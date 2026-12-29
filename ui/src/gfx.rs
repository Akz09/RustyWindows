//! GPU drawing: Direct3D 11 -> Direct2D -> flip-model swap chain -> DirectComposition.
use std::cell::RefCell;
use std::collections::HashMap;
use windows::core::*;
use windows::Graphics::DirectX::Direct3D11::{IDirect3DDevice, IDirect3DSurface};
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows_numerics::{Matrix3x2, Vector2};

pub type Color = D2D1_COLOR_F;
pub type Bitmap = ID2D1Bitmap1;

/// 0xRRGGBB plus alpha.
pub const fn rgba(hex: u32, a: f32) -> Color {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 255) as f32 / 255.0,
        g: ((hex >> 8) & 255) as f32 / 255.0,
        b: (hex & 255) as f32 / 255.0,
        a,
    }
}

pub fn alpha(c: Color, a: f32) -> Color {
    D2D1_COLOR_F { a: c.a * a, ..c }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    pub fn inset(&self, d: f32) -> Self {
        Self::new(self.x + d, self.y + d, self.w - 2.0 * d, self.h - 2.0 * d)
    }
    pub fn shift(&self, dx: f32, dy: f32) -> Self {
        Self::new(self.x + dx, self.y + dy, self.w, self.h)
    }
    /// Square of `s` centred in this rect.
    pub fn center(&self, s: f32) -> Self {
        Self::new(self.x + (self.w - s) / 2.0, self.y + (self.h - s) / 2.0, s, s)
    }
    pub fn scaled(&self, k: f32) -> Self {
        let (w, h) = (self.w * k, self.h * k);
        Self::new(self.x + (self.w - w) / 2.0, self.y + (self.h - h) / 2.0, w, h)
    }
    pub fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }
}

/// Damped spring; the only animation primitive in the shell.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub v: f32,
    pub target: f32,
    vel: f32,
    k: f32,
    d: f32,
}

impl Spring {
    pub fn new(v: f32) -> Self {
        Self { v, target: v, vel: 0.0, k: 420.0, d: 34.0 }
    }
    /// A looser spring that overshoots slightly.
    pub fn bouncy(v: f32) -> Self {
        Self { v, target: v, vel: 0.0, k: 380.0, d: 24.0 }
    }
    pub fn to(&mut self, t: f32) {
        self.target = t;
    }
    pub fn snap(&mut self, t: f32) {
        self.v = t;
        self.target = t;
        self.vel = 0.0;
    }
    pub fn kick(&mut self, vel: f32) {
        self.vel += vel;
    }
    /// Advances and returns true while still moving. Substeps keep it stable at low frame rates.
    pub fn step(&mut self, dt: f32) -> bool {
        if self.v == self.target && self.vel == 0.0 {
            return false;
        }
        let n = (dt / 0.004).ceil().max(1.0);
        let h = dt / n;
        for _ in 0..n as i32 {
            let a = (self.target - self.v) * self.k - self.vel * self.d;
            self.vel += a * h;
            self.v += self.vel * h;
        }
        if (self.v - self.target).abs() < 0.0015 && self.vel.abs() < 0.02 {
            self.snap(self.target);
            return false;
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy)]
pub struct Font {
    pub size: f32,
    pub weight: i32,
    pub align: Align,
    pub icon: bool,
    /// Allows wrapping onto more lines, aligned to the top.
    pub wrap: bool,
}

impl Font {
    pub const fn new(size: f32) -> Self {
        Self { size, weight: 400, align: Align::Left, icon: false, wrap: false }
    }
    pub const fn icon(size: f32) -> Self {
        Self { size, weight: 400, align: Align::Center, icon: true, wrap: false }
    }
    pub const fn bold(mut self) -> Self {
        self.weight = 600;
        self
    }
    pub const fn center(mut self) -> Self {
        self.align = Align::Center;
        self
    }
    pub const fn right(mut self) -> Self {
        self.align = Align::Right;
        self
    }
    pub const fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }
}

type FormatKey = (u32, i32, Align, bool, bool);

pub struct Gpu {
    d3d: ID3D11Device,
    dxgi: IDXGIDevice,
    d2d: ID2D1Device,
    pub dwrite: IDWriteFactory,
    dcomp: IDCompositionDevice,
    formats: RefCell<HashMap<FormatKey, IDWriteTextFormat>>,
    /// False when Windows only offers a software adapter.
    pub hardware: bool,
    pub adapter: String,
}

