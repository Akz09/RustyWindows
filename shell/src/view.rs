//! What the shell looks like. Drawing also records hit regions, so clicks always match the pixels.
use crate::sys::{Power, Status, Win};
use crate::tray::Tray;
use std::collections::HashMap;
use std::path::PathBuf;
use ui::gfx::*;
use ui::icons::Icons;
use ui::os::AppEntry;
use ui::windows::Win32::Foundation::RECT;

pub const DESK: usize = 0;
pub const BAR: usize = 1;
pub const MENU: usize = 2;
pub const PANEL: usize = 3;
pub const TOAST: usize = 4;
pub const OVER: usize = 5;

pub const BAR_H: f32 = 64.0;
pub const MENU_SIZE: (f32, f32) = (680.0, 640.0);
pub const PANEL_SIZE: (f32, f32) = (380.0, 330.0);
pub const TOAST_SIZE: (f32, f32) = (380.0, 124.0);
/// Room around floating panels for their shadow.
const PAD: f32 = 20.0;
const COLS: usize = 6;
const CELL: (f32, f32) = (100.0, 98.0);

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Hit {
    Start,
    Task(String),
    Tray(u64),
    Quick,
    Clock,
    Icon(usize),
    App(usize),
    Power(Power),
    Volume,
    Mute,
    Tile(usize),
    Toast,
    Window(usize),
}

pub struct Task {
    pub key: String,
    pub name: String,
    pub pinned: bool,
    pub wins: Vec<Win>,
}

pub struct DeskItem {
    pub name: String,
    pub path: PathBuf,
}

pub const TILES: [(u32, &str, &str); 4] = [
    (0xE968, "Network", "ms-settings:network"),
    (0xE702, "Bluetooth", "ms-settings:bluetooth"),
    (0xE7F4, "Display", "ms-settings:display"),
    (0xE713, "Settings", "ms-settings:"),
];

pub struct State {
    pub icons: Icons,
    pub wall: Option<Bitmap>,
    pub blur: Option<Bitmap>,
    /// Area the shell lives on (the primary monitor, or the preview frame), physical pixels.
    pub mon: RECT,
    /// Top-left of each surface, physical pixels.
    pub origin: [(i32, i32); 6],
    pub scale: f32,
    /// Every monitor, relative to the desktop surface, in DIPs.
    pub screens: Vec<Rect>,
    pub hits: [Vec<(Rect, Hit)>; 6],
    pub hover: Option<(usize, Hit)>,
    pub pressed: Option<(usize, Hit)>,
    pub glow: HashMap<(usize, Hit), Spring>,
    /// Bounce of a taskbar icon after a click.
    pub bounce: HashMap<String, Spring>,
    pub tasks: Vec<Task>,
    pub active: isize,
    pub tray: Tray,
    pub status: Status,
    pub clock: (String, String),
    pub apps: Vec<AppEntry>,
    pub query: String,
    pub found: Vec<usize>,
    pub sel: usize,
    pub scroll: Spring,
    pub open: Spring,
    pub panel: Spring,
    pub toast: Spring,
    pub toast_text: (String, String),
    pub over: Spring,
    /// Slots of the window overview in DIPs, with titles.
    pub slots: Vec<(Rect, String)>,
    pub over_sel: usize,
    pub desk: Vec<DeskItem>,
    pub desk_sel: Vec<usize>,
    pub accent: Color,
    pub user: String,
    pub hardware: bool,
}

const TEXT: Color = rgba(0xffffff, 0.95);
const DIM: Color = rgba(0xffffff, 0.62);

/// Ranks a name against what was typed; lower is better, None is no match.
pub fn rank(name: &str, q: &str) -> Option<u32> {
    let (n, q) = (name.to_lowercase(), q.trim().to_lowercase());
    if n.starts_with(&q) {
        return Some(0);
    }
    if n.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(&q)) {
        return Some(1);
    }
    let initials: String = n.split_whitespace().filter_map(|w| w.chars().next()).collect();
    if q.len() > 1 && initials.starts_with(&q) {
        return Some(2);
    }
    n.contains(&q).then_some(3)
}

impl State {
    pub fn filter(&mut self) {
        let q = self.query.clone();
        self.found = if q.trim().is_empty() {
            (0..self.apps.len()).collect()
        } else {
            let mut v: Vec<(u32, usize, usize)> = self
                .apps
                .iter()
                .enumerate()
                .filter_map(|(i, a)| rank(&a.name, &q).map(|r| (r, a.name.len(), i)))
                .collect();
            v.sort();
            v.into_iter().map(|x| x.2).collect()
        };
        self.sel = 0;
        self.scroll.to(0.0);
    }

