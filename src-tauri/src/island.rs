use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::Deserialize;
use tauri::{AppHandle, Emitter};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowLongPtrW, KillTimer, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, GWL_EXSTYLE, SW_HIDE, WM_DPICHANGED, WM_NCDESTROY, WM_TIMER, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

use crate::{appbar, focus, logger, monitor};

const ISLAND_LOGICAL_WIDTH: f64 = 480.0;
const ISLAND_LOGICAL_HEIGHT: f64 = 200.0;
const NEAR_MARGIN_LOGICAL: f64 = 40.0;

pub const ISLAND_TOP_OFFSET_LOGICAL: f64 = 5.0;
pub const OPEN_LOGICAL_WIDTH: f64 = 360.0;
pub const OPEN_LOGICAL_HEIGHT: f64 = 132.0;
pub const OPEN_LOGICAL_RADIUS: f64 = 22.0;

const POLL_NEAR_MS: u32 = 16; // ~60 Hz when cursor is near the island
const POLL_FAR_MS: u32 = 250; // 4 Hz when cursor is far away

const ISLAND_SUBCLASS_ID: usize = 3001;
const ISLAND_TIMER_ID: usize = 3002;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct PillRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
}

impl PillRect {
    pub const EMPTY: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
        radius: 0.0,
    };
}

/// Visible Hover card rect (360x132, radius 22 on all corners, opening downward from y = 5px).
pub const fn open_visible_rect() -> PillRect {
    PillRect {
        x: (ISLAND_LOGICAL_WIDTH - OPEN_LOGICAL_WIDTH) / 2.0,
        y: ISLAND_TOP_OFFSET_LOGICAL,
        width: OPEN_LOGICAL_WIDTH,
        height: OPEN_LOGICAL_HEIGHT,
        radius: OPEN_LOGICAL_RADIUS,
    }
}

/// Top-edge hover bridge above Hover's flat top span (y = 0..6, overlapping 1 logical px into
/// Hover so moving straight down from y = 0 into Hover never crosses a gap at any DPI).
/// Covers x = 82..398, which strictly contains the 190px collapsed pill (x = 145..335) and the
/// 64px equaliser pill (x = 208..272) without extending over Hover's rounded corner cutouts.
pub const fn open_top_bridge_rect() -> PillRect {
    PillRect {
        x: (ISLAND_LOGICAL_WIDTH - OPEN_LOGICAL_WIDTH) / 2.0 + OPEN_LOGICAL_RADIUS,
        y: 0.0,
        width: OPEN_LOGICAL_WIDTH - 2.0 * OPEN_LOGICAL_RADIUS,
        height: ISLAND_TOP_OFFSET_LOGICAL + 1.0,
        radius: 0.0,
    }
}

/// Tests whether physical screen point `pt` falls inside the logical rounded rectangle `rect`
/// (all four corners rounded with `rect.radius`) inside window `wr`.
pub fn point_in_rounded_rect(pt: POINT, wr: RECT, rect: PillRect, scale: f64) -> bool {
    if rect.width <= 0.0 || rect.height <= 0.0 || scale <= 0.0 {
        return false;
    }

    let left = wr.left as f64 + rect.x * scale;
    let top = wr.top as f64 + rect.y * scale;
    let right = wr.left as f64 + (rect.x + rect.width) * scale;
    let bottom = wr.top as f64 + (rect.y + rect.height) * scale;

    if pt.x < left.floor() as i32
        || pt.x >= right.ceil() as i32
        || pt.y < top.floor() as i32
        || pt.y >= bottom.ceil() as i32
    {
        return false;
    }

    let r = (rect.radius * scale)
        .min((right - left) * 0.5)
        .min((bottom - top) * 0.5)
        .max(0.0);
    if r <= 0.0 {
        return true;
    }

    let px = pt.x as f64 + 0.5;
    let py = pt.y as f64 + 0.5;

    let cx = if px < left + r {
        Some(left + r)
    } else if px > right - r {
        Some(right - r)
    } else {
        None
    };
    let cy = if py < top + r {
        Some(top + r)
    } else if py > bottom - r {
        Some(bottom - r)
    } else {
        None
    };

    if let (Some(cx), Some(cy)) = (cx, cy) {
        let dx = px - cx;
        let dy = py - cy;
        return dx * dx + dy * dy <= r * r;
    }

    true
}

