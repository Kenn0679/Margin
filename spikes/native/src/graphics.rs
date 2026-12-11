//! Direct2D + DirectWrite graphics context, WOFF2 bundled font loader, monitor/DPI helpers,
//! and premultiplied 32bpp DIB surface backing `UpdateLayeredWindow` and double-buffered `WM_PAINT`.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::rc::Rc;

use windows::core::{w, Interface, Result, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory5, IDWriteFontCollection1, IDWriteFontFallback,
    IDWriteFontFileLoader, IDWriteInMemoryFontFileLoader, IDWriteInlineObject, IDWriteTextFormat,
    IDWriteTextFormat1, IDWriteTextLayout, IDWriteTypography, DWRITE_CONTAINER_TYPE_WOFF2,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_FEATURE, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_PARAGRAPH_ALIGNMENT, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_UNICODE_RANGE, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW,
    MonitorFromPoint, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTOPRIMARY, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

// Bundled WOFF2 font files directly from the Margin repo (`src/fonts.css`).
const INTER_LATIN_400: &[u8] =
    include_bytes!("../../../node_modules/@fontsource/inter/files/inter-latin-400-normal.woff2");
const INTER_LATIN_500: &[u8] =
    include_bytes!("../../../node_modules/@fontsource/inter/files/inter-latin-500-normal.woff2");
const INTER_LATIN_600: &[u8] =
    include_bytes!("../../../node_modules/@fontsource/inter/files/inter-latin-600-normal.woff2");
const INTER_VIET_400: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/inter/files/inter-vietnamese-400-normal.woff2"
);
const INTER_VIET_500: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/inter/files/inter-vietnamese-500-normal.woff2"
);
const INTER_VIET_600: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/inter/files/inter-vietnamese-600-normal.woff2"
);
const JBMONO_LATIN_400: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/jetbrains-mono/files/jetbrains-mono-latin-400-normal.woff2"
);
const JBMONO_VIET_400: &[u8] = include_bytes!(
    "../../../node_modules/@fontsource/jetbrains-mono/files/jetbrains-mono-vietnamese-400-normal.woff2"
);

#[derive(Debug, Clone, Copy)]
pub struct MonitorMetrics {
    pub bounds: RECT,
    pub work: RECT,
    pub dpi: u32,
}

impl MonitorMetrics {
    pub fn scale(&self, dip: f32) -> i32 {
        scale_dip(dip, self.dpi)
    }
}

pub fn scale_dip(dip: f32, dpi: u32) -> i32 {
    ((dip as f64 * dpi.max(1) as f64) / 96.0).round().max(1.0) as i32
}

pub fn monitor_from_point(pt: POINT) -> MonitorMetrics {
    unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
        monitor_metrics(hmon)
    }
}

pub fn primary_monitor() -> MonitorMetrics {
    monitor_from_point(POINT { x: 0, y: 0 })
}

unsafe fn monitor_metrics(hmon: HMONITOR) -> MonitorMetrics {
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let ok = GetMonitorInfoW(hmon, &mut mi).as_bool();
    let (bounds, work) = if ok {
        (mi.rcMonitor, mi.rcWork)
    } else {
        let fallback = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        (fallback, fallback)
    };

    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    let dpi = match GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) {
        Ok(()) if dpi_y > 0 => dpi_y,
        _ => 96,
    };

    MonitorMetrics { bounds, work, dpi }
}

/// Shared Direct2D & DirectWrite factories plus bundled Inter and JetBrains Mono font collections.
pub struct Graphics {
    pub d2d: ID2D1Factory,
    pub dwrite: IDWriteFactory5,
    font_loader: IDWriteInMemoryFontFileLoader,
    latin_collection: IDWriteFontCollection1,
    inter_400_fallback: IDWriteFontFallback,
    inter_500_fallback: IDWriteFontFallback,
    inter_600_fallback: IDWriteFontFallback,
    mono_fallback: IDWriteFontFallback,
    tnum_typography: IDWriteTypography,
}

