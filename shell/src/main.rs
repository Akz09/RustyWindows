//! Ferro shell: desktop, taskbar, launcher.
//!
//!   ferro-shell --shell          take over as the Windows shell (what ferro-launch runs)
//!   ferro-shell                  preview inside a 1280x800 frame; changes nothing in Windows
//!   ferro-shell --render <dir>   draw every surface to PNG files, without opening a window
#![windows_subsystem = "windows"]
mod over;
mod sys;
mod tray;
mod view;

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::Instant;
use sys::{h, Power, Snap, Status};
use ui::gfx::*;
use ui::os::{log, AppEntry, MenuResult};
use ui::win::{Event, WindowSpec, NO_ACTIVATE, PIN_BOTTOM, WM_WAKE};
use ui::windows::core::*;
use ui::windows::Win32::Foundation::*;
use ui::windows::Win32::Graphics::Gdi::ClientToScreen;
use ui::windows::Win32::System::Threading::CreateMutexW;
use ui::windows::Win32::UI::HiDpi::GetDpiForSystem;
use ui::windows::Win32::UI::Input::KeyboardAndMouse::*;
use ui::windows::Win32::UI::Shell::*;
use ui::windows::Win32::UI::WindowsAndMessaging::*;
use view::*;

const RECYCLE_BIN: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";
const T_SECOND: usize = 1;
const T_TOAST: usize = 2;

struct Pane {
    hwnd: HWND,
    surf: Option<Surface>,
    dirty: bool,
    shown: bool,
}

struct Shell {
    gpu: Gpu,
    st: State,
    panes: [Pane; 6],
    over: over::Overview,
    real: bool,
    last: Instant,
    status_rx: Receiver<Status>,
    apps_rx: Receiver<Vec<AppEntry>>,
    pins: Vec<String>,
    shell_msg: u32,
    /// Windows minimised by "show desktop", to bring back on the second press.
    hidden: Vec<isize>,
    covered: bool,
    first: bool,
    _watch: Vec<ui::os::Watch>,
}

fn pins_file() -> PathBuf {
    ui::os::data_dir().join("pins.txt")
}

fn load_pins() -> Vec<String> {
    match std::fs::read_to_string(pins_file()) {
        Ok(s) => s.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect(),
        Err(_) => {
            let mut v = vec![ui::os::sibling("ferro-files.exe").to_string_lossy().to_string()];
            for p in [
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
                r"C:\Windows\System32\notepad.exe",
            ] {
                if std::path::Path::new(p).is_file() {
                    v.push(p.into());
                }
            }
            v
        }
    }
}

fn desk_items() -> Vec<DeskItem> {
    use std::os::windows::fs::MetadataExt;
    let mut v = vec![];
    for id in [&FOLDERID_Desktop, &FOLDERID_PublicDesktop] {
        let Some(dir) = ui::os::known(id) else { continue };
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            // Skip hidden and system files such as desktop.ini.
            if e.metadata().map_or(true, |m| m.file_attributes() & 6 != 0) {
                continue;
            }
            let path = e.path();
            let link = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk") || x.eq_ignore_ascii_case("url"));
            let name = if link { path.file_stem() } else { path.file_name() };
            let name = name.unwrap_or_default().to_string_lossy().to_string();
            v.push(DeskItem { name, path });
        }
    }
    v.sort_by_key(|d| (!d.path.is_dir(), d.name.to_lowercase()));
    v.insert(0, DeskItem { name: "Recycle Bin".into(), path: RECYCLE_BIN.into() });
    v
}

fn task_name(key: &str) -> String {
    let p = std::path::Path::new(key);
    p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

fn load_wallpaper(gpu: &Gpu, w: u32, h: u32, builtin: bool) -> (Option<Bitmap>, Option<Bitmap>) {
    let mut b = [0u16; 520];
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            b.len() as u32,
            Some(b.as_mut_ptr() as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    let path = String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(0)]);
    let wall = (!builtin && !path.is_empty())
        .then(|| ui::icons::load_cover(&path, w, h).and_then(|p| gpu.upload(p.w, p.h, &p.data)).ok())
        .flatten()
        .or_else(|| default_wallpaper(gpu, w, h));
    // A quarter-size blur looks the same and costs a sixteenth of the memory.
    let (qw, qh) = ((w / 4).max(1), (h / 4).max(1));
    let blur = wall.as_ref().and_then(|b| {
        let s = unsafe { b.GetSize() };
        let k = (qw as f32 / s.width).max(qh as f32 / s.height);
        let (iw, ih) = (s.width * k, s.height * k);
        let small = gpu
            .offscreen(qw, qh, |c| {
                c.image(b, Rect::new((qw as f32 - iw) / 2.0, (qh as f32 - ih) / 2.0, iw, ih), 1.0)
            })
            .ok()?;
        gpu.blurred(&small, qw, qh, 11.0).ok()
    });
    (wall, blur)
}

