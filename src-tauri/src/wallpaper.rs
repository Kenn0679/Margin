use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, OnceLock};
use std::thread;

use tauri::AppHandle;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{GENERIC_READ, HWND, RECT};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    DesktopWallpaper, IDesktopWallpaper, DESKTOP_WALLPAPER_POSITION, DWPOS_FILL, DWPOS_SPAN,
};

use crate::config::{self, BarEdge, Rgb};
use crate::{logger, monitor};

// shortcut: bar ink follows the wallpaper, not windows dragged under the bar

static WORKER_TX: OnceLock<mpsc::Sender<()>> = OnceLock::new();
static WALLPAPER_WARNED: AtomicBool = AtomicBool::new(false);

fn warn_once(msg: impl AsRef<str>) {
    if !WALLPAPER_WARNED.swap(true, Ordering::SeqCst) {
        logger::warn(msg);
    }
}

struct ComGuard(bool);

impl ComGuard {
    fn init_sta() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct CoTaskPwstr(PWSTR);

impl CoTaskPwstr {
    fn to_string_lossy(&self) -> String {
        if self.0.is_null() {
            return String::new();
        }
        unsafe { self.0.to_string().unwrap_or_default() }
    }
}

impl Drop for CoTaskPwstr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CoTaskMemFree(Some(self.0 .0 as *const c_void));
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct WallpaperSample {
    pub rgb: Rgb,
    pub luminance: f64,
    pub source: String,
}

fn average_bgra_rgb(bgra: &[u8]) -> Rgb {
    let mut sum_r = 0u64;
    let mut sum_g = 0u64;
    let mut sum_b = 0u64;
    let mut count = 0u64;
    for px in bgra.chunks_exact(4) {
        sum_b += px[0] as u64;
        sum_g += px[1] as u64;
        sum_r += px[2] as u64;
        count += 1;
    }
    if count == 0 {
        return Rgb::new(0, 0, 0);
    }
    Rgb::new(
        ((sum_r as f64 / count as f64).round().clamp(0.0, 255.0)) as u8,
        ((sum_g as f64 / count as f64).round().clamp(0.0, 255.0)) as u8,
        ((sum_b as f64 / count as f64).round().clamp(0.0, 255.0)) as u8,
    )
}

fn compute_strip_rect(
    img_w: u32,
    img_h: u32,
    pos: DESKTOP_WALLPAPER_POSITION,
    mon_w: u32,
    mon_h: u32,
    bar_thickness: u32,
    edge: BarEdge,
) -> WICRect {
    if img_w == 0 || img_h == 0 {
        return WICRect {
            X: 0,
            Y: 0,
            Width: 0,
            Height: 0,
        };
    }

    if (pos == DWPOS_FILL || pos == DWPOS_SPAN) && mon_w > 0 && mon_h > 0 {
        let iw = img_w as f64;
        let ih = img_h as f64;
        let mw = mon_w as f64;
        let mh = mon_h as f64;
        let scale = (mw / iw).max(mh / ih);
        let vis_w = (mw / scale).min(iw);
        let vis_h = (mh / scale).min(ih);
        let crop_x = ((iw - vis_w) * 0.5).max(0.0);
        let crop_y = ((ih - vis_h) * 0.5).max(0.0);

        match edge {
            BarEdge::Top => {
                let strip_h = (vis_h * (bar_thickness as f64 / mh)).max(1.0);
                let x = (crop_x.floor() as i32).clamp(0, img_w.saturating_sub(1) as i32);
                let y = (crop_y.floor() as i32).clamp(0, img_h.saturating_sub(1) as i32);
                let w = (vis_w.round() as i32).clamp(1, (img_w as i32 - x).max(1));
                let h = (strip_h.round() as i32).clamp(1, (img_h as i32 - y).max(1));
                WICRect {
                    X: x,
                    Y: y,
                    Width: w,
                    Height: h,
                }
            }
            BarEdge::Bottom => {
                let strip_h = (vis_h * (bar_thickness as f64 / mh)).max(1.0);
                let x = (crop_x.floor() as i32).clamp(0, img_w.saturating_sub(1) as i32);
                let w = (vis_w.round() as i32).clamp(1, (img_w as i32 - x).max(1));
                let vis_bottom = ((crop_y + vis_h).round() as i32).clamp(1, img_h as i32);
                let h = (strip_h.round() as i32).clamp(1, vis_bottom);
                let y = (vis_bottom - h).clamp(0, img_h.saturating_sub(1) as i32);
                WICRect {
                    X: x,
                    Y: y,
                    Width: w,
                    Height: h,
                }
            }
            BarEdge::Left => {
                let strip_w = (vis_w * (bar_thickness as f64 / mw)).max(1.0);
                let x = (crop_x.floor() as i32).clamp(0, img_w.saturating_sub(1) as i32);
                let y = (crop_y.floor() as i32).clamp(0, img_h.saturating_sub(1) as i32);
                let w = (strip_w.round() as i32).clamp(1, (img_w as i32 - x).max(1));
                let h = (vis_h.round() as i32).clamp(1, (img_h as i32 - y).max(1));
                WICRect {
                    X: x,
                    Y: y,
                    Width: w,
                    Height: h,
                }
            }
            BarEdge::Right => {
                let strip_w = (vis_w * (bar_thickness as f64 / mw)).max(1.0);
                let y = (crop_y.floor() as i32).clamp(0, img_h.saturating_sub(1) as i32);
                let h = (vis_h.round() as i32).clamp(1, (img_h as i32 - y).max(1));
                let vis_right = ((crop_x + vis_w).round() as i32).clamp(1, img_w as i32);
                let w = (strip_w.round() as i32).clamp(1, vis_right);
                let x = (vis_right - w).clamp(0, img_w.saturating_sub(1) as i32);
                WICRect {
                    X: x,
                    Y: y,
                    Width: w,
                    Height: h,
                }
            }
        }
    } else {
        match edge {
            BarEdge::Top => {
                let h = ((img_h as f64 * 0.05).round() as i32).clamp(1, img_h as i32);
                WICRect {
                    X: 0,
                    Y: 0,
                    Width: img_w as i32,
                    Height: h,
                }
            }
            BarEdge::Bottom => {
                let h = ((img_h as f64 * 0.05).round() as i32).clamp(1, img_h as i32);
                WICRect {
                    X: 0,
                    Y: img_h as i32 - h,
                    Width: img_w as i32,
                    Height: h,
                }
            }
            BarEdge::Left => {
                let w = ((img_w as f64 * 0.05).round() as i32).clamp(1, img_w as i32);
                WICRect {
                    X: 0,
                    Y: 0,
                    Width: w,
                    Height: img_h as i32,
                }
            }
            BarEdge::Right => {
                let w = ((img_w as f64 * 0.05).round() as i32).clamp(1, img_w as i32);
                WICRect {
                    X: img_w as i32 - w,
                    Y: 0,
                    Width: w,
                    Height: img_h as i32,
                }
            }
        }
    }
}

pub fn sample_image_file(
    path: &Path,
    pos: DESKTOP_WALLPAPER_POSITION,
    mon_w: u32,
    mon_h: u32,
    bar_thickness: u32,
    edge: BarEdge,
) -> Result<Rgb, String> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);

    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory creation failed: {e}"))?;

        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(|e| format!("WIC CreateDecoderFromFilename('{}') failed: {e}", path.display()))?;

        let frame = decoder
            .GetFrame(0)
            .map_err(|e| format!("WIC GetFrame(0) failed: {e}"))?;

        let (mut img_w, mut img_h) = (0u32, 0u32);
        frame
            .GetSize(&mut img_w, &mut img_h)
            .map_err(|e| format!("WIC GetSize failed: {e}"))?;
        if img_w == 0 || img_h == 0 {
            return Err("WIC image has zero dimensions".to_string());
        }

        let rect = compute_strip_rect(img_w, img_h, pos, mon_w, mon_h, bar_thickness, edge);
        if rect.Width <= 0 || rect.Height <= 0 {
            return Err("computed wallpaper strip is empty".to_string());
        }

        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("WIC CreateFormatConverter failed: {e}"))?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("WIC FormatConverter::Initialize failed: {e}"))?;

        let stride = (rect.Width as u32)
            .checked_mul(4)
            .ok_or_else(|| "wallpaper strip stride overflow".to_string())?;
        let byte_len = (stride as usize)
            .checked_mul(rect.Height as usize)
            .ok_or_else(|| "wallpaper strip buffer size overflow".to_string())?;
        let mut buf = vec![0u8; byte_len];
        converter
            .CopyPixels(&rect, stride, &mut buf)
            .map_err(|e| format!("WIC CopyPixels failed: {e}"))?;

        Ok(average_bgra_rgb(&buf))
    }
}