    fn view_h() -> f32 {
        MENU_SIZE.1 - 2.0 * PAD - 76.0 - 62.0
    }

    pub fn max_scroll(&self) -> f32 {
        let rows = self.found.len().div_ceil(COLS) as f32;
        (rows * CELL.1 - Self::view_h() + 8.0).max(0.0)
    }

    /// Moves the launcher selection and keeps it on screen.
    pub fn select(&mut self, dx: i32, dy: i32) {
        if self.found.is_empty() {
            return;
        }
        let n = self.sel as i32 + dx + dy * COLS as i32;
        self.sel = n.clamp(0, self.found.len() as i32 - 1) as usize;
        let top = (self.sel / COLS) as f32 * CELL.1;
        let t = self.scroll.target;
        let t = t.min(top).max(top + CELL.1 - Self::view_h());
        self.scroll.to(t.clamp(0.0, self.max_scroll()));
    }

    pub fn hit(&self, s: usize, x: f32, y: f32) -> Option<Hit> {
        self.hits[s].iter().rev().find(|(r, _)| r.has(x, y)).map(|(_, h)| h.clone())
    }

    fn glow(&mut self, s: usize, h: &Hit) -> f32 {
        let on = self.hover.as_ref().is_some_and(|(a, b)| *a == s && b == h);
        let key = (s, h.clone());
        if !on && !self.glow.contains_key(&key) {
            return 0.0;
        }
        let g = self.glow.entry(key).or_insert_with(|| Spring::new(0.0));
        g.to(if on { 1.0 } else { 0.0 });
        g.v.clamp(0.0, 1.2)
    }

    /// Advances animations; returns a dirty flag per surface.
    pub fn step(&mut self, dt: f32) -> [bool; 6] {
        let mut d = [false; 6];
        for ((s, _), g) in &mut self.glow {
            d[*s] |= g.step(dt);
        }
        self.glow.retain(|_, g| g.v != 0.0 || g.target != 0.0);
        for b in self.bounce.values_mut() {
            d[BAR] |= b.step(dt);
        }
        self.bounce.retain(|_, b| b.v != 0.0 || b.target != 0.0);
        d[MENU] |= self.scroll.step(dt) | self.open.step(dt);
        d[PANEL] |= self.panel.step(dt);
        d[TOAST] |= self.toast.step(dt);
        d[OVER] |= self.over.step(dt);
        d
    }

    /// Where the monitor lies in a surface's own coordinates; aligns the blurred wallpaper.
    fn span(&self, s: usize) -> Rect {
        let k = self.scale;
        Rect::new(
            (self.mon.left - self.origin[s].0) as f32 / k,
            (self.mon.top - self.origin[s].1) as f32 / k,
            (self.mon.right - self.mon.left) as f32 / k,
            (self.mon.bottom - self.mon.top) as f32 / k,
        )
    }

    /// A pane of frosted glass.
    fn glass(&self, c: &Canvas, s: usize, r: Rect, radius: f32, tint: f32) {
        c.shadow(r, radius, 14.0, 0.30);
        match &self.blur {
            Some(b) => c.image_window(b, r, radius, self.span(s), 1.0),
            None => c.fill(r, radius, rgba(0x20222a, 1.0)),
        }
        c.fill(r, radius, rgba(0x14161d, tint));
        // Light falls from above: a faint sheen and a brighter upper edge.
        c.gradient(
            r,
            radius,
            (r.x, r.y),
            (r.x, r.y + r.h),
            &[(0.0, rgba(0xffffff, 0.10)), (0.45, rgba(0xffffff, 0.02)), (1.0, rgba(0xffffff, 0.0))],
        );
        c.stroke(r, radius, 1.0, rgba(0xffffff, 0.14));
    }

    // ------------------------------------------------------------ desktop

