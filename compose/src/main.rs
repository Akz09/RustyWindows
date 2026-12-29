//! Ferro compositor (experimental): draws every window on the main screen itself.
//!
//!   ferro-compose [--stats] [--for <seconds>]      Ctrl+Alt+F12 stops it
//!
//! dwm.exe keeps running, because only it is given the apps' window pictures. This program takes a live
//! GPU copy of each one, composes the whole screen from them and covers what DWM drew. The cover lets all
//! input through, so apps never notice.
//!
//! It is built to fail towards the normal screen: a window it cannot capture is left as a hole through
//! which the real one shows, and if this program stops or hangs, its cover goes away with it.
#![windows_subsystem = "windows"]
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use ui::gfx::*;
use ui::os::log;
use ui::win::{Event, WindowSpec, NO_ACTIVATE};
use ui::windows::core::*;
use ui::windows::Graphics::Capture::*;
use ui::windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use ui::windows::Graphics::DirectX::DirectXPixelFormat;
use ui::windows::Graphics::SizeInt32;
use ui::windows::Win32::Foundation::*;
use ui::windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use ui::windows::Win32::Graphics::Dwm::*;
use ui::windows::Win32::System::Performance::*;
use ui::windows::Win32::System::Threading::*;
use ui::windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use ui::windows::Win32::UI::Input::KeyboardAndMouse::*;
use ui::windows::Win32::UI::WindowsAndMessaging::*;

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
/// One picture on show, one ready, one being written.
const BUFFERS: i32 = 3;

// ---------------------------------------------------------------- one window's live picture

struct Capture {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    /// Kept so that its buffer is not reused while we still draw from it.
    frame: Option<Direct3D11CaptureFrame>,
}

struct Picture {
    bmp: Bitmap,
    /// The part of the bitmap that holds the window, in pixels.
    w: f32,
    h: f32,
    /// When DWM made it, on the performance counter, in milliseconds.
    made: f64,
}

impl Capture {
    fn new(dev: &IDirect3DDevice, hwnd: HWND) -> Result<Self> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd)? };
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(dev, FORMAT, BUFFERS, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(false);
        session.StartCapture()?;
        Ok(Self { pool, session, size, frame: None })
    }

    /// The newest picture, if there is one we have not seen.
    fn poll(&mut self, gpu: &Gpu, ctx: &ID2D1DeviceContext, dev: &IDirect3DDevice) -> Option<Picture> {
        let mut newest = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            newest = Some(f);
        }
        let f = newest?;
        let size = f.ContentSize().ok()?;
        let bmp = gpu.wrap(ctx, &f.Surface().ok()?).ok()?;
        let made = f.SystemRelativeTime().ok()?.duration as f64 / 10_000.0;
        self.frame = Some(f);
        if size != self.size && size.Width > 0 && size.Height > 0 {
            self.size = size;
            let _ = self.pool.Recreate(dev, FORMAT, BUFFERS, size);
        }
        Some(Picture { bmp, w: size.Width as f32, h: size.Height as f32, made })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.frame = None;
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn now_ms() -> f64 {
    let (mut t, mut f) = (0i64, 1i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut t);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    t as f64 * 1000.0 / f as f64
}

// ---------------------------------------------------------------- the window list

/// What Windows says about one window right now.
#[derive(Clone, Copy, Debug)]
struct Seen {
    hwnd: isize,
    /// Relative to the screen we draw, in pixels.
    rect: Rect,
    /// Has a title bar: gets rounded corners, a shadow and animations.
    framed: bool,
    maximised: bool,
    opacity: f32,
    /// Asked not to be captured, such as protected video.
    private: bool,
}

fn h(v: isize) -> HWND {
    HWND(v as *mut _)
}

/// Visible windows on `mon`, topmost first.
fn look(mon: &RECT, own: HWND) -> Vec<Seen> {
    unsafe extern "system" fn each(hwnd: HWND, l: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
            (*(l.0 as *mut Vec<HWND>)).push(hwnd);
        }
        true.into()
    }
    let mut all: Vec<HWND> = vec![];
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize));
    }
    all.into_iter().filter(|w| *w != own).filter_map(|w| describe(w, mon)).collect()
}

