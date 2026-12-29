//! The jobs Explorer does out of sight: window list, startup apps, hotkeys, volume, power, sign-in handshake.
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use ui::os::log;
use ui::registry::{Key, CURRENT_USER, LOCAL_MACHINE};
use ui::windows::core::*;
use ui::windows::Win32::Foundation::*;
use ui::windows::Win32::Graphics::Dwm::*;
use ui::windows::Win32::Graphics::Gdi::*;
use ui::windows::Win32::Media::Audio::Endpoints::*;
use ui::windows::Win32::Media::Audio::*;
use ui::windows::Win32::Networking::NetworkListManager::*;
use ui::windows::Win32::Security::*;
use ui::windows::Win32::System::Com::*;
use ui::windows::Win32::System::LibraryLoader::*;
use ui::windows::Win32::System::Power::*;
use ui::windows::Win32::System::Threading::*;
use ui::windows::Win32::UI::Input::KeyboardAndMouse::*;
use ui::windows::Win32::UI::Shell::PropertiesSystem::*;
use ui::windows::Win32::UI::Shell::*;
use ui::windows::Win32::UI::WindowsAndMessaging::*;

pub fn h(v: isize) -> HWND {
    HWND(v as *mut _)
}

// ---------------------------------------------------------------- windows

#[derive(Clone, Debug, PartialEq)]
pub struct Win {
    pub hwnd: isize,
    pub title: String,
    /// Exe path, or `shell:AppsFolder\<id>` for Store apps. Doubles as icon key and launch target.
    pub key: String,
}

fn exe_of(hwnd: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut b = [0u16; 1024];
        let mut n = b.len() as u32;
        let r = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n);
        let _ = CloseHandle(p);
        r.ok().map(|_| String::from_utf16_lossy(&b[..n as usize]))
    }
}

fn app_id(hwnd: HWND) -> Option<String> {
    // PKEY_AppUserModel_ID
    let key = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };
    unsafe {
        let s: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let v = s.GetValue(&key).ok()?;
        let t = v.to_string();
        (!t.is_empty()).then_some(t)
    }
}

fn is_task(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        if ex.contains(WS_EX_TOOLWINDOW) || ex.contains(WS_EX_NOACTIVATE) {
            return false;
        }
        let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
        if owned && !ex.contains(WS_EX_APPWINDOW) {
            return false;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
        cloaked == 0
    }
}

pub fn windows() -> Vec<Win> {
    unsafe extern "system" fn each(hwnd: HWND, l: LPARAM) -> BOOL {
        let out = &mut *(l.0 as *mut Vec<Win>);
        if is_task(hwnd) {
            let mut b = [0u16; 256];
            let n = GetWindowTextW(hwnd, &mut b) as usize;
            if n > 0 {
                if let Some(mut key) = exe_of(hwnd) {
                    if key.to_lowercase().ends_with("applicationframehost.exe") {
                        if let Some(id) = app_id(hwnd) {
                            key = format!("shell:AppsFolder\\{id}");
                        }
                    }
                    out.push(Win { hwnd: hwnd.0 as isize, title: String::from_utf16_lossy(&b[..n]), key });
                }
            }
        }
        true.into()
    }
    let mut v: Vec<Win> = vec![];
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

pub fn activate(w: isize) {
    unsafe {
        if IsIconic(h(w)).as_bool() {
            let _ = ShowWindow(h(w), SW_RESTORE);
        }
        let _ = SetForegroundWindow(h(w));
    }
}

pub fn minimize(w: isize) {
    unsafe {
        let _ = ShowWindow(h(w), SW_MINIMIZE);
    }
}

pub fn close(w: isize) {
    unsafe {
        let _ = PostMessageW(Some(h(w)), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0));
    }
}

pub fn monitor_of(hwnd: HWND) -> MONITORINFO {
    let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY), &mut m);
    }
    m
}

