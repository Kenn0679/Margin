//! Shared Direct2D / DirectWrite / WIC graphics context and premultiplied 32bpp DIB surface
//! backing both per-pixel transparent `UpdateLayeredWindow` windows and offscreen PNG export.

use std::cell::RefCell;
use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::rc::Rc;

use windows::core::{Interface, Result, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, D2DERR_RECREATE_TARGET, GENERIC_WRITE, HWND, POINT, RECT, RPC_E_CHANGED_MODE, SIZE,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1RenderTarget,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory5, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, SRCCOPY, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

use crate::ui::draw::Painter;
use crate::ui::fonts::FontBank;
use crate::ui::DpiScale;

const MAX_DECODE_PIXELS: u64 = 100_000_000;

pub(crate) fn decode_wic_image(wic: &IWICImagingFactory, encoded: &[u8]) -> Result<ImageData> {
    unsafe {
        let stream = wic.CreateStream()?;
        stream.InitializeFromMemory(encoded)?;
        let decoder = wic.CreateDecoderFromStream(
            &stream,
            ptr::null(),
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = decoder.GetFrame(0)?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h)?;
        // The header picks the allocation; a small crafted file must not abort the process.
        if u64::from(w) * u64::from(h) > MAX_DECODE_PIXELS {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_OUTOFMEMORY));
        }

        let converter = wic.CreateFormatConverter()?;
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;

        let stride = w.saturating_mul(4);
        let mut pbgra = vec![0u8; (stride as usize).saturating_mul(h as usize)];
        converter.CopyPixels(ptr::null(), stride, &mut pbgra)?;
        Ok(ImageData {
            width: w,
            height: h,
            pbgra,
        })
    }
}

/// CPU-side premultiplied BGRA32 bitmap decoded via WIC or constructed from raw pixels.
/// Kept off-GPU so render-target recreation after `D2DERR_RECREATE_TARGET` never loses images.
#[derive(Debug, Clone)]
pub struct ImageData {
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA32 bytes (`width * height * 4`).
    pub pbgra: Vec<u8>,
}

impl ImageData {
    #[cfg(test)]
    /// Creates `ImageData` from straight-alpha RGBA32 bytes (`width * height * 4`).
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<Self> {
        let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if rgba.len() != expected || width == 0 || height == 0 {
            return None;
        }
        let mut pbgra = vec![0u8; expected];
        for (src, dst) in rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(pbgra.as_chunks_mut::<4>().0.iter_mut())
        {
            let a = src[3] as u16;
            dst[0] = ((src[2] as u16 * a + 127) / 255) as u8;
            dst[1] = ((src[1] as u16 * a + 127) / 255) as u8;
            dst[2] = ((src[0] as u16 * a + 127) / 255) as u8;
            dst[3] = src[3];
        }
        Some(Self {
            width,
            height,
            pbgra,
        })
    }
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Shared Direct2D, DirectWrite, WIC factories and bundled `FontBank`.
/// Single-threaded UI context; hold in an `Rc<Graphics>` across windows on the UI thread.
pub struct Graphics {
    pub d2d: ID2D1Factory,
    pub fonts: FontBank,
    wic: IWICImagingFactory,
    // Must be declared last so COM stays initialized until all COM interface fields above drop.
    _com: ComGuard,
}

impl Graphics {
    pub fn new() -> Result<Rc<Self>> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let com_guard = if hr.is_ok() {
                ComGuard(true)
            } else if hr == RPC_E_CHANGED_MODE {
                ComGuard(false)
            } else {
                return Err(hr.into());
            };