impl Gpu {
    pub fn new() -> Result<Self> {
        unsafe {
            let mut d3d: Option<ID3D11Device> = None;
            for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
                let r = D3D11CreateDevice(
                    None,
                    kind,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d3d),
                    None,
                    None,
                );
                if r.is_ok() && d3d.is_some() {
                    break;
                }
            }
            let d3d = d3d.ok_or_else(|| Error::from(E_FAIL))?;
            let dxgi: IDXGIDevice = d3d.cast()?;
            let desc = dxgi.GetAdapter()?.GetDesc()?;
            let len = desc.Description.iter().position(|c| *c == 0).unwrap_or(128);
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            Ok(Self {
                d2d: factory.CreateDevice(&dxgi)?,
                dwrite: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
                dcomp: DCompositionCreateDevice(&dxgi)?,
                // 0x1414:0x8c is Microsoft Basic Render Driver (WARP).
                hardware: !(desc.VendorId == 0x1414 && desc.DeviceId == 0x8c),
                adapter: String::from_utf16_lossy(&desc.Description[..len]),
                formats: RefCell::default(),
                dxgi,
                d3d,
            })
        }
    }

    /// The same device, as the WinRT capture API wants to see it.
    pub fn winrt(&self) -> Result<IDirect3DDevice> {
        unsafe {
            // Capture touches the device from threads of its own.
            let _ = self.d3d.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            CreateDirect3D11DeviceFromDXGIDevice(&self.dxgi)?.cast()
        }
    }

    /// Lets Direct2D draw from a captured picture without copying it.
    pub fn wrap(&self, ctx: &ID2D1DeviceContext, s: &IDirect3DSurface) -> Result<Bitmap> {
        unsafe {
            let dxgi: IDXGISurface = s.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()?;
            ctx.CreateBitmapFromDxgiSurface(&dxgi, Some(&props(D2D1_BITMAP_OPTIONS_NONE)))
        }
    }

    pub fn lost(&self) -> bool {
        unsafe { self.d3d.GetDeviceRemovedReason().is_err() }
    }

    pub fn context(&self) -> Result<ID2D1DeviceContext> {
        unsafe {
            let c = self.d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            // ClearType needs an opaque target; every surface here can be translucent.
            c.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Ok(c)
        }
    }

    pub fn format(&self, f: Font) -> Result<IDWriteTextFormat> {
        let key = (f.size.to_bits(), f.weight, f.align, f.icon, f.wrap);
        if let Some(t) = self.formats.borrow().get(&key) {
            return Ok(t.clone());
        }
        unsafe {
            let family = if f.icon {
                w!("Segoe Fluent Icons")
            } else if f.size >= 20.0 {
                w!("Segoe UI Variable Display")
            } else {
                w!("Segoe UI Variable Text")
            };
            let t = self.dwrite.CreateTextFormat(
                family,
                None,
                DWRITE_FONT_WEIGHT(f.weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                f.size,
                w!("en-us"),
            )?;
            t.SetTextAlignment(match f.align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            if f.wrap {
                t.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
            } else {
                t.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                t.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            }
            if !f.icon {
                let sign = self.dwrite.CreateEllipsisTrimmingSign(&t)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
                t.SetTrimming(&trim, &sign)?;
            }
            self.formats.borrow_mut().insert(key, t.clone());
            Ok(t)
        }
    }

    pub fn measure(&self, s: &str, f: Font) -> f32 {
        let go = || -> Result<f32> {
            unsafe {
                let u: Vec<u16> = s.encode_utf16().collect();
                let layout = self.dwrite.CreateTextLayout(&u, &self.format(f)?, 10000.0, 100.0)?;
                let mut m = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut m)?;
                Ok(m.widthIncludingTrailingWhitespace)
            }
        };
        go().unwrap_or(0.0)
    }

    /// Uploads premultiplied BGRA pixels.
    pub fn upload(&self, w: u32, h: u32, data: &[u8]) -> Result<Bitmap> {
        if w == 0 || h == 0 || data.len() < (w * h * 4) as usize {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            self.context()?.CreateBitmap(
                D2D_SIZE_U { width: w, height: h },
                Some(data.as_ptr() as *const _),
                w * 4,
                &props(D2D1_BITMAP_OPTIONS_NONE),
            )
        }
    }

    /// Draws into a new bitmap of `w` x `h` pixels.
    pub fn offscreen(&self, w: u32, h: u32, f: impl FnOnce(&Canvas)) -> Result<Bitmap> {
        unsafe {
            let ctx = self.context()?;
            let bmp = ctx.CreateBitmap(
                D2D_SIZE_U { width: w.max(1), height: h.max(1) },
                None,
                0,
                &props(D2D1_BITMAP_OPTIONS_TARGET),
            )?;
            ctx.SetTarget(&bmp);
            ctx.BeginDraw();
            let c = Canvas::new(self, &ctx)?;
            c.clear(rgba(0, 0.0));
            f(&c);
            ctx.EndDraw(None, None)?;
            ctx.SetTarget(None);
            Ok(bmp)
        }
    }

    pub fn blurred(&self, src: &Bitmap, w: u32, h: u32, radius: f32) -> Result<Bitmap> {
        self.offscreen(w, h, |c| unsafe {
            let go = || -> Result<()> {
                let fx = c.ctx.CreateEffect(&CLSID_D2D1GaussianBlur)?;
                fx.SetInput(0, src, true);
                fx.SetValue(
                    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                    D2D1_PROPERTY_TYPE_FLOAT,
                    &radius.to_ne_bytes(),
                )?;
                fx.SetValue(
                    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
                    D2D1_PROPERTY_TYPE_ENUM,
                    &(D2D1_BORDER_MODE_HARD.0 as u32).to_ne_bytes(),
                )?;
                c.ctx.DrawImage(
                    &fx.GetOutput()?,
                    None,
                    None,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    D2D1_COMPOSITE_MODE_SOURCE_OVER,
                );
                Ok(())
            };
            let _ = go();
        })
    }

    /// Reads a bitmap back to the CPU as BGRA rows.
    pub fn read_back(&self, src: &Bitmap) -> Result<(u32, u32, Vec<u8>)> {
        unsafe {
            let size = src.GetPixelSize();
            let staging = self.context()?.CreateBitmap(
                size,
                None,
                0,
                &props(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW),
            )?;
            staging.CopyFromBitmap(None, src, None)?;
            let map = staging.Map(D2D1_MAP_OPTIONS_READ)?;
            let row = (size.width * 4) as usize;
            let mut out = Vec::with_capacity(row * size.height as usize);
            for y in 0..size.height as usize {
                out.extend_from_slice(std::slice::from_raw_parts(map.bits.add(y * map.pitch as usize), row));
            }
            staging.Unmap()?;
            Ok((size.width, size.height, out))
        }
    }
}