/// Tests whether physical screen point `pt` falls inside the hover hit-box of a collapsed Island
/// pill: spans `pill.x .. pill.x + pill.width` from the very top of the screen (`y = 0`) down to
/// `pill.y + pill.height`, with square top corners (so flicking to `y = 0` above the pill counts)
/// and rounded bottom corners matching `pill.radius`.
pub fn point_in_pill_hover_box(pt: POINT, wr: RECT, pill: PillRect, scale: f64) -> bool {
    if pill.width <= 0.0 || pill.height <= 0.0 || scale <= 0.0 {
        return false;
    }

    let left = wr.left as f64 + pill.x * scale;
    let top = wr.top as f64;
    let right = wr.left as f64 + (pill.x + pill.width) * scale;
    let bottom = wr.top as f64 + (pill.y + pill.height) * scale;

    if pt.x < left.floor() as i32
        || pt.x >= right.ceil() as i32
        || pt.y < top.floor() as i32
        || pt.y >= bottom.ceil() as i32
    {
        return false;
    }

    let r = (pill.radius * scale)
        .min((right - left) * 0.5)
        .min((pill.height * scale) * 0.5)
        .max(0.0);
    if r <= 0.0 {
        return true;
    }

    let px = pt.x as f64 + 0.5;
    let py = pt.y as f64 + 0.5;
    let corner_y = bottom - r;
    if py <= corner_y {
        return true;
    }

    if px < left + r {
        let dx = (left + r) - px;
        let dy = py - corner_y;
        return dx * dx + dy * dy <= r * r;
    }
    if px > right - r {
        let dx = px - (right - r);
        let dy = py - corner_y;
        return dx * dx + dy * dy <= r * r;
    }

    true
}

/// Hover-keep region while Hover is open: the 360x132 rounded Hover card (at y = 5..137) plus
/// the top-edge bridge (y = 0..6) so moving from y = 0 down into Hover never closes it.
pub fn point_in_open_hover_region(pt: POINT, wr: RECT, scale: f64) -> bool {
    point_in_rounded_rect(pt, wr, open_visible_rect(), scale)
        || point_in_rounded_rect(pt, wr, open_top_bridge_rect(), scale)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorStep {
    pub hovered: bool,
    pub click_through: bool,
}

#[derive(Debug, Clone, Copy)]
struct HoverHitState {
    pill_rect: PillRect,
    expands_to_open: bool,
    is_open: bool,
    hovered: bool,
    hover_locked_open: bool,
}

impl HoverHitState {
    const fn new() -> Self {
        Self {
            pill_rect: PillRect::EMPTY,
            expands_to_open: false,
            is_open: false,
            hovered: false,
            hover_locked_open: false,
        }
    }

    fn update_hit_rect(&mut self, rect: PillRect, expands_to_open: bool, is_open: bool) {
        self.pill_rect = rect;
        self.expands_to_open = expands_to_open;
        self.is_open = is_open;
        if self.hovered && expands_to_open {
            self.hover_locked_open = true;
        }
    }

    fn step_cursor(
        &mut self,
        pt: POINT,
        wr: RECT,
        scale: f64,
        near: bool,
        lbutton_down: bool,
    ) -> CursorStep {
        if !near {
            self.hovered = false;
            self.hover_locked_open = false;
            return CursorStep {
                hovered: false,
                click_through: true,
            };
        }

        if self.hover_locked_open {
            if point_in_open_hover_region(pt, wr, scale) {
                self.hovered = true;
                // Keep the 5px gap above Hover click-through; only capture clicks inside the
                // visible rounded Hover card itself.
                let in_interactive = point_in_rounded_rect(pt, wr, open_visible_rect(), scale);
                return CursorStep {
                    hovered: true,
                    click_through: !in_interactive,
                };
            }
            self.hovered = false;
            self.hover_locked_open = false;
            return CursorStep {
                hovered: false,
                click_through: true,
            };
        }

        // Idle date pill, hidden state, and timer pill never open Hover and never steal clicks.
        if !self.expands_to_open {
            self.hovered = false;
            return CursorStep {
                hovered: false,
                click_through: true,
            };
        }

        let in_hover = if self.is_open {
            point_in_open_hover_region(pt, wr, scale)
        } else {
            point_in_pill_hover_box(pt, wr, self.pill_rect, scale)
        };

        // Do not snap open or intercept a drag if the user started dragging a window outside.
        let want_hover = in_hover && !lbutton_down;

        if want_hover {
            self.hovered = true;
            self.hover_locked_open = true;
            let in_interactive = point_in_rounded_rect(pt, wr, open_visible_rect(), scale);
            CursorStep {
                hovered: true,
                click_through: !in_interactive,
            }
        } else {
            self.hovered = false;
            CursorStep {
                hovered: false,
                click_through: true,
            }
        }
    }

    fn reset_on_suspend(&mut self) {
        self.hovered = false;
        self.hover_locked_open = false;
    }
}

struct IslandState {
    window_rect: RECT,
    dpi: u32,
    hit: HoverHitState,
    is_near: bool,
    click_through: bool,
    suspended: bool,
}

static ISLAND_HWND: AtomicIsize = AtomicIsize::new(0);
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static STATE: Mutex<IslandState> = Mutex::new(IslandState {
    window_rect: RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    },
    dpi: 96,
    hit: HoverHitState::new(),
    is_near: false,
    click_through: true,
    suspended: false,
});

