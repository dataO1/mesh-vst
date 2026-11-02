//! `hostcheck gui`: open and close the plugin's editor in a loop, embedded in
//! a Win32 window, at several scales and with several instances open at once.
//! Windows only (run it under Wine from Linux: `nix run .#wine-test`).
//!
//! Every step prints a line before it runs, so a hang shows where it
//! stopped. A watchdog ends the run with exit code 3 when one step takes
//! longer than `--step-timeout` seconds.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clack_extensions::gui::{GuiApiType, GuiConfiguration, GuiSize, HostGui, HostGuiImpl, PluginGui};
use clack_host::prelude::*;

use crate::{Error, PLUGIN_ID};

pub struct GuiHost;

pub struct GuiShared {
    callback: Arc<AtomicBool>,
}

impl<'a> SharedHandler<'a> for GuiShared {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {
        self.callback.store(true, Ordering::Release);
    }
}

impl HostGuiImpl for GuiShared {
    fn resize_hints_changed(&self) {}
    fn request_resize(&self, _new_size: GuiSize) -> Result<(), HostError> {
        Ok(())
    }
    fn request_show(&self) -> Result<(), HostError> {
        Ok(())
    }
    fn request_hide(&self) -> Result<(), HostError> {
        Ok(())
    }
    fn closed(&self, _was_destroyed: bool) {}
}

impl HostHandlers for GuiHost {
    type Shared<'a> = GuiShared;
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();

    fn declare_extensions(builder: &mut HostExtensions<Self>, _shared: &Self::Shared<'_>) {
        builder.register::<HostGui>();
    }
}

pub struct Settings {
    pub cycles: usize,
    pub instances: usize,
    pub scales: Vec<f64>,
    /// How long each editor stays open, pumping messages.
    pub open_ms: u64,
    pub step_timeout: u64,
}

