//! Dock window previews: live DWM thumbnails of an app's windows in a small popup above its icon.
//!
//! The popup and its 120 ms leave-check timer exist only while a preview is open; closing it
//! unregisters every thumbnail and destroys the window, so a closed preview costs nothing.
//! Behaviour modelled on PixelPerch's taskbar previews (MIT, (c) Rover1218), written natively.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Once;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, CreateRoundRectRgn, EndPaint, InvalidateRect, SetWindowRgn, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, KillTimer, RegisterClassExW, SetTimer,
    SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE, SW_SHOWNOACTIVATE, WM_DESTROY, WM_LBUTTONUP, WM_MBUTTONUP,
    WM_MOUSEMOVE, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::ui::fonts::{TextOptions, VertAlign};
use crate::ui::surface::{shared_graphics, DibSurface};
use crate::ui::tokens::Theme;
use crate::ui::{DpiScale, Rect, Size};

const CLASS: PCWSTR = w!("MarginDockPreview");
const LEAVE_TIMER: usize = 1;
/// How often the pointer is checked against the preview while it is open.
const LEAVE_MS: u32 = 120;

const PAD: f32 = 8.0;
const THUMB_W: f32 = 192.0;
const THUMB_H: f32 = 116.0;
const TITLE_H: f32 = 20.0;
const CELL_GAP: f32 = 4.0;
const RADIUS: f32 = 12.0;
/// Space between the popup and the Dock pill.
pub const ANCHOR_GAP: f32 = 6.0;
const MAX_COLUMNS: usize = 4;
pub const MAX_WINDOWS: usize = 8;

/// One window's cell: the whole card, its thumbnail area and its title row (DIP, popup-relative).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    pub card: Rect,
    pub thumb: Rect,
    pub title: Rect,
}

/// The grid of `count` cells (at most [`MAX_WINDOWS`], in rows of up to four) and its total size.
pub fn grid(count: usize) -> (Vec<Cell>, Size) {
    let count = count.clamp(0, MAX_WINDOWS);
    let columns = count.clamp(1, MAX_COLUMNS);
    let rows = count.div_ceil(columns).max(1);
    let (card_w, card_h) = (THUMB_W + 2.0 * CELL_GAP, THUMB_H + TITLE_H + 3.0 * CELL_GAP);
    let cells = (0..count)
        .map(|i| {
            let (col, row) = (i % columns, i / columns);
            let card = Rect::new(PAD + col as f32 * card_w, PAD + row as f32 * card_h, card_w, card_h);
            Cell {
                card,
                thumb: Rect::new(card.x + CELL_GAP, card.y + CELL_GAP, THUMB_W, THUMB_H),
                title: Rect::new(card.x + CELL_GAP, card.y + 2.0 * CELL_GAP + THUMB_H, THUMB_W, TITLE_H),
            }
        })
        .collect();
    (cells, Size::new(2.0 * PAD + columns as f32 * card_w, 2.0 * PAD + rows as f32 * card_h))
}

/// Largest rectangle of the source's aspect ratio inside `bounds`, centred. A source with no
/// size fills the bounds.
pub fn fit_thumb(source: (i32, i32), bounds: Rect) -> Rect {
    let (sw, sh) = (source.0 as f32, source.1 as f32);
    if sw <= 0.0 || sh <= 0.0 {
        return bounds;
    }
    let scale = (bounds.width / sw).min(bounds.height / sh).min(1.0);
    let (w, h) = (sw * scale, sh * scale);
    Rect::new(bounds.x + (bounds.width - w) / 2.0, bounds.y + (bounds.height - h) / 2.0, w, h)
}

/// The popup's top-left (px): centred over `anchor`, [`ANCHOR_GAP`] above it, kept inside `work`.
pub fn place(anchor: RECT, size_px: (i32, i32), work: RECT, gap_px: i32) -> (i32, i32) {
    let centre = (anchor.left + anchor.right) / 2;
    let x = (centre - size_px.0 / 2).clamp(work.left, (work.right - size_px.0).max(work.left));
    let y = (anchor.top - gap_px - size_px.1).max(work.top);
    (x, y)
}

/// The pointer still counts as "on" the preview: in it, in the Dock pill it belongs to, or in the
/// gap between them.
pub fn in_leave_zone(pt: POINT, popup: RECT, pill: RECT) -> bool {
    let inside = |r: RECT| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
    let bridge = RECT { left: popup.left.min(pill.left), top: popup.bottom, right: popup.right.max(pill.right), bottom: pill.top };
    inside(popup) || inside(pill) || inside(bridge)
}

struct State {
    hwnd: HWND,
    windows: Vec<isize>,
    titles: Vec<String>,
    thumbs: Vec<isize>,
    cells: Vec<Cell>,
    size: Size,
    hover: Option<usize>,
    theme: Theme,
    dpi: u32,
    pill: RECT,
    /// Called with a picked window.
    pick: fn(isize),
    close: fn(isize),
}