fn new_state(icon_target: HWND, gpu: &Gpu) -> State {
    let a = ui::os::accent();
    // Very dark accents would disappear on dark glass.
    let lum = ((a >> 16 & 255) * 3 + (a >> 8 & 255) * 6 + (a & 255)) / 10;
    State {
        icons: ui::icons::Icons::new(icon_target),
        wall: None,
        blur: None,
        mon: RECT::default(),
        origin: [(0, 0); 6],
        scale: 1.0,
        screens: vec![],
        hits: Default::default(),
        hover: None,
        pressed: None,
        glow: Default::default(),
        bounce: Default::default(),
        tasks: vec![],
        active: 0,
        tray: Default::default(),
        status: Status::default(),
        clock: sys::clock(),
        apps: vec![],
        query: String::new(),
        found: vec![],
        sel: 0,
        scroll: Spring::new(0.0),
        open: Spring::bouncy(0.0),
        panel: Spring::bouncy(0.0),
        toast: Spring::bouncy(0.0),
        toast_text: Default::default(),
        over: Spring::new(0.0),
        slots: vec![],
        over_sel: 0,
        desk: desk_items(),
        desk_sel: vec![],
        accent: rgba(if lum < 70 { 0x5b9dff } else { a }, 1.0),
        user: std::env::var("USERNAME").unwrap_or_default(),
        hardware: gpu.hardware,
    }
}

/// Physical rectangles of the surfaces for a monitor.
fn layout(mon: RECT, desk: RECT, k: f32) -> [RECT; 6] {
    let px = |v: f32| (v * k).round() as i32;
    let top = mon.bottom - px(BAR_H);
    let mid = (mon.left + mon.right) / 2;
    let up = |size: (f32, f32), right: i32| RECT {
        left: right - px(size.0),
        top: top - px(size.1) + px(14.0),
        right,
        bottom: top + px(14.0),
    };
    [
        desk,
        RECT { left: mon.left, top, right: mon.right, bottom: mon.bottom },
        up(MENU_SIZE, mid + px(MENU_SIZE.0) / 2),
        up(PANEL_SIZE, mon.right + px(10.0)),
        up(TOAST_SIZE, mon.right + px(10.0)),
        RECT { bottom: top, ..mon },
    ]
}

impl Shell {
    fn new(real: bool) -> Result<Self> {
        let gpu = Gpu::new()?;
        log(&format!("graphics: {} (hardware: {})", gpu.adapter, gpu.hardware));
        let k = unsafe { GetDpiForSystem() } as f32 / 96.0;
        let (mon, desk) = Self::area(real, k);
        let rects = layout(mon, desk, k);
        let base = WS_EX_NOREDIRECTIONBITMAP;
        let mut panes: Vec<Pane> = vec![];
        for i in 0..6 {
            let owner = (!real && i > 0).then(|| panes[0].hwnd);
            let (ex, flags) = match i {
                DESK if real => (base | WS_EX_TOOLWINDOW, PIN_BOTTOM),
                DESK => (base, 8),
                BAR | TOAST => (base | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, NO_ACTIVATE),
                _ => (base | WS_EX_TOOLWINDOW, 8),
            };
            let ex = if real && i > 0 { ex | WS_EX_TOPMOST } else { ex };
            let title = ["Ferro", "Ferro taskbar", "Ferro launcher", "Ferro quick panel", "Ferro notification", "Ferro overview"][i];
            let class = ["FerroDesktop", "FerroBar", "FerroMenu", "FerroPanel", "FerroToast", "FerroOverview"][i];
            let hwnd = ui::win::create(&WindowSpec {
                class,
                title,
                ex,
                style: WS_POPUP,
                flags,
                rect: rects[i],
                owner,
            })?;
            panes.push(Pane { hwnd, surf: None, dirty: true, shown: i < 2 });
        }
        let bar = panes[BAR].hwnd;
        let desk_hwnd = panes[DESK].hwnd;
        let (tx, apps_rx) = channel();
        let target = bar.0 as isize;
        std::thread::spawn(move || unsafe {
            use ui::windows::Win32::System::Com::*;
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = tx.send(ui::os::list_apps());
            let _ = PostMessageW(Some(h(target)), WM_WAKE, WPARAM(0), LPARAM(0));
        });
        let watch = [&FOLDERID_Desktop, &FOLDERID_PublicDesktop]
            .iter()
            .filter_map(|id| ui::os::known(id))
            .map(|d| ui::os::watch(&d, desk_hwnd))
            .collect();
        let mut s = Self {
            st: new_state(bar, &gpu),
            gpu,
            panes: panes.try_into().ok().unwrap(),
            real,
            last: Instant::now(),
            status_rx: sys::watch_status(bar),
            apps_rx,
            pins: load_pins(),
            over: Default::default(),
            shell_msg: 0,
            hidden: vec![],
            covered: false,
            first: true,
            _watch: watch,
        };
        unsafe {
            if real {
                sys::become_shell(desk_hwnd, bar);
                if let Err(e) = tray::host() {
                    log(&format!("tray host failed: {e}"));
                }
                sys::install_keys(bar);
            }
            s.shell_msg = RegisterWindowMessageW(w!("SHELLHOOK"));
            let _ = RegisterShellHookWindow(bar);
            SetTimer(Some(bar), T_SECOND, 1000, None);
        }
        s.place()?;
        s.refresh_tasks();
        unsafe {
            let _ = ShowWindow(desk_hwnd, if real { SW_SHOWNOACTIVATE } else { SW_SHOW });
            let _ = ShowWindow(bar, SW_SHOWNOACTIVATE);
        }
        Ok(s)
    }