fn props(options: D2D1_BITMAP_OPTIONS) -> D2D1_BITMAP_PROPERTIES1 {
    D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: options,
        ..Default::default()
    }
}

/// Drawing helpers over a Direct2D context. Coordinates are DIPs.
pub struct Canvas<'a> {
    pub gpu: &'a Gpu,
    pub ctx: &'a ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
}

impl<'a> Canvas<'a> {
    pub fn new(gpu: &'a Gpu, ctx: &'a ID2D1DeviceContext) -> Result<Self> {
        let brush = unsafe { ctx.CreateSolidColorBrush(&rgba(0, 1.0), None)? };
        Ok(Self { gpu, ctx, brush })
    }
    fn ink(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&c) };
        &self.brush
    }
    pub fn clear(&self, c: Color) {
        unsafe { self.ctx.Clear(Some(&c)) }
    }
    pub fn fill(&self, r: Rect, radius: f32, c: Color) {
        if c.a <= 0.0 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        unsafe { self.ctx.FillRoundedRectangle(&round(r, radius), self.ink(c)) }
    }
    pub fn stroke(&self, r: Rect, radius: f32, width: f32, c: Color) {
        unsafe { self.ctx.DrawRoundedRectangle(&round(r.inset(width / 2.0), radius), self.ink(c), width, None) }
    }
    pub fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Color) {
        unsafe {
            self.ctx.DrawLine(Vector2 { x: x0, y: y0 }, Vector2 { x: x1, y: y1 }, self.ink(c), width, None)
        }
    }
    /// Soft shadow from stacked translucent outlines; cheap enough for every frame.
    pub fn shadow(&self, r: Rect, radius: f32, size: f32, strength: f32) {
        let n = 8;
        for i in 0..n {
            let t = i as f32 / n as f32;
            let grow = size * (1.0 - t);
            let q = Rect::new(r.x - grow, r.y - grow * 0.6 + size * 0.2, r.w + 2.0 * grow, r.h + 1.6 * grow);
            self.fill(q, radius + grow, rgba(0, strength / n as f32));
        }
    }
    pub fn text(&self, s: &str, r: Rect, f: Font, c: Color) {
        if s.is_empty() || r.w <= 0.0 || c.a <= 0.0 {
            return;
        }
        let Ok(format) = self.gpu.format(f) else { return };
        let u: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.ctx.DrawText(
                &u,
                &format,
                &r.d2d(),
                self.ink(c),
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        }
    }
    pub fn glyph(&self, code: u32, r: Rect, size: f32, c: Color) {
        let s = char::from_u32(code).unwrap_or(' ').to_string();
        self.text(&s, r, Font::icon(size), c);
    }
    pub fn image(&self, b: &Bitmap, r: Rect, opacity: f32) {
        unsafe {
            self.ctx.DrawBitmap(
                b,
                Some(&r.d2d()),
                opacity,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                None,
                None,
            )
        }
    }
    /// Fits an image inside `r`, keeping its proportions.
    pub fn image_fit(&self, b: &Bitmap, r: Rect, opacity: f32) {
        let s = unsafe { b.GetSize() };
        if s.width <= 0.0 || s.height <= 0.0 {
            return;
        }
        let k = (r.w / s.width).min(r.h / s.height);
        let (w, h) = (s.width * k, s.height * k);
        self.image(b, Rect::new(r.x + (r.w - w) / 2.0, r.y + (r.h - h) / 2.0, w, h), opacity);
    }
    /// Fills a rounded shape with an image that covers `span`, so blurred wallpaper lines up behind panels.
    pub fn image_window(&self, b: &Bitmap, shape: Rect, radius: f32, span: Rect, opacity: f32) {
        unsafe {
            let s = b.GetSize();
            let go = || -> Result<()> {
                let brush = self.ctx.CreateBitmapBrush(b, None, None)?;
                brush.SetTransform(&Matrix3x2 {
                    m11: span.w / s.width,
                    m12: 0.0,
                    m21: 0.0,
                    m22: span.h / s.height,
                    m31: span.x,
                    m32: span.y,
                });
                brush.SetOpacity(opacity);
                self.ctx.FillRoundedRectangle(&round(shape, radius), &brush);
                Ok(())
            };
            let _ = go();
        }
    }
    pub fn gradient(&self, r: Rect, radius: f32, from: (f32, f32), to: (f32, f32), stops: &[(f32, Color)]) {
        unsafe {
            let go = || -> Result<()> {
                let st: Vec<D2D1_GRADIENT_STOP> =
                    stops.iter().map(|(p, c)| D2D1_GRADIENT_STOP { position: *p, color: *c }).collect();
                let base: ID2D1RenderTarget = self.ctx.cast()?;
                let coll = base.CreateGradientStopCollection(&st, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                let b = self.ctx.CreateLinearGradientBrush(
                    &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: Vector2 { x: from.0, y: from.1 },
                        endPoint: Vector2 { x: to.0, y: to.1 },
                    },
                    None,
                    &coll,
                )?;
                self.ctx.FillRoundedRectangle(&round(r, radius), &b);
                Ok(())
            };
            let _ = go();
        }
    }
    /// Draws `f` as one unit: scaled around `pivot`, moved down by `dy`, faded to `opacity`.
    pub fn group(&self, scale: f32, pivot: (f32, f32), dy: f32, opacity: f32, f: impl FnOnce()) {
        unsafe {
            let mut old = Matrix3x2::default();
            self.ctx.GetTransform(&mut old);
            self.ctx.SetTransform(&Matrix3x2 {
                m11: scale,
                m12: 0.0,
                m21: 0.0,
                m22: scale,
                m31: pivot.0 * (1.0 - scale),
                m32: pivot.1 * (1.0 - scale) + dy,
            });
            let layer = opacity < 0.999;
            if layer {
                let big = D2D_RECT_F { left: -1e6, top: -1e6, right: 1e6, bottom: 1e6 };
                let p = D2D1_LAYER_PARAMETERS1 {
                    contentBounds: big,
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_ALIASED,
                    maskTransform: Matrix3x2 { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, m31: 0.0, m32: 0.0 },
                    opacity: opacity.clamp(0.0, 1.0),
                    ..Default::default()
                };
                self.ctx.PushLayer(&p, None);
            }
            f();
            if layer {
                self.ctx.PopLayer();
            }
            self.ctx.SetTransform(&old);
        }
    }
    /// Slants what `f` draws; `top` is the height that stays in place.
    pub fn lean(&self, amount: f32, top: f32, f: impl FnOnce()) {
        if amount.abs() < 0.0005 {
            return f();
        }
        unsafe {
            let mut old = Matrix3x2::default();
            self.ctx.GetTransform(&mut old);
            // x' = x + amount * (y - top), followed by the transform already in place.
            let x = -amount * top;
            self.ctx.SetTransform(&Matrix3x2 {
                m11: old.m11,
                m12: old.m12,
                m21: amount * old.m11 + old.m21,
                m22: amount * old.m12 + old.m22,
                m31: x * old.m11 + old.m31,
                m32: x * old.m12 + old.m32,
            });
            f();
            self.ctx.SetTransform(&old);
        }
    }
    /// Erases a rounded area, so whatever is behind the window shows.
    pub fn punch(&self, r: Rect, radius: f32) {
        unsafe {
            self.ctx.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            self.ctx.FillRoundedRectangle(&round(r, radius), self.ink(rgba(0, 0.0)));
            self.ctx.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
        }
    }
    pub fn clip(&self, r: Rect, f: impl FnOnce()) {
        unsafe {
            self.ctx.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            f();
            self.ctx.PopAxisAlignedClip();
        }
    }
}