pub fn monitors() -> Vec<RECT> {
    unsafe extern "system" fn each(_: HMONITOR, _: HDC, r: *mut RECT, l: LPARAM) -> BOOL {
        (*(l.0 as *mut Vec<RECT>)).push(*r);
        true.into()
    }
    let mut v: Vec<RECT> = vec![];
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// True when the foreground window covers `mon` completely (games, video).
pub fn fullscreen_on(mon: &RECT) -> bool {
    unsafe {
        let f = GetForegroundWindow();
        let mut pid = 0;
        GetWindowThreadProcessId(f, Some(&mut pid));
        if f.is_invalid() || pid == GetCurrentProcessId() || !is_task(f) {
            return false;
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(f, &mut r);
        r.left <= mon.left && r.top <= mon.top && r.right >= mon.right && r.bottom >= mon.bottom
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Snap {
    Left,
    Right,
    Up,
    Down,
}

/// Win+Arrow, which Explorer normally implements.
pub fn snap(dir: Snap) {
    unsafe {
        let w = GetForegroundWindow();
        if w.is_invalid() || !is_task(w) {
            return;
        }
        match dir {
            Snap::Up => {
                let _ = ShowWindow(w, SW_MAXIMIZE);
                return;
            }
            Snap::Down => {
                let _ = ShowWindow(w, if IsZoomed(w).as_bool() { SW_RESTORE } else { SW_MINIMIZE });
                return;
            }
            _ => {}
        }
        let _ = ShowWindow(w, SW_RESTORE);
        let a = monitor_of(w).rcWork;
        // Windows have invisible resize borders; grow by them so the visible edges line up.
        let (mut o, mut v) = (RECT::default(), RECT::default());
        let _ = GetWindowRect(w, &mut o);
        let ok = DwmGetWindowAttribute(
            w,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut v as *mut RECT as *mut _,
            size_of::<RECT>() as u32,
        );
        if ok.is_err() {
            v = o;
        }
        let half = (a.right - a.left) / 2;
        let x = if dir == Snap::Left { a.left } else { a.left + half };
        let _ = SetWindowPos(
            w,
            None,
            x - (v.left - o.left),
            a.top - (v.top - o.top),
            half + (v.left - o.left) + (o.right - v.right),
            a.bottom - a.top + (v.top - o.top) + (o.bottom - v.bottom),
            SWP_NOZORDER,
        );
    }
}

// ---------------------------------------------------------------- becoming the shell

/// Everything Windows expects from the program named in the Winlogon `Shell` value.
pub fn become_shell(desktop: HWND, bar: HWND) {
    unsafe {
        if let Ok(user32) = GetModuleHandleW(w!("user32.dll")) {
            for (name, win) in [(s!("SetShellWindow"), desktop), (s!("SetTaskmanWindow"), bar)] {
                if let Some(f) = GetProcAddress(user32, name) {
                    let f: unsafe extern "system" fn(HWND) -> BOOL = std::mem::transmute(f);
                    if !f(win).as_bool() {
                        log("another shell already holds the shell window");
                    }
                }
            }
        }
        // Minimised windows vanish into the taskbar instead of leaving stubs on the desktop.
        let mut m = MINIMIZEDMETRICS {
            cbSize: size_of::<MINIMIZEDMETRICS>() as u32,
            iArrange: MINIMIZEDMETRICS_ARRANGE(8), // ARW_HIDE
            ..Default::default()
        };
        let _ = SystemParametersInfoW(
            SPI_SETMINIMIZEDMETRICS,
            m.cbSize,
            Some(&mut m as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
}

/// Tells Winlogon the desktop is up, which ends the "Welcome" screen.
pub fn signal_ready() {
    unsafe {
        for n in [w!("ShellDesktopSwitchEvent"), w!("Local\\ShellDesktopSwitchEvent")] {
            if let Ok(e) = OpenEventW(EVENT_MODIFY_STATE, false, n) {
                let _ = SetEvent(e);
                let _ = CloseHandle(e);
            }
        }
    }
}

pub fn set_work_area(r: RECT) {
    let mut r = r;
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            Some(&mut r as *mut _ as *mut _),
            SPIF_SENDCHANGE,
        );
    }
}

// ---------------------------------------------------------------- startup apps

/// Splits a Run-key command line into program and arguments.
pub fn split_command(s: &str) -> (String, String) {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('"') {
        if let Some((exe, args)) = rest.split_once('"') {
            return (exe.to_string(), args.trim().to_string());
        }
    }
    // Unquoted paths may contain spaces: take the shortest prefix that is a real file.
    let cuts: Vec<usize> = s.match_indices(' ').map(|m| m.0).chain([s.len()]).collect();
    for c in &cuts {
        let p = &s[..*c];
        if std::path::Path::new(p).is_file() || std::path::Path::new(&format!("{p}.exe")).is_file() {
            return (p.to_string(), s[*c..].trim().to_string());
        }
    }
    s.split_once(' ').map_or((s.to_string(), String::new()), |(a, b)| (a.to_string(), b.trim().to_string()))
}

pub fn expand(s: &str) -> String {
    use ui::windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    unsafe {
        let src = HSTRING::from(s);
        let mut b = vec![0u16; 4096];
        let n = ExpandEnvironmentStringsW(&src, Some(&mut b)) as usize;
        if n == 0 || n > b.len() {
            return s.to_string();
        }
        String::from_utf16_lossy(&b[..n - 1])
    }
}

/// Task Manager's "Startup apps" switch: an odd first byte means the user turned it off.
fn approved(root: &Key, list: &str, name: &str) -> bool {
    root.open(format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\{list}"))
        .and_then(|k| k.get_value(name))
        .map_or(true, |v| v.first().map_or(true, |b| b & 1 == 0))
}

fn run_keys(once: bool) -> Vec<String> {
    let run = r"Software\Microsoft\Windows\CurrentVersion\Run";
    let run32 = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
    let mut out = vec![];
    for (root, path, list) in [(LOCAL_MACHINE, run, "Run"), (LOCAL_MACHINE, run32, "Run32"), (CURRENT_USER, run, "Run")]
    {
        let Ok(k) = root.open(path) else { continue };
        let Ok(values) = k.values() else { continue };
        for (name, _) in values {
            if approved(root, list, &name) {
                if let Ok(cmd) = k.get_string(&name) {
                    out.push(expand(&cmd));
                }
            }
        }
    }
    if once {
        let path = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
        if let Ok(k) = CURRENT_USER.create(path) {
            let names: Vec<String> = k.values().map(|v| v.map(|x| x.0).collect()).unwrap_or_default();
            for n in names {
                if let Ok(cmd) = k.get_string(&n) {
                    // Windows removes the entry before running it.
                    if k.remove_value(&n).is_ok() {
                        out.push(expand(&cmd));
                    }
                }
            }
        }
    }
    out
}

pub fn start_startup_apps() {
    std::thread::spawn(|| {
        // Let the desktop settle first, as Explorer does.
        std::thread::sleep(std::time::Duration::from_secs(2));
        for cmd in run_keys(true) {
            let (exe, args) = split_command(&cmd);
            log(&format!("startup: {exe}"));
            ui::os::launch(&exe, &args);
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        for (id, root) in [(&FOLDERID_CommonStartup, LOCAL_MACHINE), (&FOLDERID_Startup, CURRENT_USER)] {
            let Some(dir) = ui::os::known(id) else { continue };
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.eq_ignore_ascii_case("desktop.ini") || !approved(root, "StartupFolder", &name) {
                    continue;
                }
                log(&format!("startup: {name}"));
                ui::os::launch(&e.path().to_string_lossy(), "");
            }
        }
    });
}

// ---------------------------------------------------------------- hotkeys

/// Posted to the bar when the Windows key is tapped on its own.
pub const WM_WINKEY: u32 = WM_APP + 10;
static HOOK_TARGET: AtomicIsize = AtomicIsize::new(0);
static ALONE: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == 0 {
        let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
        let win = k.vkCode == VK_LWIN.0 as u32 || k.vkCode == VK_RWIN.0 as u32;
        let down = w.0 as u32 == WM_KEYDOWN || w.0 as u32 == WM_SYSKEYDOWN;
        if win && !down {
            if ALONE.swap(false, Ordering::Relaxed) {
                let _ = PostMessageW(Some(h(HOOK_TARGET.load(Ordering::Relaxed))), WM_WINKEY, WPARAM(0), LPARAM(0));
            }
        } else if down {
            // Auto-repeat of a held Windows key must not count as a fresh press.
            let held = GetAsyncKeyState(k.vkCode as i32) < 0;
            if !win {
                ALONE.store(false, Ordering::Relaxed);
            } else if !held {
                ALONE.store(true, Ordering::Relaxed);
            }
        }
    }
    CallNextHookEx(None, code, w, l)
}

pub const HOTKEYS: &[(i32, u32, bool)] = &[
    (1, 'E' as u32, false),
    (2, 'D' as u32, false),
    (3, 'R' as u32, false),
    (4, 'I' as u32, false),
    (5, 'S' as u32, false),
    (6, 'A' as u32, false),
    (7, 'M' as u32, false),
    (8, 'S' as u32, true),
    (10, 0x25, false), // arrows
    (11, 0x27, false),
    (12, 0x26, false),
    (13, 0x28, false),
    (14, 0x09, false), // Tab
];

pub fn install_keys(target: HWND) {
    HOOK_TARGET.store(target.0 as isize, Ordering::Relaxed);
    unsafe {
        for (id, vk, shift) in HOTKEYS {
            let m = if *shift { MOD_WIN | MOD_SHIFT } else { MOD_WIN };
            if RegisterHotKey(Some(target), *id, m, *vk).is_err() {
                log(&format!("hotkey {id} is taken"));
            }
        }
        for n in 1..=9 {
            let _ = RegisterHotKey(Some(target), 20 + n, MOD_WIN | MOD_NOREPEAT, '0' as u32 + n as u32);
        }
    }
    // The hook gets its own thread so a slow frame can never delay typing system-wide.
    std::thread::spawn(|| unsafe {
        let inst = GetModuleHandleW(None).ok().map(|m| m.into());
        if let Err(e) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), inst, 0) {
            log(&format!("keyboard hook failed: {e}"));
            return;
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            DispatchMessageW(&m);
        }
    });
}

/// Windows only lets the program that received the last input take focus; an unused key code earns that.
pub fn take_focus(hwnd: HWND) {
    unsafe {
        let key = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0xe8), dwFlags: flags, ..Default::default() } },
        };
        SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

/// The classic Run dialog (shell32 ordinal 61).
pub fn run_dialog() {
    std::thread::spawn(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(shell) = LoadLibraryW(w!("shell32.dll")) else { return };
        if let Some(f) = GetProcAddress(shell, PCSTR(61 as *const u8)) {
            type RunDlg = unsafe extern "system" fn(HWND, HICON, PCWSTR, PCWSTR, PCWSTR, u32);
            let f: RunDlg = std::mem::transmute(f);
            f(HWND::default(), HICON::default(), PCWSTR::null(), PCWSTR::null(), PCWSTR::null(), 0);
        }
    });
}