    pub fn draw_desk(&mut self, c: &Canvas, w: f32, h: f32) {
        self.hits[DESK].clear();
        c.clear(rgba(0x101218, 1.0));
        if let Some(b) = &self.wall {
            let s = unsafe { b.GetSize() };
            for m in &self.screens {
                let k = (m.w / s.width).max(m.h / s.height);
                let (iw, ih) = (s.width * k, s.height * k);
                let span = Rect::new(m.x + (m.w - iw) / 2.0, m.y + (m.h - ih) / 2.0, iw, ih);
                c.image_window(b, *m, 0.0, span, 1.0);
            }
        }
        let home = self.span(DESK);
        let rows = (((home.h - BAR_H - 24.0) / 104.0) as usize).max(1);
        for i in 0..self.desk.len() {
            let r = Rect::new(
                home.x + 14.0 + (i / rows) as f32 * 96.0,
                home.y + 14.0 + (i % rows) as f32 * 104.0,
                88.0,
                96.0,
            );
            if r.x > w || r.y > h {
                break;
            }
            let hit = Hit::Icon(i);
            let g = self.glow(DESK, &hit);
            if self.desk_sel.contains(&i) {
                c.fill(r, 10.0, alpha(self.accent, 0.34));
                c.stroke(r, 10.0, 1.0, alpha(self.accent, 0.7));
            }
            c.fill(r, 10.0, rgba(0xffffff, 0.12 * g));
            let ir = Rect::new(r.x + 20.0, r.y + 8.0, 48.0, 48.0).scaled(1.0 + 0.05 * g);
            let key = self.desk[i].path.to_string_lossy().to_string();
            if let Some(b) = self.icons.get(&key) {
                c.image_fit(&b, ir, 1.0);
            }
            let label = Rect::new(r.x + 3.0, r.y + 60.0, r.w - 6.0, 32.0);
            let f = Font::new(12.0).center().wrap();
            c.text(&self.desk[i].name, label.shift(0.0, 1.0), f, rgba(0, 0.75));
            c.text(&self.desk[i].name, label, f, TEXT);
            self.hits[DESK].push((r, hit));
        }
    }

    // ------------------------------------------------------------ taskbar

    pub fn draw_bar(&mut self, c: &Canvas, w: f32, _h: f32) {
        self.hits[BAR].clear();
        let (y, bh) = (6.0, 50.0);

        // Right group, laid out from the edge inwards.
        let (time, date) = self.clock.clone();
        let cw = c.gpu.measure(&time, Font::new(13.0).bold()).max(c.gpu.measure(&date, Font::new(11.0))) + 24.0;
        let tray: Vec<usize> = (0..self.tray.icons.len()).filter(|i| !self.tray.icons[*i].hidden).take(12).collect();
        let quick = if self.status.battery.is_some() { 96.0 } else { 68.0 };
        let tw = tray.len() as f32 * 30.0;
        let right = Rect::new(w - 10.0 - (cw + quick + tw + 14.0), y, cw + quick + tw + 14.0, bh);

        // Centre group; slides left if it would run into the right one.
        let cell = 46.0;
        let mid_w = cell * (self.tasks.len() + 1) as f32 + 12.0;
        let x = ((w - mid_w) / 2.0).min(right.x - 12.0 - mid_w).max(10.0);
        let mid = Rect::new(x, y, mid_w, bh);
        self.glass(c, BAR, mid, 16.0, 0.42);
        self.glass(c, BAR, right, 16.0, 0.42);

        let r = Rect::new(mid.x + 6.0, y + 2.0, cell, cell);
        let g = self.glow(BAR, &Hit::Start);
        c.fill(r.inset(3.0), 11.0, rgba(0xffffff, 0.12 * g));
        self.logo(c, r.center(20.0 + 2.0 * g));
        self.hits[BAR].push((r, Hit::Start));

        for i in 0..self.tasks.len() {
            let r = Rect::new(mid.x + 6.0 + cell * (i + 1) as f32, y + 2.0, cell, cell);
            let (key, n) = (self.tasks[i].key.clone(), self.tasks[i].wins.len());
            let active = self.tasks[i].wins.iter().any(|x| x.hwnd == self.active);
            let hit = Hit::Task(key.clone());
            let g = self.glow(BAR, &hit);
            let hop = self.bounce.get(&key).map_or(0.0, |b| b.v);
            c.fill(r.inset(3.0), 11.0, rgba(0xffffff, 0.10 * g + if active { 0.10 } else { 0.0 }));
            let ir = r.center(28.0).scaled(1.0 + 0.14 * g).shift(0.0, -2.0 * g - 9.0 * hop.abs());
            match self.icons.get(&key) {
                Some(b) => c.image_fit(&b, ir, 1.0),
                None => c.fill(ir, 7.0, rgba(0xffffff, 0.10)),
            }
            if n > 0 {
                let dw = if active { 16.0 } else { 5.0 };
                let col = if active { self.accent } else { rgba(0xffffff, 0.55) };
                c.fill(Rect::new(r.x + (cell - dw) / 2.0, r.y + cell - 5.0, dw, 3.0), 1.5, col);
            }
            self.hits[BAR].push((r, hit));
        }

        let mut x = right.x + 7.0;
        for i in tray {
            let r = Rect::new(x, y + 8.0, 30.0, 34.0);
            let hit = Hit::Tray(self.tray.icons[i].key);
            let g = self.glow(BAR, &hit);
            c.fill(r.inset(1.0), 8.0, rgba(0xffffff, 0.12 * g));
            if let Some(b) = &self.tray.icons[i].image {
                c.image_fit(b, r.center(16.0), 1.0);
            }
            self.hits[BAR].push((r, hit));
            x += 30.0;
        }
        let q = Rect::new(x, y + 5.0, quick, 40.0);
        let g = self.glow(BAR, &Hit::Quick);
        c.fill(q, 10.0, rgba(0xffffff, 0.12 * g));
        c.glyph(self.net_glyph(), Rect::new(q.x + 6.0, q.y, 28.0, 40.0), 15.0, TEXT);
        c.glyph(self.volume_glyph(), Rect::new(q.x + 34.0, q.y, 28.0, 40.0), 15.0, TEXT);
        if let Some((p, ac)) = self.status.battery {
            let base = if ac { 0xEBAB } else { 0xEBA0 };
            c.glyph(base + (p as u32 / 10).min(10), Rect::new(q.x + 62.0, q.y, 28.0, 40.0), 16.0, TEXT);
        }
        self.hits[BAR].push((q, Hit::Quick));
        let k = Rect::new(q.x + q.w, y + 5.0, cw, 40.0);
        let g = self.glow(BAR, &Hit::Clock);
        c.fill(k, 10.0, rgba(0xffffff, 0.12 * g));
        c.text(&time, Rect::new(k.x, k.y + 4.0, k.w, 17.0), Font::new(13.0).bold().center(), TEXT);
        c.text(&date, Rect::new(k.x, k.y + 20.0, k.w, 15.0), Font::new(11.0).center(), DIM);
        self.hits[BAR].push((k, Hit::Clock));
    }

