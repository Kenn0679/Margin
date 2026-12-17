//! Dock window previews: live DWM thumbnails of an app's windows in a small popup above its icon.
//!
//! The popup and its 120 ms leave-check timer exist only while a preview is open; closing it
//! unregisters every thumbnail and destroys the window, so a closed preview costs nothing.
//! Behaviour modelled on PixelPerch's taskbar previews (MIT, (c) Rover1218), written natively.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Once;

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail,
    DwmSetWindowAttribute, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
    DWMWINDOWATTRIBUTE, DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION,
    DWM_TNP_VISIBLE,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::Graphics::Gdi::{BeginPaint, CreateRoundRectRgn, EndPaint, InvalidateRect, SetWindowRgn, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, KillTimer, RegisterClassExW, SetTimer,
    SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE, SW_SHOWNOACTIVATE, WM_DESTROY, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP,
    WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::config::{BarEdge, Material};
use crate::dock::{from_bottom, to_bottom};
use crate::ui::comp_window::CompositionWindow;
use crate::ui::draw::Painter;
use crate::ui::fonts::{TextOptions, VertAlign};
use crate::ui::surface::{shared_graphics, DibSurface};
use crate::ui::tokens::Theme;
use crate::ui::window::{CursorKind, HitMap, WindowConfig, WindowCtx, WindowHandler, WindowMode};
use crate::ui::{DpiScale, Point, Rect, Size};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

const CLASS: PCWSTR = w!("MarginDockPreview");
const LEAVE_TIMER: usize = 1;
const PREVIEW_SUBCLASS_ID: usize = 1;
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

/// One window's cell: the whole card, its thumbnail area, its title row and the close button at
/// the right end of that row (DIP, popup-relative). The row sits above the thumbnail so the DWM
/// thumbnail never covers the button.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    pub card: Rect,
    pub thumb: Rect,
    pub title: Rect,
    pub close: Rect,
}

/// Close button hit area.
pub const CLOSE_SIZE: f32 = 20.0;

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
                title: Rect::new(card.x + CELL_GAP, card.y + CELL_GAP, THUMB_W - CLOSE_SIZE - CELL_GAP, TITLE_H),
                close: Rect::new(card.x + CELL_GAP + THUMB_W - CLOSE_SIZE, card.y + CELL_GAP, CLOSE_SIZE, CLOSE_SIZE),
                thumb: Rect::new(card.x + CELL_GAP, card.y + 2.0 * CELL_GAP + TITLE_H, THUMB_W, THUMB_H),
            }
        })
        .collect();
    (cells, Size::new(2.0 * PAD + columns as f32 * card_w, 2.0 * PAD + rows as f32 * card_h))
}

/// What a pointer position (DIP) is over in the preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// The close button of card `i`: closes that window without bringing it forward.
    Close(usize),
    /// Card `i`: brings its window forward.
    Card(usize),
}