// ---------------------------------------------------------------- volume, network, battery

fn endpoint() -> Result<IAudioEndpointVolume> {
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        e.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)
    }
}

/// Volume 0..1 and mute; None without an audio device.
pub fn volume() -> Option<(f32, bool)> {
    unsafe {
        let v = endpoint().ok()?;
        Some((v.GetMasterVolumeLevelScalar().ok()?, v.GetMute().ok()?.as_bool()))
    }
}

pub fn set_volume(v: f32) {
    unsafe {
        if let Ok(e) = endpoint() {
            let _ = e.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null());
            let _ = e.SetMute(false, std::ptr::null());
        }
    }
}

pub fn toggle_mute() {
    unsafe {
        if let Ok(e) = endpoint() {
            if let Ok(m) = e.GetMute() {
                let _ = e.SetMute(!m.as_bool(), std::ptr::null());
            }
        }
    }
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Status {
    pub volume: Option<(u32, bool)>,
    pub online: bool,
    pub network: String,
    /// Percent and charging; None on desktops.
    pub battery: Option<(u8, bool)>,
}

pub fn read_status() -> Status {
    let mut s = Status { volume: volume().map(|(v, m)| ((v * 100.0).round() as u32, m)), ..Default::default() };
    unsafe {
        if let Ok(n) = CoCreateInstance::<_, INetworkListManager>(&NetworkListManager, None, CLSCTX_ALL) {
            s.online = n.IsConnectedToInternet().is_ok_and(|b| b.as_bool());
            if let Ok(e) = n.GetNetworks(NLM_ENUM_NETWORK_CONNECTED) {
                let mut one = [None];
                let mut got = 0;
                let _ = e.Next(&mut one, Some(&mut got));
                if let Some(net) = one[0].take() {
                    s.network = net.GetName().map(|b| String::from_utf16_lossy(&b)).unwrap_or_default();
                }
            }
        }
        let mut p = SYSTEM_POWER_STATUS::default();
        if GetSystemPowerStatus(&mut p).is_ok() && p.BatteryFlag & 128 == 0 && p.BatteryLifePercent <= 100 {
            s.battery = Some((p.BatteryLifePercent, p.ACLineStatus == 1));
        }
    }
    s
}

/// Polls on its own thread, because network queries can block, and wakes `hwnd` on change.
pub fn watch_status(hwnd: HWND) -> Receiver<Status> {
    let (tx, rx) = channel();
    let target = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut last = None;
        loop {
            let s = read_status();
            if last.as_ref() != Some(&s) {
                last = Some(s.clone());
                if tx.send(s).is_err() {
                    return;
                }
                let _ = PostMessageW(Some(h(target)), ui::win::WM_WAKE, WPARAM(0), LPARAM(0));
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
    rx
}

// ---------------------------------------------------------------- power

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Power {
    Lock,
    Sleep,
    SignOut,
    Restart,
    ShutDown,
    Explorer,
}

fn allow_shutdown() {
    unsafe {
        let mut t = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut t).is_err() {
            return;
        }
        let mut p = TOKEN_PRIVILEGES { PrivilegeCount: 1, ..Default::default() };
        if LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut p.Privileges[0].Luid).is_ok() {
            p.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
            let _ = AdjustTokenPrivileges(t, false, Some(&p), 0, None, None);
        }
        let _ = CloseHandle(t);
    }
}

pub fn power(p: Power) {
    use std::os::windows::process::CommandExt;
    let shutdown = |args: &[&str]| {
        let r = std::process::Command::new("shutdown.exe").args(args).creation_flags(0x0800_0000).spawn();
        if let Err(e) = r {
            log(&format!("shutdown.exe failed: {e}"));
        }
    };
    unsafe {
        match p {
            Power::Lock => {
                let _ = ui::windows::Win32::System::Shutdown::LockWorkStation();
            }
            Power::Sleep => {
                allow_shutdown();
                std::thread::spawn(|| SetSuspendState(0, 0, 0));
            }
            Power::SignOut => shutdown(&["/l"]),
            Power::Restart => shutdown(&["/r", "/t", "0"]),
            Power::ShutDown => shutdown(&["/s", "/hybrid", "/t", "0"]),
            // ferro-launch sees this exit code and starts Explorer as the shell.
            Power::Explorer => PostQuitMessage(10),
        }
    }
}

// ---------------------------------------------------------------- clock

pub fn clock() -> (String, String) {
    use ui::windows::Win32::Globalization::*;
    unsafe {
        let (mut t, mut d) = ([0u16; 64], [0u16; 128]);
        let n = GetTimeFormatEx(None, TIME_NOSECONDS, None, None, Some(&mut t)).max(1) as usize;
        let m = GetDateFormatEx(None, ENUM_DATE_FORMATS_FLAGS(0), None, w!("ddd d MMM"), Some(&mut d), None).max(1)
            as usize;
        (String::from_utf16_lossy(&t[..n - 1]), String::from_utf16_lossy(&d[..m - 1]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines() {
        let s = |x: &str| split_command(x);
        assert_eq!(s(r#""C:\A B\c.exe" --min "x y""#), (r"C:\A B\c.exe".into(), r#"--min "x y""#.into()));
        assert_eq!(s("tool /start now"), ("tool".into(), "/start now".into()));
        assert_eq!(s("  solo  "), ("solo".into(), "".into()));
        assert_eq!(s(""), ("".into(), "".into()));
        // Unquoted path with a space, using a file every Windows has.
        assert_eq!(
            s(r"C:\Windows\System32\notepad.exe C:\a b.txt"),
            (r"C:\Windows\System32\notepad.exe".into(), r"C:\a b.txt".into())
        );
    }

    #[test]
    fn expands_variables() {
        assert!(expand(r"%SystemRoot%\x").to_lowercase().ends_with(r"windows\x"));
        assert_eq!(expand("plain"), "plain");
    }
}
