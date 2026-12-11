use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::Deserialize;
use tauri::{AppHandle, Emitter};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowLongPtrW, KillTimer, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, GWL_EXSTYLE, SW_HIDE, WM_NCDESTROY, WM_TIMER, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TRANSPARENT,
};

use crate::{appbar, focus, logger, monitor};

const ISLAND_LOGICAL_WIDTH: f64 = 480.0;
const ISLAND_LOGICAL_HEIGHT: f64 = 200.0;
const NEAR_MARGIN_LOGICAL: f64 = 40.0;

pub const HOT_ZONE_LOGICAL_WIDTH: f64 = 220.0;
pub const HOT_ZONE_LOGICAL_HEIGHT: f64 = 6.0;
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

pub const fn default_hot_zone_rect() -> PillRect {
    PillRect {
        x: (ISLAND_LOGICAL_WIDTH - HOT_ZONE_LOGICAL_WIDTH) / 2.0,
        y: 0.0,
        width: HOT_ZONE_LOGICAL_WIDTH,
        height: HOT_ZONE_LOGICAL_HEIGHT,
        radius: 0.0,
    }
}

pub const fn open_hit_rect() -> PillRect {
    PillRect {
        x: (ISLAND_LOGICAL_WIDTH - OPEN_LOGICAL_WIDTH) / 2.0,
        y: 0.0,
        width: OPEN_LOGICAL_WIDTH,
        height: OPEN_LOGICAL_HEIGHT,
        radius: OPEN_LOGICAL_RADIUS,
    }
}

/// Returns true if `pt` is inside the active island hit region:
/// - While `hover_locked_open` is true, holds the full 360x132 Hover hit region so
///   the region never shrinks under the pointer during track skips or IPC latency.
/// - When `include_hot_zone` is true (idle hidden/peek), unions the 220x6 top-centre
///   hot zone so entering the wings does not flicker when the 200x30 peek opens.
/// - Otherwise (e.g. 64x18 equaliser pill or 190x30 compact notch), uses only `notch`
///   to keep a small hover target without intercepting neighbouring window chrome.
pub fn point_in_island_hit_region(
    pt: POINT,
    wr: RECT,
    notch: PillRect,
    scale: f64,
    include_hot_zone: bool,
    hover_locked_open: bool,
) -> bool {
    if hover_locked_open {
        return point_in_notch(pt, wr, open_hit_rect(), scale)
            || point_in_notch(pt, wr, notch, scale);
    }
    if include_hot_zone {
        point_in_notch(pt, wr, notch, scale)
            || point_in_notch(pt, wr, default_hot_zone_rect(), scale)
    } else {
        point_in_notch(pt, wr, notch, scale)
    }
}