    /// (area the shell uses, desktop window), physical pixels.
    fn area(real: bool, k: f32) -> (RECT, RECT) {
        unsafe {
            let (w, hh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            if real {
                let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
                let (vw, vh) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
                (
                    RECT { left: 0, top: 0, right: w, bottom: hh },
                    RECT { left: x, top: y, right: x + vw, bottom: y + vh },
                )
            } else {
                let (pw, ph) = (((1280.0 * k) as i32).min(w), ((800.0 * k) as i32).min(hh));
                let (x, y) = ((w - pw) / 2, (hh - ph) / 2);
                let r = RECT { left: x, top: y, right: x + pw, bottom: y + ph };
                (r, r)
            }
        }
    }

    /// Positions windows and rebuilds surfaces; used at start, on display changes and after GPU loss.
    fn place(&mut self) -> Result<()> {
        let dpi = unsafe { GetDpiForSystem() } as f32;
        let k = dpi / 96.0;
        let (mon, desk) = Self::area(self.real, k);
        let rects = layout(mon, desk, k);
        self.st.scale = k;
        self.st.mon = mon;
        let monitors = if self.real { sys::monitors() } else { vec![mon] };
        self.st.screens = monitors
            .iter()
            .map(|m| {
                Rect::new(
                    (m.left - desk.left) as f32 / k,
                    (m.top - desk.top) as f32 / k,
                    (m.right - m.left) as f32 / k,
                    (m.bottom - m.top) as f32 / k,
                )
            })
            .collect();
        for (i, r) in rects.iter().enumerate() {
            self.st.origin[i] = (r.left, r.top);
            let (w, hh) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
            let p = &mut self.panes[i];
            unsafe {
                let _ = SetWindowPos(p.hwnd, None, r.left, r.top, w as i32, hh as i32, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            match &mut p.surf {
                Some(s) => s.resize(w, hh, dpi)?,
                None => p.surf = Some(Surface::new(&self.gpu, p.hwnd, w, hh, dpi)?),
            }
            p.dirty = true;
        }
        let (w, hh) = ((mon.right - mon.left) as u32, (mon.bottom - mon.top) as u32);
        (self.st.wall, self.st.blur) = load_wallpaper(&self.gpu, w, hh, false);
        if self.real {
            sys::set_work_area(RECT { bottom: rects[BAR].top, ..mon });
        }
        Ok(())
    }

    /// The graphics driver was updated, reset or removed: start over on a fresh device.
    fn rebuild(&mut self) {
        log("graphics device lost, rebuilding");
        for p in &mut self.panes {
            p.surf = None;
        }
        for _ in 0..40 {
            if let Ok(g) = Gpu::new() {
                self.gpu = g;
                self.st.hardware = self.gpu.hardware;
                self.st.icons.reset();
                self.st.tray.reload(&self.gpu);
                if self.place().is_ok() {
                    log(&format!("graphics back: {}", self.gpu.adapter));
                    return;
                }
                for p in &mut self.panes {
                    p.surf = None;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        log("graphics did not come back");
        std::process::exit(3);
    }

    fn refresh_tasks(&mut self) {
        let own: Vec<isize> = self.panes.iter().map(|p| p.hwnd.0 as isize).collect();
        let wins: Vec<_> = sys::windows().into_iter().filter(|w| !own.contains(&w.hwnd)).collect();
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        let mut tasks: Vec<Task> = self
            .pins
            .iter()
            .map(|k| Task { key: k.clone(), name: task_name(k), pinned: true, wins: vec![] })
            .collect();
        // Keep running apps where they already are instead of following z-order.
        for t in &self.st.tasks {
            if !tasks.iter().any(|x| same(&x.key, &t.key)) && wins.iter().any(|w| same(&w.key, &t.key)) {
                tasks.push(Task { key: t.key.clone(), name: t.name.clone(), pinned: false, wins: vec![] });
            }
        }
        for w in wins {
            match tasks.iter_mut().find(|t| same(&t.key, &w.key)) {
                Some(t) => t.wins.push(w),
                None => {
                    let store = w.key.starts_with("shell:");
                    let name = if store { w.title.clone() } else { task_name(&w.key) };
                    tasks.push(Task { key: w.key.clone(), name, pinned: false, wins: vec![w] });
                }
            }
        }
        for t in &mut tasks {
            t.wins.sort_by_key(|w| w.hwnd);
        }
        let active = unsafe { GetForegroundWindow() }.0 as isize;
        let sig = |v: &[Task]| -> Vec<(String, bool, Vec<isize>)> {
            v.iter().map(|t| (t.key.clone(), t.pinned, t.wins.iter().map(|w| w.hwnd).collect())).collect()
        };
        if sig(&tasks) != sig(&self.st.tasks) || active != self.st.active {
            self.panes[BAR].dirty = true;
        }
        self.st.tasks = tasks;
        self.st.active = active;
    }

    fn save_pins(&mut self) {
        let _ = std::fs::create_dir_all(ui::os::data_dir());
        if let Err(e) = std::fs::write(pins_file(), self.pins.join("\n")) {
            log(&format!("could not save pins: {e}"));
        }
        self.refresh_tasks();
    }

    fn show(&mut self, i: usize, on: bool) {
        let s = match i {
            MENU => &mut self.st.open,
            PANEL => &mut self.st.panel,
            OVER => &mut self.st.over,
            _ => &mut self.st.toast,
        };
        s.to(if on { 1.0 } else { 0.0 });
        self.panes[i].dirty = true;
        if on {
            if i == MENU {
                self.st.query.clear();
                self.st.filter();
                self.st.scroll.snap(0.0);
            }
            self.panes[i].shown = true;
            self.last = Instant::now();
            unsafe {
                let _ = ShowWindow(self.panes[i].hwnd, SW_SHOWNOACTIVATE);
            }
            if i != TOAST {
                sys::take_focus(self.panes[i].hwnd);
            }
        }
    }

    fn is_open(&self, i: usize) -> bool {
        let s = [&self.st.open, &self.st.panel, &self.st.toast, &self.st.over][i - MENU];
        s.target > 0.5
    }

    fn toggle(&mut self, i: usize) {
        let on = !self.is_open(i);
        for p in [MENU, PANEL, OVER] {
            if p != i && self.is_open(p) {
                self.show(p, false);
            }
        }
        self.show(i, on);
    }

    fn toast(&mut self, title: String, text: String) {
        self.st.toast_text = (title, text);
        self.show(TOAST, true);
        unsafe {
            SetTimer(Some(self.panes[BAR].hwnd), T_TOAST, 6000, None);
        }
    }

    fn start_task(&mut self, key: &str) {
        let b = self.st.bounce.entry(key.to_string()).or_insert_with(|| Spring::bouncy(0.0));
        b.kick(22.0);
        self.panes[BAR].dirty = true;
        ui::os::launch(key, "");
    }

    fn click_task(&mut self, key: &str, x: i32, y: i32) {
        let Some(t) = self.st.tasks.iter().find(|t| t.key == key) else { return };
        let wins = t.wins.clone();
        match wins.len() {
            0 => self.start_task(key),
            1 if wins[0].hwnd == self.st.active => sys::minimize(wins[0].hwnd),
            1 => sys::activate(wins[0].hwnd),
            _ => {
                let names: Vec<&str> = wins.iter().map(|w| w.title.as_str()).collect();
                if let Some(i) = ui::os::popup(self.panes[BAR].hwnd, x, y, &names) {
                    sys::activate(wins[i].hwnd);
                }
            }
        }
    }

    fn task_menu(&mut self, key: &str, x: i32, y: i32) {
        let Some(t) = self.st.tasks.iter().find(|t| t.key == key) else { return };
        let (pinned, wins, name) = (t.pinned, t.wins.clone(), t.name.clone());
        let open = format!("Open {name}");
        let pin = if pinned { "Unpin from taskbar" } else { "Pin to taskbar" };
        let mut items = vec![open.as_str(), pin];
        let close = if wins.len() > 1 { "Close all windows" } else { "Close window" };
        if !wins.is_empty() {
            items.extend(["", close]);
        }
        match ui::os::popup(self.panes[BAR].hwnd, x, y, &items) {
            Some(0) => self.start_task(key),
            Some(1) => {
                if pinned {
                    self.pins.retain(|p| p != key);
                } else {
                    self.pins.push(key.to_string());
                }
                self.save_pins();
            }
            Some(3) => wins.iter().for_each(|w| sys::close(w.hwnd)),
            _ => {}
        }
    }

    fn overview(&mut self) {
        if self.is_open(OVER) {
            return self.show(OVER, false);
        }
        let wins: Vec<sys::Win> = self.st.tasks.iter().flat_map(|t| t.wins.clone()).collect();
        let m = self.st.mon;
        let bounds = RECT { bottom: self.st.origin[BAR].1, ..m };
        let k = self.st.scale;
        if !self.over.begin(self.panes[OVER].hwnd, bounds, wins, k) {
            self.over.end();
            return;
        }
        let slot = |i: &over::Item| {
            (Rect::new(i.to.x / k, i.to.y / k, i.to.w / k, i.to.h / k), i.win.title.clone())
        };
        self.st.slots = self.over.items.iter().map(slot).collect();
        self.st.over_sel = self.over.items.iter().position(|i| i.win.hwnd == self.st.active).unwrap_or(0);
        self.toggle(OVER);
    }

    fn pick_window(&mut self, i: usize) {
        let w = self.over.items.get(i).map(|x| x.win.hwnd);
        self.show(OVER, false);
        if let Some(w) = w {
            sys::activate(w);
        }
    }

    fn show_desktop(&mut self) {
        if self.hidden.is_empty() {
            for w in self.st.tasks.iter().flat_map(|t| &t.wins) {
                if !unsafe { IsIconic(h(w.hwnd)) }.as_bool() {
                    self.hidden.push(w.hwnd);
                    sys::minimize(w.hwnd);
                }
            }
        } else {
            for w in std::mem::take(&mut self.hidden) {
                unsafe {
                    let _ = ShowWindow(h(w), SW_SHOWNOACTIVATE);
                }
            }
        }
    }

    fn open_files(&self, args: &str) {
        ui::os::launch(&ui::os::sibling("ferro-files.exe").to_string_lossy(), args);
    }

    fn launch_selected(&mut self) {
        if let Some(i) = self.st.found.get(self.st.sel) {
            ui::os::launch(&self.st.apps[*i].target.clone(), "");
        } else if !self.st.query.trim().is_empty() {
            let (exe, args) = sys::split_command(&sys::expand(&self.st.query));
            ui::os::launch(&exe, &args);
        }
        self.show(MENU, false);
    }

    fn open_desk(&mut self) {
        for i in self.st.desk_sel.clone() {
            let Some(d) = self.st.desk.get(i) else { continue };
            if d.path.to_string_lossy() == RECYCLE_BIN {
                ui::os::launch("shell:RecycleBinFolder", "");
            } else if d.path.is_dir() {
                self.open_files(&format!("\"{}\"", d.path.display()));
            } else {
                ui::os::launch(&d.path.to_string_lossy(), "");
            }
        }
    }

    fn desk_menu(&mut self, hit: Option<Hit>, x: i32, y: i32) {
        let hwnd = self.panes[DESK].hwnd;
        if let Some(Hit::Icon(i)) = hit {
            if !self.st.desk_sel.contains(&i) {
                self.st.desk_sel = vec![i];
            }
            self.panes[DESK].dirty = true;
            self.frame_now();
            let paths: Vec<PathBuf> = self.st.desk_sel.iter().map(|i| self.st.desk[*i].path.clone()).collect();
            if ui::os::file_menu(hwnd, x, y, &paths) == MenuResult::Rename {
                self.open_files(&format!("--rename \"{}\"", paths[0].display()));
            }
            return;
        }
        let items = ["Open Files", "Paste", "Refresh", "", "Display settings", "Personalise", "", "Exit preview"];
        let n = if self.real { 6 } else { 8 };
        match ui::os::popup(hwnd, x, y, &items[..n]) {
            Some(0) => self.open_files(""),
            Some(1) => {
                let (files, cut) = ui::os::clip_get(hwnd);
                if let Some(d) = ui::os::known(&FOLDERID_Desktop) {
                    let op = if cut { ui::os::FileOp::Move(d) } else { ui::os::FileOp::Copy(d) };
                    ui::os::file_op(op, files);
                }
            }
            Some(2) => {
                self.st.icons.reset();
                self.reload_desk();
                let _ = self.place();
            }
            Some(4) => ui::os::launch("ms-settings:display", ""),
            Some(5) => ui::os::launch("ms-settings:personalization-background", ""),
            Some(7) => unsafe { PostQuitMessage(0) },
            _ => {}
        }
    }

    fn reload_desk(&mut self) {
        self.st.desk = desk_items();
        self.st.desk_sel.clear();
        self.panes[DESK].dirty = true;
    }

    fn drag_volume(&mut self, x: f32) {
        let s = State::slider(PANEL_SIZE.0);
        let v = ((x - s.x) / s.w).clamp(0.0, 1.0);
        sys::set_volume(v);
        if self.st.status.volume.is_some() {
            self.st.status.volume = Some(((v * 100.0).round() as u32, false));
        }
        self.panes[PANEL].dirty = true;
        self.panes[BAR].dirty = true;
    }

    fn nudge_volume(&mut self, d: f32) {
        if let Some((v, _)) = sys::volume() {
            sys::set_volume(v + d);
            self.st.status.volume = Some((((v + d).clamp(0.0, 1.0) * 100.0).round() as u32, false));
            self.panes[PANEL].dirty = true;
            self.panes[BAR].dirty = true;
        }
    }

    fn mute(&mut self) {
        sys::toggle_mute();
        self.st.status.volume = sys::volume().map(|(v, m)| ((v * 100.0).round() as u32, m));
        self.panes[PANEL].dirty = true;
        self.panes[BAR].dirty = true;
    }

    fn mouse_up(&mut self, s: usize, hit: Hit, right: bool, double: bool, at: POINT) {
        match hit {
            Hit::Start if right => {
                let names = ["Files", "Run…", "Task Manager", "Settings", "", "Sign out", "Restart", "Shut down"];
                match ui::os::popup(self.panes[BAR].hwnd, at.x, at.y, &names) {
                    Some(0) => self.open_files(""),
                    Some(1) => sys::run_dialog(),
                    Some(2) => ui::os::launch("taskmgr.exe", ""),
                    Some(3) => ui::os::launch("ms-settings:", ""),
                    Some(5) => sys::power(Power::SignOut),
                    Some(6) => sys::power(Power::Restart),
                    Some(7) => sys::power(Power::ShutDown),
                    _ => {}
                }
            }
            Hit::Start => self.toggle(MENU),
            Hit::Task(k) if right => self.task_menu(&k, at.x, at.y),
            Hit::Task(k) => self.click_task(&k, at.x, at.y),
            Hit::Tray(k) => {
                if let Some(i) = self.st.tray.icons.iter().find(|i| i.key == k) {
                    i.click(right, double, at.x, at.y);
                }
            }
            Hit::Quick | Hit::Clock => self.toggle(PANEL),
            Hit::App(n) if !right => {
                self.st.sel = n;
                self.launch_selected();
            }
            Hit::Power(p) => {
                self.show(MENU, false);
                sys::power(p);
            }
            Hit::Mute => self.mute(),
            Hit::Tile(i) => {
                self.show(PANEL, false);
                ui::os::launch(TILES[i].2, "");
            }
            Hit::Toast => self.show(TOAST, false),
            Hit::Window(i) => self.pick_window(i),
            _ => {}
        }
        let _ = s;
    }

    fn hotkey(&mut self, id: i32) {
        match id {
            1 => self.open_files(""),
            2 | 7 => self.show_desktop(),
            3 => sys::run_dialog(),
            4 => ui::os::launch("ms-settings:", ""),
            5 => self.toggle(MENU),
            6 => self.toggle(PANEL),
            8 => ui::os::launch("ms-screenclip:", ""),
            10 => sys::snap(Snap::Left),
            11 => sys::snap(Snap::Right),
            12 => sys::snap(Snap::Up),
            13 => sys::snap(Snap::Down),
            14 => self.overview(),
            21..=29 => {
                if let Some(t) = self.st.tasks.get(id as usize - 21) {
                    let k = t.key.clone();
                    match t.wins.first().map(|w| w.hwnd) {
                        Some(w) if w == self.st.active => sys::minimize(w),
                        Some(w) => sys::activate(w),
                        None => self.start_task(&k),
                    }
                }
            }
            _ => {}
        }
    }

    fn key(&mut self, pane: usize, vk: u16) {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let k = VIRTUAL_KEY(vk);
        if pane == MENU {
            match k {
                VK_ESCAPE => self.show(MENU, false),
                VK_RETURN => self.launch_selected(),
                VK_LEFT => self.st.select(-1, 0),
                VK_RIGHT => self.st.select(1, 0),
                VK_UP => self.st.select(0, -1),
                VK_DOWN => self.st.select(0, 1),
                _ => {}
            }
            self.panes[MENU].dirty = true;
        } else if pane == PANEL {
            match k {
                VK_ESCAPE => self.show(PANEL, false),
                VK_LEFT | VK_DOWN => self.nudge_volume(-0.02),
                VK_RIGHT | VK_UP => self.nudge_volume(0.02),
                _ => {}
            }
        } else if pane == OVER {
            let n = self.st.slots.len().max(1);
            match k {
                VK_ESCAPE => self.show(OVER, false),
                VK_RETURN => self.pick_window(self.st.over_sel),
                VK_LEFT | VK_UP => self.st.over_sel = (self.st.over_sel + n - 1) % n,
                VK_RIGHT | VK_DOWN | VK_TAB => self.st.over_sel = (self.st.over_sel + 1) % n,
                _ => {}
            }
            self.panes[OVER].dirty = true;
        } else if pane == DESK {
            match k {
                VK_RETURN => self.open_desk(),
                VK_F5 => self.reload_desk(),
                VK_ESCAPE if !self.real => unsafe { PostQuitMessage(0) },
                VK_DELETE => {
                    let v = self.st.desk_sel.iter().map(|i| self.st.desk[*i].path.clone());
                    let v = v.filter(|p| p.to_string_lossy() != RECYCLE_BIN).collect();
                    ui::os::file_op(ui::os::FileOp::Recycle, v);
                }
                VK_A if ctrl => {
                    self.st.desk_sel = (0..self.st.desk.len()).collect();
                    self.panes[DESK].dirty = true;
                }
                _ => {}
            }
        }
    }

    fn second(&mut self) {
        let c = sys::clock();
        if c != self.st.clock {
            self.st.clock = c;
            self.panes[BAR].dirty = true;
            self.panes[PANEL].dirty = true;
        }
        self.panes[BAR].dirty |= self.st.tray.prune();
        self.refresh_tasks();
        if self.real {
            let full = sys::fullscreen_on(&self.st.mon);
            if full != self.covered {
                self.covered = full;
                unsafe {
                    let _ = ShowWindow(self.panes[BAR].hwnd, if full { SW_HIDE } else { SW_SHOWNOACTIVATE });
                }
            }
        }
    }

    fn frame_now(&mut self) {
        use ui::win::App;
        let _ = self.frame();
    }
}

impl ui::win::App for Shell {
    fn event(&mut self, e: Event) {
        if e.msg == WM_COPYDATA {
            if let Some(n) = tray::parse(&e.data) {
                if let Some((t, m)) = self.st.tray.apply(n, &self.gpu) {
                    self.toast(t, m);
                }
                self.panes[BAR].dirty = true;
            }
            return;
        }
        let Some(s) = self.panes.iter().position(|p| p.hwnd == e.hwnd) else { return };
        if s == BAR && e.msg == self.shell_msg {
            match e.w as u32 & 0x7fff {
                HSHELL_APPCOMMAND => match (e.l >> 16) & 0xfff {
                    8 => self.mute(),
                    9 => self.nudge_volume(-0.02),
                    10 => self.nudge_volume(0.02),
                    _ => {}
                },
                HSHELL_WINDOWCREATED | HSHELL_WINDOWDESTROYED | HSHELL_WINDOWACTIVATED | HSHELL_REDRAW => {
                    self.refresh_tasks()
                }
                _ => {}
            }
            return;
        }
        let k = self.st.scale;
        let (px, py) = e.xy();
        let (x, y) = (px as f32 / k, py as f32 / k);
        let screen = |x: i32, y: i32| unsafe {
            let mut p = POINT { x, y };
            let _ = ClientToScreen(e.hwnd, &mut p);
            p
        };
        match e.msg {
            WM_MOUSEMOVE => {
                if self.st.pressed == Some((PANEL, Hit::Volume)) {
                    self.drag_volume(x);
                }
                let hv = self.st.hit(s, x, y).map(|h| (s, h));
                if hv != self.st.hover {
                    if let Some((o, _)) = &self.st.hover {
                        self.panes[*o].dirty = true;
                    }
                    self.st.hover = hv;
                    self.panes[s].dirty = true;
                }
            }
            ui::windows::Win32::UI::Controls::WM_MOUSELEAVE => {
                if self.st.hover.as_ref().is_some_and(|h| h.0 == s) {
                    self.st.hover = None;
                    self.panes[s].dirty = true;
                }
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                let hit = self.st.hit(s, x, y);
                self.st.pressed = hit.clone().map(|h| (s, h));
                if hit == Some(Hit::Volume) {
                    unsafe { SetCapture(e.hwnd) };
                    self.drag_volume(x);
                }
                if s == DESK && e.msg == WM_LBUTTONDOWN {
                    let ctrl = e.w & 8 != 0;
                    match hit {
                        Some(Hit::Icon(i)) if ctrl => match self.st.desk_sel.iter().position(|v| *v == i) {
                            Some(p) => drop(self.st.desk_sel.remove(p)),
                            None => self.st.desk_sel.push(i),
                        },
                        Some(Hit::Icon(i)) => self.st.desk_sel = vec![i],
                        _ => self.st.desk_sel.clear(),
                    }
                    self.panes[DESK].dirty = true;
                }
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                let hit = self.st.hit(s, x, y);
                let was = self.st.pressed.take();
                unsafe {
                    let _ = ReleaseCapture();
                }
                let at = screen(px, py);
                if s == DESK {
                    if e.msg == WM_RBUTTONUP {
                        self.desk_menu(hit, at.x, at.y);
                    }
                } else if let Some(hit) = hit.filter(|h| was == Some((s, h.clone()))) {
                    match (&hit, e.msg) {
                        (Hit::Task(k), WM_MBUTTONUP) => self.start_task(&k.clone()),
                        (_, WM_MBUTTONUP) => {}
                        _ => self.mouse_up(s, hit, e.msg == WM_RBUTTONUP, false, at),
                    }
                }
            }
            WM_LBUTTONDBLCLK => match self.st.hit(s, x, y) {
                Some(Hit::Icon(_)) => self.open_desk(),
                Some(h @ Hit::Tray(_)) => {
                    let at = screen(px, py);
                    self.mouse_up(s, h, false, true, at);
                }
                // The second press of a quick double click still counts as a press.
                Some(h) => self.st.pressed = Some((s, h)),
                None => {}
            },
            WM_MOUSEWHEEL if s == MENU => {
                let t = self.st.scroll.target - e.wheel() * 98.0;
                self.st.scroll.to(t.clamp(0.0, self.st.max_scroll()));
                self.panes[MENU].dirty = true;
            }
            WM_MOUSEWHEEL if s == PANEL || s == BAR => self.nudge_volume(e.wheel() * 0.02),
            WM_CHAR if s == MENU => {
                match char::from_u32(e.w as u32) {
                    Some('\u{8}') => drop(self.st.query.pop()),
                    Some(ch) if !ch.is_control() => self.st.query.push(ch),
                    _ => return,
                }
                self.st.filter();
                self.panes[MENU].dirty = true;
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => self.key(s, e.w as u16),
            // Clicking the Start button also deactivates the menu; let the click itself close it.
            WM_ACTIVATE if e.w & 0xffff == 0 && (s == MENU || s == PANEL || s == OVER) => {
                let toggle = matches!(self.st.hover, Some((BAR, Hit::Start | Hit::Quick | Hit::Clock)));
                if !toggle && self.is_open(s) {
                    self.show(s, false);
                }
            }
            WM_HOTKEY => self.hotkey(e.w as i32),
            sys::WM_WINKEY => self.toggle(MENU),
            WM_TIMER if e.w == T_SECOND => self.second(),
            WM_TIMER if e.w == T_TOAST => {
                unsafe {
                    let _ = KillTimer(Some(e.hwnd), T_TOAST);
                }
                self.show(TOAST, false);
            }
            ui::os::WM_FOLDER => self.reload_desk(),
            WM_PAINT => self.panes[s].dirty = true,
            WM_WAKE => {
                if self.st.icons.poll(&self.gpu) {
                    self.panes.iter_mut().for_each(|p| p.dirty = true);
                }
                while let Ok(v) = self.status_rx.try_recv() {
                    // Do not fight the user while they drag the slider.
                    if self.st.pressed != Some((PANEL, Hit::Volume)) {
                        self.st.status = v;
                    }
                    self.panes[BAR].dirty = true;
                    self.panes[PANEL].dirty = true;
                }
                while let Ok(v) = self.apps_rx.try_recv() {
                    log(&format!("{} apps found", v.len()));
                    self.st.apps = v;
                    self.st.filter();
                    self.panes[MENU].dirty = true;
                }
            }
            WM_DISPLAYCHANGE if s == DESK => {
                if self.place().is_err() {
                    self.rebuild();
                }
            }
            WM_SETTINGCHANGE if s == DESK && e.w as u32 == SPI_SETDESKWALLPAPER.0 => {
                let m = self.st.mon;
                let size = ((m.right - m.left) as u32, (m.bottom - m.top) as u32);
                (self.st.wall, self.st.blur) = load_wallpaper(&self.gpu, size.0, size.1, false);
                self.panes.iter_mut().for_each(|p| p.dirty = true);
            }
            WM_CLOSE if s == DESK && !self.real => unsafe { PostQuitMessage(0) },
            _ => {}
        }
    }

    fn frame(&mut self) -> bool {
        // After an idle spell the clock has run on; do not let springs jump.
        let dt = self.last.elapsed().as_secs_f32().min(0.034);
        self.last = Instant::now();
        let moving = self.st.step(dt);
        if moving[OVER] {
            self.over.place(self.st.over.v);
        }
        for i in MENU..=OVER {
            let v = [&self.st.open, &self.st.panel, &self.st.toast, &self.st.over][i - MENU];
            if self.panes[i].shown && v.v == 0.0 && v.target == 0.0 {
                self.panes[i].shown = false;
                if i == OVER {
                    self.over.end();
                }
                unsafe {
                    let _ = ShowWindow(self.panes[i].hwnd, SW_HIDE);
                }
            }
        }
        let mut lost = false;
        for i in 0..6 {
            self.panes[i].dirty |= moving[i];
            if !self.panes[i].dirty || !self.panes[i].shown {
                continue;
            }
            self.panes[i].dirty = false;
            let Some(surf) = &self.panes[i].surf else { continue };
            let (w, hh) = surf.size();
            let st = &mut self.st;
            let r = surf.draw(&self.gpu, |c| match i {
                DESK => st.draw_desk(c, w, hh),
                BAR => st.draw_bar(c, w, hh),
                MENU => st.draw_menu(c, w, hh),
                PANEL => st.draw_panel(c, w, hh),
                OVER => st.draw_over(c, w, hh),
                _ => st.draw_toast(c, w, hh),
            });
            lost |= r.is_err();
        }
        if lost || self.gpu.lost() {
            self.rebuild();
        }
        if std::mem::take(&mut self.first) && self.real {
            sys::signal_ready();
            sys::start_startup_apps();
            log("desktop is up");
        }
        // Hover targets are set while drawing, so ask again: something may have just started moving.
        moving.iter().any(|m| *m)
            || self.panes.iter().any(|p| p.dirty && p.shown)
            || self.st.glow.values().any(|g| g.v != g.target)
            || self.st.bounce.values().any(|b| b.v != b.target)
    }
}

/// Draws the shell off screen with sample content, for checking the design without running it.
fn render(dir: &str) -> Result<()> {
    let gpu = Gpu::new()?;
    let mut st = new_state(HWND::default(), &gpu);
    let mon = RECT { left: 0, top: 0, right: 1600, bottom: 900 };
    st.mon = mon;
    st.screens = vec![Rect::new(0.0, 0.0, 1600.0, 900.0)];
    (st.wall, st.blur) = load_wallpaper(&gpu, 1600, 900, true);
    let sample = [
        ("Notepad", r"C:\Windows\System32\notepad.exe"),
        ("Paint", r"C:\Windows\System32\mspaint.exe"),
        ("Task Manager", r"C:\Windows\System32\Taskmgr.exe"),
        ("Command Prompt", r"C:\Windows\System32\cmd.exe"),
        ("Registry Editor", r"C:\Windows\regedit.exe"),
        ("Control Panel", r"C:\Windows\System32\control.exe"),
        ("Magnifier", r"C:\Windows\System32\magnify.exe"),
        ("Character Map", r"C:\Windows\System32\charmap.exe"),
    ];
    st.desk = vec![DeskItem { name: "Recycle Bin".into(), path: RECYCLE_BIN.into() }];
    for (n, p) in &sample[..3] {
        st.desk.push(DeskItem { name: n.to_string(), path: p.into() });
    }
    st.desk_sel = vec![1];
    st.apps = sample.iter().cycle().take(32).map(|(n, p)| AppEntry { name: n.to_string(), target: p.to_string() }).collect();
    st.filter();
    for (i, (n, p)) in sample[..5].iter().enumerate() {
        let w = sys::Win { hwnd: i as isize + 1, title: n.to_string(), key: p.to_string() };
        let wins = if i < 3 { vec![w] } else { vec![] };
        st.tasks.push(Task { key: p.to_string(), name: n.to_string(), pinned: true, wins });
    }
    st.active = 1;
    st.user = "User".into();
    st.accent = rgba(0x5b9dff, 1.0);
    st.status = Status { volume: Some((62, false)), online: true, network: "Home network".into(), battery: None };
    st.toast_text = ("Download finished".into(), "setup.zip was saved to your Downloads folder.".into());
    for s in [&mut st.open, &mut st.panel, &mut st.toast] {
        s.snap(1.0);
    }
    let rects = layout(mon, mon, 1.0);
    for i in 0..6 {
        st.origin[i] = (rects[i].left, rects[i].top);
    }
    // First pass requests the icons, then wait for the worker.
    let mut last = None;
    for pass in 0..2 {
        let mut layers = vec![];
        for (i, r) in rects.iter().enumerate() {
            let (w, hh) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
            let (fw, fh) = (w as f32, hh as f32);
            let s = &mut st;
            layers.push(gpu.offscreen(w, hh, |c| match i {
                DESK => s.draw_desk(c, fw, fh),
                BAR => s.draw_bar(c, fw, fh),
                MENU => s.draw_menu(c, fw, fh),
                PANEL => s.draw_panel(c, fw, fh),
                OVER => s.draw_over(c, fw, fh),
                _ => s.draw_toast(c, fw, fh),
            })?);
        }
        if pass == 0 {
            let t = Instant::now();
            while t.elapsed().as_millis() < 2500 {
                st.icons.poll(&gpu);
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        last = Some(layers);
    }
    let layers = last.unwrap();
    std::fs::create_dir_all(dir).map_err(|_| Error::from(E_FAIL))?;
    for (name, show) in [("desktop", vec![0, 1]), ("launcher", vec![0, 1, 2]), ("panel", vec![0, 1, 3]), ("toast", vec![0, 1, 4])] {
        let all = gpu.offscreen(1600, 900, |c| {
            for i in &show {
                let r = rects[*i];
                let q = Rect::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
                c.image(&layers[*i], q, 1.0);
            }
        })?;
        let (w, hh, px) = gpu.read_back(&all)?;
        ui::icons::save_png(&format!("{dir}\\{name}.png"), w, hh, &px)?;
    }
    Ok(())
}

fn main() {
    ui::win::init();
    std::panic::set_hook(Box::new(|i| log(&format!("shell crashed: {i}"))));
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--render") {
        let r = render(args.get(1).map_or(".", |s| s.as_str()));
        if let Err(e) = &r {
            log(&format!("render failed: {e}"));
        }
        std::process::exit(r.is_err() as i32);
    }
    let real = args.iter().any(|a| a == "--shell");
    unsafe {
        let _one = CreateMutexW(None, true, if real { w!("Local\\FerroShell") } else { w!("Local\\FerroPreview") });
        if GetLastError() == ERROR_ALREADY_EXISTS {
            std::process::exit(0);
        }
    }
    let code = match Shell::new(real) {
        Ok(s) => ui::win::run(Box::new(s)),
        Err(e) => {
            log(&format!("could not start: {e}"));
            2
        }
    };
    std::process::exit(code);
}