/// Physical rect of the transparent island window: centred horizontally and flush with
/// the very top edge (`bounds.top`) of the primary monitor for every bar edge.
fn compute_island_rect(mon: &monitor::MonitorInfo) -> RECT {
    let width_px = mon.scale_logical(ISLAND_LOGICAL_WIDTH);
    let height_px = mon.scale_logical(ISLAND_LOGICAL_HEIGHT);
    let center_x = mon.bounds.left + (mon.bounds.right - mon.bounds.left) / 2;
    let left = center_x - width_px / 2;
    let top = mon.bounds.top;
    RECT {
        left,
        top,
        right: left + width_px,
        bottom: top + height_px,
    }
}

pub fn init(app: AppHandle, hwnd: HWND) {
    let _ = APP_HANDLE.set(app);
    ISLAND_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

    focus::apply_no_activate(hwnd);
    set_click_through(hwnd, true);
    if let Ok(mut guard) = STATE.lock() {
        guard.click_through = true;
    }
    reposition();

    let installed = unsafe {
        SetWindowSubclass(hwnd, Some(island_subclass_proc), ISLAND_SUBCLASS_ID, 0).as_bool()
    };
    if !installed {
        logger::error("island::init: SetWindowSubclass failed");
    }

    let timer_res = unsafe { SetTimer(hwnd, ISLAND_TIMER_ID, POLL_FAR_MS, None) };
    if timer_res == 0 {
        logger::error("island::init: SetTimer failed");
    } else {
        logger::info(format!(
            "Island initialized on HWND {:#x} (initial poll={}ms, click_through=true)",
            hwnd.0 as usize, POLL_FAR_MS
        ));
    }
}

pub fn reposition() {
    reposition_inner(true);
}

/// Repositions the island only when its computed rect or DPI changed.
pub fn reposition_if_moved() {
    reposition_inner(false);
}