fn find_primary_monitor_id(
    desktop: &IDesktopWallpaper,
    primary_bounds: Option<RECT>,
) -> Result<(CoTaskPwstr, RECT), String> {
    unsafe {
        let count = desktop
            .GetMonitorDevicePathCount()
            .map_err(|e| format!("IDesktopWallpaper::GetMonitorDevicePathCount failed: {e}"))?;
        if count == 0 {
            return Err("IDesktopWallpaper reported 0 monitors".to_string());
        }

        let mut fallback: Option<(CoTaskPwstr, RECT)> = None;
        for i in 0..count {
            let Ok(raw_id) = desktop.GetMonitorDevicePathAt(i) else {
                continue;
            };
            let id = CoTaskPwstr(raw_id);
            let rect = desktop.GetMonitorRECT(PCWSTR(id.0 .0)).unwrap_or_default();

            let matches_primary = match primary_bounds {
                Some(b) => rect == b,
                None => rect.left == 0 && rect.top == 0,
            };
            if matches_primary {
                return Ok((id, rect));
            }
            if fallback.is_none() {
                fallback = Some((id, rect));
            }
        }

        fallback.ok_or_else(|| "no valid monitor device path found".to_string())
    }
}

pub fn sample_primary_wallpaper() -> Result<WallpaperSample, String> {
    let _com = ComGuard::init_sta();

    let primary_info = monitor::resolve_primary_monitor(HWND::default());
    let primary_bounds = primary_info.map(|m| m.bounds);

    let desktop: IDesktopWallpaper = unsafe {
        CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL)
            .map_err(|e| format!("CoCreateInstance(DesktopWallpaper) failed: {e}"))?
    };

    let (mon_id, mon_rect) = find_primary_monitor_id(&desktop, primary_bounds)?;
    let wp_path_raw = unsafe {
        desktop
            .GetWallpaper(PCWSTR(mon_id.0 .0))
            .map_err(|e| format!("IDesktopWallpaper::GetWallpaper failed: {e}"))?
    };
    let wp_path = CoTaskPwstr(wp_path_raw).to_string_lossy();

    if wp_path.trim().is_empty() {
        let colorref = unsafe {
            desktop
                .GetBackgroundColor()
                .map_err(|e| format!("IDesktopWallpaper::GetBackgroundColor failed: {e}"))?
        };
        let r = (colorref.0 & 0xFF) as u8;
        let g = ((colorref.0 >> 8) & 0xFF) as u8;
        let b = ((colorref.0 >> 16) & 0xFF) as u8;
        let rgb = Rgb::new(r, g, b);
        let lum = config::relative_luminance(rgb);
        return Ok(WallpaperSample {
            rgb,
            luminance: lum,
            source: format!("solid {}", rgb.to_hex()),
        });
    }

    let pos = unsafe { desktop.GetPosition().unwrap_or(DWPOS_FILL) };
    let bounds = primary_bounds.unwrap_or(mon_rect);
    let mon_w = (bounds.right - bounds.left).max(1) as u32;
    let mon_h = (bounds.bottom - bounds.top).max(1) as u32;
    let bar_h = primary_info
        .map(|m| m.bar_height_px().max(1) as u32)
        .unwrap_or(monitor::bar_logical_height().round().max(1.0) as u32);

    let edge = monitor::bar_edge();
    let rgb = sample_image_file(Path::new(&wp_path), pos, mon_w, mon_h, bar_h, edge)?;
    let lum = config::relative_luminance(rgb);
    Ok(WallpaperSample {
        rgb,
        luminance: lum,
        source: wp_path,
    })
}