impl Graphics {
    pub fn new() -> Result<Rc<Self>> {
        unsafe {
            let d2d: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let font_loader = dwrite.CreateInMemoryFontFileLoader()?;
            let loader_base: IDWriteFontFileLoader = font_loader.cast()?;
            dwrite.RegisterFontFileLoader(&loader_base)?;

            // Build two separate collections for the Latin and Vietnamese WOFF2 subsets so
            // DirectWrite does not collide on identical (family, weight) pairs, then bridge
            // them with an IDWriteFontFallback chain: Latin -> Vietnamese -> System fallback.
            let latin_collection = build_woff2_collection(
                &dwrite,
                &font_loader,
                &[
                    INTER_LATIN_400,
                    INTER_LATIN_500,
                    INTER_LATIN_600,
                    JBMONO_LATIN_400,
                ],
            )?;
            let viet_collection = build_woff2_collection(
                &dwrite,
                &font_loader,
                &[
                    INTER_VIET_400,
                    INTER_VIET_500,
                    INTER_VIET_600,
                    JBMONO_VIET_400,
                ],
            )?;

            // `@fontsource/inter` strips OpenType nameID 16, so weights 500 and 600 carry
            // family names "Inter Medium" and "Inter SemiBold" rather than "Inter".
            let inter_400_fallback = build_fallback(&dwrite, &viet_collection, w!("Inter"))?;
            let inter_500_fallback = build_fallback(&dwrite, &viet_collection, w!("Inter Medium"))?;
            let inter_600_fallback =
                build_fallback(&dwrite, &viet_collection, w!("Inter SemiBold"))?;
            let mono_fallback = build_fallback(&dwrite, &viet_collection, w!("JetBrains Mono"))?;

            let tnum_typography = dwrite.CreateTypography()?;
            tnum_typography.AddFontFeature(DWRITE_FONT_FEATURE {
                nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                parameter: 1,
            })?;

            Ok(Rc::new(Self {
                d2d,
                dwrite,
                font_loader,
                latin_collection,
                inter_400_fallback,
                inter_500_fallback,
                inter_600_fallback,
                mono_fallback,
                tnum_typography,
            }))
        }
    }

    pub fn create_dc_render_target(&self) -> Result<ID2D1DCRenderTarget> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        unsafe {
            let rt = self.d2d.CreateDCRenderTarget(&props)?;
            // Grayscale AA is mandatory for clean premultiplied alpha on translucent glass.
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Ok(rt)
        }
    }

    pub fn make_text_format(
        &self,
        mono: bool,
        weight: DWRITE_FONT_WEIGHT,
        size_dip: f32,
        text_align: DWRITE_TEXT_ALIGNMENT,
        para_align: DWRITE_PARAGRAPH_ALIGNMENT,
        ellipsis: bool,
    ) -> Result<IDWriteTextFormat> {
        unsafe {
            let (family, fb) = if mono {
                (w!("JetBrains Mono"), &self.mono_fallback)
            } else if weight.0 >= 600 {
                (w!("Inter SemiBold"), &self.inter_600_fallback)
            } else if weight.0 >= 500 {
                (w!("Inter Medium"), &self.inter_500_fallback)
            } else {
                (w!("Inter"), &self.inter_400_fallback)
            };
            let fmt = self.dwrite.CreateTextFormat(
                family,
                &self.latin_collection,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size_dip,
                w!("en-US"),
            )?;
            fmt.SetTextAlignment(text_align)?;
            fmt.SetParagraphAlignment(para_align)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;

            let fmt1: IDWriteTextFormat1 = fmt.cast()?;
            fmt1.SetFontFallback(fb)?;

            if ellipsis {
                let sign: IDWriteInlineObject = self.dwrite.CreateEllipsisTrimmingSign(&fmt)?;
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                fmt.SetTrimming(&trimming, &sign)?;
            }

            Ok(fmt)
        }
    }

    pub fn create_layout(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        max_w: f32,
        max_h: f32,
        tabular_nums: bool,
    ) -> Result<(IDWriteTextLayout, usize)> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self.dwrite.CreateTextLayout(&wide, fmt, max_w, max_h)?;
            if tabular_nums && !wide.is_empty() {
                layout.SetTypography(
                    &self.tnum_typography,
                    DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: wide.len() as u32,
                    },
                )?;
            }
            Ok((layout, wide.len()))
        }
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        unsafe {
            if let Ok(base) = self.font_loader.cast::<IDWriteFontFileLoader>() {
                let _ = self.dwrite.UnregisterFontFileLoader(&base);
            }
        }
    }
}

