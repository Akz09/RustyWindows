//! Installs Ferro for the current user, and removes it again.
//!
//!   ferro-setup                   window with Install / Remove
//!   ferro-setup /install          install without asking
//!   ferro-setup /uninstall        remove without asking
//!
//! Nothing in Windows is deleted or patched. Installing sets one per-user value (Winlogon `Shell`), which
//! is Windows' own switch for which program starts at sign-in. Explorer's files stay where they are.
#![windows_subsystem = "windows"]
use std::path::{Path, PathBuf};
use ui::gfx::*;
use ui::os::log;
use ui::registry::CURRENT_USER;
use ui::win::{Event, WindowSpec};
use ui::windows::core::*;
use ui::windows::Win32::Foundation::*;
use ui::windows::Win32::System::Diagnostics::ToolHelp::*;
use ui::windows::Win32::System::Threading::*;
use ui::windows::Win32::UI::Input::KeyboardAndMouse::*;
use ui::windows::Win32::UI::WindowsAndMessaging::*;

/// Filled in by build.ps1, which builds the other programs first.
const FILES: [(&str, &[u8]); 3] = [
    ("ferro-launch.exe", include_bytes!(concat!(env!("FERRO_BIN"), "/ferro-launch.exe"))),
    ("ferro-shell.exe", include_bytes!(concat!(env!("FERRO_BIN"), "/ferro-shell.exe"))),
    ("ferro-files.exe", include_bytes!(concat!(env!("FERRO_BIN"), "/ferro-files.exe"))),
];

type Res<T> = std::result::Result<T, String>;

/// Where things go. Tests point this at a throwaway registry key and folder.
struct Target {
    dir: PathBuf,
    winlogon: String,
    uninstall: String,
    state: String,
}

impl Target {
    fn user() -> Self {
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        Self {
            dir: Path::new(&local).join(r"Programs\Ferro"),
            winlogon: r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon".into(),
            uninstall: r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Ferro".into(),
            state: r"Software\Ferro".into(),
        }
    }
    fn shell_value(&self) -> String {
        format!("\"{}\"", self.dir.join("ferro-launch.exe").display())
    }
    fn installed(&self) -> bool {
        self.current_shell().is_some_and(|s| s == self.shell_value())
    }
    fn current_shell(&self) -> Option<String> {
        CURRENT_USER.open(&self.winlogon).ok()?.get_string("Shell").ok()
    }

    fn install(&self, setup: &Path) -> Res<()> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("Could not create the program folder: {e}"))?;
        for (name, data) in FILES {
            self.put(name, data)?;
        }
        if setup != self.dir.join("ferro-setup.exe") {
            let me = std::fs::read(setup).map_err(|e| format!("Could not read the setup file: {e}"))?;
            self.put("ferro-setup.exe", &me)?;
        }
        let reg = |e: Error| format!("Could not write to the registry: {e}");
        // Remember whatever was there, so removing Ferro brings it back.
        if !self.installed() {
            let st = CURRENT_USER.create(&self.state).map_err(reg)?;
            match self.current_shell() {
                Some(s) => st.set_string("PreviousShell", s).map_err(reg)?,
                None => drop(st.remove_value("PreviousShell")),
            }
        }
        let u = CURRENT_USER.create(&self.uninstall).map_err(reg)?;
        let exe = self.dir.join("ferro-setup.exe").display().to_string();
        for (k, v) in [
            ("DisplayName", "Ferro shell".to_string()),
            ("DisplayVersion", env!("CARGO_PKG_VERSION").to_string()),
            ("Publisher", "Ferro".to_string()),
            ("DisplayIcon", self.dir.join("ferro-shell.exe").display().to_string()),
            ("InstallLocation", self.dir.display().to_string()),
            ("UninstallString", format!("\"{exe}\"")),
            ("QuietUninstallString", format!("\"{exe}\" /uninstall")),
        ] {
            u.set_string(k, v).map_err(reg)?;
        }
        u.set_u32("NoModify", 1).map_err(reg)?;
        u.set_u32("NoRepair", 1).map_err(reg)?;
        // Last, and only once every file is in place: this is what takes effect at the next sign-in.
        let w = CURRENT_USER.create(&self.winlogon).map_err(reg)?;
        w.set_string("Shell", self.shell_value()).map_err(reg)?;
        log("installed");
        Ok(())
    }

    /// Writes a file; a running copy is moved aside, since Windows locks programs in use.
    fn put(&self, name: &str, data: &[u8]) -> Res<()> {
        let to = self.dir.join(name);
        let old = self.dir.join(format!("{name}.old"));
        let _ = std::fs::remove_file(&old);
        if to.exists() {
            std::fs::rename(&to, &old).map_err(|e| format!("Could not replace {name}: {e}"))?;
        }
        std::fs::write(&to, data).map_err(|e| format!("Could not write {name}: {e}"))
    }

    fn uninstall(&self) -> Res<()> {
        let reg = |e: Error| format!("Could not write to the registry: {e}");
        // Restore the shell first: whatever fails after this, the next sign-in works.
        if self.installed() {
            let prev = CURRENT_USER.open(&self.state).ok().and_then(|k| k.get_string("PreviousShell").ok());
            let w = CURRENT_USER.create(&self.winlogon).map_err(reg)?;
            match prev {
                Some(s) => w.set_string("Shell", s).map_err(reg)?,
                None => w.remove_value("Shell").map_err(reg)?,
            }
        }
        for k in [&self.uninstall, &self.state] {
            let _ = CURRENT_USER.remove_tree(k);
        }
        log("removed");
        Ok(())
    }

    /// Deletes only the files setup put there. Returns true if a running copy is left behind.
    fn delete_files(&self) -> bool {
        let names = FILES.iter().map(|f| f.0).chain(["ferro-setup.exe"]);
        let mut left = false;
        for n in names {
            for f in [self.dir.join(n), self.dir.join(format!("{n}.old"))] {
                left |= f.exists() && std::fs::remove_file(&f).is_err();
            }
        }
        let _ = std::fs::remove_dir(&self.dir); // only succeeds when empty
        left
    }
}

