use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use windows::core::{Error, Result};
use windows::Win32::Foundation::{E_FAIL, RECT};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use crate::config::{WallpaperSection, WallpaperSource};
use crate::ui::surface::{decode_wic_image, ImageData};

pub(super) const MAX_BYTES: usize = 24 * 1024 * 1024;
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(super) struct Record {
    pub attempt_day: Option<u64>,
    pub image: Option<String>,
    pub attribution: String,
}

pub(super) fn dir() -> PathBuf { crate::config::config_dir().join("wallpapers") }
fn name(display: &str, source: WallpaperSource, section: WallpaperSection) -> String {
    let key = format!("{}-{}", source.as_str(), section.as_str());
    if display.is_empty() { key } else { format!("{display}-{key}") }
}
fn state_path(display: &str, source: WallpaperSource, section: WallpaperSection) -> PathBuf {
    dir().join(format!("{}.json", name(display, source, section)))
}
pub(super) fn load(display: &str, source: WallpaperSource, section: WallpaperSection) -> std::result::Result<Record, String> {
    crate::kept::load(&state_path(display, source, section))
}
pub(super) fn save(display: &str, source: WallpaperSource, section: WallpaperSection, record: &Record) -> std::result::Result<(), String> {
    crate::kept::save(&state_path(display, source, section), record)
}

fn current_in(dir: &Path, record: &Record) -> Option<PathBuf> {
    let name = record.image.as_deref()?;
    if !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)) { return None; }
    let path = dir.join(name);
    path.is_file().then_some(path)
}

pub(super) fn current(record: &Record) -> Option<PathBuf> { current_in(&dir(), record) }

fn write_store_at(
    dir: &Path,
    state_file: &Path,
    file: String,
    bytes: &[u8],
    caption: String,
) -> std::result::Result<PathBuf, String> {
    let record: Record = crate::kept::load(state_file)?;
    let previous = current_in(dir, &record);
    let path = dir.join(&file);
    crate::kept::write_bytes_atomic(&path, bytes)?;
    let next = Record { image: Some(file), attribution: caption, ..record };
    if let Err(error) = crate::kept::save(state_file, &next) {
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    if let Some(previous) = previous.filter(|previous| *previous != path) {
        let _ = std::fs::remove_file(previous);
    }
    Ok(path)
}

pub(super) fn store(display: &str, source: WallpaperSource, section: WallpaperSection, bytes: &[u8], caption: String)
    -> std::result::Result<PathBuf, String>
{
    let factory: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
        .map_err(|_| "Image decoding is unavailable".to_owned())?;
    decode_wic_image(&factory, bytes).map_err(|_| "Provider returned an invalid image".to_owned())?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_millis());
    let file = format!("{}-{now}.img", name(display, source, section));
    write_store_at(&dir(), &state_path(display, source, section), file, bytes, caption)
}

fn crop(source: (u32, u32), display: (u32, u32)) -> WICRect {
    let (sw, sh) = (u64::from(source.0), u64::from(source.1));
    let (dw, dh) = (u64::from(display.0).max(1), u64::from(display.1).max(1));
    let (w, h) = if sw * dh > sh * dw { ((sh * dw / dh).max(1), sh) }
        else { (sw, (sw * dh / dw).max(1)) };
    WICRect { X: ((sw - w) / 2) as i32, Y: ((sh - h) / 2) as i32, Width: w as i32, Height: h as i32 }
}

