//! Window overview. DWM keeps compositing the screen; it also lends out live GPU copies of any window
//! (thumbnails), and moving those is all the overview does. No pixels are captured or copied by us, and
//! if this code fails the worst case is an overview that does not open.
use crate::sys::{h, Win};
use ui::gfx::Rect;
use ui::windows::Win32::Foundation::*;
use ui::windows::Win32::Graphics::Dwm::*;
use ui::windows::Win32::UI::WindowsAndMessaging::*;

pub struct Item {
    pub win: Win,
    thumb: isize,
    /// Where the window really is, and its slot in the overview; physical pixels in the host window.
    from: Rect,
    pub to: Rect,
}

#[derive(Default)]
pub struct Overview {
    /// Sits above the overview's own drawing and holds nothing but thumbnails.
    host: Option<HWND>,
    pub items: Vec<Item>,
}

/// Packs windows of the given sizes into rows that fill `area`, all at one scale, never enlarged.
pub fn pack(sizes: &[(f32, f32)], area: Rect, gap: f32, label: f32) -> Vec<Rect> {
    let mut best: (f32, Vec<Rect>) = (0.0, vec![]);
    for rows in 1..=sizes.len() {
        let per = sizes.len().div_ceil(rows);
        let lines: Vec<&[(f32, f32)]> = sizes.chunks(per).collect();
        let widest = lines
            .iter()
            .map(|l| (area.w - gap * (l.len() as f32 - 1.0)).max(1.0) / l.iter().map(|s| s.0).sum::<f32>().max(1.0))
            .fold(f32::MAX, f32::min);
        let tall: f32 = lines.iter().map(|l| l.iter().map(|s| s.1).fold(0.0, f32::max)).sum();
        let room = area.h - (gap + label) * lines.len() as f32 + gap;
        let k = widest.min(room.max(1.0) / tall.max(1.0)).min(1.0);
        if k <= best.0 {
            continue;
        }
        let mut out = vec![];
        let used = tall * k + (gap + label) * lines.len() as f32 - gap;
        let mut y = area.y + (area.h - used).max(0.0) / 2.0;
        for l in &lines {
            let high = l.iter().map(|s| s.1).fold(0.0, f32::max) * k;
            let wide = l.iter().map(|s| s.0 * k).sum::<f32>() + gap * (l.len() as f32 - 1.0);
            let mut x = area.x + (area.w - wide) / 2.0;
            for s in *l {
                out.push(Rect::new(x, y + (high - s.1 * k) / 2.0, s.0 * k, s.1 * k));
                x += s.0 * k + gap;
            }
            y += high + label + gap;
        }
        best = (k, out);
    }
    best.1
}

fn lerp(a: Rect, b: Rect, t: f32) -> Rect {
    let m = |x: f32, y: f32| x + (y - x) * t;
    Rect::new(m(a.x, b.x), m(a.y, b.y), m(a.w, b.w), m(a.h, b.h))
}

impl Overview {
    /// Collects the open windows and registers a live thumbnail for each. False when there is nothing to show.
    pub fn begin(&mut self, owner: HWND, bounds: RECT, wins: Vec<Win>, k: f32) -> bool {
        self.end();
        let host = match self.host {
            Some(w) => w,
            None => {
                let w = ui::win::create(&ui::win::WindowSpec {
                    class: "FerroThumbs",
                    title: "",
                    // Transparent to the mouse: clicks land on the overview underneath.
                    ex: WS_EX_NOREDIRECTIONBITMAP
                        | WS_EX_TOOLWINDOW
                        | WS_EX_TOPMOST
                        | WS_EX_NOACTIVATE
                        | WS_EX_LAYERED
                        | WS_EX_TRANSPARENT,
                    style: WS_POPUP,
                    flags: ui::win::NO_ACTIVATE,
                    rect: bounds,
                    owner: Some(owner),
                });
                let Ok(w) = w else { return false };
                self.host = Some(w);
                w
            }
        };
        let (w, hh) = ((bounds.right - bounds.left) as f32, (bounds.bottom - bounds.top) as f32);
        for win in wins {
            unsafe {
                if IsIconic(h(win.hwnd)).as_bool() {
                    continue;
                }
                let Ok(thumb) = DwmRegisterThumbnail(host, h(win.hwnd)) else { continue };
                let mut r = RECT::default();
                let attr = DWMWA_EXTENDED_FRAME_BOUNDS;
                let size = size_of::<RECT>() as u32;
                if DwmGetWindowAttribute(h(win.hwnd), attr, &mut r as *mut _ as *mut _, size).is_err() {
                    let _ = GetWindowRect(h(win.hwnd), &mut r);
                }
                let from = Rect::new(
                    (r.left - bounds.left) as f32,
                    (r.top - bounds.top) as f32,
                    (r.right - r.left).max(1) as f32,
                    (r.bottom - r.top).max(1) as f32,
                );
                self.items.push(Item { win, thumb, from, to: from });
            }
        }
        if self.items.is_empty() {
            return false;
        }
        let area = Rect::new(0.0, 0.0, w, hh).inset(44.0 * k);
        let sizes: Vec<_> = self.items.iter().map(|i| (i.from.w, i.from.h)).collect();
        for (i, r) in pack(&sizes, area, 30.0 * k, 34.0 * k).into_iter().enumerate() {
            self.items[i].to = r;
        }
        self.place(0.0);
        unsafe {
            let (x, y) = (bounds.left, bounds.top);
            let _ = SetWindowPos(host, Some(HWND_TOPMOST), x, y, w as i32, hh as i32, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        true
    }

    /// `t` runs from 0 (windows where they really are) to 1 (laid out).
    pub fn place(&self, t: f32) {
        for i in &self.items {
            let r = lerp(i.from, i.to, t);
            let p = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                rcDestination: RECT {
                    left: r.x.round() as i32,
                    top: r.y.round() as i32,
                    right: (r.x + r.w).round() as i32,
                    bottom: (r.y + r.h).round() as i32,
                },
                opacity: 255,
                fVisible: true.into(),
                ..Default::default()
            };
            unsafe {
                let _ = DwmUpdateThumbnailProperties(i.thumb, &p);
            }
        }
    }

    pub fn end(&mut self) {
        for i in self.items.drain(..) {
            unsafe {
                let _ = DwmUnregisterThumbnail(i.thumb);
            }
        }
        if let Some(w) = self.host {
            unsafe {
                let _ = ShowWindow(w, SW_HIDE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packing_fits_without_overlap() {
        let area = Rect::new(40.0, 40.0, 1840.0, 940.0);
        for n in 1..=30 {
            let sizes: Vec<_> = (0..n).map(|i| (600.0 + (i * 137 % 1300) as f32, 400.0 + (i * 91 % 600) as f32)).collect();
            let v = pack(&sizes, area, 30.0, 34.0);
            assert_eq!(v.len(), n);
            for (i, a) in v.iter().enumerate() {
                assert!(a.x >= area.x - 1.0 && a.x + a.w <= area.x + area.w + 1.0, "{n} windows: too wide");
                assert!(a.y >= area.y - 1.0 && a.y + a.h <= area.y + area.h + 1.0, "{n} windows: too tall");
                assert!(((a.w / a.h) - sizes[i].0 / sizes[i].1).abs() < 0.01, "proportions kept");
                assert!(a.w <= sizes[i].0 + 0.1, "never enlarged");
                for b in &v[i + 1..] {
                    let apart = a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
                    assert!(apart, "{n} windows: overlap");
                }
            }
        }
        assert!(pack(&[], area, 30.0, 34.0).is_empty());
    }
}