/// Stops Ferro programs running from `dir`, the restarter first. Returns whether the shell was among them.
fn stop_running(dir: &Path) -> bool {
    let mut shell = false;
    for name in ["ferro-launch.exe", "ferro-shell.exe", "ferro-files.exe"] {
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { continue };
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snap, &mut e).is_ok();
            while more {
                let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
                if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case(name) {
                    let rights = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
                    if let Ok(p) = OpenProcess(rights, false, e.th32ProcessID) {
                        let mut b = [0u16; 1024];
                        let mut n = 1024;
                        let _ = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n);
                        let path = String::from_utf16_lossy(&b[..n as usize]);
                        if path.eq_ignore_ascii_case(&dir.join(name).to_string_lossy()) {
                            shell |= name == "ferro-shell.exe";
                            let _ = TerminateProcess(p, 0);
                            WaitForSingleObject(p, 3000);
                        }
                        let _ = CloseHandle(p);
                    }
                }
                more = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
        }
    }
    shell
}

fn remove_everything(t: &Target) -> Res<()> {
    use std::os::windows::process::CommandExt;
    t.uninstall()?;
    if stop_running(&t.dir) {
        let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let _ = std::process::Command::new(format!(r"{windir}\explorer.exe")).spawn();
    }
    for f in ["ferro.log", "ferro.old.log", "pins.txt"] {
        let _ = std::fs::remove_file(ui::os::data_dir().join(f));
    }
    let _ = std::fs::remove_dir(ui::os::data_dir());
    if t.delete_files() {
        // The remaining file is this program; delete it once we have exited.
        let d = t.dir.display();
        let cmd = format!("/c ping -n 4 127.0.0.1 >nul & del \"{d}\\ferro-setup.exe\" & rmdir \"{d}\"");
        let _ = std::process::Command::new("cmd.exe").raw_arg(cmd).creation_flags(0x0800_0000).spawn();
    }
    Ok(())
}

// ---------------------------------------------------------------- window

#[derive(Clone, Copy, PartialEq)]
enum Btn {
    Install,
    Remove,
    Close,
    SignOut,
}

struct Setup {
    gpu: Gpu,
    surf: Surface,
    hwnd: HWND,
    target: Target,
    title: String,
    text: String,
    buttons: Vec<Btn>,
    rects: Vec<(Rect, Btn)>,
    hover: Option<Btn>,
    dirty: bool,
}

