//! Icons and thumbnails, extracted on a worker thread so the UI never waits on disk.
use crate::gfx::{Bitmap, Gpu};
use crate::win::WM_WAKE;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

fn wic() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

fn pull(f: &IWICImagingFactory, src: &IWICBitmapSource) -> Result<Pixels> {
    unsafe {
        let conv = f.CreateFormatConverter()?;
        conv.Initialize(
            src,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let (mut w, mut h) = (0, 0);
        conv.GetSize(&mut w, &mut h)?;
        let mut data = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut data)?;
        Ok(Pixels { w, h, data })
    }
}

pub fn from_hicon(icon: HICON) -> Result<Pixels> {
    unsafe {
        let f = wic()?;
        let b: IWICBitmapSource = f.CreateBitmapFromHICON(icon)?.cast()?;
        pull(&f, &b)
    }
}

/// Decodes an image file scaled so it covers `w` x `h`.
pub fn load_cover(path: &str, w: u32, h: u32) -> Result<Pixels> {
    unsafe {
        let f = wic()?;
        let dec = f.CreateDecoderFromFilename(
            &HSTRING::from(path),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = dec.GetFrame(0)?;
        let (mut iw, mut ih) = (0, 0);
        frame.GetSize(&mut iw, &mut ih)?;
        if iw == 0 || ih == 0 {
            return Err(E_FAIL.into());
        }
        let k = (w as f64 / iw as f64).max(h as f64 / ih as f64);
        let (sw, sh) = ((iw as f64 * k).round().max(1.0) as u32, (ih as f64 * k).round().max(1.0) as u32);
        let sc = f.CreateBitmapScaler()?;
        sc.Initialize(&frame, sw, sh, WICBitmapInterpolationModeFant)?;
        pull(&f, &sc.cast()?)
    }
}

pub fn save_png(path: &str, w: u32, h: u32, bgra: &[u8]) -> Result<()> {
    unsafe {
        let f = wic()?;
        let stream = f.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(path), GENERIC_WRITE.0)?;
        let enc = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(|| Error::from(E_FAIL))?;
        frame.Initialize(None)?;
        frame.SetSize(w, h)?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt)?;
        frame.WritePixels(h, w * 4, bgra)?;
        frame.Commit()?;
        enc.Commit()
    }
}

/// Key forms: a parsing name (path or `shell:AppsFolder\id`), `thumb:<path>`, or `ext:<ext>|<path>`.
fn extract(f: &IWICImagingFactory, key: &str) -> Result<Pixels> {
    let (path, size, flags) = if let Some(p) = key.strip_prefix("thumb:") {
        (p, 192, SIIGBF_RESIZETOFIT)
    } else if let Some(p) = key.strip_prefix("ext:") {
        (p.split_once('|').map_or(p, |x| x.1), 96, SIIGBF_ICONONLY)
    } else {
        (key, 96, SIIGBF_ICONONLY)
    };
    unsafe {
        let item: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        let hbmp = item.GetImage(SIZE { cx: size, cy: size }, flags)?;
        let out = f
            .CreateBitmapFromHBITMAP(hbmp, Default::default(), WICBitmapUsePremultipliedAlpha)
            .and_then(|b| pull(f, &b.cast()?));
        let _ = DeleteObject(hbmp.into());
        out
    }
}

fn cache_key(key: &str) -> &str {
    if key.starts_with("ext:") {
        key.split_once('|').map_or(key, |x| x.0)
    } else {
        key
    }
}

pub struct Icons {
    tx: Sender<String>,
    rx: Receiver<(String, Option<Pixels>)>,
    map: HashMap<String, Option<Bitmap>>,
}

impl Icons {
    /// `notify` gets a WM_WAKE whenever an icon is ready.
    pub fn new(notify: HWND) -> Self {
        let (tx, jobs) = channel::<String>();
        let (done, rx) = channel();
        let hwnd = notify.0 as isize;
        std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let Ok(f) = wic() else { return };
            for key in jobs {
                let px = extract(&f, &key).ok();
                if done.send((cache_key(&key).to_string(), px)).is_err() {
                    return;
                }
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0));
            }
        });
        Self { tx, rx, map: HashMap::new() }
    }

    /// Returns the icon if it is ready, and asks for it otherwise.
    pub fn get(&mut self, key: &str) -> Option<Bitmap> {
        let ck = cache_key(key);
        if let Some(b) = self.map.get(ck) {
            return b.clone();
        }
        self.map.insert(ck.to_string(), None);
        let _ = self.tx.send(key.to_string());
        None
    }

    pub fn poll(&mut self, gpu: &Gpu) -> bool {
        let mut any = false;
        while let Ok((key, px)) = self.rx.try_recv() {
            if let Some(b) = px.and_then(|p| gpu.upload(p.w, p.h, &p.data).ok()) {
                self.map.insert(key, Some(b));
                any = true;
            }
        }
        any
    }

    /// Forget everything, for example after the GPU device was replaced.
    pub fn reset(&mut self) {
        self.map.clear();
    }

    /// Drops thumbnails, which are large and only useful in the folder they came from.
    pub fn drop_thumbs(&mut self) {
        self.map.retain(|k, _| !k.starts_with("thumb:"));
    }
}
