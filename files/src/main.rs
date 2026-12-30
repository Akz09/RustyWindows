//! Ferro Files: a GPU-drawn file manager.
//!
//!   ferro-files [folder]            open a folder (Home without one)
//!   ferro-files --rename <path>     open the parent folder with that item ready to rename
#![windows_subsystem = "windows"]
mod model;

use model::*;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Instant;
use ui::gfx::*;
use ui::icons::Icons;
use ui::os::{self, FileOp, MenuResult};
use ui::win::{Event, WindowSpec, WM_WAKE};
use ui::windows::core::*;
use ui::windows::Win32::Foundation::*;
use ui::windows::Win32::Graphics::Gdi::ClientToScreen;
use ui::windows::Win32::UI::Input::KeyboardAndMouse::*;
use ui::windows::Win32::UI::WindowsAndMessaging::*;

const TOP: f32 = 54.0;
const SIDE: f32 = 204.0;
const FOOT: f32 = 28.0;
const HEAD: f32 = 30.0;
const ROW: f32 = 34.0;
const TILE: (f32, f32) = (124.0, 134.0);
const TEXT: Color = rgba(0xffffff, 0.94);
const DIM: Color = rgba(0xffffff, 0.60);

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Hit {
    Back,
    Forward,
    Up,
    Crumb(usize),
    PathBar,
    Filter,
    View,
    Place(usize),
    Sort(SortBy),
    Item(usize),
}

#[derive(PartialEq, Clone, Copy, Debug)]
enum Focus {
    List,
    Path,
    Filter,
    Rename(usize),
}

struct Files {
    gpu: Gpu,
    surf: Surface,
    hwnd: HWND,
    icons: Icons,
    /// None is Home, the list of drives.
    cur: Option<PathBuf>,
    back: Vec<Option<PathBuf>>,
    forward: Vec<Option<PathBuf>>,
    all: Vec<Entry>,
    /// Indices into `all`, filtered and sorted.
    view: Vec<usize>,
    sel: BTreeSet<usize>,
    cursor: usize,
    anchor: usize,
    sort: SortBy,
    desc: bool,
    grid: bool,
    focus: Focus,
    edit: Edit,
    filter: String,
    places: Vec<Place>,
    scroll: Spring,
    hits: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    glow: HashMap<Hit, Spring>,
    dirty: bool,
    last: Instant,
    tx: Sender<(u64, std::result::Result<Vec<Entry>, String>)>,
    rx: Receiver<(u64, std::result::Result<Vec<Entry>, String>)>,
    /// Bumped per listing, so results of a folder already left are ignored.
    job: u64,
    loading: bool,
    error: String,
    /// Names to select once the listing arrives, and whether to start renaming.
    want: Vec<String>,
    want_rename: bool,
    watch: Option<os::Watch>,
    accent: Color,
    typed: (String, Instant),
}

impl Files {
    fn new(start: Option<PathBuf>, want: Vec<String>, want_rename: bool) -> Result<Self> {
        let k = unsafe { ui::windows::Win32::UI::HiDpi::GetDpiForSystem() } as f32 / 96.0;
        let hwnd = ui::win::create(&WindowSpec {
            class: "FerroFiles",
            title: "Files",
            ex: WS_EX_NOREDIRECTIONBITMAP,
            style: WS_OVERLAPPEDWINDOW,
            flags: 0,
            rect: RECT {
                left: CW_USEDEFAULT,
                top: CW_USEDEFAULT,
                right: CW_USEDEFAULT + (1040.0 * k) as i32,
                bottom: CW_USEDEFAULT + (680.0 * k) as i32,
            },
            owner: None,
        })?;
        ui::win::backdrop(hwnd, 2, true);
        let gpu = Gpu::new()?;
        let (w, h) = ui::win::client(hwnd);
        let surf = Surface::new(&gpu, hwnd, w, h, ui::win::dpi(hwnd))?;
        let mut s = Self::with(gpu, surf, hwnd);
        s.want_rename = want_rename;
        s.want = want;
        s.go(start, false);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(s)
    }

    fn with(gpu: Gpu, surf: Surface, hwnd: HWND) -> Self {
        let (tx, rx) = channel();
        Self {
            gpu,
            surf,
            hwnd,
            icons: Icons::new(hwnd),
            cur: None,
            back: vec![],
            forward: vec![],
            all: vec![],
            view: vec![],
            sel: BTreeSet::new(),
            cursor: 0,
            anchor: 0,
            sort: SortBy::Name,
            desc: false,
            grid: false,
            focus: Focus::List,
            edit: Edit::default(),
            filter: String::new(),
            places: places(),
            scroll: Spring::new(0.0),
            hits: vec![],
            hover: None,
            glow: HashMap::new(),
            dirty: true,
            last: Instant::now(),
            tx,
            rx,
            job: 0,
            loading: false,
            error: String::new(),
            want: vec![],
            want_rename: false,
            watch: None,
            accent: rgba(os::accent(), 1.0),
            typed: (String::new(), Instant::now()),
        }
    }

    // ------------------------------------------------------------ navigation

