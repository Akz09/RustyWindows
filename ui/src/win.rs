//! Windows and the event loop.
//!
//! The window procedure never touches app state: it answers what must be answered on the spot and
//! queues the rest. `pump` hands queued events to the app, so nested message loops (menus, resizing)
//! can never re-enter it.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::IContextMenu3;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Debug)]
pub struct Event {
    pub hwnd: HWND,
    pub msg: u32,
    pub w: usize,
    pub l: isize,
    /// Payload of WM_COPYDATA, copied because the sender's memory goes away.
    pub data: Vec<u8>,
}

impl Event {
    /// Mouse position in physical client pixels.
    pub fn xy(&self) -> (i32, i32) {
        ((self.l & 0xffff) as i16 as i32, ((self.l >> 16) & 0xffff) as i16 as i32)
    }
    pub fn wheel(&self) -> f32 {
        ((self.w >> 16) & 0xffff) as i16 as f32 / 120.0
    }
}

pub trait App {
    fn event(&mut self, e: Event);
    /// Draws whatever changed; returns true while something is animating.
    fn frame(&mut self) -> bool;
}

/// Never takes focus when clicked.
pub const NO_ACTIVATE: isize = 1;
/// Always stays under every other window.
pub const PIN_BOTTOM: isize = 2;
/// Receives tray icon traffic.
pub const TRAY_HOST: isize = 4;

/// Posted by worker threads when results are ready.
pub const WM_WAKE: u32 = WM_APP + 1;

thread_local! {
    static QUEUE: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
    static APP: RefCell<Option<Box<dyn App>>> = const { RefCell::new(None) };
    static ANIMATING: Cell<bool> = const { Cell::new(false) };
    /// Shell context menu being shown; it draws its own submenus.
    pub(crate) static MENU: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
}

pub fn init() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = windows::Win32::System::Ole::OleInitialize(None);
        // uxtheme ordinal 135, SetPreferredAppMode(ForceDark): dark native menus.
        if let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) {
            if let Some(f) = GetProcAddress(ux, PCSTR(135 as *const u8)) {
                let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
                f(2);
            }
        }
    }
}

pub struct WindowSpec<'a> {
    pub class: &'a str,
    pub title: &'a str,
    pub ex: WINDOW_EX_STYLE,
    pub style: WINDOW_STYLE,
    pub flags: isize,
    pub rect: RECT,
    pub owner: Option<HWND>,
}

pub fn create(s: &WindowSpec) -> Result<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let class = HSTRING::from(s.class);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconW(Some(inst.into()), PCWSTR(1 as *const u16)).unwrap_or_default(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc); // fails harmlessly when already registered
        let r = s.rect;
        let hwnd = CreateWindowExW(
            s.ex,
            &class,
            &HSTRING::from(s.title),
            s.style,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            s.owner,
            None,
            Some(inst.into()),
            None,
        )?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, s.flags);
        Ok(hwnd)
    }
}

/// Rounded corners, dark frame and a system backdrop (2 = Mica, 3 = acrylic).
pub fn backdrop(hwnd: HWND, kind: i32, round: bool) {
    unsafe {
        let set = |attr: DWMWINDOWATTRIBUTE, v: i32| {
            let _ = DwmSetWindowAttribute(hwnd, attr, &v as *const i32 as *const _, 4);
        };
        set(DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
        if round {
            set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0);
        }
        let m = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
        set(DWMWA_SYSTEMBACKDROP_TYPE, kind);
    }
}

pub fn dpi(hwnd: HWND) -> f32 {
    unsafe { GetDpiForWindow(hwnd).max(96) as f32 }
}

pub fn client(hwnd: HWND) -> (u32, u32) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    (r.right.max(1) as u32, r.bottom.max(1) as u32)
}

fn push(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) {
    QUEUE.with(|q| q.borrow_mut().push_back(Event { hwnd, msg, w: w.0, l: l.0, data: vec![] }));
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let flags = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
        match msg {
            WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => {
                let menu = MENU.with(|m| m.borrow().clone());
                if let Some(m) = menu {
                    let mut out = LRESULT(0);
                    if m.HandleMenuMsg2(msg, w, l, Some(&mut out)).is_ok() {
                        return if msg == WM_MENUCHAR { out } else { LRESULT(0) };
                    }
                }
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let _ = ValidateRect(Some(hwnd), None);
                push(hwnd, msg, w, l);
                pump();
                return LRESULT(0);
            }
            WM_CLOSE => {
                push(hwnd, msg, w, l);
                return LRESULT(0);
            }
            WM_MOUSEACTIVATE if flags & NO_ACTIVATE != 0 => return LRESULT(MA_NOACTIVATE as isize),
            WM_WINDOWPOSCHANGING if flags & PIN_BOTTOM != 0 => {
                let p = &mut *(l.0 as *mut WINDOWPOS);
                p.hwndInsertAfter = HWND_BOTTOM;
                p.flags &= !SWP_NOZORDER;
            }
            WM_GETMINMAXINFO if flags == 0 => {
                let k = dpi(hwnd) / 96.0;
                (*(l.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: (560.0 * k) as i32, y: (360.0 * k) as i32 };
                return LRESULT(0);
            }
            WM_COPYDATA if flags & TRAY_HOST != 0 => {
                let cds = &*(l.0 as *const COPYDATASTRUCT);
                if cds.dwData == 1 && !cds.lpData.is_null() {
                    let data = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize).to_vec();
                    QUEUE.with(|q| {
                        q.borrow_mut().push_back(Event { hwnd, msg, w: w.0, l: cds.dwData as isize, data })
                    });
                    // Wake the loop: a sent message alone does not return from GetMessage.
                    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                    return LRESULT(1);
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut t);
                push(hwnd, msg, w, l);
                return LRESULT(0);
            }
            WM_DPICHANGED if flags == 0 => {
                let r = &*(l.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                push(hwnd, WM_SIZE, w, l);
                return LRESULT(0);
            }
            WM_SIZE => {
                push(hwnd, msg, w, l);
                pump(); // keeps the content live while the user drags a window edge
                return LRESULT(0);
            }
            WM_NULL | WM_NCHITTEST | WM_SETCURSOR | WM_GETICON | WM_NCMOUSEMOVE | WM_GETTEXT => {}
            _ => push(hwnd, msg, w, l),
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}

/// Delivers queued events and draws. Does nothing if the app is already running further up the stack.
fn pump() {
    APP.with(|a| {
        let Ok(mut a) = a.try_borrow_mut() else { return };
        let Some(app) = a.as_mut() else { return };
        while let Some(e) = QUEUE.with(|q| q.borrow_mut().pop_front()) {
            app.event(e);
        }
        ANIMATING.with(|x| x.set(app.frame()));
    });
}

pub fn run(app: Box<dyn App>) -> i32 {
    APP.with(|a| *a.borrow_mut() = Some(app));
    unsafe {
        let mut m = MSG::default();
        loop {
            pump();
            if ANIMATING.with(|x| x.get()) {
                if DwmFlush().is_err() {
                    std::thread::sleep(std::time::Duration::from_millis(8));
                }
            } else if QUEUE.with(|q| q.borrow().is_empty()) {
                if !GetMessageW(&mut m, None, 0, 0).as_bool() {
                    return m.wParam.0 as i32;
                }
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                if m.message == WM_QUIT {
                    return m.wParam.0 as i32;
                }
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
}
