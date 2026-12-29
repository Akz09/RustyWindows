//! Talking to Windows: launching, file operations, native menus, known folders, installed apps.
use crate::win::MENU;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub fn take(p: PWSTR) -> String {
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// Opens a file, folder, URI or program. Runs off the UI thread because handlers can be slow.
pub fn launch(target: &str, args: &str) {
    let (t, a) = (target.to_string(), args.to_string());
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dir = Path::new(&t).parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        let dir = if Path::new(&dir).is_dir() { dir } else { std::env::var("USERPROFILE").unwrap_or_default() };
        let r = ShellExecuteW(
            None,
            None,
            &HSTRING::from(&t),
            &HSTRING::from(&a),
            &HSTRING::from(dir),
            SW_SHOWNORMAL,
        );
        if r.0 as isize <= 32 {
            log(&format!("launch failed ({}) {t} {a}", r.0 as isize));
        }
        // Give out-of-process handlers time to finish with this apartment.
        std::thread::sleep(std::time::Duration::from_secs(2));
    });
}

/// Appends to %LOCALAPPDATA%\Ferro\ferro.log.
pub fn log(s: &str) {
    use std::io::Write;
    let dir = data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("ferro.log");
    if std::fs::metadata(&file).map_or(false, |m| m.len() > 1_000_000) {
        let _ = std::fs::rename(&file, dir.join("ferro.old.log"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let _ = writeln!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {s}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
    }
}

pub fn data_dir() -> PathBuf {
    PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into())).join("Ferro")
}

pub fn known(id: &GUID) -> Option<PathBuf> {
    unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok().map(|p| PathBuf::from(take(p))) }
}

#[derive(Clone, Debug)]
pub struct AppEntry {
    pub name: String,
    /// `shell:AppsFolder\<id>`; both the launch target and the icon key.
    pub target: String,
}

/// Every app Windows lists in Start, desktop and Store alike.
pub fn list_apps() -> Vec<AppEntry> {
    let go = || -> Result<Vec<AppEntry>> {
        unsafe {
            let folder: IShellItem = SHCreateItemFromParsingName(w!("shell:AppsFolder"), None)?;
            let en: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
            let mut out = vec![];
            loop {
                let mut it = [None];
                let mut n = 0u32;
                let _ = en.Next(&mut it, Some(&mut n));
                let Some(item) = it[0].take().filter(|_| n > 0) else { break };
                let (Ok(name), Ok(id)) =
                    (item.GetDisplayName(SIGDN_NORMALDISPLAY), item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING))
                else {
                    continue;
                };
                let (name, id) = (take(name), take(id));
                if !name.is_empty() {
                    out.push(AppEntry { name, target: format!("shell:AppsFolder\\{id}") });
                }
            }
            out.sort_by_key(|a| a.name.to_lowercase());
            Ok(out)
        }
    };
    go().unwrap_or_else(|e| {
        log(&format!("could not list apps: {e}"));
        vec![]
    })
}

fn double_null(paths: &[PathBuf]) -> Vec<u16> {
    let mut v = vec![];
    for p in paths {
        v.extend(p.as_os_str().encode_wide());
        v.push(0);
    }
    v.push(0);
    v
}

pub enum FileOp {
    Recycle,
    Copy(PathBuf),
    Move(PathBuf),
}

/// Runs a file operation with Windows' own progress and conflict dialogs.
pub fn file_op(op: FileOp, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let from = double_null(&paths);
        let (func, to, extra) = match op {
            FileOp::Recycle => (FO_DELETE, vec![0, 0], FOF_ALLOWUNDO | FOF_WANTNUKEWARNING),
            FileOp::Copy(d) => {
                let same = paths.iter().any(|p| p.parent() == Some(d.as_path()));
                let x = if same { FOF_RENAMEONCOLLISION } else { FILEOPERATION_FLAGS(0) };
                (FO_COPY, double_null(&[d]), FOF_ALLOWUNDO | x)
            }
            FileOp::Move(d) => (FO_MOVE, double_null(&[d]), FOF_ALLOWUNDO),
        };
        let mut s = SHFILEOPSTRUCTW {
            wFunc: func,
            pFrom: PCWSTR(from.as_ptr()),
            pTo: PCWSTR(to.as_ptr()),
            fFlags: extra.0 as u16,
            ..Default::default()
        };
        let r = SHFileOperationW(&mut s);
        if r != 0 && !s.fAnyOperationsAborted.as_bool() {
            log(&format!("file operation failed: {r:#x}"));
        }
    });
}

/// A plain menu. Entries with an empty label are separators. Returns the chosen index.
pub fn popup(hwnd: HWND, x: i32, y: i32, items: &[&str]) -> Option<usize> {
    unsafe {
        let m = CreatePopupMenu().ok()?;
        for (i, t) in items.iter().enumerate() {
            let _ = if t.is_empty() {
                AppendMenuW(m, MF_SEPARATOR, 0, None)
            } else {
                AppendMenuW(m, MF_STRING, i + 1, &HSTRING::from(*t))
            };
        }
        let _ = SetForegroundWindow(hwnd);
        let r = TrackPopupMenuEx(m, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, hwnd, None).0;
        let _ = DestroyMenu(m);
        (r > 0).then(|| r as usize - 1)
    }
}

#[derive(PartialEq)]
pub enum MenuResult {
    Nothing,
    Ran,
    Rename,
}