thread_local! {
    static PREVIEW: RefCell<Option<State>> = const { RefCell::new(None) };
}
static REGISTER: Once = Once::new();

/// The windows the open preview shows (so a refresh can tell whether it still applies).
pub fn showing() -> Option<Vec<isize>> {
    PREVIEW.with(|p| p.borrow().as_ref().map(|s| s.windows.clone()))
}

/// Opens the preview for `windows` above `anchor` (screen px), replacing any open one.
#[allow(clippy::too_many_arguments)]
pub fn show(
    windows: Vec<isize>,
    titles: Vec<String>,
    anchor: RECT,
    pill: RECT,
    work: RECT,
    dpi: u32,
    theme: Theme,
    pick: fn(isize),
    close: fn(isize),
) {
    dismiss();
    let windows: Vec<isize> = windows.into_iter().take(MAX_WINDOWS).collect();
    if windows.is_empty() {
        return;
    }
    let scale = DpiScale::from_dpi(dpi);
    let (cells, size) = grid(windows.len());
    let (wpx, hpx) = (scale.dip_to_px(size.width), scale.dip_to_px(size.height));
    let (x, y) = place(anchor, (wpx, hpx), work, scale.dip_to_px(ANCHOR_GAP));
    let Some(hwnd) = create(x, y, wpx, hpx, scale.dip_to_px(RADIUS) * 2) else {
        return;
    };
    let mut thumbs = Vec::new();
    for (cell, &src) in cells.iter().zip(&windows) {
        if let Some(t) = register(hwnd, HWND(src as *mut c_void), cell.thumb, scale) {
            thumbs.push(t);
        } else {
            thumbs.push(0);
        }
    }
    PREVIEW.with(|p| {
        *p.borrow_mut() = Some(State { hwnd, windows, titles, thumbs, cells, size, hover: None, theme, dpi, pill, pick, close });
    });
    unsafe {
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, wpx, hpx, SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(hwnd, LEAVE_TIMER, LEAVE_MS, None);
    }
}

/// Closes the preview: stops its timer, unregisters its thumbnails and destroys the window.
pub fn dismiss() {
    let state = PREVIEW.with(|p| p.borrow_mut().take());
    if let Some(s) = state {
        unsafe {
            let _ = KillTimer(s.hwnd, LEAVE_TIMER);
            for t in s.thumbs.iter().filter(|t| **t != 0) {
                let _ = DwmUnregisterThumbnail(*t);
            }
            let _ = DestroyWindow(s.hwnd);
        }
    }
}

fn create(x: i32, y: i32, w: i32, h: i32, round: i32) -> Option<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        REGISTER.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: hinst.into(),
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            CLASS,
            w!("Margin Dock preview"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            hinst,
            None,
        )
        .ok()?;
        let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, round, round);
        SetWindowRgn(hwnd, region, true);
        Some(hwnd)
    }
}

fn register(dest: HWND, src: HWND, thumb: Rect, scale: DpiScale) -> Option<isize> {
    unsafe {
        let id = DwmRegisterThumbnail(dest, src).ok()?;
        let source = DwmQueryThumbnailSourceSize(id).map(|s| (s.cx, s.cy)).unwrap_or((0, 0));
        let px = Rect::new(
            scale.dip_to_px(thumb.x) as f32,
            scale.dip_to_px(thumb.y) as f32,
            scale.dip_to_px(thumb.width) as f32,
            scale.dip_to_px(thumb.height) as f32,
        );
        let fit = fit_thumb(source, px);
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
            rcDestination: RECT {
                left: fit.x.round() as i32,
                top: fit.y.round() as i32,
                right: (fit.x + fit.width).round() as i32,
                bottom: (fit.y + fit.height).round() as i32,
            },
            opacity: 255,
            fVisible: BOOL(1),
            ..Default::default()
        };
        if DwmUpdateThumbnailProperties(id, &props).is_err() {
            let _ = DwmUnregisterThumbnail(id);
            return None;
        }
        Some(id)
    }
}

