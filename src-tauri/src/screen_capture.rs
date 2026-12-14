use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;

use windows::core::Result;
use windows::Win32::Foundation::{HANDLE, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::ui::{draw::Painter, tokens::{with_alpha, Theme}, window::*, Point, Rect, Size};

const HOTKEY_ID: i32 = 0x4e1a;

thread_local! {
    static SELECTOR: RefCell<Option<(LayeredWindow, crate::rail::DismissHooks)>> = const { RefCell::new(None) };
    static KEY: std::cell::Cell<Option<(u32, u32)>> = const { std::cell::Cell::new(None) };
}

pub fn configure() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT};
    let config = crate::config::current_payload().config;
    let wanted = config.island.tabs.contains(&crate::ui::panel::PanelId::Tools)
        .then(|| crate::config::parse_hotkey(&config.tools.screenshot_hotkey).ok()).flatten();
    let hwnd = crate::app::dispatcher_window();
    if wanted == KEY.get() { return; }
    let previous = KEY.replace(None);
    if previous.is_some() { let _ = unsafe { UnregisterHotKey(hwnd, HOTKEY_ID) }; }
    if let Some((mods, key)) = wanted {
        if unsafe { RegisterHotKey(hwnd, HOTKEY_ID, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, key) }.is_ok() {
            KEY.set(wanted);
        } else {
            crate::logger::warn("Tools: screenshot shortcut unavailable");
        }
    }
}

pub fn key(id: i32, lparam: isize) -> bool {
    if id != HOTKEY_ID { return false; }
    if KEY.get() == Some(((lparam as u32) & 0xf, (lparam as u32) >> 16)) {
        start_region();
    }
    true
}

pub fn cancel() {
    SELECTOR.with(|slot| slot.borrow_mut().take());
}

pub fn start_region() {
    if crate::launcher::game_running() { return; }
    if SELECTOR.with(|s| s.borrow().is_some()) { cancel(); return; }
    let Some(monitor) = crate::edit_mode::target_monitor() else { return };
    let theme = Theme::from_config(&crate::config::current_payload().config);
    let bounds = monitor.bounds;
    let scale = crate::ui::DpiScale::from_dpi(monitor.dpi);
    crate::island::close_tab();
    let Some(graphics) = crate::ui::surface::shared_graphics() else { return };
    let config = WindowConfig {
        title: "Margin region capture".into(), mode: WindowMode::Topmost,
        position_px: POINT { x: bounds.left, y: bounds.top },
        logical_size: Size::new(scale.px_to_dip(bounds.right - bounds.left), scale.px_to_dip(bounds.bottom - bounds.top)),
        dpi: monitor.dpi, visible: true,
    };
    if let Ok(window) = LayeredWindow::create(graphics, config, Selection { bounds, theme, start: None, end: None }) {
        let dismiss = crate::rail::DismissHooks::escape_only(cancel);
        SELECTOR.with(|slot| *slot.borrow_mut() = Some((window, dismiss)));
    }
}

struct Selection { bounds: RECT, theme: Theme, start: Option<Point>, end: Option<Point> }
impl WindowHandler for Selection {
    fn paint(&mut self, painter: &mut Painter<'_>, hits: &mut HitMap, ctx: &mut WindowCtx<'_>) -> Result<()> {
        let full = Rect::from_size(ctx.logical_size.width, ctx.logical_size.height);
        painter.fill_rect(full, with_alpha(self.theme.palette.solid, 0.27))?;
        hits.push_rect(1, full, CursorKind::Arrow);
        if let (Some(a), Some(b)) = (self.start, self.end) {
            let rect = Rect::new(a.x.min(b.x), a.y.min(b.y), (a.x-b.x).abs(), (a.y-b.y).abs());
            painter.stroke_rounded_rect(rect, 0.0, 1.0, self.theme.palette.accent)?;
        }
        Ok(())
    }
    fn on_pointer(&mut self, pointer: PointerEvent, ctx: &mut WindowCtx<'_>) {
        match pointer {
            PointerEvent::MouseDown { pos, .. } => { self.start = Some(pos); self.end = Some(pos); }
            PointerEvent::HoverMove { pos, .. } if self.start.is_some() => self.end = Some(pos),
            PointerEvent::MouseUp { pos, .. } => {
                let Some(start) = self.start.take() else { return };
                let rect = selected_rect(start, pos, self.bounds, ctx.dpi);
                let _ = crate::app::AppHandle.run_on_main_thread(move || {
                    cancel();
                    let _ = unsafe { windows::Win32::Graphics::Dwm::DwmFlush() };
                    if let Some(rect) = rect { save(rect, None); }
                });
            }
            _ => {}
        }
        ctx.request_redraw();
    }
}