pub fn hit(cells: &[Cell], x: f32, y: f32) -> Option<Hit> {
    let i = cells.iter().position(|c| c.card.contains_point(x, y))?;
    Some(if cells[i].close.contains_point(x, y) { Hit::Close(i) } else { Hit::Card(i) })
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

/// The popup's top-left (px): centred on `anchor`, [`ANCHOR_GAP`] from it on the side away from
/// the dock's `edge` (above a bottom dock), kept inside `work`.
pub fn place(anchor: RECT, size_px: (i32, i32), work: RECT, gap_px: i32, edge: BarEdge) -> (i32, i32) {
    let (a, k) = (to_bottom(edge, anchor), to_bottom(edge, work));
    let (w, h) = if matches!(edge, BarEdge::Left | BarEdge::Right) { (size_px.1, size_px.0) } else { size_px };
    let centre = (a.left + a.right) / 2;
    let x = (centre - w / 2).clamp(k.left, (k.right - w).max(k.left));
    let y = (a.top - gap_px - h).max(k.top);
    let r = from_bottom(edge, RECT { left: x, top: y, right: x + w, bottom: y + h });
    (r.left, r.top)
}

/// The pointer still counts as "on" the preview: in it, in the Dock pill it belongs to, or in the
/// gap between them.
pub fn in_leave_zone(pt: POINT, popup: RECT, pill: RECT, edge: BarEdge) -> bool {
    let at = to_bottom(edge, RECT { left: pt.x, top: pt.y, right: pt.x + 1, bottom: pt.y + 1 });
    let (pt, popup, pill) = (POINT { x: at.left, y: at.top }, to_bottom(edge, popup), to_bottom(edge, pill));
    let inside = |r: RECT| pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
    let bridge = RECT { left: popup.left.min(pill.left), top: popup.bottom, right: popup.right.max(pill.right), bottom: pill.top };
    inside(popup) || inside(pill) || inside(bridge)
}

struct State {
    hwnd: HWND,
    composition: Option<CompositionWindow>,
    windows: Vec<isize>,
    titles: Vec<String>,
    thumbs: Vec<isize>,
    cells: Vec<Cell>,
    size: Size,
    hover: Option<Hit>,
    theme: Theme,
    acrylic: bool,
    dpi: u32,
    pill: RECT,
    /// The dock's edge (the popup opens away from it).
    edge: BarEdge,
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

/// Requests a coalesced repaint for an open Glass Dock preview (main thread).
pub(crate) fn redraw_glass() -> bool {
    PREVIEW.with(|slot| {
        let Ok(guard) = slot.try_borrow() else {
            return false;
        };
        let Some(st) = guard.as_ref() else {
            return false;
        };
        if st.composition.is_some() || st.acrylic {
            redraw(st);
            true
        } else {
            false
        }
    })
}

fn redraw(state: &State) {
    if let Some(window) = &state.composition {
        window.request_redraw();
    } else {
        unsafe { let _ = InvalidateRect(state.hwnd, None, false); }
    }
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
    edge: BarEdge,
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
    let (x, y) = place(anchor, (wpx, hpx), work, scale.dip_to_px(ANCHOR_GAP), edge);
    let composition = create_liquid_preview(POINT { x, y }, size, dpi, theme.palette.material);
    let (hwnd, acrylic) = if let Some(window) = &composition {
        (window.hwnd(), false)
    } else {
        let Some(native) = create(x, y, wpx, hpx, scale.dip_to_px(RADIUS) * 2, &theme) else {
            return;
        };
        native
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
        *p.borrow_mut() = Some(State { hwnd, composition, windows, titles, thumbs, cells, size, hover: None, theme, acrylic, dpi, pill, edge, pick, close });
    });
    unsafe {
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, wpx, hpx, SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(hwnd, LEAVE_TIMER, LEAVE_MS, None);
    }
    redraw_glass();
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
            if s.composition.is_none() {
                let _ = DestroyWindow(s.hwnd);
            }
        }
    }
}

struct LiquidPreview;

impl WindowHandler for LiquidPreview {
    fn supports_liquid_glass(&self) -> bool {
        true
    }

    fn paint(&mut self, painter: &mut Painter<'_>, hits: &mut HitMap, ctx: &mut WindowCtx<'_>) -> Result<()> {
        PREVIEW.with(|slot| {
            let preview = slot.borrow();
            let Some(state) = preview.as_ref() else { return Ok(()); };
            let bounds = Rect::new(0.0, 0.0, state.size.width, state.size.height);
            let palette = &state.theme.palette;
            ctx.set_backdrop_shape(bounds, RADIUS);
            ctx.set_region_spec(bounds, RADIUS, None);
            hits.push_rounded(1, bounds, RADIUS, CursorKind::Arrow);
            painter.fill_rounded_rect(bounds, RADIUS, palette.glass_panel_surface(ctx.has_composition_backdrop()))?;
            paint_cards(painter, &state.theme, &state.cells, &state.titles, state.hover, state.size)
        })
    }
}

fn create_liquid_preview(position_px: POINT, logical_size: Size, dpi: u32, material: Material) -> Option<CompositionWindow> {
    if material != Material::Glass || !crate::config::liquid_glass_selected()
        || !crate::ui::tokens::transparency_enabled()
    {
        return None;
    }
    let window = CompositionWindow::create(shared_graphics()?, WindowConfig {
        title: "Margin Dock preview".into(),
        position_px,
        dpi,
        logical_size,
        mode: WindowMode::Topmost,
        visible: false,
    }, LiquidPreview).ok()?;
    // Keep the existing native thumbnail interactions while the shared host paints the glass.
    unsafe { SetWindowSubclass(window.hwnd(), Some(preview_subclass), PREVIEW_SUBCLASS_ID, 0) }
        .as_bool().then_some(window)
}