/// The current step, for the watchdog: a step number and when it started.
struct Watch {
    started: AtomicU64,
    step: std::sync::Mutex<String>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Watch {
    fn step(&self, s: String) {
        println!("step: {s}");
        use std::io::Write;
        let _ = std::io::stdout().flush();
        if let Ok(mut g) = self.step.lock() {
            *g = s;
        }
        self.started.store(now_ms(), Ordering::Release);
    }
}

pub fn run(entry: &PluginEntry, s: &Settings) -> Result<(), Error> {
    let watch = Arc::new(Watch { started: AtomicU64::new(now_ms()), step: std::sync::Mutex::new("start".into()) });
    {
        let watch = watch.clone();
        let limit = s.step_timeout * 1000;
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            let elapsed = now_ms().saturating_sub(watch.started.load(Ordering::Acquire));
            if elapsed > limit {
                let step = watch.step.lock().map(|g| g.clone()).unwrap_or_default();
                eprintln!("HANG: no progress for {}s in step: {step}", elapsed / 1000);
                std::process::exit(3);
            }
        });
    }

    let host_info = HostInfo::new("hostcheck", "mesh vst", "https://github.com/dataO1/mesh-vst", "0.1")?;
    let factory = entry.get_plugin_factory().ok_or("no plugin factory")?;
    let descriptor = factory
        .plugin_descriptors()
        .find(|d| d.id().is_some_and(|id| id.to_bytes() == PLUGIN_ID))
        .ok_or("mesh vst not in the bundle")?;
    let id = descriptor.id().ok_or("no id")?;

    let mut instances = Vec::new();
    for i in 0..s.instances {
        watch.step(format!("instance {i}: create"));
        let callback = Arc::new(AtomicBool::new(false));
        let cb = callback.clone();
        let instance = PluginInstance::<GuiHost>::new(move |_| GuiShared { callback: cb }, |_| (), entry, id, &host_info)?;
        instances.push((instance, callback));
    }
    let config = GuiConfiguration { api_type: GuiApiType::WIN32, is_floating: false };
    for (i, (instance, _)) in instances.iter_mut().enumerate() {
        let handle = instance.plugin_handle();
        let gui = handle.get_extension::<PluginGui>().ok_or("no gui extension")?;
        if !gui.is_api_supported(&handle, config) {
            return Err(format!("instance {i}: embedded win32 editor not supported").into());
        }
    }

    for cycle in 0..s.cycles {
        let scale = s.scales[cycle % s.scales.len()];
        let mut parents = Vec::new();
        for (i, (instance, _)) in instances.iter_mut().enumerate() {
            let handle = instance.plugin_handle();
            let gui = handle.get_extension::<PluginGui>().ok_or("no gui extension")?;
            watch.step(format!("cycle {cycle} instance {i}: gui.create"));
            gui.create(&handle, config).map_err(|e| format!("gui.create: {e:?}"))?;
            watch.step(format!("cycle {cycle} instance {i}: set_scale {scale}"));
            let _ = gui.set_scale(&handle, scale);
            let size = gui.get_size(&handle).unwrap_or(GuiSize { width: 800, height: 600 });
            watch.step(format!("cycle {cycle} instance {i}: parent window {}x{}", size.width, size.height));
            let parent = win::Parent::new(size.width as i32, size.height as i32)?;
            watch.step(format!("cycle {cycle} instance {i}: set_parent"));
            // SAFETY: the parent window outlives the editor (destroyed after gui.destroy).
            unsafe { gui.set_parent(&handle, clack_extensions::gui::Window::from_win32_hwnd(parent.hwnd)) }.map_err(|e| format!("set_parent: {e:?}"))?;
            watch.step(format!("cycle {cycle} instance {i}: show"));
            gui.show(&handle).map_err(|e| format!("show: {e:?}"))?;
            parents.push(parent);
        }
        watch.step(format!("cycle {cycle}: pump {} ms", s.open_ms));
        let end = Instant::now() + Duration::from_millis(s.open_ms);
        while Instant::now() < end {
            win::pump();
            for (instance, callback) in instances.iter_mut() {
                if callback.swap(false, Ordering::AcqRel) {
                    instance.call_on_main_thread_callback();
                }
            }
            std::thread::sleep(Duration::from_millis(5));
            // Pumping is progress: the watchdog only catches a blocked loop.
            watch.started.store(now_ms(), Ordering::Release);
        }
        for (i, (instance, _)) in instances.iter_mut().enumerate() {
            let handle = instance.plugin_handle();
            let gui = handle.get_extension::<PluginGui>().ok_or("no gui extension")?;
            if cycle % 2 == 1 {
                watch.step(format!("cycle {cycle} instance {i}: hide"));
                let _ = gui.hide(&handle);
            }
            watch.step(format!("cycle {cycle} instance {i}: gui.destroy"));
            gui.destroy(&handle);
        }
        watch.step(format!("cycle {cycle}: destroy parents"));
        drop(parents);
        win::pump();
        println!("cycle {cycle} ok (scale {scale})");
    }
    watch.step("drop instances".into());
    drop(instances);
    println!("gui: {} cycles, {} instances, scales {:?}: ok", s.cycles, s.instances, s.scales);
    Ok(())
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    pub struct Parent {
        pub hwnd: *mut c_void,
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        DefWindowProcW(hwnd, msg, w, l)
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    impl Parent {
        pub fn new(w: i32, h: i32) -> Result<Self, crate::Error> {
            let class = wide("hostcheck-parent");
            let title = wide("hostcheck");
            // SAFETY: plain Win32 calls with valid, NUL-terminated strings.
            unsafe {
                let inst = GetModuleHandleW(std::ptr::null());
                let wc = WNDCLASSW {
                    style: 0,
                    lpfnWndProc: Some(proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: inst,
                    hIcon: std::ptr::null_mut(),
                    hCursor: std::ptr::null_mut(),
                    hbrBackground: std::ptr::null_mut(),
                    lpszMenuName: std::ptr::null(),
                    lpszClassName: class.as_ptr(),
                };
                // Fails harmlessly when the class exists already.
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(0, class.as_ptr(), title.as_ptr(), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 50, 50, w + 16, h + 39, std::ptr::null_mut(), std::ptr::null_mut(), inst, std::ptr::null());
                if hwnd.is_null() {
                    return Err("CreateWindowExW failed".into());
                }
                Ok(Self { hwnd })
            }
        }
    }

    impl Drop for Parent {
        fn drop(&mut self) {
            // SAFETY: our own window.
            unsafe { DestroyWindow(self.hwnd) };
        }
    }

    pub fn pump() {
        // SAFETY: a standard message loop step.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

#[cfg(not(windows))]
mod win {
    use std::ffi::c_void;

    pub struct Parent {
        pub hwnd: *mut c_void,
    }

    impl Parent {
        pub fn new(_w: i32, _h: i32) -> Result<Self, crate::Error> {
            Err("hostcheck gui embeds the editor in a Win32 window: run the Windows build (nix run .#wine-test)".into())
        }
    }

    pub fn pump() {}
}