    /// Ferro's mark: three stacked bars.
    fn logo(&self, c: &Canvas, r: Rect) {
        let u = r.w / 10.0;
        let a = self.accent;
        c.fill(Rect::new(r.x + u, r.y + u, 8.0 * u, 2.2 * u), u, rgba(0xffffff, 0.95));
        c.fill(Rect::new(r.x + u, r.y + 4.0 * u, 5.8 * u, 2.2 * u), u, a);
        c.fill(Rect::new(r.x + u, r.y + 7.0 * u, 3.4 * u, 2.2 * u), u, alpha(a, 0.6));
    }

    fn net_glyph(&self) -> u32 {
        if self.status.online {
            0xE839
        } else {
            0xF384
        }
    }

    fn volume_glyph(&self) -> u32 {
        match self.status.volume {
            None | Some((_, true)) => 0xE74F,
            Some((0, _)) => 0xE992,
            Some((v, _)) if v < 34 => 0xE993,
            Some((v, _)) if v < 67 => 0xE994,
            _ => 0xE995,
        }
    }

    // ------------------------------------------------------------ launcher

    pub fn draw_menu(&mut self, c: &Canvas, w: f32, h: f32) {
        self.hits[MENU].clear();
        let o = self.open.v;
        let body = Rect::new(PAD, PAD, w - 2.0 * PAD, h - 2.0 * PAD);
        c.group(0.94 + 0.06 * o, (w / 2.0, h), (1.0 - o) * 26.0, o, || {
            self.glass(c, MENU, body, 22.0, 0.52);
            self.menu_content(c, body);
        });
    }