fn reposition_inner(force: bool) {
    let raw = ISLAND_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);

    let Some(mon) = monitor::resolve_primary_monitor(hwnd) else {
        logger::warn("island::reposition: primary monitor unavailable");
        return;
    };

    let (prev_rect, prev_dpi) = STATE
        .lock()
        .map(|g| (g.window_rect, g.dpi))
        .unwrap_or((RECT::default(), 0));
    let new_rect = compute_island_rect(&mon);
    if !force && new_rect == prev_rect && mon.dpi == prev_dpi {
        if !appbar::primary_is_fullscreen() {
            appbar::ensure_bars_below_island();
        }
        return;
    }

    let width_px = new_rect.right - new_rect.left;
    let height_px = new_rect.bottom - new_rect.top;
    let fullscreen = appbar::primary_is_fullscreen();
    let (insert_after, flags) = appbar::island_window_pos_params(hwnd, fullscreen);

    if let Err(e) = unsafe {
        SetWindowPos(
            hwnd,
            insert_after,
            new_rect.left,
            new_rect.top,
            width_px,
            height_px,
            flags,
        )
    } {
        logger::error(format!("island::reposition: SetWindowPos failed: {e}"));
        return;
    }

    if !fullscreen {
        appbar::ensure_bars_below_island();
    }

    if let Ok(mut guard) = STATE.lock() {
        guard.window_rect = new_rect;
        guard.dpi = mon.dpi;
    }

    logger::info(format!(
        "Island positioned: primary={} rect=({}, {}, {}, {}) size={}x{} dpi={}",
        mon.name,
        new_rect.left,
        new_rect.top,
        new_rect.right,
        new_rect.bottom,
        width_px,
        height_px,
        mon.dpi
    ));
}

/// Hides the island and stops cursor polling while a fullscreen app is up on the primary monitor.
/// Showing it again is done by `reposition`; this only restarts the timer.
pub fn set_suspended(suspend: bool) {
    let raw = ISLAND_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);

    let changed = {
        if let Ok(mut state) = STATE.lock() {
            if state.suspended == suspend {
                false
            } else {
                state.suspended = suspend;
                if suspend {
                    state.is_near = false;
                    state.hit.reset_on_suspend();
                    state.click_through = true;
                }
                true
            }
        } else {
            true
        }
    };
    if !changed {
        return;
    }

    if !suspend {
        if unsafe { SetTimer(hwnd, ISLAND_TIMER_ID, POLL_FAR_MS, None) } == 0 {
            logger::warn("island::set_suspended: SetTimer failed");
        }
        return;
    }

    unsafe {
        let _ = KillTimer(hwnd, ISLAND_TIMER_ID);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    set_click_through(hwnd, true);
    if let Some(app) = APP_HANDLE.get() {
        if let Err(e) = app.emit_to("island", "island-hover", false) {
            logger::warn(format!("island: emit_to('island-hover') failed: {e}"));
        }
    }
}

pub fn update_pill_rect(rect: PillRect, expands_to_open: bool, is_open: bool) {
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || !rect.radius.is_finite()
        || rect.width < 0.0
        || rect.height < 0.0
        || rect.radius < 0.0
    {
        return;
    }

    if let Ok(mut guard) = STATE.lock() {
        guard.hit.update_hit_rect(rect, expands_to_open, is_open);
    }
}

fn set_click_through(hwnd: HWND, enable: bool) {
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let ct_bits = (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize;
        let new_style = if enable {
            ex_style | ct_bits | (WS_EX_NOACTIVATE.0 as isize)
        } else {
            (ex_style & !ct_bits) | (WS_EX_NOACTIVATE.0 as isize)
        };
        if new_style != ex_style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_style);
        }
    }
}