fn cell_at(state: &State, lparam: LPARAM) -> Option<usize> {
    let s = DpiScale::from_dpi(state.dpi);
    let x = s.px_to_dip((lparam.0 & 0xFFFF) as i16 as i32);
    let y = s.px_to_dip(((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
    state.cells.iter().position(|c| c.card.contains_point(x, y))
}

fn paint(hwnd: HWND) {
    let Some(gfx) = shared_graphics() else { return };
    PREVIEW.with(|p| {
        let guard = p.borrow();
        let Some(st) = guard.as_ref() else { return };
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            if let Ok(mut surf) = DibSurface::new_px(gfx, rc.right.max(1), rc.bottom.max(1), st.dpi) {
                let pal = &st.theme.palette;
                let ok = surf.render(pal.solid, |p| {
                    let full = Rect::new(0.0, 0.0, st.size.width, st.size.height);
                    for (i, cell) in st.cells.iter().enumerate() {
                        if st.hover == Some(i) {
                            p.fill_rounded_rect(cell.card, 8.0, pal.line)?;
                        }
                        let opts = TextOptions { valign: VertAlign::Center, ellipsis: true, ..TextOptions::single_line() };
                        let title = st.titles.get(i).map_or("", String::as_str);
                        p.draw_text(title, cell.title, st.theme.text.bar_module, pal.ink, opts)?;
                    }
                    p.stroke_rounded_rect(full, RADIUS, 1.0, pal.line)
                });
                if ok.is_ok() {
                    let _ = surf.blit_to(hdc, 0, 0);
                }
            }
            let _ = EndPaint(hwnd, &ps);
        }
    });
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let changed = PREVIEW.with(|p| {
                let mut guard = p.borrow_mut();
                let st = guard.as_mut()?;
                let hover = cell_at(st, lparam);
                (st.hover != hover).then(|| st.hover = hover)
            });
            if changed.is_some() {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_MBUTTONUP => {
            let hit = PREVIEW.with(|p| {
                let guard = p.borrow();
                let st = guard.as_ref()?;
                cell_at(st, lparam).map(|i| (st.windows[i], st.pick, st.close))
            });
            if let Some((window, pick, close)) = hit {
                if msg == WM_LBUTTONUP {
                    dismiss();
                    pick(window);
                } else {
                    // Middle click closes that window; the preview goes with it.
                    dismiss();
                    close(window);
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == LEAVE_TIMER => {
            let left = PREVIEW.with(|p| {
                let guard = p.borrow();
                let st = guard.as_ref()?;
                let mut pt = POINT::default();
                let mut popup = RECT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(st.hwnd, &mut popup);
                }
                Some(!in_leave_zone(pt, popup, st.pill))
            });
            if left == Some(true) {
                dismiss();
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    #[test]
    fn grid_wraps_after_four_and_caps_at_eight() {
        let (cells, size) = grid(1);
        assert_eq!(cells.len(), 1);
        let (one_w, one_h) = (size.width, size.height);
        let (cells, size) = grid(4);
        assert_eq!((cells.len(), size.height), (4, one_h), "four share one row");
        assert!(size.width > one_w);
        let (cells, size) = grid(5);
        assert_eq!(cells[4].card.y, cells[0].card.y + cells[0].card.height, "fifth starts a second row");
        assert!(size.height > one_h);
        assert_eq!(grid(40).0.len(), MAX_WINDOWS);
        assert!(grid(0).0.is_empty());
        for c in grid(8).0 {
            assert!(c.thumb.right() <= c.card.right() && c.title.bottom() <= c.card.bottom());
        }
    }

    #[test]
    fn thumbnails_keep_their_aspect_and_never_upscale_past_the_box() {
        let b = Rect::new(10.0, 10.0, 192.0, 116.0);
        let wide = fit_thumb((1920, 1080), b);
        assert!((wide.width / wide.height - 1920.0 / 1080.0).abs() < 0.01);
        assert!(wide.width <= 192.0 && wide.height <= 116.0);
        let tall = fit_thumb((300, 900), b);
        assert!(tall.height <= 116.0 && tall.width < tall.height);
        let tiny = fit_thumb((60, 40), b);
        assert_eq!((tiny.width, tiny.height), (60.0, 40.0), "small windows are not enlarged");
        assert_eq!(fit_thumb((0, 0), b), b);
    }

    #[test]
    fn popup_sits_above_the_icon_and_stays_on_screen() {
        let work = r(0, 0, 1920, 1040);
        let icon = r(900, 980, 932, 1012);
        assert_eq!(place(icon, (400, 200), work, 8), (716, 772));
        assert_eq!(place(r(0, 980, 32, 1012), (400, 200), work, 8).0, 0, "clamped left");
        assert_eq!(place(r(1900, 980, 1920, 1012), (400, 200), work, 8).0, 1520, "clamped right");
        assert_eq!(place(icon, (400, 2000), work, 8).1, 0, "taller than the screen: top of the screen");
    }

    #[test]
    fn leave_zone_covers_the_popup_the_dock_and_the_gap_between() {
        let popup = r(700, 600, 1100, 800);
        let pill = r(640, 960, 1280, 1012);
        let at = |x, y| POINT { x, y };
        assert!(in_leave_zone(at(800, 700), popup, pill), "in the popup");
        assert!(in_leave_zone(at(900, 980), popup, pill), "on the dock");
        assert!(in_leave_zone(at(900, 880), popup, pill), "crossing the gap");
        assert!(!in_leave_zone(at(300, 700), popup, pill), "away to the side");
        assert!(!in_leave_zone(at(900, 300), popup, pill), "above");
    }
}