    fn go(&mut self, to: Option<PathBuf>, remember: bool) {
        if remember && to != self.cur {
            self.back.push(self.cur.clone());
            self.forward.clear();
        }
        self.cur = to;
        self.filter.clear();
        self.focus = Focus::List;
        self.scroll.snap(0.0);
        self.all.clear();
        self.view.clear();
        self.sel.clear();
        (self.cursor, self.anchor) = (0, 0);
        self.icons.drop_thumbs();
        self.watch = self.cur.as_ref().map(|p| os::watch(p, self.hwnd));
        self.places = places();
        let title = match &self.cur {
            Some(p) => p.file_name().map_or(p.display().to_string(), |n| n.to_string_lossy().to_string()),
            None => "Files".into(),
        };
        unsafe {
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
        }
        self.load();
    }

    fn load(&mut self) {
        self.job += 1;
        self.loading = true;
        self.dirty = true;
        let (id, tx, dir, hwnd) = (self.job, self.tx.clone(), self.cur.clone(), self.hwnd.0 as isize);
        std::thread::spawn(move || {
            let r = match dir {
                Some(d) => list(&d).map_err(|e| e.to_string()),
                None => Ok(drives()),
            };
            let _ = tx.send((id, r));
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn reload(&mut self) {
        if self.want.is_empty() {
            self.want = self.selected().iter().map(|p| name_of(p)).collect();
        }
        self.load();
    }

    fn loaded(&mut self, r: std::result::Result<Vec<Entry>, String>) {
        self.loading = false;
        self.dirty = true;
        match r {
            Ok(v) => (self.all, self.error) = (v, String::new()),
            Err(e) => (self.all, self.error) = (vec![], e),
        }
        self.arrange();
        let want = std::mem::take(&mut self.want);
        if !want.is_empty() {
            self.sel = (0..self.view.len()).filter(|i| want.contains(&self.item(*i).name)).collect();
            if let Some(i) = self.sel.first().copied() {
                (self.cursor, self.anchor) = (i, i);
                if std::mem::take(&mut self.want_rename) {
                    self.reveal();
                    self.start_rename();
                }
            }
        }
    }

    fn arrange(&mut self) {
        self.view = arrange(&self.all, &self.filter, self.sort, self.desc);
        self.sel.clear();
        self.cursor = self.cursor.min(self.view.len().saturating_sub(1));
        self.scroll.to(self.scroll.target.clamp(0.0, self.max_scroll()));
        self.dirty = true;
    }

    fn item(&self, i: usize) -> &Entry {
        &self.all[self.view[i]]
    }

    fn selected(&self) -> Vec<PathBuf> {
        self.sel.iter().filter(|i| **i < self.view.len()).map(|i| self.item(*i).path.clone()).collect()
    }

    fn step_back(&mut self, fwd: bool) {
        let (from, to) = if fwd { (&mut self.forward, &mut self.back) } else { (&mut self.back, &mut self.forward) };
        if let Some(p) = from.pop() {
            to.push(self.cur.clone());
            self.go(p, false);
        }
    }

    fn up(&mut self) {
        if let Some(p) = self.cur.clone() {
            self.want = vec![name_of(&p)];
            self.go(p.parent().map(Path::to_path_buf), true);
        }
    }

    fn open(&mut self) {
        let v = self.selected();
        if v.len() == 1 && self.item(*self.sel.first().unwrap()).is_dir {
            return self.go(Some(v[0].clone()), true);
        }
        for p in v {
            if p.is_dir() {
                os::launch(&os::sibling("ferro-files.exe").to_string_lossy(), &format!("\"{}\"", p.display()));
            } else {
                os::launch(&p.to_string_lossy(), "");
            }
        }
    }

    // ------------------------------------------------------------ geometry

    fn list_area(&self) -> Rect {
        let (w, h) = self.surf.size();
        let head = if self.grid || self.cur.is_none() { 6.0 } else { HEAD };
        Rect::new(SIDE, TOP + head, (w - SIDE - 10.0).max(50.0), (h - TOP - head - FOOT).max(20.0))
    }

    fn tiles(&self) -> bool {
        self.grid || self.cur.is_none()
    }

    fn cell(&self) -> (f32, f32) {
        if self.cur.is_none() {
            (252.0, 92.0)
        } else {
            TILE
        }
    }

    fn cols(&self) -> usize {
        if self.tiles() {
            ((self.list_area().w / self.cell().0) as usize).max(1)
        } else {
            1
        }
    }

    fn row_h(&self) -> f32 {
        if self.tiles() {
            self.cell().1
        } else {
            ROW
        }
    }

    fn max_scroll(&self) -> f32 {
        let rows = self.view.len().div_ceil(self.cols()) as f32;
        (rows * self.row_h() + 8.0 - self.list_area().h).max(0.0)
    }

    fn cell_rect(&self, i: usize) -> Rect {
        let a = self.list_area();
        let y = a.y + (i / self.cols()) as f32 * self.row_h() - self.scroll.v;
        if self.tiles() {
            let (cw, ch) = self.cell();
            Rect::new(a.x + (i % self.cols()) as f32 * cw, y, cw, ch).inset(4.0)
        } else {
            Rect::new(a.x, y, a.w, ROW - 2.0)
        }
    }

    fn reveal(&mut self) {
        let top = (self.cursor / self.cols()) as f32 * self.row_h();
        let t = self.scroll.target.min(top).max(top + self.row_h() - self.list_area().h);
        self.scroll.to(t.clamp(0.0, self.max_scroll()));
        self.dirty = true;
    }

    // ------------------------------------------------------------ actions

    fn move_cursor(&mut self, d: i32, shift: bool) {
        if self.view.is_empty() {
            return;
        }
        let n = if self.sel.is_empty() { 0 } else { self.cursor as i32 + d };
        self.cursor = n.clamp(0, self.view.len() as i32 - 1) as usize;
        self.pick(shift, false);
        self.reveal();
    }

    fn pick(&mut self, shift: bool, ctrl: bool) {
        let c = self.cursor;
        if shift {
            self.sel = (self.anchor.min(c)..=self.anchor.max(c)).collect();
        } else if ctrl {
            if !self.sel.remove(&c) {
                self.sel.insert(c);
            }
            self.anchor = c;
        } else {
            self.sel = [c].into();
            self.anchor = c;
        }
        self.dirty = true;
    }

    fn start_rename(&mut self) {
        if self.cur.is_none() || self.sel.is_empty() {
            return;
        }
        self.cursor = *self.sel.first().unwrap();
        let e = self.item(self.cursor).clone();
        self.edit = Edit::new(&e.name);
        if !e.is_dir {
            // Leave the extension out of the selection, so typing replaces only the name.
            if let Some(p) = e.name.rfind('.').filter(|p| *p > 0) {
                self.edit.select(0, e.name[..p].chars().count());
            }
        }
        self.focus = Focus::Rename(self.cursor);
        self.dirty = true;
    }

    fn commit(&mut self) {
        let text = self.edit.text();
        match std::mem::replace(&mut self.focus, Focus::List) {
            Focus::Path => {
                let p = PathBuf::from(text.trim().trim_matches('"'));
                if p.as_os_str().is_empty() {
                    self.go(None, true);
                } else if p.is_dir() {
                    self.go(Some(p), true);
                } else {
                    os::launch(&p.to_string_lossy(), "");
                }
            }
            Focus::Rename(i) if i < self.view.len() => {
                let from = self.item(i).path.clone();
                match rename(&from, &text) {
                    Ok(()) => {
                        self.want = vec![text.trim().to_string()];
                        self.load();
                    }
                    Err(e) => self.warn(&e),
                }
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn warn(&self, text: &str) {
        unsafe {
            MessageBoxW(Some(self.hwnd), &HSTRING::from(text), w!("Files"), MB_OK | MB_ICONWARNING);
        }
    }

    fn new_folder(&mut self) {
        let Some(d) = &self.cur else { return };
        let name = (1..)
            .map(|n| if n == 1 { "New folder".to_string() } else { format!("New folder ({n})") })
            .find(|n| !d.join(n).exists())
            .unwrap();
        match std::fs::create_dir(d.join(&name)) {
            Ok(()) => {
                self.want = vec![name];
                self.want_rename = true;
                self.load();
            }
            Err(e) => self.warn(&format!("The folder could not be created: {e}")),
        }
    }

    fn copy(&mut self, cut: bool) {
        let v = self.selected();
        if !v.is_empty() && self.cur.is_some() {
            os::clip_set(self.hwnd, &v, cut);
        }
    }

    fn paste(&mut self) {
        let (v, cut) = os::clip_get(self.hwnd);
        if let Some(d) = self.cur.clone() {
            os::file_op(if cut { FileOp::Move(d) } else { FileOp::Copy(d) }, v);
        }
    }

    fn set_view(&mut self, grid: bool) {
        self.grid = grid;
        self.scroll.snap(0.0);
        self.reveal();
    }

    fn menu(&mut self, hit: Option<Hit>, at: POINT) {
        if let Some(Hit::Item(i)) = hit {
            if !self.sel.contains(&i) {
                self.cursor = i;
                self.pick(false, false);
            }
            use ui::win::App;
            let _ = self.frame();
            match os::file_menu(self.hwnd, at.x, at.y, &self.selected()) {
                MenuResult::Rename => self.start_rename(),
                MenuResult::Ran => self.reload(),
                MenuResult::Nothing => {}
            }
            return;
        }
        if self.cur.is_none() {
            return;
        }
        let view = if self.grid { "Show as list" } else { "Show as grid" };
        match os::popup(self.hwnd, at.x, at.y, &["New folder", "Paste", "", view, "Refresh", "", "Open in Terminal"]) {
            Some(0) => self.new_folder(),
            Some(1) => self.paste(),
            Some(3) => self.set_view(!self.grid),
            Some(4) => self.reload(),
            Some(6) => {
                if let Some(d) = &self.cur {
                    let d = d.display().to_string();
                    // A trailing backslash would escape the closing quote.
                    let d = if d.ends_with('\\') { format!("{d}.") } else { d };
                    os::launch("wt.exe", &format!("-d \"{d}\""));
                }
            }
            _ => {}
        }
    }

    fn click(&mut self, hit: Option<Hit>, x: f32, shift: bool, ctrl: bool) {
        let editing = self.focus;
        match &hit {
            Some(Hit::Filter) if editing == Focus::Filter => return self.edit_click(x),
            Some(Hit::PathBar) if editing == Focus::Path => return self.edit_click(x),
            Some(Hit::Item(i)) if editing == Focus::Rename(*i) => return self.edit_click(x),
            _ => {}
        }
        if matches!(editing, Focus::Rename(_)) {
            self.commit();
        }
        self.focus = Focus::List;
        self.dirty = true;
        match hit {
            Some(Hit::Back) => self.step_back(false),
            Some(Hit::Forward) => self.step_back(true),
            Some(Hit::Up) => self.up(),
            Some(Hit::Crumb(0)) => self.go(None, true),
            Some(Hit::Crumb(n)) => {
                if let Some(p) = &self.cur {
                    let parts = p.ancestors().count();
                    let to = p.ancestors().nth(parts - n).map(Path::to_path_buf);
                    self.go(to, true);
                }
            }
            Some(Hit::PathBar) => self.edit_path(),
            Some(Hit::Filter) => {
                self.edit = Edit::new(&self.filter);
                self.focus = Focus::Filter;
            }
            Some(Hit::View) => self.set_view(!self.grid),
            Some(Hit::Place(i)) => self.go(self.places[i].path.clone(), true),
            Some(Hit::Sort(s)) => {
                self.desc = self.sort == s && !self.desc;
                self.sort = s;
                self.arrange();
            }
            Some(Hit::Item(i)) => {
                self.cursor = i;
                self.pick(shift, ctrl);
            }
            None if !ctrl && !shift => self.sel.clear(),
            None => {}
        }
    }

    fn edit_click(&mut self, x: f32) {
        // Put the caret at the character nearest to the click.
        let f = Font::new(13.0);
        let start = self.edit.x;
        let n = self.edit.len();
        let best = (0..=n)
            .min_by_key(|i| ((start + self.gpu.measure(&self.edit.slice(0, *i), f) - x).abs() * 10.0) as i32)
            .unwrap_or(n);
        self.edit.select(best, best);
        self.dirty = true;
    }

    fn edit_path(&mut self) {
        self.edit = Edit::new(&self.cur.as_ref().map(|p| p.display().to_string()).unwrap_or_default());
        self.focus = Focus::Path;
        self.dirty = true;
    }

    fn key(&mut self, vk: u16) {
        let down = |v: VIRTUAL_KEY| unsafe { GetKeyState(v.0 as i32) } < 0;
        let (ctrl, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
        let k = VIRTUAL_KEY(vk);
        self.dirty = true;
        if self.focus != Focus::List {
            match k {
                VK_ESCAPE => {
                    if self.focus == Focus::Filter {
                        self.filter.clear();
                        self.arrange();
                    }
                    self.focus = Focus::List;
                }
                VK_RETURN if self.focus == Focus::Filter => {
                    self.focus = Focus::List;
                    self.move_cursor(0, false);
                }
                VK_RETURN => self.commit(),
                VK_LEFT => self.edit.arrow(-1, shift),
                VK_RIGHT => self.edit.arrow(1, shift),
                VK_HOME => self.edit.arrow(i32::MIN, shift),
                VK_END => self.edit.arrow(i32::MAX, shift),
                VK_DELETE => self.edit.delete(),
                VK_A if ctrl => self.edit.select(0, self.edit.len()),
                VK_V if ctrl => {
                    let t = clip_text(self.hwnd);
                    self.edit.insert(&t);
                }
                _ => return,
            }
            return self.edited();
        }
        let cols = self.cols() as i32;
        let page = ((self.list_area().h / self.row_h()) as i32 * cols).max(1);
        match k {
            VK_LEFT if alt => self.step_back(false),
            VK_RIGHT if alt => self.step_back(true),
            VK_UP if alt => self.up(),
            VK_D if alt => self.edit_path(),
            VK_LEFT if self.tiles() => self.move_cursor(-1, shift),
            VK_RIGHT if self.tiles() => self.move_cursor(1, shift),
            VK_UP => self.move_cursor(-cols, shift),
            VK_DOWN => self.move_cursor(cols, shift),
            VK_PRIOR => self.move_cursor(-page, shift),
            VK_NEXT => self.move_cursor(page, shift),
            VK_HOME => self.move_cursor(-1_000_000, shift),
            VK_END => self.move_cursor(1_000_000, shift),
            VK_RETURN if !self.sel.is_empty() => self.open(),
            VK_BACK => self.up(),
            VK_ESCAPE => self.sel.clear(),
            VK_F2 => self.start_rename(),
            VK_F5 => self.reload(),
            VK_DELETE if self.cur.is_some() => os::file_op(FileOp::Recycle, self.selected()),
            VK_A if ctrl => self.sel = (0..self.view.len()).collect(),
            VK_C if ctrl => self.copy(false),
            VK_X if ctrl => self.copy(true),
            VK_V if ctrl => self.paste(),
            VK_L if ctrl => self.edit_path(),
            VK_F if ctrl => {
                self.edit = Edit::new(&self.filter);
                self.focus = Focus::Filter;
            }
            VK_N if ctrl && shift => self.new_folder(),
            VK_N if ctrl => {
                let a = self.cur.as_ref().map(|p| format!("\"{}\"", p.display())).unwrap_or_default();
                os::launch(&os::sibling("ferro-files.exe").to_string_lossy(), &a);
            }
            VK_W if ctrl => unsafe { PostQuitMessage(0) },
            _ => {}
        }
    }

    fn edited(&mut self) {
        if self.focus == Focus::Filter && self.edit.text() != self.filter {
            self.filter = self.edit.text();
            self.arrange();
        }
    }

    fn typed(&mut self, c: char) {
        if self.focus != Focus::List {
            match c {
                '\u{8}' => self.edit.backspace(),
                c if !c.is_control() => self.edit.insert(&c.to_string()),
                _ => return,
            }
            self.dirty = true;
            return self.edited();
        }
        if c.is_control() || c == ' ' && self.typed.0.is_empty() {
            return;
        }
        // Typing in the list jumps to the first match.
        if self.typed.1.elapsed().as_millis() > 900 {
            self.typed.0.clear();
        }
        self.typed.0.extend(c.to_lowercase());
        self.typed.1 = Instant::now();
        let q = self.typed.0.clone();
        if let Some(i) = (0..self.view.len()).find(|i| self.item(*i).name.to_lowercase().starts_with(&q)) {
            self.cursor = i;
            self.pick(false, false);
            self.reveal();
        }
    }
}

// ---------------------------------------------------------------- drawing

fn glow(map: &mut HashMap<Hit, Spring>, hover: &Option<Hit>, h: &Hit) -> f32 {
    let on = hover.as_ref() == Some(h);
    if !on && !map.contains_key(h) {
        return 0.0;
    }
    let g = map.entry(h.clone()).or_insert_with(|| Spring::new(0.0));
    g.to(if on { 1.0 } else { 0.0 });
    g.v.clamp(0.0, 1.0)
}

impl Files {
    fn paint(&mut self, c: &Canvas) {
        let (w, h) = self.surf.size();
        self.hits.clear();
        c.fill(Rect::new(0.0, 0.0, w, h), 0.0, rgba(0x14161c, 0.55));
        self.paint_top(c, w);
        self.paint_side(c, h);
        self.paint_list(c, w, h);
    }

    fn button(&mut self, c: &Canvas, r: Rect, glyph: u32, hit: Hit, on: bool) {
        let g = if on { glow(&mut self.glow, &self.hover, &hit) } else { 0.0 };
        c.fill(r, 8.0, rgba(0xffffff, 0.10 * g));
        c.glyph(glyph, r, 14.0, if on { TEXT } else { rgba(0xffffff, 0.28) });
        self.hits.push((r, hit));
    }

    fn field(&mut self, c: &Canvas, r: Rect) {
        let f = Font::new(13.0);
        c.fill(r, 7.0, rgba(0x000000, 0.45));
        c.stroke(r, 7.0, 1.0, self.accent);
        let area = Rect::new(r.x + 9.0, r.y, r.w - 18.0, r.h);
        let (a, b) = self.edit.range();
        let at = |i: usize| self.gpu.measure(&self.edit.slice(0, i), f);
        // Keep the caret in view when the text is longer than the box.
        let x = area.x - (at(self.edit.caret) - area.w + 4.0).max(0.0);
        let (sx, sw, cx) = (x + at(a), at(b) - at(a), x + at(self.edit.caret));
        let text = self.edit.text();
        self.edit.x = x;
        c.clip(area, || {
            c.fill(Rect::new(sx, r.y + 5.0, sw, r.h - 10.0), 3.0, alpha(self.accent, 0.5));
            c.text(&text, Rect::new(x, r.y, 20000.0, r.h), f, TEXT);
            c.fill(Rect::new(cx, r.y + 6.0, 1.3, r.h - 12.0), 0.0, TEXT);
        });
    }

    fn paint_top(&mut self, c: &Canvas, w: f32) {
        let b = |i: f32| Rect::new(12.0 + i * 38.0, 11.0, 34.0, 32.0);
        self.button(c, b(0.0), 0xE72B, Hit::Back, !self.back.is_empty());
        self.button(c, b(1.0), 0xE72A, Hit::Forward, !self.forward.is_empty());
        self.button(c, b(2.0), 0xE74A, Hit::Up, self.cur.is_some());
        let fw = 190.0;
        let bar = Rect::new(136.0, 11.0, (w - 136.0 - fw - 64.0).max(80.0), 32.0);
        self.hits.push((bar, Hit::PathBar));
        if self.focus == Focus::Path {
            self.field(c, bar);
        } else {
            c.fill(bar, 8.0, rgba(0xffffff, 0.06));
            let mut parts = vec!["Home".to_string()];
            if let Some(p) = &self.cur {
                let mut a: Vec<_> = p.ancestors().collect();
                a.reverse();
                parts.extend(a.iter().map(|p| crumb(p)));
            }
            let f = Font::new(13.0);
            let widths: Vec<f32> = parts.iter().map(|p| self.gpu.measure(p, f) + 16.0).collect();
            // Drop leading parts until the rest fits.
            let mut from = 0;
            while from + 1 < parts.len() && widths[from..].iter().map(|x| x + 14.0).sum::<f32>() > bar.w - 12.0 {
                from += 1;
            }
            let mut x = bar.x + 6.0;
            for i in from..parts.len() {
                let r = Rect::new(x, bar.y + 3.0, widths[i].min(bar.x + bar.w - x - 4.0), 26.0);
                let hit = Hit::Crumb(i);
                let g = glow(&mut self.glow, &self.hover, &hit);
                c.fill(r, 6.0, rgba(0xffffff, 0.12 * g));
                c.text(&parts[i], r, f.center(), if i + 1 == parts.len() { TEXT } else { DIM });
                self.hits.push((r, hit));
                x += widths[i];
                if i + 1 < parts.len() {
                    c.glyph(0xE76C, Rect::new(x, bar.y, 14.0, 32.0), 8.0, DIM);
                    x += 14.0;
                }
            }
        }
        let fr = Rect::new(w - fw - 54.0, 11.0, fw, 32.0);
        self.hits.push((fr, Hit::Filter));
        if self.focus == Focus::Filter {
            self.field(c, fr);
        } else {
            c.fill(fr, 8.0, rgba(0xffffff, 0.06));
            c.glyph(0xE721, Rect::new(fr.x + 4.0, fr.y, 26.0, 32.0), 12.0, DIM);
            let t = if self.filter.is_empty() { "Filter this folder" } else { &self.filter };
            c.text(t, Rect::new(fr.x + 32.0, fr.y, fr.w - 38.0, 32.0), Font::new(13.0), DIM);
        }
        let icon = if self.grid { 0xE8FD } else { 0xF0E2 };
        self.button(c, Rect::new(w - 46.0, 11.0, 34.0, 32.0), icon, Hit::View, self.cur.is_some());
    }

    fn paint_side(&mut self, c: &Canvas, h: f32) {
        let mut y = TOP + 6.0;
        for i in 0..self.places.len() {
            let p = self.places[i].clone();
            if p.gap {
                y += 12.0;
            }
            if y + 34.0 > h {
                break;
            }
            let r = Rect::new(10.0, y, SIDE - 22.0, 32.0);
            let hit = Hit::Place(i);
            let g = glow(&mut self.glow, &self.hover, &hit);
            let on = p.path == self.cur;
            c.fill(r, 8.0, rgba(0xffffff, 0.08 * g + if on { 0.09 } else { 0.0 }));
            if on {
                c.fill(Rect::new(r.x, r.y + 9.0, 3.0, 14.0), 1.5, self.accent);
            }
            let ir = Rect::new(r.x + 11.0, r.y + 7.0, 18.0, 18.0);
            match p.path.as_ref().and_then(|q| self.icons.get(&q.to_string_lossy())) {
                Some(b) => c.image_fit(&b, ir, 1.0),
                None => c.glyph(p.glyph, ir, 15.0, TEXT),
            }
            c.text(&p.name, Rect::new(r.x + 38.0, r.y, r.w - 44.0, r.h), Font::new(13.0), TEXT);
            self.hits.push((r, hit));
            y += 34.0;
        }
    }

    fn columns(w: f32) -> [(f32, f32); 4] {
        let (d, k, s) = (150.0, if w > 560.0 { 130.0 } else { 0.0 }, 90.0);
        let n = w - d - k - s - 14.0;
        [(0.0, n), (n, d), (n + d, k), (n + d + k, s)]
    }

    fn paint_list(&mut self, c: &Canvas, w: f32, h: f32) {
        let a = self.list_area();
        let f = Font::new(13.0);
        let cols = Self::columns(a.w);
        if !self.tiles() {
            let names = [("Name", SortBy::Name), ("Modified", SortBy::Date), ("Type", SortBy::Kind), ("Size", SortBy::Size)];
            for (i, (n, s)) in names.into_iter().enumerate() {
                let r = Rect::new(a.x + cols[i].0, TOP, cols[i].1, HEAD - 4.0);
                if r.w < 1.0 {
                    continue;
                }
                let g = glow(&mut self.glow, &self.hover, &Hit::Sort(s));
                let col = alpha(TEXT, 0.62 + 0.38 * g);
                let t = Rect::new(r.x + 10.0, r.y, r.w - 20.0, r.h);
                let ff = if i == 3 { Font::new(12.0).right() } else { Font::new(12.0) };
                c.text(n, t, ff, col);
                if self.sort == s {
                    let nx = if i == 3 { r.x + 4.0 } else { t.x + self.gpu.measure(n, ff) + 4.0 };
                    let arrow = if self.desc { 0xE70D } else { 0xE70E };
                    c.glyph(arrow, Rect::new(nx, r.y, 14.0, r.h), 8.0, col);
                }
                self.hits.push((r, Hit::Sort(s)));
            }
        }
        let msg = if !self.error.is_empty() {
            Some(format!("This folder could not be opened. {}", self.error))
        } else if self.view.is_empty() && !self.loading {
            Some(if self.filter.is_empty() { "This folder is empty".into() } else { "Nothing matches the filter".into() })
        } else {
            None
        };
        if let Some(m) = msg {
            c.text(&m, Rect::new(a.x + 20.0, a.y, a.w - 40.0, a.h.min(220.0)), Font::new(14.0).center(), DIM);
        }

        // Only rows on screen are laid out, so folders with 100,000 files scroll like small ones.
        let n = self.cols();
        let first = ((self.scroll.v / self.row_h()).floor().max(0.0) as usize) * n;
        let count = ((a.h / self.row_h()).ceil() as usize + 1) * n;
        c.clip(a, || {
            for i in first..(first + count).min(self.view.len()) {
                let r = self.cell_rect(i);
                let e = self.item(i).clone();
                let hit = Hit::Item(i);
                let g = glow(&mut self.glow, &self.hover, &hit);
                let on = self.sel.contains(&i);
                let round = if self.tiles() { 11.0 } else { 7.0 };
                if on {
                    c.fill(r, round, alpha(self.accent, 0.30));
                    c.stroke(r, round, 1.0, alpha(self.accent, 0.55));
                }
                c.fill(r, round, rgba(0xffffff, 0.07 * g));
                let fade = if e.hidden { 0.5 } else { 1.0 };
                let renaming = self.focus == Focus::Rename(i);
                if self.cur.is_none() {
                    self.paint_drive(c, r, &e);
                } else if self.grid {
                    let ir = Rect::new(r.x + (r.w - 76.0) / 2.0, r.y + 8.0, 76.0, 76.0).scaled(1.0 + 0.04 * g);
                    if let Some(b) = self.icons.get(&e.icon_key(true)) {
                        c.image_fit(&b, ir, fade);
                    }
                    if renaming {
                        self.field(c, Rect::new(r.x + 2.0, r.y + 90.0, r.w - 4.0, 28.0));
                    } else {
                        let tr = Rect::new(r.x + 5.0, r.y + 88.0, r.w - 10.0, 34.0);
                        c.text(&e.name, tr, Font::new(12.0).center().wrap(), alpha(TEXT, fade));
                    }
                } else {
                    let ir = Rect::new(r.x + 10.0, r.y + 6.0, 20.0, 20.0);
                    if let Some(b) = self.icons.get(&e.icon_key(false)) {
                        c.image_fit(&b, ir, fade);
                    }
                    let nr = Rect::new(r.x + 40.0, r.y, cols[0].1 - 46.0, r.h);
                    if renaming {
                        self.field(c, Rect::new(nr.x - 9.0, r.y + 2.0, nr.w.min(420.0), r.h - 4.0));
                    } else {
                        c.text(&e.name, nr, f, alpha(TEXT, fade));
                    }
                    let col = |k: usize| Rect::new(r.x + cols[k].0 + 10.0, r.y, cols[k].1 - 20.0, r.h);
                    c.text(&date_text(e.time), col(1), Font::new(12.0), DIM);
                    c.text(&e.kind(), col(2), Font::new(12.0), DIM);
                    if !e.is_dir {
                        c.text(&size_text(e.size), col(3), Font::new(12.0).right(), DIM);
                    }
                }
                let top = r.y.max(a.y);
                self.hits.push((Rect::new(r.x, top, r.w, (r.y + r.h).min(a.y + a.h) - top), hit));
            }
        });

        let max = self.max_scroll();
        if max > 0.0 {
            let th = (a.h * a.h / (a.h + max)).max(30.0);
            let y = a.y + (a.h - th) * (self.scroll.v / max).clamp(0.0, 1.0);
            c.fill(Rect::new(w - 7.0, y, 4.0, th), 2.0, rgba(0xffffff, 0.25));
        }
        let files = self.sel.iter().filter(|i| **i < self.view.len()).map(|i| self.item(*i));
        let bytes: u64 = files.map(|e| if e.is_dir { 0 } else { e.size }).sum();
        let plural = |n: usize| if n == 1 { "1 item".to_string() } else { format!("{n} items") };
        let mut t = if self.loading { "Loading…".into() } else { plural(self.view.len()) };
        if !self.sel.is_empty() {
            t += &format!("    {} selected", self.sel.len());
            if bytes > 0 && self.cur.is_some() {
                t += &format!(", {}", size_text(bytes));
            }
        }
        c.text(&t, Rect::new(SIDE + 10.0, h - FOOT, w - SIDE - 20.0, FOOT), Font::new(12.0), DIM);
    }

    fn paint_drive(&mut self, c: &Canvas, r: Rect, e: &Entry) {
        c.fill(r, 11.0, rgba(0xffffff, 0.05));
        if let Some(b) = self.icons.get(&e.path.to_string_lossy()) {
            c.image_fit(&b, Rect::new(r.x + 12.0, r.y + 18.0, 44.0, 44.0), 1.0);
        }
        let x = r.x + 68.0;
        let bw = r.w - 82.0;
        c.text(&e.name, Rect::new(x, r.y + 13.0, bw, 18.0), Font::new(13.0).bold(), TEXT);
        if e.size > 0 {
            let used = 1.0 - e.free as f32 / e.size as f32;
            let bar = Rect::new(x, r.y + 38.0, bw, 6.0);
            c.fill(bar, 3.0, rgba(0xffffff, 0.14));
            let col = if used > 0.92 { rgba(0xff5b5b, 1.0) } else { self.accent };
            c.fill(Rect::new(bar.x, bar.y, (bw * used).max(4.0), 6.0), 3.0, col);
            let t = format!("{} free of {}", size_text(e.free), size_text(e.size));
            c.text(&t, Rect::new(x, r.y + 50.0, bw, 18.0), Font::new(11.0), DIM);
        }
    }

    fn rebuild(&mut self) {
        os::log("files: graphics device lost, rebuilding");
        for _ in 0..40 {
            if let Ok(g) = Gpu::new() {
                let (w, h) = ui::win::client(self.hwnd);
                // A window can hold only one composition target; release the old one by replacing it late.
                match Surface::new(&g, self.hwnd, w, h, ui::win::dpi(self.hwnd)) {
                    Ok(s) => {
                        self.surf = s;
                        self.gpu = g;
                        self.icons.reset();
                        self.dirty = true;
                        return;
                    }
                    Err(e) => os::log(&format!("files: {e}")),
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        std::process::exit(3);
    }
}

impl ui::win::App for Files {
    fn event(&mut self, e: Event) {
        let k = 96.0 / self.surf.dpi;
        let (x, y) = (e.xy().0 as f32 * k, e.xy().1 as f32 * k);
        let hit = || self.hits.iter().rev().find(|h| h.0.has(x, y)).map(|h| h.1.clone());
        match e.msg {
            WM_MOUSEMOVE => {
                let h = hit();
                if h != self.hover {
                    (self.hover, self.dirty) = (h, true);
                }
            }
            ui::windows::Win32::UI::Controls::WM_MOUSELEAVE => (self.hover, self.dirty) = (None, true),
            WM_LBUTTONDOWN => {
                let h = hit();
                self.click(h, x, e.w & 4 != 0, e.w & 8 != 0);
            }
            WM_LBUTTONDBLCLK => match hit() {
                Some(Hit::Item(i)) if self.focus != Focus::Rename(i) => self.open(),
                h => self.click(h, x, false, false),
            },
            WM_RBUTTONUP => {
                let h = hit();
                let mut p = POINT { x: e.xy().0, y: e.xy().1 };
                unsafe {
                    let _ = ClientToScreen(self.hwnd, &mut p);
                }
                if matches!(h, None | Some(Hit::Item(_))) && x > SIDE && y > TOP {
                    self.menu(h, p);
                }
            }
            WM_XBUTTONUP => self.step_back((e.w >> 16) & 0xffff == 2),
            WM_MOUSEWHEEL => {
                let t = self.scroll.target - e.wheel() * self.row_h() * if self.tiles() { 1.0 } else { 3.0 };
                self.scroll.to(t.clamp(0.0, self.max_scroll()));
                self.dirty = true;
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => self.key(e.w as u16),
            WM_CHAR => {
                if let Some(c) = char::from_u32(e.w as u32) {
                    self.typed(c);
                }
            }
            WM_WAKE => {
                self.dirty |= self.icons.poll(&self.gpu);
                while let Ok((id, r)) = self.rx.try_recv() {
                    if id == self.job {
                        self.loaded(r);
                    }
                }
            }
            // A refresh would throw away what is being typed.
            os::WM_FOLDER if !matches!(self.focus, Focus::Rename(_)) => self.reload(),
            WM_SIZE => {
                let (w, h) = ui::win::client(self.hwnd);
                if self.surf.resize(w, h, ui::win::dpi(self.hwnd)).is_err() {
                    self.rebuild();
                }
                self.scroll.to(self.scroll.target.clamp(0.0, self.max_scroll()));
                self.dirty = true;
            }
            WM_PAINT => self.dirty = true,
            WM_CLOSE => unsafe { PostQuitMessage(0) },
            _ => {}
        }
    }

    fn frame(&mut self) -> bool {
        let dt = self.last.elapsed().as_secs_f32().min(0.034);
        self.last = Instant::now();
        let mut moving = self.scroll.step(dt);
        for g in self.glow.values_mut() {
            moving |= g.step(dt);
        }
        self.glow.retain(|_, g| g.v != 0.0 || g.target != 0.0);
        if !(std::mem::take(&mut self.dirty) || moving) {
            return false;
        }
        // Surface and Gpu move out for the draw call, since painting needs the rest of `self` mutably.
        let me: *mut Self = self;
        let r = self.surf.draw(&self.gpu, |c| unsafe { (*me).paint(c) });
        if r.is_err() || self.gpu.lost() {
            self.rebuild();
        }
        moving || self.dirty || self.glow.values().any(|g| g.v != g.target)
    }
}

fn main() {
    ui::win::init();
    std::panic::set_hook(Box::new(|i| os::log(&format!("files crashed: {i}"))));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (start, want, rename) = match args.first().map(String::as_str) {
        Some("--rename") if args.len() > 1 => {
            let p = PathBuf::from(&args[1]);
            (p.parent().map(Path::to_path_buf), vec![name_of(&p)], true)
        }
        Some("--select") if args.len() > 1 => {
            let p = PathBuf::from(&args[1]);
            (p.parent().map(Path::to_path_buf), vec![name_of(&p)], false)
        }
        Some(p) => (Some(PathBuf::from(p)).filter(|p| p.is_dir()), vec![], false),
        None => (None, vec![], false),
    };
    let code = match Files::new(start, want, rename) {
        Ok(f) => ui::win::run(Box::new(f)),
        Err(e) => {
            os::log(&format!("files could not start: {e}"));
            1
        }
    };
    std::process::exit(code);
}
