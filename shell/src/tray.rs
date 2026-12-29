//! Notification area host: owns `Shell_TrayWnd` and speaks the Shell_NotifyIcon wire format.
use ui::gfx::{Bitmap, Gpu};
use ui::windows::core::*;
use ui::windows::Win32::Foundation::*;
use ui::windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Notice {
    pub op: u32,
    pub hwnd: u32,
    pub uid: u32,
    pub flags: u32,
    pub callback: u32,
    pub icon: u32,
    pub tip: String,
    pub state: u32,
    pub state_mask: u32,
    pub info: String,
    pub version: u32,
    pub info_title: String,
    pub guid: [u8; 16],
}

const NIF_MESSAGE: u32 = 1;
const NIF_ICON: u32 = 2;
const NIF_TIP: u32 = 4;
const NIF_STATE: u32 = 8;
const NIF_INFO: u32 = 16;
const NIF_GUID: u32 = 32;

/// Handles inside the message are always 32-bit, whatever the sender's bitness.
pub fn parse(b: &[u8]) -> Option<Notice> {
    let u = |o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]));
    let text = |o: usize, n: usize| {
        let end = (o + n * 2).min(b.len());
        let v: Vec<u16> = b
            .get(o..end)
            .unwrap_or(&[])
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|c| *c != 0)
            .collect();
        String::from_utf16_lossy(&v)
    };
    if u(0)? != 0x3475_3423 {
        return None;
    }
    let mut guid = [0; 16];
    if let Some(g) = b.get(944..960) {
        guid.copy_from_slice(g);
    }
    Some(Notice {
        op: u(4)?,
        hwnd: u(12)?,
        uid: u(16)?,
        flags: u(20)?,
        callback: u(24)?,
        icon: u(28)?,
        tip: text(32, 128),
        state: u(288).unwrap_or(0),
        state_mask: u(292).unwrap_or(0),
        info: text(296, 256),
        version: u(808).unwrap_or(0),
        info_title: text(812, 64),
        guid,
    })
}

pub struct TrayIcon {
    pub key: u64,
    hwnd: u32,
    uid: u32,
    guid: [u8; 16],
    callback: u32,
    version: u32,
    handle: u32,
    pub tip: String,
    pub hidden: bool,
    pub image: Option<Bitmap>,
}

#[derive(Default)]
pub struct Tray {
    pub icons: Vec<TrayIcon>,
    next: u64,
}

impl Tray {
    /// Applies one message. Returns a (title, text) balloon if it carried one.
    pub fn apply(&mut self, n: Notice, gpu: &Gpu) -> Option<(String, String)> {
        let has_guid = n.flags & NIF_GUID != 0;
        let at = self.icons.iter().position(|i| {
            if has_guid {
                i.guid == n.guid
            } else {
                i.hwnd == n.hwnd && i.uid == n.uid
            }
        });
        match n.op {
            0 | 1 => {
                let at = match at {
                    Some(a) => a,
                    None if n.op == 0 => {
                        self.next += 1;
                        self.icons.push(TrayIcon {
                            key: self.next,
                            hwnd: n.hwnd,
                            uid: n.uid,
                            guid: if has_guid { n.guid } else { [0; 16] },
                            callback: 0,
                            version: 0,
                            handle: 0,
                            tip: String::new(),
                            hidden: false,
                            image: None,
                        });
                        self.icons.len() - 1
                    }
                    None => return None,
                };
                let i = &mut self.icons[at];
                i.hwnd = n.hwnd;
                if n.flags & NIF_MESSAGE != 0 {
                    i.callback = n.callback;
                }
                if n.flags & NIF_ICON != 0 {
                    i.handle = n.icon;
                    i.load(gpu);
                }
                if n.flags & NIF_TIP != 0 {
                    i.tip = n.tip;
                }
                if n.flags & NIF_STATE != 0 && n.state_mask & 1 != 0 {
                    i.hidden = n.state & 1 != 0;
                }
                if n.flags & NIF_INFO != 0 && !n.info.is_empty() {
                    let title = if n.info_title.is_empty() { i.tip.clone() } else { n.info_title };
                    return Some((title, n.info));
                }
            }
            2 => {
                if let Some(a) = at {
                    self.icons.remove(a);
                }
            }
            4 => {
                if let Some(a) = at {
                    self.icons[a].version = n.version;
                }
            }
            _ => {}
        }
        None
    }

    /// Drops icons whose program has gone away. Returns true if any were.
    pub fn prune(&mut self) -> bool {
        let n = self.icons.len();
        self.icons.retain(|i| unsafe { IsWindow(Some(i.window())).as_bool() });
        n != self.icons.len()
    }