/// The real Windows context menu for some files, third-party entries included.
pub fn file_menu(hwnd: HWND, x: i32, y: i32, paths: &[PathBuf]) -> MenuResult {
    unsafe {
        let mut ids: Vec<*const ITEMIDLIST> = vec![];
        for p in paths {
            let mut id = std::ptr::null_mut();
            if SHParseDisplayName(&HSTRING::from(p.as_os_str()), None, &mut id, 0, None).is_ok() {
                ids.push(id);
            }
        }
        let go = || -> Result<MenuResult> {
            let arr = SHCreateShellItemArrayFromIDLists(&ids)?;
            let cm: IContextMenu = arr.BindToHandler(None, &BHID_SFUIObject)?;
            let m = CreatePopupMenu()?;
            cm.QueryContextMenu(m, 0, 1, 0x7fff, CMF_NORMAL | CMF_CANRENAME).ok()?;
            MENU.with(|s| *s.borrow_mut() = cm.cast().ok());
            let _ = SetForegroundWindow(hwnd);
            let r = TrackPopupMenuEx(m, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, hwnd, None).0;
            MENU.with(|s| *s.borrow_mut() = None);
            let mut out = MenuResult::Nothing;
            if r > 0 {
                let id = r as usize - 1;
                let mut verb = [0u16; 64];
                let _ = cm.GetCommandString(id, GCS_VERBW, None, PSTR(verb.as_mut_ptr() as *mut u8), 64);
                let len = verb.iter().position(|c| *c == 0).unwrap_or(0);
                if String::from_utf16_lossy(&verb[..len]) == "rename" {
                    out = MenuResult::Rename;
                } else {
                    let ici = CMINVOKECOMMANDINFO {
                        cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
                        hwnd,
                        lpVerb: PCSTR(id as *const u8),
                        nShow: SW_SHOWNORMAL.0,
                        ..Default::default()
                    };
                    if let Err(e) = cm.InvokeCommand(&ici) {
                        log(&format!("menu command failed: {e}"));
                    }
                    out = MenuResult::Ran;
                }
            }
            let _ = DestroyMenu(m);
            Ok(out)
        };
        let r = go();
        for id in ids {
            ILFree(Some(id));
        }
        r.unwrap_or(MenuResult::Nothing)
    }
}

/// Puts files on the clipboard so that any Windows app can paste them.
pub fn clip_set(hwnd: HWND, paths: &[PathBuf], cut: bool) {
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    unsafe fn block(bytes: &[u8]) -> Option<HANDLE> {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Some(HANDLE(h.0))
    }
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        // DROPFILES: pFiles = 20, pt = 0,0, fNC = 0, fWide = 1.
        let mut buf = vec![0u8; 20];
        buf[0] = 20;
        buf[16] = 1;
        for u in double_null(paths) {
            buf.extend_from_slice(&u.to_le_bytes());
        }
        if let Some(h) = block(&buf) {
            let _ = SetClipboardData(15, Some(h)); // CF_HDROP
        }
        let effect: u32 = if cut { 2 } else { 5 };
        if let Some(h) = block(&effect.to_le_bytes()) {
            let _ = SetClipboardData(RegisterClipboardFormatW(w!("Preferred DropEffect")), Some(h));
        }
        let _ = CloseClipboard();
    }
}

/// Files on the clipboard, and whether they were cut.
pub fn clip_get(hwnd: HWND) -> (Vec<PathBuf>, bool) {
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    let mut out = vec![];
    let mut cut = false;
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return (out, cut);
        }
        if let Ok(h) = GetClipboardData(15) {
            let drop = HDROP(h.0);
            for i in 0..DragQueryFileW(drop, u32::MAX, None) {
                let n = DragQueryFileW(drop, i, None) as usize;
                let mut b = vec![0u16; n + 1];
                DragQueryFileW(drop, i, Some(&mut b));
                out.push(PathBuf::from(String::from_utf16_lossy(&b[..n])));
            }
        }
        if let Ok(h) = GetClipboardData(RegisterClipboardFormatW(w!("Preferred DropEffect"))) {
            let p = GlobalLock(HGLOBAL(h.0)) as *const u32;
            if !p.is_null() {
                cut = p.read_unaligned() & 2 != 0 && p.read_unaligned() & 1 == 0;
                let _ = GlobalUnlock(HGLOBAL(h.0));
            }
        }
        let _ = CloseClipboard();
    }
    (out, cut)
}

/// The user's accent colour as 0xRRGGBB.
pub fn accent() -> u32 {
    windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\DWM")
        .and_then(|k| k.get_u32("AccentColor"))
        .map(|c| ((c & 0xff) << 16) | (c & 0xff00) | ((c >> 16) & 0xff))
        .unwrap_or(0x4c8dff)
}

/// Path of a sibling program installed next to this one.
pub fn sibling(name: &str) -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join(name))).unwrap_or_else(|| name.into())
}

/// Posts WM_FOLDER to a window when a folder's contents change. Stops when dropped.
pub struct Watch(std::sync::Arc<std::sync::atomic::AtomicBool>);

pub const WM_FOLDER: u32 = WM_APP + 2;

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

pub fn watch(dir: &Path, hwnd: HWND) -> Watch {
    use std::sync::atomic::*;
    use windows::Win32::Storage::FileSystem::*;
    use windows::Win32::System::Threading::WaitForSingleObject;
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (s, d, h) = (stop.clone(), dir.to_path_buf(), hwnd.0 as isize);
    std::thread::spawn(move || unsafe {
        let what = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE;
        let Ok(n) = FindFirstChangeNotificationW(&HSTRING::from(d.as_os_str()), false, what) else { return };
        while !s.load(Ordering::Relaxed) {
            if WaitForSingleObject(n, 400) == WAIT_OBJECT_0 {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_FOLDER, WPARAM(0), LPARAM(0));
                std::thread::sleep(std::time::Duration::from_millis(150)); // merge bursts
                if FindNextChangeNotification(n).is_err() {
                    break;
                }
            }
        }
        let _ = FindCloseChangeNotification(n);
    });
    Watch(stop)
}