impl Setup {
    fn new() -> Result<Self> {
        let k = unsafe { ui::windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
        let (w, h) = ((520.0 * k) as i32, (400.0 * k) as i32);
        let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let (x, y) = ((sw - w) / 2, (sh - h) / 2);
        let hwnd = ui::win::create(&WindowSpec {
            class: "FerroSetup",
            title: "Ferro setup",
            ex: WS_EX_NOREDIRECTIONBITMAP,
            style: WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            flags: 8,
            rect: RECT { left: x, top: y, right: x + w, bottom: y + h },
            owner: None,
        })?;
        ui::win::backdrop(hwnd, 2, true);
        let gpu = Gpu::new()?;
        let (cw, ch) = ui::win::client(hwnd);
        let surf = Surface::new(&gpu, hwnd, cw, ch, ui::win::dpi(hwnd))?;
        let target = Target::user();
        let on = target.installed();
        let mut s = Self {
            gpu,
            surf,
            hwnd,
            target,
            title: String::new(),
            text: String::new(),
            buttons: vec![],
            rects: vec![],
            hover: None,
            dirty: true,
        };
        if on {
            s.say(
                "Ferro is installed",
                "Ferro starts instead of Explorer when you sign in. You can update it to this version, or remove it \
                 and go back to your previous desktop.",
                vec![Btn::Remove, Btn::Install],
            );
        } else {
            s.say(
                "Replace Explorer with Ferro",
                "Ferro will become your desktop, taskbar, launcher and file manager from your next sign-in. Explorer \
                 will not be started, and no Windows files are changed.\n\nTo get back at any time: hold Shift while \
                 signing in, or remove Ferro in Settings > Apps.",
                vec![Btn::Close, Btn::Install],
            );
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        Ok(s)
    }

    fn say(&mut self, title: &str, text: &str, buttons: Vec<Btn>) {
        (self.title, self.text, self.buttons, self.dirty) = (title.into(), text.into(), buttons, true);
    }

    fn press(&mut self, b: Btn) {
        match b {
            Btn::Close => unsafe { PostQuitMessage(0) },
            Btn::SignOut => {
                let _ = std::process::Command::new("shutdown.exe").arg("/l").spawn();
            }
            Btn::Install => {
                let me = std::env::current_exe().unwrap_or_default();
                match self.target.install(&me) {
                    Ok(()) => self.say(
                        "Ferro is ready",
                        "Sign out and back in to start using it. Save your work first: signing out closes every app.",
                        vec![Btn::Close, Btn::SignOut],
                    ),
                    Err(e) => self.say("Ferro could not be installed", &e, vec![Btn::Close, Btn::Install]),
                }
            }
            Btn::Remove => match remove_everything(&self.target) {
                Ok(()) => self.say(
                    "Ferro was removed",
                    "Your previous desktop is back. Sign out and in once to finish.",
                    vec![Btn::Close],
                ),
                Err(e) => self.say("Ferro could not be removed", &e, vec![Btn::Close, Btn::Remove]),
            },
        }
    }
}

impl ui::win::App for Setup {
    fn event(&mut self, e: Event) {
        let k = 96.0 / self.surf.dpi;
        let (x, y) = (e.xy().0 as f32 * k, e.xy().1 as f32 * k);
        let at = self.rects.iter().find(|r| r.0.has(x, y)).map(|r| r.1);
        match e.msg {
            WM_MOUSEMOVE if at != self.hover => (self.hover, self.dirty) = (at, true),
            WM_LBUTTONUP => {
                if let Some(b) = at {
                    self.press(b)
                }
            }
            WM_KEYDOWN if e.w as u16 == VK_ESCAPE.0 => self.press(Btn::Close),
            WM_KEYDOWN if e.w as u16 == VK_RETURN.0 => {
                if let Some(b) = self.buttons.last() {
                    self.press(*b)
                }
            }
            WM_CLOSE => self.press(Btn::Close),
            WM_PAINT => self.dirty = true,
            WM_SIZE | WM_DPICHANGED => {
                let (w, h) = ui::win::client(self.hwnd);
                let _ = self.surf.resize(w, h, ui::win::dpi(self.hwnd));
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn frame(&mut self) -> bool {
        if !std::mem::take(&mut self.dirty) {
            return false;
        }
        let (w, h) = self.surf.size();
        let accent = rgba(0x4c8dff, 1.0);
        let mut x = w - 28.0;
        self.rects.clear();
        for b in self.buttons.iter().rev() {
            x -= 124.0;
            self.rects.push((Rect::new(x, h - 60.0, 116.0, 34.0), *b));
        }
        let _ = self.surf.draw(&self.gpu, |c| {
            let bars = [(24.0, rgba(0xffffff, 0.95)), (17.0, accent), (10.0, alpha(accent, 0.6))];
            for (i, (bw, col)) in bars.iter().enumerate() {
                c.fill(Rect::new(28.0, 26.0 + i as f32 * 9.0, *bw, 6.0), 3.0, *col);
            }
            c.text(&self.title, Rect::new(28.0, 66.0, w - 56.0, 36.0), Font::new(24.0).bold(), rgba(0xffffff, 0.95));
            let body = Rect::new(28.0, 112.0, w - 56.0, h - 190.0);
            c.text(&self.text, body, Font::new(14.0).wrap(), rgba(0xffffff, 0.75));
            for (r, b) in &self.rects {
                let primary = self.buttons.last() == Some(b) && *b != Btn::Close;
                c.fill(*r, 8.0, if primary { accent } else { rgba(0xffffff, 0.10) });
                if self.hover == Some(*b) {
                    c.fill(*r, 8.0, rgba(0xffffff, 0.12));
                }
                let label = match b {
                    Btn::Install => "Install",
                    Btn::Remove => "Remove",
                    Btn::Close => "Close",
                    Btn::SignOut => "Sign out now",
                };
                c.text(label, *r, Font::new(13.0).bold().center(), rgba(0xffffff, 0.97));
            }
        });
        false
    }
}

fn main() {
    ui::win::init();
    let arg = std::env::args().nth(1).unwrap_or_default().to_lowercase();
    let t = Target::user();
    let r = match arg.as_str() {
        "/install" => t.install(&std::env::current_exe().unwrap_or_default()),
        "/uninstall" => remove_everything(&t),
        _ => match Setup::new() {
            Ok(s) => std::process::exit(ui::win::run(Box::new(s))),
            Err(e) => Err(format!("Could not open the setup window: {e}")),
        },
    };
    if let Err(e) = r {
        log(&e);
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs against a throwaway key and folder; never touches the real Winlogon key.
    fn sandbox(name: &str) -> (Target, String) {
        let root = format!(r"Software\FerroTest-{}-{name}", std::process::id());
        let dir = std::env::temp_dir().join(format!("ferro-test-{}-{name}", std::process::id()));
        let t = Target {
            dir,
            winlogon: format!(r"{root}\Winlogon"),
            uninstall: format!(r"{root}\Uninstall"),
            state: format!(r"{root}\State"),
        };
        (t, root)
    }

    fn cycle(name: &str, before: Option<&str>) {
        let (t, root) = sandbox(name);
        let w = CURRENT_USER.create(&t.winlogon).unwrap();
        if let Some(b) = before {
            w.set_string("Shell", b).unwrap();
        }
        let me = std::env::current_exe().unwrap();
        t.install(&me).unwrap();
        assert!(t.installed());
        // Installing twice (an update) must not forget the original shell.
        t.install(&me).unwrap();
        for (n, data) in FILES {
            assert_eq!(std::fs::read(t.dir.join(n)).unwrap(), data);
        }
        t.uninstall().unwrap();
        assert_eq!(t.current_shell().as_deref(), before);
        assert!(!t.delete_files());
        assert!(!t.dir.exists());
        CURRENT_USER.remove_tree(&root).unwrap();
    }

    #[test]
    fn clean_windows_goes_back_to_default() {
        cycle("clean", None);
    }

    #[test]
    fn existing_shell_is_restored() {
        cycle("other", Some(r#""C:\Other\shell.exe""#));
    }

    #[test]
    fn leaves_a_shell_set_by_someone_else() {
        let (t, root) = sandbox("foreign");
        t.install(&std::env::current_exe().unwrap()).unwrap();
        let w = CURRENT_USER.create(&t.winlogon).unwrap();
        w.set_string("Shell", "later.exe").unwrap();
        t.uninstall().unwrap();
        assert_eq!(t.current_shell().as_deref(), Some("later.exe"));
        t.delete_files();
        CURRENT_USER.remove_tree(&root).unwrap();
    }
}
