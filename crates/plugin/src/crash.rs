//! Crash and error reports, written to `<cache dir>/mesh-vst/reports/`
//! (`%LOCALAPPDATA%\mesh-vst\reports` on Windows). The editor offers them for
//! sending on its next start (see `report`).
//!
//! - Panics (any thread): the panic hook writes a JSON report with the
//!   message, the place, a backtrace and the frames' offsets in this module.
//!   A panic that reaches the host aborts the host, so the hook is the only
//!   chance to record it.
//! - Native crashes on Windows (access violation, stack overflow, illegal
//!   instruction): a vectored exception handler writes a small `.crash` file
//!   when the faulting address lies inside this module, then lets the host's
//!   own handling go on. Crashes in the host or other plugins are ignored.
//!   The next start turns the file into a report (`collect`).
//! - wgpu validation errors: logged and reported once per process, instead of
//!   wgpu's default panic (see `visual`).
//!
//! The frames' module offsets resolve against the build's debug file
//! (`nix run .#symbolize -- report.json`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};

use serde::{Deserialize, Serialize};

/// What the report knows about the setup, filled in as the plugin learns it.
#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct Meta {
    pub plugin_version: String,
    /// CLAP or VST3, from this module's file name.
    pub format: String,
    pub os: String,
    pub arch: String,
    /// The host program (the DAW's executable name).
    pub host_exe: String,
    pub module: String,
    pub sample_rate: Option<f64>,
    pub max_block: Option<u32>,
    pub layout: Option<String>,
    pub gpu: Option<String>,
    pub gpu_backend: Option<String>,
    pub scale: Option<f64>,
}

#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct Report {
    /// `panic`, `native`, `wgpu` or `bug`.
    pub kind: String,
    pub time: String,
    pub pid: u32,
    pub message: String,
    pub location: Option<String>,
    pub thread: Option<String>,
    pub backtrace: Option<String>,
    /// Frame addresses as offsets in this module (`0x1a2b3c`), for symbolizing.
    pub frames: Vec<String>,
    pub meta: Meta,
    /// The end of the log file at the time of writing.
    pub log_tail: String,
    /// What the user wrote (bug reports).
    pub note: Option<String>,
}

static META: Mutex<Option<Meta>> = Mutex::new(None);
static INSTALL: Once = Once::new();
static WGPU_REPORTED: AtomicBool = AtomicBool::new(false);

pub fn dir() -> Option<PathBuf> {
    dirs::cache_dir().map(|d| d.join("mesh-vst").join("reports"))
}

/// Install the panic hook and (Windows) the exception handler, once per process.
pub fn install() {
    INSTALL.call_once(|| {
        if let Some(d) = dir() {
            let _ = std::fs::create_dir_all(&d);
        }
        update(|_| {});
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let message = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".into());
            let location = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
            let backtrace = std::backtrace::Backtrace::force_capture().to_string();
            let mut r = new_report("panic", message);
            r.location = location;
            r.thread = std::thread::current().name().map(str::to_string);
            r.backtrace = Some(backtrace);
            r.frames = module_frames();
            crate::log::log!("panic: {} at {}", r.message, r.location.as_deref().unwrap_or("?"));
            save(&r);
            previous(info);
        }));
        // iced's GPU device: wgpu errors into the log and a report instead
        // of a panic, and the chosen GPU into the setup info.
        let _ = iced_wgpu::hooks::ERROR.set(|e| wgpu_error(e));
        let _ = iced_wgpu::hooks::ADAPTER.set(|a| {
            update(|m| {
                m.gpu = Some(format!("{} ({:?}, {} {})", a.name, a.device_type, a.driver, a.driver_info));
                m.gpu_backend = Some(format!("{:?}", a.backend));
            })
        });
        #[cfg(windows)]
        native::install();
    });
}

/// Change the setup info. Never call from the audio thread.
pub fn update(f: impl FnOnce(&mut Meta)) {
    let Ok(mut g) = META.lock() else { return };
    let m = g.get_or_insert_with(base_meta);
    f(m);
    #[cfg(windows)]
    native::save_session(m);
}

fn base_meta() -> Meta {
    let module = module_path().map(|p| p.display().to_string()).unwrap_or_default();
    let lower = module.to_lowercase();
    let format = if lower.ends_with(".clap") {
        "CLAP"
    } else if lower.contains(".vst3") {
        "VST3"
    } else {
        "standalone"
    };
    Meta {
        plugin_version: env!("CARGO_PKG_VERSION").into(),
        format: format.into(),
        os: os_version(),
        arch: std::env::consts::ARCH.into(),
        host_exe: std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default(),
        module,
        ..Meta::default()
    }
}

pub fn meta() -> Meta {
    // try_lock: the panic hook may run while the lock is held.
    META.try_lock().ok().and_then(|g| g.clone()).unwrap_or_else(base_meta)
}

