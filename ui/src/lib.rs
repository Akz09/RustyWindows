//! Shared UI layer for the Ferro shell.
#![allow(clippy::missing_safety_doc)]
pub mod gfx;
pub mod icons;
pub mod os;
pub mod win;

pub use windows;
pub use windows_registry as registry;

#[cfg(test)]
mod tests {
    use crate::gfx::*;

    #[test]
    fn spring_settles_at_any_frame_rate() {
        for fps in [15.0, 30.0, 75.0, 240.0] {
            let mut s = Spring::bouncy(0.0);
            s.to(1.0);
            let mut n = 0;
            while s.step(1.0 / fps) {
                n += 1;
                assert!(n < 2000, "never settled at {fps} fps");
                assert!(s.v.abs() < 2.0, "unstable at {fps} fps");
            }
            assert_eq!(s.v, 1.0);
        }
    }

    #[test]
    fn offscreen_pixels_round_trip() {
        let g = Gpu::new().unwrap();
        let b = g
            .offscreen(8, 8, |c| c.fill(Rect::new(0.0, 0.0, 8.0, 8.0), 0.0, rgba(0x3366cc, 1.0)))
            .unwrap();
        let (w, h, px) = g.read_back(&b).unwrap();
        assert_eq!((w, h), (8, 8));
        assert_eq!(&px[4 * 27..4 * 27 + 4], &[0xcc, 0x66, 0x33, 0xff]);
    }
}
