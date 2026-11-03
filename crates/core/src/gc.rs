//! RT-safe garbage collection for audio buffers
//!
//! This module provides a global `basedrop` collector that enables deferred
//! deallocation of large audio buffers. When a `Shared<T>` pointer is dropped
//! on the audio thread, it doesn't immediately free memory - instead it enqueues
//! the pointer for collection by a background GC thread.
//!
//! ## Why This Matters
//!
//! Memory deallocation involves system calls (munmap, madvise) that can take
//! 100ms+ for large buffers like `StemBuffers` (~450MB). This would cause
//! audio underruns if done on the RT audio thread.
//!
//! With `basedrop::Shared<T>`:
//! - Drop on RT thread: ~50ns (just enqueues a pointer)
//! - Actual deallocation: happens on GC thread where latency doesn't matter
//!
//! ## Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │                        Application Startup                          │
//! │                               │                                     │
//! │                    ┌──────────▼──────────┐                          │
//! │                    │   gc_handle()       │  First call initializes  │
//! │                    │   OnceLock<Handle>  │  the GC system           │
//! │                    └──────────┬──────────┘                          │
//! │                               │                                     │
//! │              ┌────────────────┴────────────────┐                    │
//! │              │                                 │                    │
//! │   ┌──────────▼──────────┐          ┌──────────▼──────────┐         │
//! │   │   audio-gc thread   │          │    Handle (Clone)   │         │
//! │   │   owns Collector    │◄─────────│  distributed to     │         │
//! │   │   runs collect()    │  mpsc    │  all threads        │         │
//! │   │   every 100ms       │          └─────────────────────┘         │
//! │   └─────────────────────┘                                          │
//! └─────────────────────────────────────────────────────────────────────┘
//!
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │                        Runtime Operation                            │
//! │                                                                     │
//! │   UI Thread                         Audio RT Thread                 │
//! │   ┌────────────────┐                ┌────────────────┐              │
//! │   │ Load new track │                │ Replace deck   │              │
//! │   │                │                │ track with new │              │
//! │   │ Shared::new()  │────────────────│                │              │
//! │   │ ~1µs           │   command      │ Old Shared     │              │
//! │   └────────────────┘   queue        │ dropped ~50ns  │              │
//! │                                     └───────┬────────┘              │
//! │                                             │ enqueue               │
//! │                                             ▼                       │
//! │                              ┌──────────────────────────┐           │
//! │                              │    audio-gc thread       │           │
//! │                              │    collector.collect()   │           │
//! │                              │    actual dealloc ~100ms │           │
//! │                              │    (doesn't block RT)    │           │
//! │                              └──────────────────────────┘           │
//! └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! ## When to Use `Shared<T>` vs `Arc<T>`
//!
//! | Type | Use Case | Drop Behavior |
//! |------|----------|---------------|
//! | `Shared<T>` | Large buffers (audio, images) that may be dropped on RT threads | Deferred to GC thread |
//! | `Arc<T>` | Small data, config, metadata not dropped on RT threads | Immediate deallocation |
//!
//! **Rule of thumb**: Use `Shared<T>` for any data that:
//! 1. Is large (>1MB)
//! 2. Might be dropped on the audio callback thread
//! 3. Would cause latency spikes if deallocated synchronously
//!
//! ## Performance Characteristics
//!
//! | Operation | Time | Notes |
//! |-----------|------|-------|
//! | `Shared::new()` | ~1µs | Same as `Arc::new()` + handle lookup |
//! | `Shared::clone()` | ~10ns | Atomic increment, same as `Arc` |
//! | `Shared::drop()` (not last ref) | ~10ns | Atomic decrement, same as `Arc` |
//! | `Shared::drop()` (last ref) | ~50ns | Enqueues pointer, no syscalls |
//! | `collector.collect()` | varies | Actual deallocation, 100ms+ for large buffers |
//!
//! ## Thread Safety
//!
//! - `Handle`: `Clone + Send + Sync` - can be shared across threads
//! - `Shared<T>`: `Clone + Send + Sync` (if T is) - same semantics as `Arc<T>`
//! - `Collector`: `!Sync` - must stay on one thread (the audio-gc thread)
//!
//! ## Usage
//!
//! ```ignore
//! use basedrop::Shared;
//! use crate::gc::gc_handle;
//!
//! // Create a Shared pointer (instead of Arc)
//! let data = Shared::new(&gc_handle(), StemBuffers::with_length(1000));
//!
//! // Clone works the same as Arc
//! let data2 = data.clone();
//!
//! // When dropped on any thread, deallocation is deferred to GC thread
//! drop(data);
//! drop(data2);  // Last reference - queued for GC, not freed immediately
//! ```
//!
//! ## Caveats
//!
//! 1. **Memory is not freed immediately**: After dropping the last `Shared<T>`,
//!    memory stays allocated until the next GC cycle (up to 100ms).
//!
//! 2. **Debug trait**: `Shared<T>` does not implement `Debug`. Use wrapper types
//!    with manual `Debug` impls if needed (see `StemsLoadResult` in mesh-cue).
//!
//! 3. **The GC thread stops with its last user**: a plugin instance holds a
//!    [`GcUser`]. When the last one drops, the thread collects once more and
//!    ends, so no thread runs on in a plugin DLL the host unloads (a thread
//!    left running there wakes in unmapped memory and crashes the host).
//!    The next `gc_handle()` or `GcUser::new()` starts a new collector. A
//!    `Shared` dropped while no collector runs is leaked, never freed unsafely.