            let d2d: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let fonts = FontBank::new(dwrite.clone())?;
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            Ok(Rc::new(Self {
                d2d,
                fonts,
                wic,
                _com: com_guard,
            }))
        }
    }

    pub fn create_dc_render_target(&self, dpi: u32) -> Result<ID2D1DCRenderTarget> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi.max(96) as f32,
            dpiY: dpi.max(96) as f32,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        unsafe {
            let rt = self.d2d.CreateDCRenderTarget(&props)?;
            // Grayscale AA is required for clean premultiplied alpha on translucent glass surfaces.
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Ok(rt)
        }
    }

    /// Decodes encoded raster bytes (PNG, JPEG, BMP, GIF, ICO, WebP) into premultiplied BGRA32.
    pub fn decode_image(&self, encoded: &[u8]) -> Result<ImageData> {
        decode_wic_image(&self.wic, encoded)
    }

    pub fn write_jpeg(&self, path: &Path, image: &ImageData) -> Result<()> {
        use windows::Win32::Graphics::Imaging::{GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, WICBitmapEncoderNoCache};
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let pixels: Vec<u8> = image.pbgra.as_chunks::<4>().0.iter()
            .flat_map(|p| [p[0].saturating_add(255 - p[3]), p[1].saturating_add(255 - p[3]), p[2].saturating_add(255 - p[3])])
            .collect();
        unsafe {
            let stream = self.wic.CreateStream()?;
            stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), GENERIC_WRITE.0)?;
            let encoder = self.wic.CreateEncoder(&GUID_ContainerFormatJpeg, ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            encoder.CreateNewFrame(&mut frame, ptr::null_mut())?;
            let frame = frame.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
            frame.Initialize(None)?;
            frame.SetSize(image.width, image.height)?;
            let mut format = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut format)?;
            frame.WritePixels(image.height, image.width * 3, &pixels)?;
            frame.Commit()?;
            encoder.Commit()
        }
    }

    /// Encodes a premultiplied BGRA32 buffer as a standard straight-alpha PNG file via WIC.
    pub fn write_pbgra_png(
        &self,
        path: &Path,
        width: u32,
        height: u32,
        pbgra: &[u8],
    ) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let straight_bgra = unpremultiply_bgra(pbgra);
        let wide_path: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            let stream = self.wic.CreateStream()?;
            stream.InitializeFromFilename(PCWSTR(wide_path.as_ptr()), GENERIC_WRITE.0)?;

            let encoder = self.wic.CreateEncoder(&GUID_ContainerFormatPng, ptr::null())?;
            encoder.Initialize(&stream, windows::Win32::Graphics::Imaging::WICBitmapEncoderNoCache)?;

            let mut frame = None;
            encoder.CreateNewFrame(&mut frame, ptr::null_mut())?;
            let frame = frame.expect("WIC CreateNewFrame returned Ok without frame");
            frame.Initialize(None)?;
            frame.SetSize(width, height)?;
            let mut fmt = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut fmt)?;

            let stride = width * 4;
            frame.WritePixels(height, stride, &straight_bgra)?;
            frame.Commit()?;
            encoder.Commit()?;
        }
        Ok(())
    }
}