fn on_timer_tick(hwnd: HWND) {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }

    let lbutton_down = (unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000) != 0;

    let (timer_change, ct_change, hover_change) = {
        let Ok(mut state) = STATE.lock() else {
            return;
        };

        let wr = state.window_rect;
        if wr.right <= wr.left || wr.bottom <= wr.top {
            return;
        }

        let scale = state.dpi as f64 / 96.0;
        let pad = (NEAR_MARGIN_LOGICAL * scale).round() as i32;

        let near = pt.x >= wr.left - pad
            && pt.x <= wr.right + pad
            && pt.y >= wr.top - pad
            && pt.y <= wr.bottom + pad;

        let timer_change = if near != state.is_near {
            state.is_near = near;
            Some(if near { POLL_NEAR_MS } else { POLL_FAR_MS })
        } else {
            None
        };

        let prev_hovered = state.hit.hovered;
        let step = state.hit.step_cursor(pt, wr, scale, near, lbutton_down);

        let ct_change = if step.click_through != state.click_through {
            state.click_through = step.click_through;
            Some(step.click_through)
        } else {
            None
        };

        let hover_change = if step.hovered != prev_hovered {
            Some(step.hovered)
        } else {
            None
        };

        (timer_change, ct_change, hover_change)
    };

    if let Some(interval_ms) = timer_change {
        let res = unsafe { SetTimer(hwnd, ISLAND_TIMER_ID, interval_ms, None) };
        if res == 0 {
            logger::warn(format!("island: SetTimer({interval_ms}ms) failed"));
        }
    }

    if let Some(enable_ct) = ct_change {
        set_click_through(hwnd, enable_ct);
    }

    if let Some(hovered) = hover_change {
        if let Some(app) = APP_HANDLE.get() {
            if let Err(e) = app.emit_to("island", "island-hover", hovered) {
                logger::warn(format!("island: emit_to('island-hover') failed: {e}"));
            }
        }
    }
}