unsafe extern "system" fn preview_subclass(
    hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, subclass_id: usize, _: usize,
) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => return LRESULT(0),
        WM_MOUSEMOVE | WM_LBUTTONUP | WM_MBUTTONUP => return proc(hwnd, msg, wp, lp),
        WM_TIMER if wp.0 == LEAVE_TIMER => return proc(hwnd, msg, wp, lp),
        WM_NCDESTROY => { let _ = RemoveWindowSubclass(hwnd, Some(preview_subclass), subclass_id); }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

fn create(x: i32, y: i32, w: i32, h: i32, round: i32, theme: &Theme) -> Option<(HWND, bool)> {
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
        let mut acrylic = false;
        if theme.palette.material == crate::config::Material::Glass
            && crate::ui::tokens::transparency_enabled()
        {
            let dark: i32 = i32::from(theme.palette.mode == crate::config::ColorMode::Dark);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(20),
                &dark as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
            let corner: i32 = 2; // DWMWCP_ROUND
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(33),
                &corner as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            );
            let backdrop: i32 = 3; // DWMSBT_TRANSIENTWINDOW (Acrylic)
            if DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(38),
                &backdrop as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            )
            .is_ok()
            {
                let margins = MARGINS {
                    cxLeftWidth: -1,
                    cxRightWidth: -1,
                    cyTopHeight: -1,
                    cyBottomHeight: -1,
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
                acrylic = true;
            }
        }
        if !acrylic {
            let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, round, round);
            SetWindowRgn(hwnd, region, true);
        }
        Some((hwnd, acrylic))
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