    fn menu_content(&mut self, c: &Canvas, body: Rect) {
        let s = Rect::new(body.x + 20.0, body.y + 18.0, body.w - 40.0, 44.0);
        c.fill(s, 12.0, rgba(0x000000, 0.26));
        c.stroke(s, 12.0, 1.0, alpha(self.accent, 0.55));
        c.glyph(0xE721, Rect::new(s.x + 6.0, s.y, 36.0, s.h), 15.0, DIM);
        let field = Rect::new(s.x + 44.0, s.y, s.w - 56.0, s.h);
        let f = Font::new(15.0);
        if self.query.is_empty() {
            c.text("Search apps, or type a command", field.shift(5.0, 0.0), f, rgba(0xffffff, 0.45));
        }
        c.text(&self.query, field, f, TEXT);
        let cx = (field.x + c.gpu.measure(&self.query, f)).min(field.x + field.w);
        c.fill(Rect::new(cx + 1.0, s.y + 13.0, 1.5, 18.0), 0.7, self.accent);

        let area = Rect::new(body.x + 20.0, body.y + 76.0, body.w - 40.0, Self::view_h());
        let scroll = self.scroll.v;
        if self.found.is_empty() {
            let m = if self.query.is_empty() { "Looking for apps…" } else { "No app matches. Press Enter to run it as a command." };
            c.text(m, area, Font::new(14.0).center(), DIM);
        }
        c.clip(area, || {
            for n in 0..self.found.len() {
                let r = Rect::new(
                    area.x + (n % COLS) as f32 * CELL.0,
                    area.y + 4.0 + (n / COLS) as f32 * CELL.1 - scroll,
                    CELL.0,
                    CELL.1,
                );
                if r.y + r.h < area.y || r.y > area.y + area.h {
                    continue;
                }
                let hit = Hit::App(n);
                let g = self.glow(MENU, &hit);
                let app = self.apps[self.found[n]].clone();
                let q = r.inset(4.0);
                if n == self.sel {
                    c.fill(q, 12.0, rgba(0xffffff, 0.10));
                    c.stroke(q, 12.0, 1.0, alpha(self.accent, 0.6));
                }
                c.fill(q, 12.0, rgba(0xffffff, 0.10 * g));
                let ir = Rect::new(r.x + 30.0, r.y + 14.0, 40.0, 40.0).scaled(1.0 + 0.10 * g);
                match self.icons.get(&app.target) {
                    Some(b) => c.image_fit(&b, ir, 1.0),
                    None => c.fill(ir, 9.0, rgba(0xffffff, 0.08)),
                }
                let label = Rect::new(q.x + 4.0, r.y + 62.0, q.w - 8.0, 20.0);
                c.text(&app.name, label, Font::new(12.0).center(), TEXT);
                // Only the visible part of a cell is clickable.
                let top = r.y.max(area.y);
                let vis = Rect::new(r.x, top, r.w, (r.y + r.h).min(area.y + area.h) - top);
                self.hits[MENU].push((vis, hit));
            }
        });

        let fy = body.y + body.h - 54.0;
        c.line(body.x + 20.0, fy, body.x + body.w - 20.0, fy, 1.0, rgba(0xffffff, 0.10));
        c.glyph(0xE77B, Rect::new(body.x + 22.0, fy + 9.0, 32.0, 36.0), 16.0, DIM);
        c.text(&self.user, Rect::new(body.x + 58.0, fy + 9.0, 200.0, 36.0), Font::new(13.0), TEXT);
        let buttons = [
            (Power::Explorer, 0xE8A7, "Explorer"),
            (Power::Lock, 0xE72E, "Lock"),
            (Power::Sleep, 0xE708, "Sleep"),
            (Power::SignOut, 0xF3B1, "Sign out"),
            (Power::Restart, 0xE777, "Restart"),
            (Power::ShutDown, 0xE7E8, "Shut down"),
        ];
        let mut x = body.x + body.w - 20.0 - buttons.len() as f32 * 60.0;
        for (p, g, label) in buttons {
            let r = Rect::new(x, fy + 5.0, 58.0, 44.0);
            let hit = Hit::Power(p);
            let v = self.glow(MENU, &hit);
            c.fill(r, 10.0, rgba(0xffffff, 0.12 * v));
            c.glyph(g, Rect::new(r.x, r.y + 3.0, r.w, 22.0), 15.0, TEXT);
            c.text(label, Rect::new(r.x, r.y + 26.0, r.w, 14.0), Font::new(10.0).center(), DIM);
            self.hits[MENU].push((r, hit));
            x += 60.0;
        }
    }

    // ------------------------------------------------------------ quick panel

    pub fn slider(w: f32) -> Rect {
        Rect::new(PAD + 66.0, PAD + 62.0, w - 2.0 * PAD - 66.0 - 62.0, 24.0)
    }