fn selected_rect(a: Point, b: Point, bounds: RECT, dpi: crate::ui::DpiScale) -> Option<RECT> {
    // Signed: `dip_to_px` is for sizes and never returns less than one pixel.
    let px = |n: f32| (f64::from(n) * f64::from(dpi.factor())).round() as i32;
    let x = |n| (bounds.left + px(n)).clamp(bounds.left, bounds.right);
    let y = |n| (bounds.top + px(n)).clamp(bounds.top, bounds.bottom);
    let rect = RECT { left: x(a.x.min(b.x)), top: y(a.y.min(b.y)), right: x(a.x.max(b.x)), bottom: y(a.y.max(b.y)) };
    (rect.right - rect.left > 1 && rect.bottom - rect.top > 1).then_some(rect)
}

pub fn screen() {
    if let Some(monitor) = crate::edit_mode::target_monitor() {
        crate::island::close_tab();
        let _ = unsafe { windows::Win32::Graphics::Dwm::DwmFlush() };
        save(monitor.bounds, None);
    }
}

pub fn window() {
    let hwnd = unsafe { GetForegroundWindow() };
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)); }
    if hwnd.is_invalid() || owner == std::process::id() { return; }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
        crate::island::close_tab();
        save(rect, Some(hwnd));
    }
}

fn save(rect: RECT, hwnd: Option<HWND>) {
    if crate::launcher::game_running() { return; }
    let result = pixels(rect, hwnd).and_then(|image| {
        let graphics = crate::ui::surface::shared_graphics()?;
        let dir = crate::config::config_dir().join("screenshots");
        std::fs::create_dir_all(&dir).ok()?;
        let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
        let file: PathBuf = dir.join(format!("margin-{millis}.png"));
        graphics.write_pbgra_png(&file, image.width, image.height, &image.pbgra).ok()?;
        Some(file)
    });
    crate::island::announce(if result.is_some() { "Screenshot saved" } else { "Screenshot unavailable" }.into());
}

fn pixels(rect: RECT, window: Option<HWND>) -> Option<crate::ui::surface::ImageData> {
    let width = rect.right.checked_sub(rect.left)?;
    let height = rect.bottom.checked_sub(rect.top)?;
    if width <= 0 || height <= 0 || width.checked_mul(height)? > 32_000_000 { return None; }
    unsafe {
        let source = GetDC(HWND::default());
        if source.is_invalid() { return None; }
        let target = CreateCompatibleDC(source);
        let mut bits: *mut c_void = std::ptr::null_mut();
        let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0,
            ..BITMAPINFOHEADER::default() }, ..BITMAPINFO::default() };
        let result = CreateDIBSection(source, &info, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0).ok()
            .and_then(|bitmap| {
                let previous = SelectObject(target, bitmap);
                let ok = !previous.is_invalid() && match window {
                    Some(hwnd) => windows::Win32::Storage::Xps::PrintWindow(hwnd, target, windows::Win32::Storage::Xps::PRINT_WINDOW_FLAGS(2)).as_bool(),
                    None => BitBlt(target, 0, 0, width, height, source, rect.left, rect.top, SRCCOPY | CAPTUREBLT).is_ok(),
                };
                let result = if ok && !bits.is_null() {
                    let mut pbgra = std::slice::from_raw_parts(bits.cast::<u8>(), width as usize * height as usize * 4).to_vec();
                    for pixel in pbgra.as_chunks_mut::<4>().0 { pixel[3] = 255; }
                    Some(crate::ui::surface::ImageData { width: width as u32, height: height as u32, pbgra })
                } else { None };
                if !previous.is_invalid() { SelectObject(target, previous); }
                let _ = DeleteObject(bitmap);
                result
            });
        let _ = DeleteDC(target);
        ReleaseDC(HWND::default(), source);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_clamps_on_negative_origin_at_125_percent() {
        let bounds = RECT { left: -1920, top: 0, right: 0, bottom: 1080 };
        let result = selected_rect(Point::new(-10.0, 40.0), Point::new(100.0, 100.0), bounds,
            crate::ui::DpiScale::from_dpi(120)).unwrap();
        assert_eq!((result.left, result.top, result.right, result.bottom),(-1920,50,-1795,125));
    }
}