fn hit_at(state: &State, lparam: LPARAM) -> Option<Hit> {
    let s = DpiScale::from_dpi(state.dpi);
    let x = s.px_to_dip((lparam.0 & 0xFFFF) as i16 as i32);
    let y = s.px_to_dip(((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
    hit(&state.cells, x, y)
}

/// The popup's cards: hover fill, title row and `×`. The thumbnails themselves are DWM's.
pub fn paint_cards(p: &crate::ui::draw::Painter<'_>, theme: &Theme, cells: &[Cell], titles: &[String], hover: Option<Hit>, size: Size) -> windows::core::Result<()> {
    let pal = &theme.palette;
    let full = Rect::new(0.0, 0.0, size.width, size.height);
    for (i, cell) in cells.iter().enumerate() {
        let on_card = matches!(hover, Some(Hit::Card(c) | Hit::Close(c)) if c == i);
        if on_card {
            p.fill_rounded_rect(cell.card, 8.0, pal.line)?;
            let over_close = hover == Some(Hit::Close(i));
            if over_close {
                p.fill_rounded_rect(cell.close, 6.0, D2D1_COLOR_F { a: 0.20, ..pal.accent })?;
            }
            let c = cell.close.inset(6.0, 6.0);
            let ink = if over_close { pal.accent } else { pal.ink };
            p.draw_line(Point::new(c.x, c.y), Point::new(c.right(), c.bottom()), 1.5, ink)?;
            p.draw_line(Point::new(c.right(), c.y), Point::new(c.x, c.bottom()), 1.5, ink)?;
        }
        let opts = TextOptions { valign: VertAlign::Center, ellipsis: true, ..TextOptions::single_line() };
        let title = titles.get(i).map_or("", String::as_str);
        p.draw_text(title, cell.title, theme.text.bar_module, pal.ink, opts)?;
    }
    p.stroke_rounded_rect(full, RADIUS, 1.0, pal.line)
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
                let bg = if st.acrylic {
                    pal.glass_panel_surface(true)
                } else {
                    pal.solid
                };
                let ok = surf.render(bg, |p| paint_cards(p, &st.theme, &st.cells, &st.titles, st.hover, st.size));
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
            PREVIEW.with(|p| {
                let mut guard = p.borrow_mut();
                if let Some(st) = guard.as_mut() {
                    let hover = hit_at(st, lparam);
                    if st.hover != hover {
                        st.hover = hover;
                        redraw(st);
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_MBUTTONUP => {
            let hit = PREVIEW.with(|p| {
                let guard = p.borrow();
                let st = guard.as_ref()?;
                hit_at(st, lparam).map(|h| (h, st.windows[match h { Hit::Close(i) | Hit::Card(i) => i }], st.pick, st.close))
            });
            if let Some((h, window, pick, close)) = hit {
                dismiss();
                match (msg == WM_LBUTTONUP, h) {
                    // The × button, or a middle click anywhere on the card: close that window. It
                    // is never brought forward first.
                    (true, Hit::Close(_)) | (false, _) => close(window),
                    (true, Hit::Card(_)) => pick(window),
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
                Some(!in_leave_zone(pt, popup, st.pill, st.edge))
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

    #[test]
    fn live_dwm_thumbnail_stays_above_liquid_glass_on_both_displays() {
        if std::env::var_os("MARGIN_TEST_LIVE_LIQUID_GLASS").is_none() {
            return;
        }
        use std::time::{Duration, Instant};
        use windows::Win32::Foundation::COLORREF;
        use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, GetDC, GetPixel, ReleaseDC};
        use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetWindowRect, PeekMessageW, SendMessageW, TranslateMessage, UnregisterClassW, MSG, PM_REMOVE,
        };

        struct Source(HWND);
        impl Drop for Source {
            fn drop(&mut self) {
                dismiss();
                unsafe { let _ = DestroyWindow(self.0); }
            }
        }

        unsafe extern "system" fn source_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            DefWindowProcW(hwnd, msg, wp, lp)
        }

        let monitors = crate::monitor::enumerate_monitors();
        assert!(monitors.len() >= 2);
        let module = unsafe { GetModuleHandleW(None).unwrap() };
        let class = w!("MarginPreviewLayerTest");
        let brush = unsafe { CreateSolidBrush(COLORREF(0x2040f0)) };
        let registration = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            hInstance: module.into(),
            lpfnWndProc: Some(source_proc),
            lpszClassName: class,
            hbrBackground: brush,
            ..Default::default()
        };
        assert_ne!(unsafe { RegisterClassExW(&registration) }, 0);
        crate::config::TEST_LIQUID_GLASS.with(|value| value.set(true));
        crate::ui::tokens::with_test_transparency(true, || {
            for monitor in monitors.iter().take(2) {
                let left = monitor.bounds.left;
                let top = monitor.bounds.top;
                let source = Source(unsafe {
                    let hwnd = CreateWindowExW(
                        WS_EX_TOPMOST, class, w!("Margin thumbnail fixture"), WS_POPUP,
                        left + 100, top + 100, 950, 620, None, None, module, None,
                    ).unwrap();
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    hwnd
                });
                let mut cursor = POINT::default();
                unsafe { GetCursorPos(&mut cursor).unwrap(); }
                show(
                    vec![source.0.0 as isize], vec!["Thumbnail fixture".into()],
                    r(left + 532, top + 640, left + 568, top + 675),
                    r(cursor.x - 80, cursor.y - 80, cursor.x + 80, cursor.y + 80),
                    monitor.work, monitor.dpi, Theme::new(crate::config::ColorMode::Dark, Material::Glass, 38),
                    BarEdge::Bottom, |_| {}, |_| {},
                );
                let deadline = Instant::now() + Duration::from_secs(3);
                let pixel = loop {
                    let mut msg = MSG::default();
                    unsafe {
                        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                    let (ready, pixel) = PREVIEW.with_borrow(|preview| {
                        let state = preview.as_ref().expect("preview stays open");
                        assert_ne!(state.thumbs[0], 0);
                        let window = state.composition.as_ref().expect("Liquid Glass host");
                        let thumb = state.cells[0].thumb;
                        let scale = DpiScale::from_dpi(monitor.dpi);
                        let mut rect = RECT::default();
                        let pixel = unsafe {
                            GetWindowRect(state.hwnd, &mut rect).unwrap();
                            let dc = GetDC(None);
                            let pixel = GetPixel(dc, rect.left + scale.dip_to_px(thumb.x + thumb.width / 2.0),
                                rect.top + scale.dip_to_px(thumb.y + thumb.height / 2.0));
                            ReleaseDC(None, dc);
                            pixel.0
                        };
                        (window.liquid_glass_visible(), pixel)
                    });
                    if ready && (pixel & 0xff) > 220 && ((pixel >> 8) & 0xff) < 90 {
                        break pixel;
                    }
                    assert!(Instant::now() < deadline, "{}: lens={ready}, thumbnail color={pixel:#08x}", monitor.name);
                    std::thread::sleep(Duration::from_millis(16));
                };
                eprintln!("{}: Liquid Glass and live DWM thumbnail sampled at {pixel:#08x}", monitor.name);
                let preview = PREVIEW.with_borrow(|state| state.as_ref().unwrap().hwnd);
                unsafe {
                    let padding = LPARAM((16 << 16) | 5);
                    SendMessageW(preview, WM_LBUTTONDOWN, WPARAM(1), padding);
                    SendMessageW(preview, WM_LBUTTONUP, WPARAM(0), padding);
                    assert_ne!(GetCapture(), preview);
                }
            }
        });
        crate::config::TEST_LIQUID_GLASS.with(|value| value.set(false));
        unsafe {
            let _ = UnregisterClassW(class, module);
            let _ = DeleteObject(brush);
        }
    }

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
            assert!(c.thumb.right() <= c.card.right() && c.thumb.bottom() <= c.card.bottom());
            assert!(c.close.right() <= c.card.right() && c.close.y >= c.card.y, "inside the card's top right");
            assert!(c.close.bottom() <= c.thumb.y, "above the thumbnail, which DWM paints over everything");
            assert!(c.title.right() <= c.close.x, "title never runs under the button");
            assert_eq!((c.close.width, c.close.height), (20.0, 20.0));
        }
    }

    #[test]
    fn the_close_button_closes_and_the_rest_of_the_card_picks() {
        let (cells, _) = grid(3);
        let c = cells[1];
        assert_eq!(hit(&cells, c.close.x + 10.0, c.close.y + 10.0), Some(Hit::Close(1)));
        assert_eq!(hit(&cells, c.thumb.x + 20.0, c.thumb.y + 20.0), Some(Hit::Card(1)));
        assert_eq!(hit(&cells, c.title.x + 4.0, c.title.y + 4.0), Some(Hit::Card(1)), "the title picks");
        assert_eq!(hit(&cells, 2.0, 2.0), None, "outside every card");
    }

    #[test]
    fn the_largest_preview_fits_a_1080p_laptop_at_125_and_150_percent() {
        let (_, size) = grid(MAX_WINDOWS);
        for dpi in [120u32, 144] {
            let s = DpiScale::from_dpi(dpi);
            assert!(s.dip_to_px(size.width) <= 1920 - 64, "{dpi}: {} px wide", s.dip_to_px(size.width));
            assert!(s.dip_to_px(size.height) <= 1080 / 2, "{dpi}: {} px tall", s.dip_to_px(size.height));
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
        assert_eq!(place(icon, (400, 200), work, 8, BarEdge::Bottom), (716, 772));
        assert_eq!(place(r(0, 980, 32, 1012), (400, 200), work, 8, BarEdge::Bottom).0, 0, "clamped left");
        assert_eq!(place(r(1900, 980, 1920, 1012), (400, 200), work, 8, BarEdge::Bottom).0, 1520, "clamped right");
        assert_eq!(place(icon, (400, 2000), work, 8, BarEdge::Bottom).1, 0, "taller than the screen: top of the screen");
    }

    #[test]
    fn leave_zone_covers_the_popup_the_dock_and_the_gap_between() {
        let popup = r(700, 600, 1100, 800);
        let pill = r(640, 960, 1280, 1012);
        let at = |x, y| POINT { x, y };
        assert!(in_leave_zone(at(800, 700), popup, pill, BarEdge::Bottom), "in the popup");
        assert!(in_leave_zone(at(900, 980), popup, pill, BarEdge::Bottom), "on the dock");
        assert!(in_leave_zone(at(900, 880), popup, pill, BarEdge::Bottom), "crossing the gap");
        assert!(!in_leave_zone(at(300, 700), popup, pill, BarEdge::Bottom), "away to the side");
        assert!(!in_leave_zone(at(900, 300), popup, pill, BarEdge::Bottom), "above");
    }
}