    pub fn draw_panel(&mut self, c: &Canvas, w: f32, h: f32) {
        self.hits[PANEL].clear();
        let o = self.panel.v;
        let body = Rect::new(PAD, PAD, w - 2.0 * PAD, h - 2.0 * PAD);
        c.group(0.94 + 0.06 * o, (w - PAD, h), (1.0 - o) * 20.0, o, || {
            self.glass(c, PANEL, body, 20.0, 0.50);
            let (t, d) = self.clock.clone();
            c.text(&t, Rect::new(body.x + 20.0, body.y + 10.0, 150.0, 34.0), Font::new(22.0).bold(), TEXT);
            c.text(&d, Rect::new(body.x + 150.0, body.y + 10.0, body.w - 170.0, 34.0), Font::new(13.0).right(), DIM);

            let s = Self::slider(w);
            let (v, muted) = self.status.volume.unwrap_or((0, true));
            let mr = Rect::new(body.x + 18.0, s.y - 6.0, 36.0, 36.0);
            let g = self.glow(PANEL, &Hit::Mute);
            c.fill(mr, 10.0, rgba(0xffffff, 0.08 + 0.10 * g));
            c.glyph(self.volume_glyph(), mr, 16.0, TEXT);
            self.hits[PANEL].push((mr, Hit::Mute));
            let g = self.glow(PANEL, &Hit::Volume);
            let track = Rect::new(s.x, s.y + 9.0 - g, s.w, 6.0 + 2.0 * g);
            c.fill(track, 4.0, rgba(0xffffff, 0.18));
            let fw = s.w * v as f32 / 100.0;
            let col = if muted { rgba(0xffffff, 0.35) } else { self.accent };
            c.fill(Rect::new(track.x, track.y, fw.max(4.0), track.h), 4.0, col);
            c.fill(Rect::new(s.x + fw - 8.0, s.y + 4.0, 16.0, 16.0).scaled(1.0 + 0.15 * g), 10.0, rgba(0xffffff, 1.0));
            let label = if self.status.volume.is_none() { "None".into() } else { v.to_string() };
            c.text(&label, Rect::new(s.x + s.w + 10.0, s.y, 40.0, 24.0), Font::new(13.0).center(), DIM);
            self.hits[PANEL].push((s, Hit::Volume));

            for (i, (glyph, name, _)) in TILES.iter().enumerate() {
                let tw = (body.w - 52.0) / 2.0;
                let r = Rect::new(
                    body.x + 20.0 + (i % 2) as f32 * (tw + 12.0),
                    body.y + 108.0 + (i / 2) as f32 * 70.0,
                    tw,
                    58.0,
                );
                let hit = Hit::Tile(i);
                let g = self.glow(PANEL, &hit);
                let on = i == 0 && self.status.online;
                c.fill(r, 13.0, if on { alpha(self.accent, 0.55) } else { rgba(0xffffff, 0.08) });
                c.fill(r, 13.0, rgba(0xffffff, 0.08 * g));
                c.glyph(*glyph, Rect::new(r.x + 8.0, r.y, 32.0, r.h), 17.0, TEXT);
                let sub = match i {
                    0 if !self.status.network.is_empty() => self.status.network.clone(),
                    0 => "Not connected".into(),
                    _ => String::new(),
                };
                let tx = r.x + 46.0;
                if sub.is_empty() {
                    c.text(name, Rect::new(tx, r.y, r.w - 52.0, r.h), Font::new(13.0), TEXT);
                } else {
                    c.text(name, Rect::new(tx, r.y + 11.0, r.w - 52.0, 18.0), Font::new(13.0), TEXT);
                    c.text(&sub, Rect::new(tx, r.y + 29.0, r.w - 52.0, 16.0), Font::new(11.0), DIM);
                }
                self.hits[PANEL].push((r, hit));
            }
            let render = if self.hardware { "Drawing on your graphics card" } else { "Software drawing: no graphics driver yet" };
            let foot = match self.status.battery {
                Some((p, true)) => format!("Battery {p}%, charging"),
                Some((p, false)) => format!("Battery {p}%"),
                None => render.to_string(),
            };
            let fr = Rect::new(body.x + 20.0, body.y + body.h - 34.0, body.w - 40.0, 20.0);
            c.text(&foot, fr, Font::new(11.0).center(), DIM);
        });
    }