pub fn new_report(kind: &str, message: String) -> Report {
    Report {
        kind: kind.into(),
        time: crate::log::stamp(),
        pid: std::process::id(),
        message,
        meta: meta(),
        log_tail: log_tail(32 * 1024),
        ..Report::default()
    }
}

/// Write a report file; returns its path.
pub fn save(r: &Report) -> Option<PathBuf> {
    let d = dir()?;
    let _ = std::fs::create_dir_all(&d);
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let p = d.join(format!("{ms}-{}-{}.json", r.kind, r.pid));
    std::fs::write(&p, serde_json::to_vec_pretty(r).ok()?).ok()?;
    Some(p)
}

/// A wgpu error: logged every time, reported once per process.
pub fn wgpu_error(e: &dyn std::fmt::Display) {
    let msg = e.to_string();
    crate::log::log!("wgpu error: {msg}");
    if !WGPU_REPORTED.swap(true, Ordering::AcqRel) {
        let mut r = new_report("wgpu", msg);
        r.backtrace = Some(std::backtrace::Backtrace::force_capture().to_string());
        r.frames = module_frames();
        save(&r);
    }
}

/// The reports waiting to be sent: turns native `.crash` files into reports
/// first. Newest first.
pub fn collect() -> Vec<PathBuf> {
    let Some(d) = dir() else { return Vec::new() };
    #[cfg(windows)]
    native::convert(&d);
    let mut v: Vec<PathBuf> = std::fs::read_dir(&d)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json") && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("session-")))
        .collect();
    v.sort();
    v.reverse();
    v
}

pub fn load(p: &std::path::Path) -> Option<Report> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

/// The last `max` bytes of the log, from a line start.
pub fn log_tail(max: usize) -> String {
    let Some(p) = crate::log::path() else { return String::new() };
    let Ok(bytes) = std::fs::read(p) else { return String::new() };
    let start = bytes.len().saturating_sub(max);
    let s = String::from_utf8_lossy(&bytes[start..]).into_owned();
    match (start > 0, s.find('\n')) {
        (true, Some(i)) => s[i + 1..].to_string(),
        _ => s,
    }
}

/// The current stack's frames that lie in this module, as offsets.
fn module_frames() -> Vec<String> {
    let Some((base, size)) = module_range() else { return Vec::new() };
    let mut v = Vec::new();
    backtrace::trace(|f| {
        let ip = f.ip() as usize;
        if ip >= base && ip < base + size {
            v.push(format!("{:#x}", ip - base));
        }
        v.len() < 64
    });
    v
}

/// This module's file.
pub fn module_path() -> Option<PathBuf> {
    #[cfg(windows)]
    return native::module_path();
    #[cfg(unix)]
    {
        // SAFETY: dladdr on an address in this module; the name is a C string owned by the loader.
        unsafe {
            let mut info: libc::Dl_info = std::mem::zeroed();
            if libc::dladdr(install as *const libc::c_void, &mut info) == 0 || info.dli_fname.is_null() {
                return None;
            }
            Some(PathBuf::from(std::ffi::CStr::from_ptr(info.dli_fname).to_string_lossy().into_owned()))
        }
    }
    #[cfg(not(any(windows, unix)))]
    None
}

/// This module's load address and size.
fn module_range() -> Option<(usize, usize)> {
    #[cfg(windows)]
    return native::module_range();
    #[cfg(unix)]
    {
        // SAFETY: as in `module_path`. The size is unknown here: frames up to
        // 256 MB above the base count as ours.
        unsafe {
            let mut info: libc::Dl_info = std::mem::zeroed();
            if libc::dladdr(install as *const libc::c_void, &mut info) == 0 {
                return None;
            }
            Some((info.dli_fbase as usize, 256 << 20))
        }
    }
    #[cfg(not(any(windows, unix)))]
    None
}

fn os_version() -> String {
    #[cfg(windows)]
    return native::os_version();
    #[cfg(target_os = "linux")]
    {
        let pretty = std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|s| s.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string())))
            .unwrap_or_else(|| "Linux".into());
        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        return format!("{pretty} (kernel {})", kernel.trim());
    }
    #[allow(unreachable_code)]
    std::env::consts::OS.into()
}