pub(super) fn raster(path: &Path, desktop: RECT, monitors: &[RECT]) -> Result<ImageData> {
    let width = (desktop.right - desktop.left).max(1) as u32;
    let height = (desktop.bottom - desktop.top).max(1) as u32;
    if u64::from(width) * u64::from(height) > 34_000_000
        || std::fs::metadata(path).map_or(true, |file| file.len() > MAX_BYTES as u64) {
        return Err(Error::from(E_FAIL));
    }
    let bytes = std::fs::read(path).map_err(|_| Error::from(E_FAIL))?;
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let image = decode_wic_image(&factory, &bytes)?;
        let source = factory.CreateBitmapFromMemory(image.width, image.height, &GUID_WICPixelFormat32bppPBGRA,
            image.width * 4, &image.pbgra)?;
        let mut output = vec![0; width as usize * height as usize * 4];
        for screen in monitors {
            let w = (screen.right - screen.left).max(1) as u32;
            let h = (screen.bottom - screen.top).max(1) as u32;
            let x = (screen.left - desktop.left).max(0) as usize;
            let y = (screen.top - desktop.top).max(0) as usize;
            let clip = factory.CreateBitmapClipper()?;
            clip.Initialize(&source, &crop((image.width, image.height), (w, h)))?;
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&clip, w, h, WICBitmapInterpolationModeFant)?;
            let mut pixels = vec![0; w as usize * h as usize * 4];
            scaler.CopyPixels(std::ptr::null(), w * 4, &mut pixels)?;
            for (line, input) in pixels.chunks_exact(w as usize * 4).enumerate() {
                let at = ((y + line) * width as usize + x) * 4;
                if let Some(slice) = output.get_mut(at..at + input.len()) { slice.copy_from_slice(input); }
            }
        }
        for pixel in output.as_chunks_mut::<4>().0 { pixel[3] = 255; }
        Ok(ImageData { width, height, pbgra: output })
    }
}

/// A glass pane samples this image in screen coordinates, so preserve the display's
/// crop even when making a smaller GPU backdrop. Decode through WIC's windowed
/// pipeline so we do not also allocate a full-size CPU desktop composite.
pub(super) fn raster_glass(path: &Path, display: RECT) -> Result<ImageData> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::GENERIC_READ;

    let width = (display.right - display.left).max(1) as u32;
    let height = (display.bottom - display.top).max(1) as u32;
    let max_edge = width.max(height);
    let width_out = if max_edge > 1280 { (width * 1280 / max_edge).max(1) } else { width };
    let height_out = if max_edge > 1280 { (height * 1280 / max_edge).max(1) } else { height };
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromFilename(PCWSTR(name.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let (mut source_w, mut source_h) = (0, 0);
        frame.GetSize(&mut source_w, &mut source_h)?;
        if source_w == 0 || source_h == 0 || u64::from(source_w) * u64::from(source_h) > 8_500_000 {
            return Err(E_FAIL.into());
        }
        let clip = factory.CreateBitmapClipper()?;
        clip.Initialize(&frame, &crop((source_w, source_h), (width, height)))?;
        let scale = factory.CreateBitmapScaler()?;
        scale.Initialize(&clip, width_out, height_out, WICBitmapInterpolationModeFant)?;
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &scale, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None,
            0.0, WICBitmapPaletteTypeCustom,
        )?;
        let mut pbgra = vec![0; (width_out * height_out * 4) as usize];
        converter.CopyPixels(std::ptr::null(), width_out * 4, &mut pbgra)?;
        Ok(ImageData { width: width_out, height: height_out, pbgra })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crop_centres_portrait_and_ultrawide_displays() {
        let portrait = crop((1920, 1080), (1080,1920));
        assert_eq!((portrait.X, portrait.Width, portrait.Height), (656,607,1080));
        let wide = crop((1920,1080), (2560,720));
        assert_eq!((wide.Y, wide.Width, wide.Height), (270,1920,540));
    }

    #[test]
    fn locked_cache_record_is_not_overwritten_by_store() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("margin-wp-cache-a1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let state_file = dir.join("DISPLAY1-wallhaven-daily.json");
        let existing = Record {
            attempt_day: Some(5),
            image: Some("old.img".into()),
            attribution: "Old".into(),
        };
        crate::kept::save(&state_file, &existing).unwrap();
        std::fs::write(dir.join("old.img"), b"old").unwrap();

        let lock = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&state_file).unwrap();
        assert!(write_store_at(&dir, &state_file, "new.img".into(), b"new", "New".into()).is_err());
        assert!(!dir.join("new.img").exists());
        assert!(dir.join("old.img").exists());
        drop(lock);

        assert_eq!(crate::kept::load::<Record>(&state_file).unwrap(), existing);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