unsafe fn build_woff2_collection(
    dwrite: &IDWriteFactory5,
    loader: &IDWriteInMemoryFontFileLoader,
    woff2_blobs: &[&[u8]],
) -> Result<IDWriteFontCollection1> {
    let builder = dwrite.CreateFontSetBuilder()?;
    for blob in woff2_blobs {
        let stream = dwrite.UnpackFontFile(
            DWRITE_CONTAINER_TYPE_WOFF2,
            blob.as_ptr().cast(),
            blob.len() as u32,
        )?;
        let size = stream.GetFileSize()?;
        let mut frag_start: *mut c_void = ptr::null_mut();
        let mut frag_ctx: *mut c_void = ptr::null_mut();
        stream.ReadFileFragment(&mut frag_start, 0, size, &mut frag_ctx)?;
        // Passing `None` as owner instructs DirectWrite to make an internal copy of the font data.
        let font_file = loader.CreateInMemoryFontFileReference(
            dwrite,
            frag_start as *const c_void,
            size as u32,
            None,
        );
        stream.ReleaseFileFragment(frag_ctx);
        builder.AddFontFile(&font_file?)?;
    }
    let font_set = builder.CreateFontSet()?;
    dwrite.CreateFontCollectionFromFontSet(&font_set)
}

unsafe fn build_fallback(
    dwrite: &IDWriteFactory5,
    viet_collection: &IDWriteFontCollection1,
    family: PCWSTR,
) -> Result<IDWriteFontFallback> {
    let builder = dwrite.CreateFontFallbackBuilder()?;
    // Try our bundled Vietnamese subset across BMP/SMP before falling through to system fonts
    // (Segoe UI / Consolas / CJK / emoji).
    let ranges = [DWRITE_UNICODE_RANGE {
        first: 0x0080,
        last: 0x10_FFFF,
    }];
    let targets = [family.as_ptr()];
    builder.AddMapping(
        &ranges,
        &targets,
        viet_collection,
        PCWSTR::null(),
        PCWSTR::null(),
        1.0,
    )?;
    let sys_fallback = dwrite.GetSystemFontFallback()?;
    builder.AddMappings(&sys_fallback)?;
    builder.CreateFontFallback()
}

/// Top-down 32bpp premultiplied BGRA DIB + memory DC + `ID2D1DCRenderTarget`.
///
/// Used both for `UpdateLayeredWindow` (clock card, island pill) and flicker-free `BitBlt`
/// presentation (input test window).
pub struct DibSurface {
    rt: ID2D1DCRenderTarget,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    width_px: i32,
    height_px: i32,
    dpi: u32,
}

impl DibSurface {
    pub fn new(gfx: &Graphics, width_px: i32, height_px: i32, dpi: u32) -> Result<Self> {
        let rt = gfx.create_dc_render_target()?;
        let mem_dc = unsafe { CreateCompatibleDC(HDC::default()) };
        let mut surface = Self {
            rt,
            mem_dc,
            bitmap: HBITMAP::default(),
            old_obj: HGDIOBJ::default(),
            width_px: 0,
            height_px: 0,
            dpi,
        };
        surface.resize(width_px, height_px, dpi)?;
        Ok(surface)
    }

    pub fn resize(&mut self, width_px: i32, height_px: i32, dpi: u32) -> Result<()> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        self.dpi = dpi.max(96);

        if w == self.width_px && h == self.height_px && !self.bitmap.0.is_null() {
            unsafe {
                self.rt.SetDpi(self.dpi as f32, self.dpi as f32);
            }
            return Ok(());
        }

        unsafe {
            self.release_bitmap();
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // negative = top-down DIB matching Direct2D coordinates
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
            self.width_px = w;
            self.height_px = h;
            self.rt.SetDpi(self.dpi as f32, self.dpi as f32);
        }
        Ok(())
    }

    pub fn render<F>(&self, clear: D2D1_COLOR_F, draw: F) -> Result<()>
    where
        F: FnOnce(&ID2D1DCRenderTarget) -> Result<()>,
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
            let draw_res = draw(&self.rt);
            let end_res = self.rt.EndDraw(None, None);
            draw_res?;
            end_res
        }
    }

    /// Commits the DIB surface to a `WS_EX_LAYERED` window using per-pixel premultiplied alpha.
    /// Transparent pixels (`alpha == 0`) are natively click-through in Win32 with zero CPU cost.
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

    /// Blits the rendered DIB onto a `WM_PAINT` HDC for standard overlapped windows.
    pub fn blit_to(&self, dst_dc: HDC) {
        unsafe {
            let _ = BitBlt(
                dst_dc,
                0,
                0,
                self.width_px,
                self.height_px,
                self.mem_dc,
                0,
                0,
                SRCCOPY,
            );
        }
    }

    unsafe fn release_bitmap(&mut self) {
        if !self.bitmap.0.is_null() {
            SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(self.bitmap);
            self.bitmap = HBITMAP::default();
            self.old_obj = HGDIOBJ::default();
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