/// Tests whether physical screen point `pt` falls inside the logical notch `rect`
/// (square top corners, rounded bottom corners with radius `rect.radius`) inside window `wr`.
pub fn point_in_notch(pt: POINT, wr: RECT, rect: PillRect, scale: f64) -> bool {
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
        .min(bottom - top)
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

#[derive(Debug, Clone, Copy)]
struct HoverHitState {
    pill_rect: PillRect,
    include_hot_zone: bool,
    expands_to_open: bool,
    hovered: bool,
    hover_locked_open: bool,
}

impl HoverHitState {
    const fn new() -> Self {
        Self {
            pill_rect: default_hot_zone_rect(),
            include_hot_zone: true,
            expands_to_open: false,
            hovered: false,
            hover_locked_open: false,
        }
    }

    fn update_hit_rect(&mut self, rect: PillRect, include_hot_zone: bool, expands_to_open: bool) {
        self.pill_rect = rect;
        self.include_hot_zone = include_hot_zone;
        self.expands_to_open = expands_to_open;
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
    ) -> bool {
        let in_pill = if near {
            point_in_island_hit_region(
                pt,
                wr,
                self.pill_rect,
                scale,
                self.include_hot_zone,
                self.hover_locked_open,
            )
        } else {
            false
        };

        // Do not snap open or intercept a drag if the user started dragging a window outside the notch.
        let want_hover = if !self.hovered && in_pill && lbutton_down {
            false
        } else {
            in_pill
        };

        self.hovered = want_hover;
        if want_hover {
            if self.expands_to_open {
                self.hover_locked_open = true;
            }
        } else {
            self.hover_locked_open = false;
        }

        want_hover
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

pub fn update_pill_rect(rect: PillRect, include_hot_zone: bool, expands_to_open: bool) {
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
        guard
            .hit
            .update_hit_rect(rect, include_hot_zone, expands_to_open);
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
        let want_hover = state.hit.step_cursor(pt, wr, scale, near, lbutton_down);

        let want_click_through = !want_hover;
        let ct_change = if want_click_through != state.click_through {
            state.click_through = want_click_through;
            Some(want_click_through)
        } else {
            None
        };

        let hover_change = if want_hover != prev_hovered {
            Some(want_hover)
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

    fn compact_hit_rect() -> PillRect {
        PillRect {
            x: (ISLAND_LOGICAL_WIDTH - 190.0) / 2.0,
            y: 0.0,
            width: 190.0,
            height: 30.0,
            radius: 15.0,
        }
    }

    fn pill_hit_rect() -> PillRect {
        PillRect {
            x: (ISLAND_LOGICAL_WIDTH - 64.0) / 2.0,
            y: 0.0,
            width: 64.0,
            height: 18.0,
            radius: 9.0,
        }
    }

    fn peek_hit_rect() -> PillRect {
        PillRect {
            x: (ISLAND_LOGICAL_WIDTH - 200.0) / 2.0,
            y: 0.0,
            width: 200.0,
            height: 30.0,
            radius: 15.0,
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
    fn notch_hit_test_respects_square_top_and_rounded_bottom_corners() {
        let wr = test_window_rect();
        let open = open_hit_rect();
        // open is x=60..420 -> screen x=780..1140, y=0..132, bottom radius 22

        // Top-left square corner IS inside the notch
        assert!(point_in_notch(POINT { x: 780, y: 0 }, wr, open, 1.0));
        // Top-right square corner IS inside the notch
        assert!(point_in_notch(POINT { x: 1139, y: 0 }, wr, open, 1.0));
        // Bottom-left outside the 22px rounded corner is click-through (false)
        assert!(!point_in_notch(POINT { x: 781, y: 131 }, wr, open, 1.0));
        // Bottom-right outside the 22px rounded corner is click-through (false)
        assert!(!point_in_notch(POINT { x: 1138, y: 131 }, wr, open, 1.0));
        // Bottom center is inside
        assert!(point_in_notch(POINT { x: 960, y: 131 }, wr, open, 1.0));

        // 190x30 compact notch (x=145..335 -> screen x=865..1055, y=0..30, bottom radius 15)
        let compact = compact_hit_rect();
        assert!(point_in_island_hit_region(
            POINT { x: 865, y: 0 },
            wr,
            compact,
            1.0,
            false,
            false
        ));
        assert!(point_in_island_hit_region(
            POINT { x: 960, y: 29 },
            wr,
            compact,
            1.0,
            false,
            false
        ));
        // Outside rounded bottom-left corner of 190x30 notch
        assert!(!point_in_island_hit_region(
            POINT { x: 866, y: 29 },
            wr,
            compact,
            1.0,
            false,
            false
        ));
        // Hot-zone wing outside 190x30 notch (x=855, y=2) is click-through
        assert!(!point_in_island_hit_region(
            POINT { x: 855, y: 2 },
            wr,
            compact,
            1.0,
            false,
            false
        ));

        // 64x18 equaliser pill (x=208..272 -> screen x=928..992, y=0..18, bottom radius 9)
        let pill = pill_hit_rect();
        assert!(point_in_island_hit_region(
            POINT { x: 928, y: 0 },
            wr,
            pill,
            1.0,
            false,
            false
        ));
        assert!(point_in_island_hit_region(
            POINT { x: 960, y: 17 },
            wr,
            pill,
            1.0,
            false,
            false
        ));
        // Outside rounded bottom-left corner of pill
        assert!(!point_in_island_hit_region(
            POINT { x: 929, y: 17 },
            wr,
            pill,
            1.0,
            false,
            false
        ));
        // Old 220x6 hot-zone wings (x=855, y=2) do NOT trigger hover on the 64x18 pill
        assert!(!point_in_island_hit_region(
            POINT { x: 855, y: 2 },
            wr,
            pill,
            1.0,
            false,
            false
        ));

        // Hot zone (220x6 at top center: x=130..350 -> screen x=850..1070, y=0..6)
        let hot = default_hot_zone_rect();
        assert!(point_in_notch(POINT { x: 850, y: 0 }, wr, hot, 1.0));
        assert!(point_in_notch(POINT { x: 1069, y: 5 }, wr, hot, 1.0));
        assert!(!point_in_notch(POINT { x: 960, y: 6 }, wr, hot, 1.0));
        assert!(!point_in_notch(POINT { x: 849, y: 2 }, wr, hot, 1.0));

        // Peek keeps the 220x6 hot-zone wings active so entering at x=855, y=2 does not flicker.
        let peek = peek_hit_rect();
        assert!(point_in_island_hit_region(
            POINT { x: 855, y: 2 },
            wr,
            peek,
            1.0,
            true,
            false
        ));
        assert!(point_in_island_hit_region(
            POINT { x: 960, y: 25 },
            wr,
            peek,
            1.0,
            true,
            false
        ));
        assert!(!point_in_island_hit_region(
            POINT { x: 855, y: 12 },
            wr,
            peek,
            1.0,
            true,
            false
        ));
        assert!(!point_in_island_hit_region(
            POINT { x: 960, y: 31 },
            wr,
            peek,
            1.0,
            true,
            false
        ));
    }

    #[test]
    fn hover_lock_holds_full_open_hit_region_until_pointer_leaves() {
        let wr = test_window_rect();
        let mut hit = HoverHitState::new();
        let pill = pill_hit_rect();

        // Collapsed 64x18 pill (small hover target, expands to Hover on enter).
        hit.update_hit_rect(pill, false, true);

        // Pointer in old hot-zone wing outside pill does not hover.
        assert!(!hit.step_cursor(POINT { x: 860, y: 2 }, wr, 1.0, true, false));
        assert!(!hit.hover_locked_open);

        // Pointer enters the 64x18 pill -> immediately locks Hover (360x132).
        assert!(hit.step_cursor(POINT { x: 960, y: 12 }, wr, 1.0, true, false));
        assert!(hit.hover_locked_open);

        // Even before frontend sends set_island_pill_rect(360x132), moving down to the
        // Next button area (y=105) stays hovered without flicker.
        assert!(hit.step_cursor(POINT { x: 1010, y: 105 }, wr, 1.0, true, false));

        // Clicking Next (lbutton_down = true) inside Hover stays hovered.
        assert!(hit.step_cursor(POINT { x: 1010, y: 105 }, wr, 1.0, true, true));

        // Even if an unexpected smaller rect arrived while hovered, hover_locked_open
        // prevents the hit region from shrinking under the cursor.
        hit.update_hit_rect(peek_hit_rect(), true, false);
        assert!(hit.step_cursor(POINT { x: 1010, y: 105 }, wr, 1.0, true, false));
        assert!(hit.hover_locked_open);

        // Moving pointer outside 360x132 finally releases hover and the open lock.
        assert!(!hit.step_cursor(POINT { x: 1010, y: 140 }, wr, 1.0, true, false));
        assert!(!hit.hover_locked_open);
    }

    #[test]
    fn idle_peek_does_not_lock_to_open_until_upgraded_and_suspend_clears_lock() {
        let wr = test_window_rect();
        let mut hit = HoverHitState::new();

        // Idle hidden -> hot zone enter opens peek, NOT locked to 360x132.
        hit.update_hit_rect(default_hot_zone_rect(), true, false);
        assert!(hit.step_cursor(POINT { x: 960, y: 3 }, wr, 1.0, true, false));
        assert!(!hit.hover_locked_open);

        hit.update_hit_rect(peek_hit_rect(), true, false);
        // Below peek (y=50) leaves hover because peek is 200x30.
        assert!(!hit.step_cursor(POINT { x: 960, y: 50 }, wr, 1.0, true, false));

        // Re-enter peek, then media starts -> frontend upgrades to open (expands_to_open = true).
        assert!(hit.step_cursor(POINT { x: 960, y: 15 }, wr, 1.0, true, false));
        hit.update_hit_rect(open_hit_rect(), false, true);
        assert!(hit.hover_locked_open);
        assert!(hit.step_cursor(POINT { x: 960, y: 105 }, wr, 1.0, true, false));

        // Fullscreen suspend clears hover and open lock.
        hit.reset_on_suspend();
        assert!(!hit.hovered);
        assert!(!hit.hover_locked_open);
    }

    #[test]
    fn timer_notch_is_click_through_outside_visible_190x30_and_never_locks_open() {
        let wr = test_window_rect();
        let mut hit = HoverHitState::new();
        let timer_notch = compact_hit_rect(); // 190x30, bottom radius 15 (screen x=865..1055, y=0..30)

        // Timer notch: include_hot_zone = false, expands_to_open = false.
        hit.update_hit_rect(timer_notch, false, false);

        // Hot-zone wing outside 190x30 (x=855, y=2) stays click-through.
        assert!(!hit.step_cursor(POINT { x: 855, y: 2 }, wr, 1.0, true, false));
        assert!(!hit.hover_locked_open);

        // Rounded bottom-left corner outside 190x30 radius 15 stays click-through.
        assert!(!hit.step_cursor(POINT { x: 866, y: 29 }, wr, 1.0, true, false));

        // Inside the visible 190x30 notch is interactive (not click-through) and does NOT lock open.
        assert!(hit.step_cursor(POINT { x: 960, y: 15 }, wr, 1.0, true, false));
        assert!(!hit.hover_locked_open);

        // Moving below the 30px notch (y=35) immediately returns to click-through.
        assert!(!hit.step_cursor(POINT { x: 960, y: 35 }, wr, 1.0, true, false));

        // If media takes over while cursor is inside the timer notch, upgrading to open locks cleanly.
        assert!(hit.step_cursor(POINT { x: 960, y: 15 }, wr, 1.0, true, false));
        hit.update_hit_rect(open_hit_rect(), false, true);
        assert!(hit.hover_locked_open);
        assert!(hit.step_cursor(POINT { x: 960, y: 105 }, wr, 1.0, true, false));
    }
}