#[cfg(windows)]
mod native {
    //! The Windows exception handler. It runs on the crashing thread, maybe
    //! with almost no stack left (stack overflow) and with the heap in an
    //! unknown state, so it allocates nothing: the file name is prepared at
    //! install time and the text goes through a fixed buffer.

    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
        flags: u32,
        record: *mut ExceptionRecord,
        address: *mut c_void,
        nparams: u32,
        info: [usize; 15],
    }
    #[repr(C)]
    struct ExceptionPointers {
        record: *mut ExceptionRecord,
        context: *mut c_void,
    }
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }

    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 4;
    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 2;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_ALWAYS: u32 = 2;
    const INVALID_HANDLE: isize = -1;

    #[link(name = "kernel32")]
    extern "system" {
        fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*mut ExceptionPointers) -> i32) -> *mut c_void;
        fn RemoveVectoredExceptionHandler(handle: *mut c_void) -> u32;
        fn GetModuleHandleExW(flags: u32, name: *const u16, module: *mut *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, buf: *mut u16, size: u32) -> u32;
        fn CreateFileW(name: *const u16, access: u32, share: u32, sec: *mut c_void, disposition: u32, flags: u32, template: *mut c_void) -> isize;
        fn WriteFile(file: isize, buf: *const u8, len: u32, written: *mut u32, overlapped: *mut c_void) -> i32;
        fn CloseHandle(h: isize) -> i32;
        fn RtlCaptureStackBackTrace(skip: u32, count: u32, frames: *mut *mut c_void, hash: *mut u32) -> u16;
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }

    static BASE: AtomicUsize = AtomicUsize::new(0);
    static SIZE: AtomicUsize = AtomicUsize::new(0);
    static ENTERED: AtomicBool = AtomicBool::new(false);
    /// The registered handler, removed when the host unloads this DLL.
    static HANDLER: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    /// The `.crash` file's name, NUL-terminated UTF-16, set once at install.
    static mut CRASH_FILE: [u16; 1024] = [0; 1024];

    fn module() -> *mut c_void {
        let mut m = std::ptr::null_mut();
        // SAFETY: looks up the module holding this function; no refcount change.
        unsafe {
            GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, module as *const u16, &mut m);
        }
        m
    }

    pub fn module_range() -> Option<(usize, usize)> {
        let base = module() as usize;
        if base == 0 {
            return None;
        }
        // SAFETY: a loaded PE image: e_lfanew at 0x3c, SizeOfImage at 0x50 in the NT headers.
        let size = unsafe {
            let nt = base + *((base + 0x3c) as *const u32) as usize;
            *((nt + 0x50) as *const u32) as usize
        };
        Some((base, size))
    }

    pub fn module_path() -> Option<PathBuf> {
        let mut buf = [0u16; 1024];
        // SAFETY: the buffer's size is passed along.
        let n = unsafe { GetModuleFileNameW(module(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        (n > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }

    pub fn os_version() -> String {
        let mut v = OsVersionInfo { size: std::mem::size_of::<OsVersionInfo>() as u32, major: 0, minor: 0, build: 0, platform: 0, csd: [0; 128] };
        // SAFETY: RtlGetVersion fills the struct (the real version, unlike GetVersionEx).
        unsafe { RtlGetVersion(&mut v) };
        let wine = std::env::var("WINELOADER").is_ok() || Path::new("Z:\\dev\\shm").exists();
        format!("Windows {}.{} build {}{}", v.major, v.minor, v.build, if wine { " (Wine)" } else { "" })
    }

    pub fn install() {
        let Some((base, size)) = module_range() else { return };
        BASE.store(base, Ordering::Release);
        SIZE.store(size, Ordering::Release);
        let Some(d) = super::dir() else { return };
        let path: Vec<u16> = d.join(format!("native-{}.crash", std::process::id())).as_os_str().to_string_lossy().encode_utf16().collect();
        if path.len() >= 1023 {
            return;
        }
        // SAFETY: written once here, before the handler can read it.
        unsafe {
            let dst = &mut *std::ptr::addr_of_mut!(CRASH_FILE);
            dst[..path.len()].copy_from_slice(&path);
        }
        // SAFETY: registers our handler, called last (0): the host's own come first.
        let h = unsafe { AddVectoredExceptionHandler(0, handler) };
        HANDLER.store(h, Ordering::Release);
    }

    /// Hosts load and unload plugin DLLs many times. A handler left behind
    /// after the unload points into unmapped memory and takes the host down
    /// on its next exception, so it goes with the DLL.
    #[no_mangle]
    pub extern "system" fn DllMain(_module: *mut c_void, reason: u32, _reserved: *mut c_void) -> i32 {
        const DLL_PROCESS_DETACH: u32 = 0;
        if reason == DLL_PROCESS_DETACH {
            let h = HANDLER.swap(std::ptr::null_mut(), Ordering::AcqRel);
            if !h.is_null() {
                // SAFETY: the handle AddVectoredExceptionHandler returned.
                unsafe { RemoveVectoredExceptionHandler(h) };
            }
        }
        1
    }

    /// The session's setup next to the crash file, so a native report gets
    /// the setup of the crashed process.
    pub fn save_session(m: &super::Meta) {
        if let (Some(d), Ok(j)) = (super::dir(), serde_json::to_vec(m)) {
            let _ = std::fs::write(d.join(format!("session-{}.json", std::process::id())), j);
        }
    }

    struct Buf {
        b: [u8; 4096],
        n: usize,
    }
    impl std::fmt::Write for Buf {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let s = s.as_bytes();
            let k = s.len().min(self.b.len() - self.n);
            self.b[self.n..self.n + k].copy_from_slice(&s[..k]);
            self.n += k;
            Ok(())
        }
    }

    unsafe extern "system" fn handler(info: *mut ExceptionPointers) -> i32 {
        const CONTINUE_SEARCH: i32 = 0;
        let rec = &*(*info).record;
        let fatal = matches!(rec.code, 0xC000_0005 | 0xC000_00FD | 0xC000_001D | 0xC000_0094 | 0xC000_0096 | 0xC000_0409);
        let (base, size) = (BASE.load(Ordering::Acquire), SIZE.load(Ordering::Acquire));
        let addr = rec.address as usize;
        if !fatal || addr < base || addr >= base + size || ENTERED.swap(true, Ordering::AcqRel) {
            return CONTINUE_SEARCH;
        }
        use std::fmt::Write;
        let mut out = Buf { b: [0; 4096], n: 0 };
        let _ = writeln!(out, "code={:#010x}", rec.code);
        let _ = writeln!(out, "offset={:#x}", addr - base);
        if rec.code == 0xC000_0005 && rec.nparams >= 2 {
            let _ = writeln!(out, "access={} target={:#x}", if rec.info[0] == 1 { "write" } else if rec.info[0] == 8 { "execute" } else { "read" }, rec.info[1]);
        }
        // No stack walk on a stack overflow: too little stack left for it.
        if rec.code != 0xC000_00FD {
            let mut frames = [std::ptr::null_mut::<c_void>(); 48];
            let n = RtlCaptureStackBackTrace(0, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) as usize;
            let _ = out.write_str("frames=");
            for f in &frames[..n] {
                let a = *f as usize;
                if a >= base && a < base + size {
                    let _ = write!(out, "{:#x} ", a - base);
                }
            }
            let _ = out.write_str("\n");
        }
        let file = CreateFileW(std::ptr::addr_of!(CRASH_FILE) as *const u16, GENERIC_WRITE, 0, std::ptr::null_mut(), CREATE_ALWAYS, 0, std::ptr::null_mut());
        if file != INVALID_HANDLE {
            let mut w = 0u32;
            WriteFile(file, out.b.as_ptr(), out.n as u32, &mut w, std::ptr::null_mut());
            CloseHandle(file);
        }
        CONTINUE_SEARCH
    }

    /// `.crash` files of earlier processes into reports.
    pub fn convert(dir: &Path) {
        let me = std::process::id();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let Some(pid) = name.strip_prefix("native-").and_then(|s| s.strip_suffix(".crash")).and_then(|s| s.parse::<u32>().ok()) else { continue };
            if pid == me {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k).map(str::to_string));
            let session = dir.join(format!("session-{pid}.json"));
            let mut r = super::new_report("native", String::new());
            if let Some(m) = std::fs::read(&session).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
                r.meta = m;
            }
            let code = field("code=").unwrap_or_default();
            let what = match code.as_str() {
                "0xc0000005" => "access violation",
                "0xc00000fd" => "stack overflow",
                "0xc000001d" => "illegal instruction (Rust abort)",
                "0xc0000094" => "integer division by zero",
                _ => "native crash",
            };
            r.pid = pid;
            r.message = format!("{what} ({code}) at offset {}", field("offset=").unwrap_or_default());
            r.location = field("access=");
            r.frames = field("frames=").map(|f| f.split_whitespace().map(str::to_string).collect()).unwrap_or_default();
            r.backtrace = Some(text.clone());
            if super::save(&r).is_some() {
                let _ = std::fs::remove_file(&p);
                let _ = std::fs::remove_file(&session);
            }
        }
        // Sessions that ended without a crash: drop those older than a day.
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() > 86_400);
            if old && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("session-")) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

/// `MESH_VST_TEST_CRASH=panic|native|wgpu`: crash on purpose when the editor
/// opens, to check the capture (`nix run .#wine-test` does).
pub fn test_crash() {
    match std::env::var("MESH_VST_TEST_CRASH").as_deref() {
        Ok("panic") => panic!("MESH_VST_TEST_CRASH: test panic"),
        // SAFETY: none, on purpose: a write to address 8 faults in this module.
        Ok("native") => unsafe { std::ptr::write_volatile(std::hint::black_box(8usize) as *mut u32, 1) },
        Ok("wgpu") => wgpu_error(&"MESH_VST_TEST_CRASH: test wgpu error"),
        _ => {}
    }
}