unsafe extern "system" fn island_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    _dwrefdata: usize,
) -> LRESULT {
    match msg {
        WM_TIMER if wparam.0 == ISLAND_TIMER_ID => {
            on_timer_tick(hwnd);
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            reposition_if_moved();
            return res;
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, ISLAND_TIMER_ID);
            let _ = RemoveWindowSubclass(hwnd, Some(island_subclass_proc), uidsubclass);
        }
        _ => {}
    }

    DefSubclassProc(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_window_rect() -> RECT {
        RECT {
            left: 720,
            top: 0,
            right: 1200,
            bottom: 200,
        }
    }

    fn compact_hit_rect(bar_height: f64) -> PillRect {
        let h = bar_height - 10.0;
        PillRect {
            x: (ISLAND_LOGICAL_WIDTH - 190.0) / 2.0,
            y: ISLAND_TOP_OFFSET_LOGICAL,
            width: 190.0,
            height: h,
            radius: 10.0_f64.min(h / 2.0),
        }
    }

    fn date_hit_rect(bar_height: f64) -> PillRect {
        let h = bar_height - 10.0;
        PillRect {
            x: (ISLAND_LOGICAL_WIDTH - 128.0) / 2.0,
            y: ISLAND_TOP_OFFSET_LOGICAL,
            width: 128.0,
            height: h,
            radius: 10.0_f64.min(h / 2.0),
        }
    }

    fn eq_pill_hit_rect() -> PillRect {
        PillRect {
            x: (ISLAND_LOGICAL_WIDTH - 64.0) / 2.0,
            y: ISLAND_TOP_OFFSET_LOGICAL,
            width: 64.0,
            height: 18.0,
            radius: 9.0,
        }
    }

    #[test]
    fn island_sits_flush_at_primary_monitor_top_center() {
        let mon = monitor::MonitorInfo {
            name: "DISPLAY1".to_string(),
            bounds: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            work: RECT {
                left: 38,
                top: 48,
                right: 1920,
                bottom: 1032,
            },
            dpi: 96,
            is_primary: true,
        };

        // Flush with mon.bounds.top (0), ignoring work.top (48) and bar edges.
        assert_eq!(
            compute_island_rect(&mon),
            RECT {
                left: 720,
                top: 0,
                right: 1200,
                bottom: 200
            }
        );
    }

    #[test]
    fn island_handles_negative_monitor_origin_and_high_dpi() {
        let mon = monitor::MonitorInfo {
            name: "DISPLAY2".to_string(),
            bounds: RECT {
                left: -1920,
                top: -1080,
                right: 0,
                bottom: 0,
            },
            work: RECT {
                left: -1920,
                top: -1042,
                right: -38,
                bottom: -48,
            },
            dpi: 144, // 150% -> 480*1.5 = 720, 200*1.5 = 300
            is_primary: true,
        };
        assert_eq!(
            compute_island_rect(&mon),
            RECT {
                left: -1320,
                top: -1080,
                right: -600,
                bottom: -780
            }
        );
    }

    #[test]
    fn rounded_rect_and_pill_hover_box_respect_5px_offset_all_four_corners_and_top_edge() {
        let wr = test_window_rect(); // screen x=720..1200, y=0..200
        let open = open_visible_rect(); // x=60..420 -> screen x=780..1140, y=5..137, r=22

        // 5px gap above Hover is OUTSIDE the visible rounded Hover card (remains click-through).
        assert!(!point_in_rounded_rect(POINT { x: 960, y: 0 }, wr, open, 1.0));
        assert!(!point_in_rounded_rect(POINT { x: 960, y: 4 }, wr, open, 1.0));
        // Inside Hover's flat top and bottom edges
        assert!(point_in_rounded_rect(POINT { x: 960, y: 5 }, wr, open, 1.0));
        assert!(point_in_rounded_rect(POINT { x: 960, y: 136 }, wr, open, 1.0));
        assert!(!point_in_rounded_rect(POINT { x: 960, y: 137 }, wr, open, 1.0));
        // All four 22px rounded corners of Hover are click-through outside the arc.
        assert!(!point_in_rounded_rect(POINT { x: 781, y: 6 }, wr, open, 1.0));
        assert!(!point_in_rounded_rect(POINT { x: 1138, y: 6 }, wr, open, 1.0));
        assert!(!point_in_rounded_rect(POINT { x: 781, y: 135 }, wr, open, 1.0));
        assert!(!point_in_rounded_rect(POINT { x: 1138, y: 135 }, wr, open, 1.0));

        // Open hover region INCLUDES the y=0..5 bridge above Hover's flat top span (x=82..398 -> 802..1118),
        // while keeping Hover's rounded corner cutouts excluded.
        assert!(point_in_open_hover_region(POINT { x: 960, y: 0 }, wr, 1.0));
        assert!(point_in_open_hover_region(POINT { x: 865, y: 0 }, wr, 1.0));
        assert!(point_in_open_hover_region(POINT { x: 1054, y: 4 }, wr, 1.0));
        assert!(!point_in_open_hover_region(POINT { x: 781, y: 2 }, wr, 1.0));
        assert!(!point_in_open_hover_region(POINT { x: 781, y: 6 }, wr, 1.0));
        assert!(!point_in_open_hover_region(POINT { x: 1138, y: 135 }, wr, 1.0));

        // Collapsed 190x28 pill at bar.height=38 (x=145..335 -> screen x=865..1055, y=5..33, r=10).
        let compact = compact_hit_rect(38.0);
        // Hover box reaches y = 0 directly above the collapsed pill.
        assert!(point_in_pill_hover_box(POINT { x: 865, y: 0 }, wr, compact, 1.0));
        assert!(point_in_pill_hover_box(POINT { x: 960, y: 0 }, wr, compact, 1.0));
        assert!(point_in_pill_hover_box(POINT { x: 1054, y: 0 }, wr, compact, 1.0));
        assert!(point_in_pill_hover_box(POINT { x: 960, y: 4 }, wr, compact, 1.0));
        assert!(point_in_pill_hover_box(POINT { x: 960, y: 32 }, wr, compact, 1.0));
        // Outside collapsed pill width at y = 0 does NOT count.
        assert!(!point_in_pill_hover_box(POINT { x: 864, y: 0 }, wr, compact, 1.0));
        assert!(!point_in_pill_hover_box(POINT { x: 1055, y: 0 }, wr, compact, 1.0));
        // Below pill (y = 33) and outside bottom rounded corners are excluded.
        assert!(!point_in_pill_hover_box(POINT { x: 960, y: 33 }, wr, compact, 1.0));
        assert!(!point_in_pill_hover_box(POINT { x: 866, y: 32 }, wr, compact, 1.0));
        assert!(!point_in_pill_hover_box(POINT { x: 1053, y: 32 }, wr, compact, 1.0));

        // Works across bar.height extremes (24 -> h=14, r=7; 64 -> h=54, r=10).
        let compact_min = compact_hit_rect(24.0);
        assert!(point_in_pill_hover_box(POINT { x: 960, y: 0 }, wr, compact_min, 1.0));
        assert!(point_in_pill_hover_box(POINT { x: 960, y: 18 }, wr, compact_min, 1.0));
        assert!(!point_in_pill_hover_box(POINT { x: 960, y: 19 }, wr, compact_min, 1.0));

        let compact_max = compact_hit_rect(64.0);
        assert!(point_in_pill_hover_box(POINT { x: 960, y: 0 }, wr, compact_max, 1.0));
        assert!(point_in_pill_hover_box(POINT { x: 960, y: 58 }, wr, compact_max, 1.0));
        assert!(!point_in_pill_hover_box(POINT { x: 960, y: 59 }, wr, compact_max, 1.0));
    }

    #[test]
    fn flicking_to_y0_opens_hover_keeps_gap_click_through_and_moving_down_never_closes() {
        for scale in [1.0_f64, 1.25, 1.5, 1.75, 2.0] {
            let wr = RECT {
                left: (720.0 * scale).round() as i32,
                top: 0,
                right: ((720.0 + ISLAND_LOGICAL_WIDTH) * scale).round() as i32,
                bottom: (ISLAND_LOGICAL_HEIGHT * scale).round() as i32,
            };
            let center_x = (wr.left + wr.right) / 2;
            let mut hit = HoverHitState::new();
            hit.update_hit_rect(compact_hit_rect(38.0), true, false);

            // Flicking straight to y = 0 above the collapsed pill opens & locks Hover, while
            // keeping click_through = true in the 5px gap so clicks there are never stolen.
            let at_top = hit.step_cursor(POINT { x: center_x, y: 0 }, wr, scale, true, false);
            assert_eq!(
                at_top,
                CursorStep {
                    hovered: true,
                    click_through: true
                },
                "scale={scale}: y=0 must open Hover without stealing clicks"
            );
            assert!(hit.hover_locked_open);

            // Moving pixel-by-pixel from y = 0 straight down into Hover (y = 0..100 logical px)
            // must NEVER drop hover; once inside the visible Hover card, click_through becomes false.
            let max_y = (100.0 * scale).round() as i32;
            let mut saw_interactive = false;
            for py in 0..=max_y {
                let step = hit.step_cursor(POINT { x: center_x, y: py }, wr, scale, true, false);
                assert!(
                    step.hovered,
                    "scale={scale}: moving down at py={py} must not close Hover"
                );
                if !step.click_through {
                    saw_interactive = true;
                }
            }
            assert!(saw_interactive, "scale={scale}: Hover interior must accept clicks");
        }
    }

    #[test]
    fn hover_lock_holds_open_across_track_skips_and_drag_guard_never_steals_window_drags() {
        let wr = test_window_rect();
        let mut hit = HoverHitState::new();
        let eq_pill = eq_pill_hit_rect();

        hit.update_hit_rect(eq_pill, true, false);

        // Dragging a window across the top edge (lbutton_down = true) must not open Hover.
        assert_eq!(
            hit.step_cursor(POINT { x: 960, y: 0 }, wr, 1.0, true, true),
            CursorStep {
                hovered: false,
                click_through: true
            }
        );
        assert!(!hit.hover_locked_open);

        // Outside the 64px equaliser pill at y = 0 does not trigger hover.
        assert_eq!(
            hit.step_cursor(POINT { x: 880, y: 0 }, wr, 1.0, true, false),
            CursorStep {
                hovered: false,
                click_through: true
            }
        );

        // Entering the 64x18 equaliser pill immediately locks Hover open and enables clicks inside Hover.
        assert_eq!(
            hit.step_cursor(POINT { x: 960, y: 12 }, wr, 1.0, true, false),
            CursorStep {
                hovered: true,
                click_through: false
            }
        );
        assert!(hit.hover_locked_open);

        // Moving down to the Next button area (y = 110) stays hovered & interactive even before
        // frontend sends set_island_pill_rect(open).
        assert_eq!(
            hit.step_cursor(POINT { x: 1010, y: 110 }, wr, 1.0, true, false),
            CursorStep {
                hovered: true,
                click_through: false
            }
        );
        // Clicking Next (lbutton_down = true) inside Hover stays hovered & interactive.
        assert_eq!(
            hit.step_cursor(POINT { x: 1010, y: 110 }, wr, 1.0, true, true),
            CursorStep {
                hovered: true,
                click_through: false
            }
        );

        // Even if a non-expanding rect arrives unexpectedly while locked open, Hover does not
        // shrink under the cursor until the pointer leaves.
        hit.update_hit_rect(date_hit_rect(38.0), false, false);
        assert_eq!(
            hit.step_cursor(POINT { x: 1010, y: 110 }, wr, 1.0, true, false),
            CursorStep {
                hovered: true,
                click_through: false
            }
        );

        // Leaving Hover (y = 140) releases hover, releases open lock, and restores click-through.
        assert_eq!(
            hit.step_cursor(POINT { x: 1010, y: 140 }, wr, 1.0, true, false),
            CursorStep {
                hovered: false,
                click_through: true
            }
        );
        assert!(!hit.hover_locked_open);
    }

    #[test]
    fn idle_date_hidden_and_timer_pills_never_open_hover_and_stay_click_through() {
        let wr = test_window_rect();
        let mut hit = HoverHitState::new();

        // Default initial state before frontend loads: fully click-through, no hover.
        assert_eq!(
            hit.step_cursor(POINT { x: 960, y: 0 }, wr, 1.0, true, false),
            CursorStep {
                hovered: false,
                click_through: true
            }
        );

        // Idle date pill (128x28 at y=5): pointing anywhere (y=0, inside pill, around pill)
        // neither opens Hover nor steals clicks.
        hit.update_hit_rect(date_hit_rect(38.0), false, false);
        for pt in [
            POINT { x: 960, y: 0 },
            POINT { x: 960, y: 4 },
            POINT { x: 960, y: 18 },
            POINT { x: 890, y: 18 },
        ] {
            assert_eq!(
                hit.step_cursor(pt, wr, 1.0, true, false),
                CursorStep {
                    hovered: false,
                    click_through: true
                }
            );
            assert!(!hit.hover_locked_open);
        }

        // Focus timer pill (190x28 at y=5): also never opens Hover or steals clicks.
        hit.update_hit_rect(compact_hit_rect(38.0), false, false);
        for pt in [
            POINT { x: 960, y: 0 },
            POINT { x: 960, y: 18 },
            POINT { x: 865, y: 18 },
        ] {
            assert_eq!(
                hit.step_cursor(pt, wr, 1.0, true, false),
                CursorStep {
                    hovered: false,
                    click_through: true
                }
            );
            assert!(!hit.hover_locked_open);
        }

        // When media takes over while cursor is already resting on the pill, upgrading to
        // expands_to_open = true opens Hover on the next tick and suspend clears the lock.
        hit.update_hit_rect(compact_hit_rect(38.0), true, false);
        assert_eq!(
            hit.step_cursor(POINT { x: 960, y: 18 }, wr, 1.0, true, false),
            CursorStep {
                hovered: true,
                click_through: false
            }
        );
        assert!(hit.hover_locked_open);

        hit.reset_on_suspend();
        assert!(!hit.hovered);
        assert!(!hit.hover_locked_open);
    }
}
