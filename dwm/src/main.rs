//! A Rust stand-in for dwm.exe. FOR A THROWAWAY VM ONLY: when it fails, the screen stays black.
//!
//! Winlogon starts it in dwm.exe's place, under the DWM account. It registers this process with Windows as
//! the session's window manager and then runs Microsoft's engine (dwmredir, dwmcore, uDWM), the same job
//! the original does. See ../compose/DWM-NOTES.md for where the steps come from. Everything here relies on
//! undocumented calls that can change with any Windows update.
#![windows_subsystem = "windows"]
use std::ffi::c_void;
use std::io::Write;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use ui::windows::core::*;
use ui::windows::Win32::Foundation::*;
use ui::windows::Win32::System::LibraryLoader::*;
use ui::windows::Win32::System::Threading::*;
use ui::windows::Win32::UI::WindowsAndMessaging::*;

/// Next to the program, so the DWM account must be allowed to write there.
fn log(s: &str) {
    let path = std::env::current_exe().unwrap_or_default().with_extension("log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{:>6} {s}", std::process::id());
    }
}

/// Finds a function by name, or by number for exports without one.
fn find(dll: &str, name: Option<&str>, number: u16) -> std::result::Result<*const c_void, String> {
    unsafe {
        let m = LoadLibraryW(&HSTRING::from(dll)).map_err(|e| format!("{dll} did not load: {e}"))?;
        let z = name.map(|n| format!("{n}\0"));
        let p = z.as_ref().map_or(PCSTR(number as usize as *const u8), |z| PCSTR(z.as_ptr()));
        GetProcAddress(m, p)
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{dll} has no {}", name.map_or(format!("#{number}"), String::from)))
    }
}

/// Casts a found function to its type; use inside `unsafe`.
macro_rules! import {
    ($dll:expr, $name:literal, $t:ty) => {
        std::mem::transmute::<*const c_void, $t>(find($dll, Some($name), 0)?)
    };
    ($dll:expr, #$n:literal, $t:ty) => {
        std::mem::transmute::<*const c_void, $t>(find($dll, None, $n)?)
    };
}

// ---------------------------------------------------------------- the port to Winlogon

type AlpcSend = unsafe extern "system" fn(
    usize,
    u32,
    *mut PortMessage,
    *mut c_void,
    *mut PortMessage,
    *mut usize,
    *mut c_void,
    *const i64,
) -> i32;

/// A kernel PORT_MESSAGE (0x28 bytes) followed by up to 16 bytes of our own.
#[repr(C)]
#[derive(Default)]
struct PortMessage {
    data_len: u16,
    total_len: u16,
    kind: u16,
    info: u16,
    process: u64,
    thread: u64,
    id: u64,
    view: u64,
    number: u32,
    status: u32,
    payload: u64,
}

const HEADER: u16 = 0x28;
static PORT: AtomicUsize = AtomicUsize::new(0);
static SEND: AtomicUsize = AtomicUsize::new(0);

fn message(number: u32, payload: Option<u64>) -> PortMessage {
    let data_len = if payload.is_some() { 16 } else { 8 };
    PortMessage { data_len, total_len: HEADER + data_len, number, payload: payload.unwrap_or(0), ..Default::default() }
}

/// Sends a one-way message, or a question when `ask` is set, and returns the status.
fn post(mut m: PortMessage, ask: bool) -> i32 {
    let (port, send) = (PORT.load(SeqCst), SEND.load(SeqCst));
    if port == 0 || send == 0 {
        return 0;
    }
    unsafe {
        let send: AlpcSend = std::mem::transmute(send);
        let p: *mut PortMessage = &mut m;
        if !ask {
            return send(port, 0x10000, p, null_mut(), null_mut(), null_mut(), null_mut(), null());
        }
        let mut attributes = [0u32; 16];
        attributes[0] = 0x4000_0000;
        let mut len = size_of::<PortMessage>();
        let r = send(port, 0x20000, p, attributes.as_mut_ptr() as *mut _, p, &mut len, null_mut(), null());
        if r < 0 {
            r
        } else {
            (*p).status as i32
        }
    }
}