fn describe(w: HWND, mon: &RECT) -> Option<Seen> {
    unsafe {
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(w, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
        if cloaked != 0 {
            return None;
        }
        let mut r = RECT::default();
        let size = size_of::<RECT>() as u32;
        if DwmGetWindowAttribute(w, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size).is_err() {
            GetWindowRect(w, &mut r).ok()?;
        }
        let empty = r.right - r.left < 2 || r.bottom - r.top < 2;
        if empty || r.right <= mon.left || r.left >= mon.right || r.bottom <= mon.top || r.top >= mon.bottom {
            return None;
        }
        let style = WINDOW_STYLE(GetWindowLongPtrW(w, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(w, GWL_EXSTYLE) as u32);
        let mut opacity = 1.0;
        if ex.contains(WS_EX_LAYERED) {
            let (mut a, mut f) = (255u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
            if GetLayeredWindowAttributes(w, None, Some(&mut a), Some(&mut f)).is_ok() && f.contains(LWA_ALPHA) {
                opacity = a as f32 / 255.0;
            }
        }
        let mut affinity = 0u32;
        let _ = GetWindowDisplayAffinity(w, &mut affinity);
        Some(Seen {
            hwnd: w.0 as isize,
            rect: Rect::new(
                (r.left - mon.left) as f32,
                (r.top - mon.top) as f32,
                (r.right - r.left) as f32,
                (r.bottom - r.top) as f32,
            ),
            framed: style.contains(WS_CAPTION),
            maximised: IsZoomed(w).as_bool(),
            opacity,
            private: affinity != 0,
        })
    }
}

/// How many windows, from the top, can be seen: everything under a solid one that fills the screen is hidden.
fn visible(rects: &[(Rect, bool)], w: f32, h: f32) -> usize {
    let fills = |r: &Rect| r.x <= 0.0 && r.y <= 0.0 && r.x + r.w >= w && r.y + r.h >= h;
    rects.iter().position(|(r, solid)| *solid && fills(r)).map_or(rects.len(), |i| i + 1)
}

// ---------------------------------------------------------------- composing

struct Layer {
    seen: Seen,
    cap: Option<Capture>,
    pic: Option<Picture>,
    born: Instant,
    /// 0 when it appears, 1 at rest.
    open: Spring,
    /// Windows lean away from the direction they are dragged in.
    lean: Spring,
}

struct Leaving {
    layer: Layer,
    /// 1 when it goes, 0 when gone.
    left: Spring,
    minimised: bool,
}

#[derive(Default)]
struct Stats {
    /// Milliseconds from DWM finishing a window's picture to ours being handed over.
    delay: Vec<f32>,
    /// Milliseconds of our own work per drawn frame.
    work: Vec<f32>,
    drawn: u32,
    since: Option<Instant>,
}

fn percentile(v: &[f32], p: f32) -> f32 {
    let mut s = v.to_vec();
    s.sort_by(f32::total_cmp);
    s.get(((s.len().max(1) - 1) as f32 * p).round() as usize).copied().unwrap_or(0.0)
}

struct Compositor {
    gpu: Gpu,
    ctx: ID2D1DeviceContext,
    dev: IDirect3DDevice,
    surf: Surface,
    hwnd: HWND,
    mon: RECT,
    /// Topmost first.
    layers: Vec<Layer>,
    leaving: Vec<Leaving>,
    last: Instant,
    raised: Instant,
    paused: bool,
    show_stats: bool,
    stats: Stats,
    line: String,
    until: Option<Instant>,
}

fn screen() -> RECT {
    unsafe { RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) } }
}

impl Compositor {
    fn new(show_stats: bool, until: Option<Instant>) -> Result<Self> {
        let gpu = Gpu::new()?;
        log(&format!("compositor: drawing with {} (hardware: {})", gpu.adapter, gpu.hardware));
        let mon = screen();
        let hwnd = ui::win::create(&WindowSpec {
            class: "FerroCompositor",
            title: "Ferro compositor",
            // Layered + transparent is what passes the mouse on to other programs' windows.
            ex: WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT,
            style: WS_POPUP,
            flags: NO_ACTIVATE,
            rect: mon,
            owner: None,
        })?;
        let surf = Surface::new(&gpu, hwnd, mon.right as u32, mon.bottom as u32, 96.0)?;
        unsafe {
            let _ = RegisterHotKey(Some(hwnd), 1, MOD_CONTROL | MOD_ALT, VK_F12.0 as u32);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(Self {
            ctx: gpu.context()?,
            dev: gpu.winrt()?,
            gpu,
            surf,
            hwnd,
            mon,
            layers: vec![],
            leaving: vec![],
            last: Instant::now(),
            raised: Instant::now(),
            paused: false,
            show_stats,
            stats: Stats::default(),
            line: String::new(),
            until,
        })
    }

    /// Things that are better left to DWM: full-screen games and video, and Ferro's own overview.
    fn should_pause(&self) -> bool {
        unsafe {
            if FindWindowW(w!("FerroThumbs"), None).is_ok_and(|w| IsWindowVisible(w).as_bool()) {
                return true;
            }
            let f = GetForegroundWindow();
            if f.is_invalid() || f == GetShellWindow() || f == GetDesktopWindow() {
                return false;
            }
            let mut r = RECT::default();
            let _ = GetWindowRect(f, &mut r);
            let style = WINDOW_STYLE(GetWindowLongPtrW(f, GWL_STYLE) as u32);
            let m = &self.mon;
            !style.contains(WS_CAPTION)
                && r.left <= m.left
                && r.top <= m.top
                && r.right >= m.right
                && r.bottom >= m.bottom
                && describe(f, m).is_some()
        }
    }

    /// Brings the layers in line with the real windows. Returns whether anything looks different.
    fn sync(&mut self) -> bool {
        let seen = look(&self.mon, self.hwnd);
        let mut old: HashMap<isize, Layer> = self.layers.drain(..).map(|l| (l.seen.hwnd, l)).collect();
        let order: Vec<isize> = seen.iter().map(|s| s.hwnd).collect();
        let mut changed = false;
        for s in seen {
            let mut l = old.remove(&s.hwnd).unwrap_or_else(|| {
                changed = true;
                let cap = if s.private { None } else { Capture::new(&self.dev, h(s.hwnd)).ok() };
                let mut open = Spring::bouncy(if s.framed { 0.0 } else { 1.0 });
                open.to(1.0);
                Layer { seen: s, cap, pic: None, born: Instant::now(), open, lean: Spring::bouncy(0.0) }
            });
            let (a, b) = (l.seen.rect, s.rect);
            if a != b {
                changed = true;
                if s.framed && (a.w, a.h) == (b.w, b.h) {
                    l.lean.kick((a.x - b.x) * 0.012);
                }
            }
            changed |= l.seen.opacity != s.opacity;
            l.seen = s;
            if let Some(c) = &mut l.cap {
                if let Some(p) = c.poll(&self.gpu, &self.ctx, &self.dev) {
                    l.pic = Some(p);
                    changed = true;
                }
            }
            self.layers.push(l);
        }
        for (hwnd, mut l) in old {
            changed = true;
            if l.seen.framed && l.pic.is_some() {
                // The picture stays, the capture goes. The frame must outlive the picture.
                if let Some(c) = &mut l.cap {
                    let _ = c.session.Close();
                }
                let mut left = Spring::new(1.0);
                left.to(0.0);
                let minimised = unsafe { IsIconic(h(hwnd)) }.as_bool();
                self.leaving.push(Leaving { layer: l, left, minimised });
            }
        }
        // A window that came back must not be shown twice.
        self.leaving.retain(|l| !order.contains(&l.layer.seen.hwnd));
        changed
    }

    /// Other topmost windows can end up above the cover; step back over them, but never in a tight loop.
    fn stay_on_top(&mut self) {
        if self.raised.elapsed() < Duration::from_millis(120) {
            return;
        }
        self.raised = Instant::now();
        unsafe {
            let mut w = GetTopWindow(None).unwrap_or_default();
            while !w.is_invalid() && !IsWindowVisible(w).as_bool() {
                w = GetWindow(w, GW_HWNDNEXT).unwrap_or_default();
            }
            if w != self.hwnd {
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            }
        }
    }

    fn step(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for l in &mut self.layers {
            if l.pic.is_some() {
                moving |= l.open.step(dt);
            }
            moving |= l.lean.step(dt);
        }
        for l in &mut self.leaving {
            moving |= l.left.step(dt);
        }
        let before = self.leaving.len();
        self.leaving.retain(|l| l.left.v > 0.01);
        moving || before != self.leaving.len()
    }

    fn draw(&mut self) -> Result<()> {
        let (w, hh) = self.surf.size();
        let solid = |l: &Layer| !l.seen.framed && l.pic.is_some() && l.seen.opacity >= 1.0 || l.seen.maximised;
        let rects: Vec<(Rect, bool)> = self.layers.iter().map(|l| (l.seen.rect, solid(l))).collect();
        let count = visible(&rects, w, hh);
        let (layers, leaving, line, show) = (&self.layers, &self.leaving, &self.line, self.show_stats);
        self.surf.draw(&self.gpu, |c| {
            for l in layers[..count].iter().rev() {
                match &l.pic {
                    Some(_) => draw_layer(c, l, l.open.v, 0.0),
                    // Its first picture is on the way. If none comes, let the real window show through.
                    None if l.cap.is_some() && l.born.elapsed().as_millis() < 120 => {}
                    None => c.punch(l.seen.rect, radius(&l.seen)),
                }
            }
            for l in leaving {
                let sink = if l.minimised { hh - l.layer.seen.rect.y - l.layer.seen.rect.h / 2.0 } else { 0.0 };
                draw_layer(c, &l.layer, l.left.v, sink);
            }
            if show {
                let r = Rect::new(w / 2.0 - 260.0, 10.0, 520.0, 30.0);
                c.fill(r, 15.0, rgba(0x101018, 0.85));
                c.text(line, r, Font::new(13.0).bold().center(), rgba(0xffffff, 0.95));
            }
        })
    }

    fn measure(&mut self, started: f64) {
        let done = now_ms();
        self.stats.work.push((done - started) as f32);
        self.stats.drawn += 1;
        for l in &mut self.layers {
            if let Some(p) = &mut l.pic {
                if p.made > 0.0 {
                    self.stats.delay.push((done - p.made) as f32);
                    p.made = 0.0; // count each picture once
                }
            }
        }
        let since = *self.stats.since.get_or_insert_with(Instant::now);
        let secs = since.elapsed().as_secs_f32();
        if secs >= 2.0 {
            let s = std::mem::take(&mut self.stats);
            self.line = format!(
                "Rust compositor   {} windows   {:.0} fps   work {:.1} ms   delay {:.1} ms (95%: {:.1})",
                self.layers.len(),
                s.drawn as f32 / secs,
                percentile(&s.work, 0.5),
                percentile(&s.delay, 0.5),
                percentile(&s.delay, 0.95),
            );
            log(&self.line);
        }
    }
}

fn radius(s: &Seen) -> f32 {
    if s.framed && !s.maximised {
        8.0
    } else {
        0.0
    }
}

/// `t` is how present the window is: 1 at rest, 0 gone. `sink` moves it down as it goes.
fn draw_layer(c: &Canvas, l: &Layer, t: f32, sink: f32) {
    let Some(p) = &l.pic else { return };
    let (r, round) = (l.seen.rect, radius(&l.seen));
    let size = unsafe { p.bmp.GetSize() };
    // The bitmap can be larger than the window's part of it.
    let span = Rect::new(r.x, r.y, r.w * size.width / p.w.max(1.0), r.h * size.height / p.h.max(1.0));
    let away = 1.0 - t;
    let scale = 1.0 - away * if sink > 0.0 { 0.8 } else { 0.1 };
    let middle = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    c.group(scale, middle, sink * away, t.clamp(0.0, 1.0) * l.seen.opacity, || {
        c.lean(l.lean.v.clamp(-0.07, 0.07), r.y, || {
            if round > 0.0 {
                c.shadow(r, round, 26.0, 0.42);
            }
            c.image_window(&p.bmp, r, round, span, 1.0);
        })
    });
}

impl ui::win::App for Compositor {
    fn event(&mut self, e: Event) {
        match e.msg {
            WM_HOTKEY | WM_CLOSE => unsafe { PostQuitMessage(0) },
            WM_DISPLAYCHANGE => {
                self.mon = screen();
                let (w, hh) = (self.mon.right, self.mon.bottom);
                unsafe {
                    let _ = SetWindowPos(self.hwnd, None, 0, 0, w, hh, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                if self.surf.resize(w as u32, hh as u32, 96.0).is_err() {
                    unsafe { PostQuitMessage(4) };
                }
            }
            _ => {}
        }
    }

    fn frame(&mut self) -> bool {
        BEAT.store(now_ms() as u64, Ordering::Relaxed);
        if self.until.is_some_and(|t| Instant::now() > t) {
            unsafe { PostQuitMessage(0) };
        }
        let pause = self.should_pause();
        if pause != self.paused {
            self.paused = pause;
            log(if pause { "compositor: stepping aside" } else { "compositor: back" });
            if pause {
                self.layers.clear();
                self.leaving.clear();
            }
            unsafe {
                let _ = ShowWindow(self.hwnd, if pause { SW_HIDE } else { SW_SHOWNOACTIVATE });
            }
        }
        if pause {
            return true;
        }
        let started = now_ms();
        let dt = self.last.elapsed().as_secs_f32().min(0.034);
        self.last = Instant::now();
        self.stay_on_top();
        let changed = self.sync();
        let waiting = self.layers.iter().any(|l| l.pic.is_none() && l.born.elapsed().as_millis() < 200);
        if changed | self.step(dt) | waiting {
            if self.draw().is_err() || self.gpu.lost() {
                // Leaving uncovers the normal screen, which is the safest answer to a lost graphics device.
                log("compositor: graphics device lost, stopping");
                unsafe { PostQuitMessage(3) };
            }
            self.measure(started);
        }
        // Always asks for the next refresh: window pictures arrive without a message.
        true
    }
}

static BEAT: AtomicU64 = AtomicU64::new(0);

/// Ends this program when the loop stops turning, so a hang can never leave a frozen picture on screen.
fn watchdog() {
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(250));
        let beat = BEAT.load(Ordering::Relaxed);
        if beat != 0 && (now_ms() as u64).saturating_sub(beat) > 2000 {
            log("compositor: stopped responding, giving the screen back");
            unsafe {
                let _ = TerminateProcess(GetCurrentProcess(), 5);
            }
        }
    });
}

fn main() {
    ui::win::init();
    std::panic::set_hook(Box::new(|i| log(&format!("compositor crashed: {i}"))));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let secs = args.iter().position(|a| a == "--for").and_then(|i| args.get(i + 1)?.parse().ok());
    let until = secs.map(|s| Instant::now() + Duration::from_secs(s));
    unsafe {
        let _one = CreateMutexW(None, true, w!("Local\\FerroCompositor"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
    }
    watchdog();
    let code = match Compositor::new(args.iter().any(|a| a == "--stats"), until) {
        Ok(c) => ui::win::run(Box::new(c)),
        Err(e) => {
            log(&format!("compositor could not start: {e}"));
            2
        }
    };
    log(&format!("compositor ended with code {code}"));
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_only_what_is_really_covered() {
        let full = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let small = Rect::new(100.0, 100.0, 600.0, 400.0);
        assert_eq!(visible(&[(small, false), (full, true), (small, false), (full, true)], 1920.0, 1080.0), 2);
        assert_eq!(visible(&[(small, true), (full, false), (small, false)], 1920.0, 1080.0), 3);
        assert_eq!(visible(&[(Rect::new(0.0, 0.0, 1920.0, 1040.0), true), (full, true)], 1920.0, 1080.0), 2);
        assert_eq!(visible(&[], 1920.0, 1080.0), 0);
    }

    #[test]
    fn percentiles() {
        let v: Vec<f32> = (1..=101).rev().map(|x| x as f32).collect();
        assert_eq!(percentile(&v, 0.5), 51.0);
        assert_eq!(percentile(&v, 0.95), 96.0);
        assert_eq!(percentile(&[], 0.5), 0.0);
    }
}