use basedrop::{Collector, Handle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// The running collector: its handle, its thread and the plugin instances using it.
struct Gc {
    handle: Handle,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    users: usize,
}

static GC: Mutex<Option<Gc>> = Mutex::new(None);

/// Start the GC thread: it owns the Collector (`!Sync`) and sends back a handle.
fn start() -> Gc {
    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let thread = thread::Builder::new()
        .name("audio-gc".to_string())
        .spawn(move || {
            let mut collector = Collector::new();
            tx.send(collector.handle()).expect("Failed to send GC handle");
            log::info!("Audio GC thread started");
            while !stop_thread.load(Ordering::Acquire) {
                collector.collect();
                // 100ms is fast enough for memory reclamation; `GcUser::drop`
                // unparks the thread to stop it at once.
                thread::park_timeout(Duration::from_millis(100));
            }
            collector.collect();
            log::info!("Audio GC thread stopped");
        })
        .expect("Failed to spawn audio GC thread");
    let handle = rx.recv().expect("Failed to receive GC handle");
    Gc { handle, stop, thread, users: 0 }
}

/// Get a handle for creating Shared<T> allocations
///
/// Call this when you need to wrap a value in `Shared<T>`.
/// The handle is lightweight and can be cloned.
///
/// ## Example
///
/// ```ignore
/// use basedrop::Shared;
/// use crate::gc::gc_handle;
///
/// let stems = Shared::new(&gc_handle(), StemBuffers::with_length(1000));
/// ```
pub fn gc_handle() -> Handle {
    let mut g = GC.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(start).handle.clone()
}

/// Keeps the GC thread alive; the last one to drop stops and joins it.
/// Not for the audio thread (starting and joining block).
pub struct GcUser(());

impl GcUser {
    pub fn new() -> Self {
        let mut g = GC.lock().unwrap_or_else(|e| e.into_inner());
        g.get_or_insert_with(start).users += 1;
        GcUser(())
    }
}

impl Default for GcUser {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for GcUser {
    fn drop(&mut self) {
        let last = {
            let mut g = GC.lock().unwrap_or_else(|e| e.into_inner());
            match g.as_mut() {
                Some(gc) if gc.users > 1 => {
                    gc.users -= 1;
                    None
                }
                Some(_) => g.take(),
                None => None,
            }
        };
        if let Some(gc) = last {
            gc.stop.store(true, Ordering::Release);
            gc.thread.thread().unpark();
            let _ = gc.thread.join();
        }
    }
}

/// Whether a collector thread runs (for tests).
pub fn running() -> bool {
    GC.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_user_stops_the_thread_and_a_new_one_restarts_it() {
        // Other tests share the global collector: hold a user while checking.
        let a = GcUser::new();
        let b = GcUser::new();
        let shared = basedrop::Shared::new(&gc_handle(), vec![0u8; 1024]);
        drop(a);
        assert!(running());
        drop(shared);
        drop(b);
        let c = GcUser::new();
        assert!(running());
        drop(c);
    }
}