    pub fn draw_toast(&mut self, c: &Canvas, w: f32, h: f32) {
        self.hits[TOAST].clear();
        let o = self.toast.v;
        let body = Rect::new(PAD, PAD, w - 2.0 * PAD, h - 2.0 * PAD);
        c.group(0.96 + 0.04 * o, (w, h), (1.0 - o) * 16.0, o, || {
            self.glass(c, TOAST, body, 16.0, 0.55);
            c.fill(Rect::new(body.x + 14.0, body.y + 16.0, 3.0, body.h - 32.0), 1.5, self.accent);
            let (t, m) = self.toast_text.clone();
            c.text(&t, Rect::new(body.x + 28.0, body.y + 10.0, body.w - 44.0, 20.0), Font::new(13.0).bold(), TEXT);
            let mr = Rect::new(body.x + 28.0, body.y + 32.0, body.w - 44.0, body.h - 40.0);
            c.text(&m, mr, Font::new(12.0).wrap(), DIM);
            self.hits[TOAST].push((body, Hit::Toast));
        });
    }
}

impl State {
    /// Backdrop, frames and titles of the overview; the windows themselves are live DWM thumbnails above it.
    pub fn draw_over(&mut self, c: &Canvas, w: f32, h: f32) {
        self.hits[OVER].clear();
        let o = self.over.v.clamp(0.0, 1.0);
        let all = Rect::new(0.0, 0.0, w, h);
        if let Some(b) = &self.blur {
            c.image_window(b, all, 0.0, self.span(OVER), o);
        }
        c.fill(all, 0.0, rgba(0x0b0d13, 0.45 * o));
        for i in 0..self.slots.len() {
            let (r, title) = self.slots[i].clone();
            let hit = Hit::Window(i);
            let g = self.glow(OVER, &hit).max(if i == self.over_sel { 0.7 } else { 0.0 });
            c.shadow(r, 8.0, 18.0, 0.35 * o);
            c.stroke(r.inset(-5.0), 11.0, 2.5, alpha(self.accent, g * o));
            let tw = (c.gpu.measure(&title, Font::new(13.0)) + 28.0).min(r.w.max(120.0));
            let t = Rect::new(r.x + (r.w - tw) / 2.0, r.y + r.h + 9.0, tw, 24.0);
            c.fill(t, 12.0, rgba(0x000000, 0.35 * o));
            c.text(&title, Rect::new(t.x + 12.0, t.y, t.w - 24.0, t.h), Font::new(13.0).center(), alpha(TEXT, o));
            self.hits[OVER].push((Rect::new(r.x, r.y, r.w, r.h + 34.0), hit));
        }
    }
}

/// Built-in wallpaper, used when Windows has none set.
pub fn default_wallpaper(gpu: &Gpu, w: u32, h: u32) -> Option<Bitmap> {
    let (fw, fh) = (w as f32, h as f32);
    let art = gpu
        .offscreen(w, h, |c| {
            let all = Rect::new(0.0, 0.0, fw, fh);
            c.gradient(all, 0.0, (0.0, 0.0), (fw, fh), &[
                (0.0, rgba(0x0d1b3d, 1.0)),
                (0.5, rgba(0x25306b, 1.0)),
                (1.0, rgba(0x0b1026, 1.0)),
            ]);
            for (x, y, s, col, a) in [
                (0.78, 0.20, 0.62, 0xff7a59, 0.75),
                (0.58, 0.42, 0.55, 0xc04bff, 0.55),
                (0.20, 0.78, 0.70, 0x1fb6ff, 0.55),
                (0.92, 0.72, 0.45, 0xffc46b, 0.45),
            ] {
                let d = fh * s;
                c.fill(Rect::new(fw * x - d / 2.0, fh * y - d / 2.0, d, d), d / 2.0, rgba(col, a));
            }
        })
        .ok()?;
    gpu.blurred(&art, w, h, fh * 0.11).ok()
}

#[cfg(test)]
mod tests {
    use super::rank;

    #[test]
    fn search_ranking() {
        assert_eq!(rank("Notepad", "note"), Some(0));
        assert_eq!(rank("Windows PowerShell", "power"), Some(1));
        assert_eq!(rank("Visual Studio Code", "vsc"), Some(2));
        assert_eq!(rank("Calculator", "cula"), Some(3));
        assert_eq!(rank("Paint", "xyz"), None);
    }
}