/// Converts premultiplied BGRA32 into straight-alpha BGRA32 for PNG encoding.
pub(crate) fn unpremultiply_bgra(pbgra: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; pbgra.len()];
    for (src, dst) in pbgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = src[3];
        if a == 0 {
            dst.copy_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            dst.copy_from_slice(src);
        } else {
            let a_u32 = a as u32;
            dst[0] = ((src[0] as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;
            dst[1] = ((src[1] as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;
            dst[2] = ((src[2] as u32 * 255 + a_u32 / 2) / a_u32).min(255) as u8;
            dst[3] = a;
        }
    }
    out
}

thread_local! {
    static SHARED_GFX: RefCell<Option<Rc<Graphics>>> = const { RefCell::new(None) };
}

pub(crate) fn release_shared_graphics() {
    drop(SHARED_GFX.with(RefCell::take));
}

/// Returns the main-thread-local shared Direct2D/DirectWrite/WIC `Graphics` context,
/// initializing it once across all native UI surfaces (bar, tooltip, island).
pub(crate) fn shared_graphics() -> Option<Rc<Graphics>> {
    SHARED_GFX.with(|slot| {
        if let Some(gfx) = slot.borrow().as_ref() {
            return Some(gfx.clone());
        }
        match Graphics::new() {
            Ok(gfx) => {
                *slot.borrow_mut() = Some(gfx.clone());
                Some(gfx)
            }
            Err(e) => {
                crate::logger::error(format!(
                    "ui: failed to initialize Direct2D/DirectWrite Graphics: {e}"
                ));
                None
            }
        }
    })
}

/// Top-down 32bpp premultiplied BGRA DIB + memory DC + `ID2D1DCRenderTarget`.
///
/// The same `DibSurface` + [`Painter`] drives both live `UpdateLayeredWindow` windows and
/// headless offscreen PNG rendering, guaranteeing pixel-identical output.
pub struct DibSurface {
    gfx: Rc<Graphics>,
    rt: ID2D1DCRenderTarget,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    width_px: i32,
    height_px: i32,
    scale: DpiScale,
}

impl DibSurface {
    pub fn new(gfx: Rc<Graphics>, width_dip: f32, height_dip: f32, dpi: u32) -> Result<Self> {
        let scale = DpiScale::from_dpi(dpi);
        let rt = gfx.create_dc_render_target(scale.dpi())?;
        let mem_dc = unsafe { CreateCompatibleDC(HDC::default()) };
        let mut surface = Self {
            gfx,
            rt,
            mem_dc,
            bitmap: HBITMAP::default(),
            old_obj: HGDIOBJ::default(),
            bits: ptr::null_mut(),
            width_px: 0,
            height_px: 0,
            scale,
        };
        surface.resize_dip(width_dip, height_dip, scale.dpi())?;
        Ok(surface)
    }

    pub fn new_px(gfx: Rc<Graphics>, width_px: i32, height_px: i32, dpi: u32) -> Result<Self> {
        let scale = DpiScale::from_dpi(dpi);
        let rt = gfx.create_dc_render_target(scale.dpi())?;
        let mem_dc = unsafe { CreateCompatibleDC(HDC::default()) };
        let mut surface = Self {
            gfx,
            rt,
            mem_dc,
            bitmap: HBITMAP::default(),
            old_obj: HGDIOBJ::default(),
            bits: ptr::null_mut(),
            width_px: 0,
            height_px: 0,
            scale,
        };
        surface.resize_px(width_px, height_px, scale.dpi())?;
        Ok(surface)
    }

    #[cfg(test)]
    pub fn width_px(&self) -> i32 {
        self.width_px
    }

    #[cfg(test)]
    pub fn height_px(&self) -> i32 {
        self.height_px
    }

    pub fn resize_dip(&mut self, width_dip: f32, height_dip: f32, dpi: u32) -> Result<()> {
        let scale = DpiScale::from_dpi(dpi);
        self.resize_px(
            scale.dip_to_px(width_dip),
            scale.dip_to_px(height_dip),
            scale.dpi(),
        )
    }

    pub fn resize_px(&mut self, width_px: i32, height_px: i32, dpi: u32) -> Result<()> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        self.scale = DpiScale::from_dpi(dpi);

        if w == self.width_px && h == self.height_px && !self.bitmap.0.is_null() {
            unsafe {
                self.rt
                    .SetDpi(self.scale.dpi() as f32, self.scale.dpi() as f32);
            }
            return Ok(());
        }

        unsafe {
            self.release_bitmap();
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down DIB matching Direct2D coordinates
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = CreateDIBSection(self.mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old_obj = SelectObject(self.mem_dc, bitmap);
            self.bitmap = bitmap;
            self.old_obj = old_obj;
            self.bits = bits.cast::<u8>();
            self.width_px = w;
            self.height_px = h;
            self.rt
                .SetDpi(self.scale.dpi() as f32, self.scale.dpi() as f32);
        }
        Ok(())
    }

    /// Recreates the underlying `ID2D1DCRenderTarget` after a `D2DERR_RECREATE_TARGET` device loss.
    pub fn recreate_target(&mut self) -> Result<()> {
        self.rt = self.gfx.create_dc_render_target(self.scale.dpi())?;
        Ok(())
    }

    /// Renders a frame onto the DIB surface, transparently recovering once from device loss
    /// (`D2DERR_RECREATE_TARGET`).
    pub fn render<F>(&mut self, clear: D2D1_COLOR_F, mut draw: F) -> Result<()>
    where
        F: FnMut(&mut Painter<'_>) -> Result<()>,
    {
        for attempt in 0..2 {
            let res = self.render_once(clear, &mut draw);
            match res {
                Ok(()) => return Ok(()),
                Err(e) if attempt == 0 && e.code() == D2DERR_RECREATE_TARGET => {
                    self.recreate_target()?;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn render_once<F>(&self, clear: D2D1_COLOR_F, draw: &mut F) -> Result<()>
    where
        F: FnMut(&mut Painter<'_>) -> Result<()>,
    {
        let rc = RECT {
            left: 0,
            top: 0,
            right: self.width_px,
            bottom: self.height_px,
        };
        unsafe {
            self.rt.BindDC(self.mem_dc, &rc)?;
            self.rt.BeginDraw();
            self.rt.Clear(Some(&clear));
            let base_rt: ID2D1RenderTarget = self.rt.cast()?;
            let mut painter = Painter::new(&base_rt, &self.gfx, self.scale);
            let draw_res = draw(&mut painter);
            let end_res = self.rt.EndDraw(None, None);
            // If EndDraw reports device loss, surface that error so `render` can recreate and retry.
            end_res?;
            draw_res
        }
    }

    /// Commits the DIB surface to a `WS_EX_LAYERED` window using per-pixel premultiplied alpha.
    pub fn present_layered(&self, hwnd: HWND, pos: Option<POINT>) -> Result<()> {
        let size = SIZE {
            cx: self.width_px,
            cy: self.height_px,
        };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                HDC::default(),
                pos.as_ref().map(|p| p as *const POINT),
                Some(&size),
                self.mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
    }

    /// Copies the rendered surface onto an ordinary (opaque) window DC at `(x, y)`.
    /// Only meant for frames cleared to an opaque colour; alpha is ignored.
    pub fn blit_to(&self, hdc: HDC, x: i32, y: i32) -> Result<()> {
        unsafe {
            BitBlt(
                hdc,
                x,
                y,
                self.width_px,
                self.height_px,
                self.mem_dc,
                0,
                0,
                SRCCOPY,
            )
        }
    }

    #[cfg(test)]
    /// Returns a slice of the rendered premultiplied BGRA32 pixels (`width_px * height_px * 4`).
    pub fn pixels_pbgra(&self) -> &[u8] {
        if self.bits.is_null() || self.width_px <= 0 || self.height_px <= 0 {
            return &[];
        }
        let len = (self.width_px as usize) * (self.height_px as usize) * 4;
        unsafe { std::slice::from_raw_parts(self.bits, len) }
    }

    #[cfg(test)]
    /// Saves the currently rendered surface to a standard PNG file.
    pub fn save_png(&self, path: &Path) -> Result<()> {
        self.gfx.write_pbgra_png(
            path,
            self.width_px as u32,
            self.height_px as u32,
            self.pixels_pbgra(),
        )
    }

    #[cfg(test)]
    /// Convenience helper: renders `draw` offscreen at `(width_dip, height_dip, dpi)` and writes PNG.
    pub fn render_to_png<F>(
        gfx: Rc<Graphics>,
        width_dip: f32,
        height_dip: f32,
        dpi: u32,
        clear: D2D1_COLOR_F,
        path: &Path,
        draw: F,
    ) -> Result<()>
    where
        F: FnMut(&mut Painter<'_>) -> Result<()>,
    {
        let mut surface = Self::new(gfx, width_dip, height_dip, dpi)?;
        surface.render(clear, draw)?;
        surface.save_png(path)
    }

    unsafe fn release_bitmap(&mut self) {
        if !self.bitmap.0.is_null() {
            SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(self.bitmap);
            self.bitmap = HBITMAP::default();
            self.old_obj = HGDIOBJ::default();
            self.bits = ptr::null_mut();
        }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            self.release_bitmap();
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tokens::{rgb, TRANSPARENT};
    use crate::ui::Rect;

    #[test]
    fn device_loss_recreate_target_still_renders_clean_pixels() {
        let gfx = Graphics::new().unwrap();
        let mut surf = DibSurface::new(gfx, 40.0, 20.0, 96).unwrap();
        surf.render(TRANSPARENT, |p| {
            p.fill_rect(Rect::new(4.0, 4.0, 10.0, 10.0), rgb(0xE0, 0x40, 0x2F))
        })
        .unwrap();
        let before = surf.pixels_pbgra().to_vec();

        surf.recreate_target().unwrap();
        surf.render(TRANSPARENT, |p| {
            p.fill_rect(Rect::new(4.0, 4.0, 10.0, 10.0), rgb(0xE0, 0x40, 0x2F))
        })
        .unwrap();
        assert_eq!(surf.pixels_pbgra(), before.as_slice());
        // Check a painted pixel at (8, 8) is opaque red (#E0402F in BGRA = [0x2F, 0x40, 0xE0, 0xFF]).
        let idx = (8 * 40 + 8) * 4;
        assert_eq!(&before[idx..idx + 4], &[0x2F, 0x40, 0xE0, 0xFF]);
        // Check an unpainted pixel at (0, 0) has alpha == 0.
        assert_eq!(before[3], 0);
    }

    #[test]
    fn unpremultiply_restores_straight_rgb_for_translucent_glass() {
        // Glass dark: rgb(18, 18, 18) at alpha 0.72 -> alpha byte 184, premul channel ~13
        let pbgra = [13u8, 13, 13, 184];
        let straight = unpremultiply_bgra(&pbgra);
        assert_eq!(straight[3], 184);
        assert!((straight[0] as i32 - 18).abs() <= 1);
    }
}