pub fn start_worker(app: AppHandle) {
    let (tx, rx) = mpsc::channel::<()>();
    if WORKER_TX.set(tx).is_err() {
        return;
    }

    let _ = thread::Builder::new()
        .name("margin-wallpaper".to_string())
        .spawn(move || {
            while rx.recv().is_ok() {
                while rx.try_recv().is_ok() {}
                match sample_primary_wallpaper() {
                    Ok(sample) => {
                        logger::info(format!(
                            "wallpaper sampled: avg={} L={:.3} (source={})",
                            sample.rgb.to_hex(),
                            sample.luminance,
                            sample.source
                        ));
                        config::apply_wallpaper_color(&app, sample.rgb);
                    }
                    Err(err) => {
                        warn_once(format!(
                            "wallpaper auto-ink failed (falling back to white + dark halo): {err}"
                        ));
                        config::apply_wallpaper_color(&app, Rgb::new(0, 0, 0));
                    }
                }
            }
        });

    refresh_async();
}

pub fn refresh_async() {
    if let Some(tx) = WORKER_TX.get() {
        let _ = tx.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    /// Writes a minimal uncompressed 24-bit top-down BMP image where pixels along `edge`
    /// within `thickness` px have `edge_rgb` and remaining pixels have `body_rgb`.
    fn write_edge_band_bmp(
        path: &Path,
        width: u32,
        height: u32,
        edge: BarEdge,
        thickness: u32,
        edge_rgb: (u8, u8, u8),
        body_rgb: (u8, u8, u8),
    ) {
        let row_bytes = width * 3;
        let row_stride = (row_bytes + 3) & !3;
        let pixel_size = row_stride * height;
        let file_size = 54 + pixel_size;

        let mut data = Vec::with_capacity(file_size as usize);
        // BITMAPFILEHEADER (14 bytes)
        data.extend_from_slice(b"BM");
        data.extend_from_slice(&file_size.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&54u32.to_le_bytes());

        // BITMAPINFOHEADER (40 bytes); negative height = top-down row order
        data.extend_from_slice(&40u32.to_le_bytes());
        data.extend_from_slice(&(width as i32).to_le_bytes());
        data.extend_from_slice(&(-(height as i32)).to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&24u16.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        data.extend_from_slice(&pixel_size.to_le_bytes());
        data.extend_from_slice(&2835i32.to_le_bytes());
        data.extend_from_slice(&2835i32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());

        let pad = (row_stride - row_bytes) as usize;
        for y in 0..height {
            for x in 0..width {
                let in_strip = match edge {
                    BarEdge::Top => y < thickness,
                    BarEdge::Bottom => y >= height.saturating_sub(thickness),
                    BarEdge::Left => x < thickness,
                    BarEdge::Right => x >= width.saturating_sub(thickness),
                };
                let (r, g, b) = if in_strip { edge_rgb } else { body_rgb };
                data.push(b);
                data.push(g);
                data.push(r);
            }
            data.resize(data.len() + pad, 0);
        }

        fs::write(path, data).expect("write synthetic BMP");
    }

    fn temp_bmp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("margin_test_{}_{}.bmp", std::process::id(), name))
    }

    #[test]
    fn strip_rect_covers_all_four_edges_for_fill_and_fallback() {
        use windows::Win32::UI::Shell::DWPOS_FIT;

        // Exact aspect fit: 200x100 image on 200x100 monitor, 10px bar
        assert_eq!(
            compute_strip_rect(200, 100, DWPOS_FILL, 200, 100, 10, BarEdge::Top),
            WICRect { X: 0, Y: 0, Width: 200, Height: 10 }
        );
        assert_eq!(
            compute_strip_rect(200, 100, DWPOS_FILL, 200, 100, 10, BarEdge::Bottom),
            WICRect { X: 0, Y: 90, Width: 200, Height: 10 }
        );
        assert_eq!(
            compute_strip_rect(200, 100, DWPOS_FILL, 200, 100, 10, BarEdge::Left),
            WICRect { X: 0, Y: 0, Width: 10, Height: 100 }
        );
        assert_eq!(
            compute_strip_rect(200, 100, DWPOS_FILL, 200, 100, 10, BarEdge::Right),
            WICRect { X: 190, Y: 0, Width: 10, Height: 100 }
        );

        // Tall image cropped vertically: 200x200 on 200x100 monitor -> visible y is 50..150
        assert_eq!(
            compute_strip_rect(200, 200, DWPOS_FILL, 200, 100, 10, BarEdge::Top),
            WICRect { X: 0, Y: 50, Width: 200, Height: 10 }
        );
        assert_eq!(
            compute_strip_rect(200, 200, DWPOS_FILL, 200, 100, 10, BarEdge::Bottom),
            WICRect { X: 0, Y: 140, Width: 200, Height: 10 }
        );

        // Wide image cropped horizontally: 400x100 on 200x100 monitor -> visible x is 100..300
        assert_eq!(
            compute_strip_rect(400, 100, DWPOS_FILL, 200, 100, 10, BarEdge::Left),
            WICRect { X: 100, Y: 0, Width: 10, Height: 100 }
        );
        assert_eq!(
            compute_strip_rect(400, 100, DWPOS_FILL, 200, 100, 10, BarEdge::Right),
            WICRect { X: 290, Y: 0, Width: 10, Height: 100 }
        );

        // Non-Fill fallback (5% strip along each edge of 200x100 image)
        assert_eq!(
            compute_strip_rect(200, 100, DWPOS_FIT, 1920, 1080, 38, BarEdge::Top),
            WICRect { X: 0, Y: 0, Width: 200, Height: 5 }
        );
        assert_eq!(
            compute_strip_rect(200, 100, DWPOS_FIT, 1920, 1080, 38, BarEdge::Bottom),
            WICRect { X: 0, Y: 95, Width: 200, Height: 5 }
        );
        assert_eq!(
            compute_strip_rect(200, 100, DWPOS_FIT, 1920, 1080, 38, BarEdge::Left),
            WICRect { X: 0, Y: 0, Width: 10, Height: 100 }
        );
        assert_eq!(
            compute_strip_rect(200, 100, DWPOS_FIT, 1920, 1080, 38, BarEdge::Right),
            WICRect { X: 190, Y: 0, Width: 10, Height: 100 }
        );
    }

    #[test]
    fn average_rgb_and_auto_ink_with_synthetic_white_and_black_strips() {
        let _com = ComGuard::init_sta();

        // 200x100 image matching 200x100 monitor with a 10px bar at each edge.
        for edge in [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right] {
            let white_path = temp_bmp_path(&format!("white_{}", edge.as_str()));
            write_edge_band_bmp(&white_path, 200, 100, edge, 10, (255, 255, 255), (0, 0, 0));
            let white_rgb = sample_image_file(&white_path, DWPOS_FILL, 200, 100, 10, edge)
                .expect("white strip BMP should decode");
            let _ = fs::remove_file(&white_path);

            assert_eq!(white_rgb, Rgb::new(255, 255, 255), "white edge={edge:?}");
            let dark_ink = config::pick_ink(white_rgb);
            assert_eq!(dark_ink, config::AutoInk::Dark);
            assert_eq!(dark_ink.ink(), "#1D1D1F");
            assert_eq!(dark_ink.ink_muted(), "#1D1D1FA6");
            assert_eq!(dark_ink.text_halo(), "0 0 6px #FFFFFFB3");

            let black_path = temp_bmp_path(&format!("black_{}", edge.as_str()));
            write_edge_band_bmp(&black_path, 200, 100, edge, 10, (0, 0, 0), (255, 255, 255));
            let black_rgb = sample_image_file(&black_path, DWPOS_FILL, 200, 100, 10, edge)
                .expect("black strip BMP should decode");
            let _ = fs::remove_file(&black_path);

            assert_eq!(black_rgb, Rgb::new(0, 0, 0), "black edge={edge:?}");
            let light_ink = config::pick_ink(black_rgb);
            assert_eq!(light_ink, config::AutoInk::Light);
            assert_eq!(light_ink.ink(), "#FFFFFF");
            assert_eq!(light_ink.ink_muted(), "#FFFFFFA6");
            assert_eq!(
                light_ink.text_halo(),
                "0 1px 3px #000000B3, 0 0 8px #00000066"
            );
        }
    }
}