/// Tells the window manager that a system-wide setting changed.
fn notify(what: u32) {
    let number = 0x4000_002f;
    post(message(number, Some(number as u64 | (what as u64) << 32)), false);
}

// ---------------------------------------------------------------- messages from Windows

/// The object the port hands us with each message; we only know these four entries of its table.
#[repr(C)]
struct Incoming {
    table: *const IncomingTable,
}
#[repr(C)]
struct IncomingTable {
    unknown: [usize; 2],
    message: unsafe extern "system" fn(*mut Incoming) -> *const PortMessage,
    reply: unsafe extern "system" fn(*mut Incoming, i32) -> i32,
}

static WINDOW: AtomicUsize = AtomicUsize::new(0);
static EXIT: AtomicU32 = AtomicU32::new(0);
/// The code Windows uses for "the session is ending", which is not a failure.
const SESSION_ENDS: u32 = 0xd000_02fe;

unsafe extern "system" fn on_message(m: *mut Incoming, _: usize, handled: *mut i32, stop: *mut i32) -> i32 {
    let p = &*((*(*m).table).message)(m);
    *handled = 1;
    *stop = 0;
    let kind = p.kind & 0xff;
    match (kind, p.number) {
        // Asked to leave: answer first, then close.
        (1, 0x2000_0001 | 0x2000_0003) => {
            log(&format!("asked to stop ({:x})", p.number));
            ((*(*m).table).reply)(m, 0);
            *stop = 1;
            EXIT.store(SESSION_ENDS, SeqCst);
            let _ = PostMessageW(Some(HWND(WINDOW.load(SeqCst) as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        (1 | 3, 0x2000_0002 | 0x2000_0034) => log(&format!("message {:x} noted", p.number)),
        (1 | 3, _) => *handled = 0,
        _ => {}
    }
    0
}

unsafe extern "system" fn on_window(w: HWND, msg: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    match msg {
        WM_DESTROY => PostQuitMessage(0),
        WM_CLOSE => drop(DestroyWindow(w)),
        WM_SYSCOLORCHANGE => notify(8),
        WM_THEMECHANGED => notify(4),
        _ => return DefWindowProcW(w, msg, a, b),
    }
    LRESULT(0)
}

fn window() -> Result<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(on_window),
            hInstance: inst.into(),
            lpszClassName: w!("Dwm"),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(Error::from_thread());
        }
        let title = w!("DWM Notification Window");
        let style = WS_POPUP | WS_CLIPCHILDREN;
        let w = CreateWindowExW(WINDOW_EX_STYLE(0), w!("Dwm"), title, style, 0, 0, 0, 0, None, None, Some(inst.into()), None)?;
        for m in [WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED, 0x31b] {
            let _ = ChangeWindowMessageFilterEx(w, m, MSGFLT_ALLOW, None);
        }
        Ok(w)
    }
}

// ---------------------------------------------------------------- startup, in the original's order

fn check(step: &str, r: i32) -> std::result::Result<(), String> {
    if r < 0 {
        return Err(format!("{step} failed: {r:08x}"));
    }
    log(&format!("{step}: ok ({r:x})"));
    Ok(())
}

fn check_bool(step: &str, r: i32) -> std::result::Result<(), String> {
    let e = unsafe { GetLastError() };
    if r == 0 {
        return Err(format!("{step} refused, error {}", e.0));
    }
    log(&format!("{step}: ok"));
    Ok(())
}

// ---------------------------------------------------------------- the manager object the port wants
// dwm.exe hands DwmInitializePort (and the window manager, ordinal 101) a multi-interface C++ object, not a blank
// buffer: a vtable pointer at +0x00, a refcount at +0x08, a second vtable at +0x38. dwmredir calls IUnknown and
// window-manager methods through those vtables, so a zeroed buffer is a null-vtable crash (0xC0000005 in dwmredir).
// We supply real QueryInterface/AddRef/Release and S_OK stubs for the rest, in the same shape, and fill in real
// methods as the port turns out to call them.
//
// Proven from a full crash dump (parser in scratch\parsedump.ps1, via .pdata): uDWM's DwmInitializePort worker
// (dwmredir -> uDWM 0x7d520 -> 0x7d568 -> 0x7d644) QueryInterfaces THIS manager for the private host interface
// IID {3AE5DFF1-7681-484A-956A-6FD06C8E671E}, then calls that interface's slot-3 method (vtable+0x18) and
// dereferences the returned pointer as a COM object. Returning *out=this + S_OK meant uDWM called our catch-all
// stub (which returned 0) and deref'd null -> AV at udwm+0x7D6B5. We answer that one QI with a dedicated CHILD
// object whose slot-3 method returns a non-null object, so uDWM's init can proceed past the deref.
const UDWM_HOST_IID: [u8; 16] =
    [0xf1, 0xdf, 0xe5, 0x3a, 0x81, 0x76, 0x4a, 0x48, 0x95, 0x6a, 0x6f, 0xd0, 0x6c, 0x8e, 0x67, 0x1e];

/// The non-null object handed back for UDWM_HOST_IID; its slot-3 method returns something uDWM can dereference.
static CHILD: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn mgr_query(this: *mut c_void, iid: *const c_void, out: *mut *mut c_void) -> i32 {
    if !iid.is_null() {
        let asked = std::slice::from_raw_parts(iid as *const u8, 16);
        if asked == UDWM_HOST_IID {
            let c = CHILD.load(SeqCst);
            if c != 0 {
                if !out.is_null() {
                    *out = c as *mut c_void;
                }
                return 0;
            }
        }
    }
    if !out.is_null() {
        *out = this;
    }
    0
}
unsafe extern "system" fn mgr_addref(_this: *mut c_void) -> u32 {
    2
}
unsafe extern "system" fn mgr_release(_this: *mut c_void) -> u32 {
    1
}
unsafe extern "system" fn mgr_stub(_this: *mut c_void) -> i32 {
    0
}
/// Slot 3 (vtable+0x18) of the host interface: uDWM derefs the return as a COM object, so hand back a non-null
/// object (the child itself). Returns a pointer, not an HRESULT.
unsafe extern "system" fn child_get(this: *mut c_void) -> *mut c_void {
    this
}

/// A stand-in for dwm.exe's window-manager object, in the layout the port reads.
fn make_manager() -> *mut [usize; 32] {
    let vtable = || {
        let v: &'static mut [usize; 24] = Box::leak(Box::new([mgr_stub as usize; 24]));
        v[0] = mgr_query as usize;
        v[1] = mgr_addref as usize;
        v[2] = mgr_release as usize;
        v.as_ptr() as usize
    };
    // The child object uDWM fetches via QueryInterface(UDWM_HOST_IID); its slot-3 method returns non-null so
    // uDWM's init does not deref a null (udwm+0x7D6B5). Its own vtable[1] is AddRef (returns >=0), which uDWM
    // calls next with (IID,&out) and only tests for a negative HRESULT, tolerating an unset out-param.
    let cv: &'static mut [usize; 24] = Box::leak(Box::new([mgr_stub as usize; 24]));
    cv[0] = mgr_query as usize;
    cv[1] = mgr_addref as usize;
    cv[2] = mgr_release as usize;
    cv[3] = child_get as usize; // vtable+0x18
    let child: &'static mut [usize; 32] = Box::leak(Box::new([0usize; 32]));
    child[0] = cv.as_ptr() as usize;
    child[1] = 1;
    CHILD.store(child.as_ptr() as usize, SeqCst);

    let obj: &'static mut [usize; 32] = Box::leak(Box::new([0usize; 32]));
    obj[0] = vtable(); // +0x00 primary vtable
    obj[1] = 1; // +0x08 refcount
    obj[7] = vtable(); // +0x38 secondary vtable
    obj as *mut [usize; 32]
}

fn start() -> std::result::Result<(), String> {
    type Hr0 = unsafe extern "system" fn() -> i32;
    type Handler = unsafe extern "system" fn(*mut Incoming, usize, *mut i32, *mut i32) -> i32;
    type InitPort = unsafe extern "system" fn(*mut [usize; 32], Handler, *mut usize, *mut i32) -> i32;
    type Session = unsafe extern "system" fn(usize) -> i32;
    type Engine = unsafe extern "system" fn(u32, *mut usize) -> i32;
    type Priority = unsafe extern "system" fn(HANDLE, u32) -> i32;
    type Manager = unsafe extern "system" fn(*mut [usize; 32]) -> i32;
    type SetInfo = unsafe extern "system" fn(isize, u32, *const u32, u32) -> i32;

    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
        let set: SetInfo = import!("ntdll.dll", "NtSetInformationProcess", SetInfo);
        log(&format!("process setting 0x36: {:x}", set(-1, 0x36, &1, 4)));
        check("DXGIDeclareAdapterRemovalSupport", import!("dxgi.dll", "DXGIDeclareAdapterRemovalSupport", Hr0)())?;
        SEND.store(find("ntdll.dll", Some("NtAlpcSendWaitReceivePort"), 0)? as usize, SeqCst);

        let w = window().map_err(|e| format!("notification window: {e}"))?;
        WINDOW.store(w.0 as usize, SeqCst);

        // dwm.exe passes a window-manager object here (two vtables + a refcount), not a blank buffer; see make_manager.
        let manager = make_manager();
        let (mut port, mut taken) = (0usize, 0i32);
        let redirection = "api-ms-win-composition-redirection-l1-1-0.dll";
        let init = import!(redirection, "DwmInitializePort", InitPort);
        check("DwmInitializePort", init(manager, on_message, &mut port, &mut taken))?;
        PORT.store(port, SeqCst);
        log(&format!("port {port:x}, composition taken: {taken}"));

        if taken == 0 {
            SetLastError(WIN32_ERROR(0));
            let private = "api-ms-win-rtcore-ntuser-private-l1-1-0.dll";
            check_bool("RegisterSessionPort", import!(private, "RegisterSessionPort", Session)(port))?;
            let mut out = 0;
            let engine = import!("dwmcore.dll", "MilCompositionEngine_Initialize", Engine);
            check("MilCompositionEngine_Initialize", engine(0x0f, &mut out))?;
        }
        let gdi = import!("gdi32.dll", "D3DKMTSetProcessSchedulingPriorityClass", Priority);
        log(&format!("GPU priority: {:x}", gdi(GetCurrentProcess(), 5)));
        if taken == 0 {
            let wm = "api-ms-win-composition-windowmanager-l1-1-0.dll";
            check("window manager", import!(wm, #101, Manager)(manager))?;
        }
        if port != 0 {
            check("announce start", post(message(0x4000_0025, None), false))?;
            SetLastError(WIN32_ERROR(0));
            let private = "api-ms-win-rtcore-ntuser-private-l1-1-2.dll";
            check_bool("DwmKernelStartup", import!(private, "DwmKernelStartup", Hr0)())?;
            check("announce ready", post(message(0x4000_0026, None), false))?;
            let number = 0x8000_000a;
            check("first frame", post(message(number, Some(number as u64)), true))?;
        }
    }
    Ok(())
}

fn main() {
    std::panic::set_hook(Box::new(|i| log(&format!("crashed: {i}"))));
    log(&format!("--- started: {}", std::env::args().skip(1).collect::<Vec<_>>().join(" ")));
    let code = match start() {
        Ok(()) => unsafe {
            log("running as the window manager");
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            EXIT.load(SeqCst)
        },
        Err(e) => {
            log(&e);
            0x8898_0003
        }
    };
    log(&format!("ended with {code:x}"));
    std::process::exit(code as i32);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    /// These offsets are what the original writes to; the kernel rejects a message that is off by a byte.
    #[test]
    fn messages_match_the_original() {
        assert_eq!(size_of::<PortMessage>(), 0x38);
        assert_eq!(offset_of!(PortMessage, number), 0x28);
        assert_eq!(offset_of!(PortMessage, status), 0x2c);
        assert_eq!(offset_of!(PortMessage, payload), 0x30);
        let short = message(0x4000_0025, None);
        assert_eq!((short.data_len, short.total_len), (8, 0x30));
        let long = message(0x4000_002f, Some(1));
        assert_eq!((long.data_len, long.total_len), (0x10, 0x38));
    }

    #[test]
    fn callback_table_matches_the_original() {
        assert_eq!(offset_of!(IncomingTable, message), 0x10);
        assert_eq!(offset_of!(IncomingTable, reply), 0x18);
    }
}