    pub fn reload(&mut self, gpu: &Gpu) {
        for i in &mut self.icons {
            i.load(gpu);
        }
    }
}

impl TrayIcon {
    fn window(&self) -> HWND {
        HWND(self.hwnd as i32 as isize as *mut _)
    }

    fn load(&mut self, gpu: &Gpu) {
        let icon = HICON(self.handle as i32 as isize as *mut _);
        self.image =
            ui::icons::from_hicon(icon).ok().and_then(|p| gpu.upload(p.w, p.h, &p.data).ok());
    }

    fn send(&self, msg: u32, x: i32, y: i32) {
        let (w, l) = if self.version >= 4 {
            (((y as u16 as usize) << 16) | x as u16 as usize, ((self.uid as isize) << 16) | msg as isize)
        } else {
            (self.uid as usize, msg as isize)
        };
        unsafe {
            let _ = SendNotifyMessageW(self.window(), self.callback, WPARAM(w), LPARAM(l));
        }
    }

    /// Forwards a click at screen position `x`, `y`.
    pub fn click(&self, right: bool, double: bool, x: i32, y: i32) {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(self.window(), Some(&mut pid));
            let _ = AllowSetForegroundWindow(pid);
        }
        if right {
            self.send(WM_RBUTTONDOWN, x, y);
            self.send(WM_RBUTTONUP, x, y);
            if self.version >= 3 {
                self.send(WM_CONTEXTMENU, x, y);
            }
        } else if double {
            self.send(WM_LBUTTONDBLCLK, x, y);
        } else {
            self.send(WM_LBUTTONDOWN, x, y);
            self.send(WM_LBUTTONUP, x, y);
            if self.version >= 3 {
                self.send(WM_USER, x, y); // NIN_SELECT
            }
        }
    }
}

/// Creates the window that apps look for, then asks them to add their icons again.
pub fn host() -> Result<HWND> {
    let hwnd = ui::win::create(&ui::win::WindowSpec {
        class: "Shell_TrayWnd",
        title: "",
        ex: WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        style: WS_POPUP,
        flags: ui::win::TRAY_HOST | ui::win::NO_ACTIVATE,
        rect: RECT::default(),
        owner: None,
    })?;
    unsafe {
        // Lets sandboxed apps reach us as well.
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
        let _ = SendNotifyMessageW(
            HWND_BROADCAST,
            RegisterWindowMessageW(w!("TaskbarCreated")),
            WPARAM(0),
            LPARAM(0),
        );
    }
    Ok(hwnd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(op: u32, flags: u32) -> Vec<u8> {
        let mut b = vec![0u8; 964];
        let mut put = |o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        put(0, 0x3475_3423);
        put(4, op);
        put(8, 956);
        put(12, 0x1234);
        put(16, 7);
        put(20, flags);
        put(24, 0x8001);
        put(808, 4);
        for (i, c) in "Hello".encode_utf16().enumerate() {
            b[32 + i * 2..34 + i * 2].copy_from_slice(&c.to_le_bytes());
            b[296 + i * 2..298 + i * 2].copy_from_slice(&c.to_le_bytes());
        }
        b
    }

    #[test]
    fn parses_fields() {
        let n = parse(&message(0, NIF_TIP | NIF_MESSAGE)).unwrap();
        assert_eq!((n.op, n.hwnd, n.uid, n.callback, n.version), (0, 0x1234, 7, 0x8001, 4));
        assert_eq!((n.tip.as_str(), n.info.as_str()), ("Hello", "Hello"));
    }

    #[test]
    fn rejects_junk_and_truncation() {
        assert!(parse(&[]).is_none());
        assert!(parse(&[0; 964]).is_none());
        for n in 0..964 {
            let _ = parse(&message(0, 0xff)[..n]); // must never panic
        }
    }

    #[test]
    fn add_modify_delete() {
        let g = Gpu::new().unwrap();
        let mut t = Tray::default();
        assert!(t.apply(parse(&message(1, NIF_TIP)).unwrap(), &g).is_none());
        assert!(t.icons.is_empty(), "modify must not create");
        t.apply(parse(&message(0, NIF_TIP)).unwrap(), &g);
        assert_eq!(t.icons[0].tip, "Hello");
        let b = t.apply(parse(&message(1, NIF_INFO)).unwrap(), &g).unwrap();
        assert_eq!(b, ("Hello".into(), "Hello".into()));
        t.apply(parse(&message(2, 0)).unwrap(), &g);
        assert!(t.icons.is_empty());
    }
}