fn round(r: Rect, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius }
}

/// A window's swap chain, composited with per-pixel alpha.
pub struct Surface {
    ctx: ID2D1DeviceContext,
    swap: IDXGISwapChain1,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    pub w: u32,
    pub h: u32,
    pub dpi: f32,
}

impl Surface {
    pub fn new(gpu: &Gpu, hwnd: HWND, w: u32, h: u32, dpi: f32) -> Result<Self> {
        unsafe {
            let (w, h) = (w.max(1), h.max(1));
            let dxgi: IDXGIFactory2 = gpu.dxgi.GetAdapter()?.GetParent()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let swap = dxgi.CreateSwapChainForComposition(&gpu.d3d, &desc, None)?;
            let target = gpu.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = gpu.dcomp.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            gpu.dcomp.Commit()?;
            let s = Self { ctx: gpu.context()?, swap, _target: target, _visual: visual, w, h, dpi };
            s.bind()?;
            Ok(s)
        }
    }

    fn bind(&self) -> Result<()> {
        unsafe {
            let back: IDXGISurface = self.swap.GetBuffer(0)?;
            let p = props(D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW);
            let bmp = self.ctx.CreateBitmapFromDxgiSurface(&back, Some(&p))?;
            self.ctx.SetTarget(&bmp);
            self.ctx.SetDpi(self.dpi, self.dpi);
            Ok(())
        }
    }

    pub fn resize(&mut self, w: u32, h: u32, dpi: f32) -> Result<()> {
        let (w, h) = (w.max(1), h.max(1));
        if (w, h) == (self.w, self.h) && dpi == self.dpi {
            return Ok(());
        }
        unsafe {
            self.ctx.SetTarget(None);
            self.swap.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
        }
        (self.w, self.h, self.dpi) = (w, h, dpi);
        self.bind()
    }

    /// Size in DIPs.
    pub fn size(&self) -> (f32, f32) {
        (self.w as f32 * 96.0 / self.dpi, self.h as f32 * 96.0 / self.dpi)
    }

    pub fn draw(&self, gpu: &Gpu, f: impl FnOnce(&Canvas)) -> Result<()> {
        unsafe {
            self.ctx.BeginDraw();
            let c = Canvas::new(gpu, &self.ctx)?;
            c.clear(rgba(0, 0.0));
            f(&c);
            self.ctx.EndDraw(None, None)?;
            // The loop paces itself on DwmFlush, so several surfaces can animate at full rate.
            self.swap.Present(0, DXGI_PRESENT(0)).ok()
        }
    }
}
