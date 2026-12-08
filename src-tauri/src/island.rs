use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::Deserialize;
use tauri::{AppHandle, Emitter};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, DeleteObject, GetWindowRgnBox, SetWindowRgn, HRGN, NULLREGION, RGN_ERROR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowLongPtrW, KillTimer, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, GWL_EXSTYLE, HWND_TOPMOST, SW_HIDE, WM_NCDESTROY, WM_TIMER, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

use crate::{appbar, focus, logger, monitor};

const ISLAND_LOGICAL_WIDTH: f64 = 480.0;
const ISLAND_LOGICAL_HEIGHT: f64 = 200.0;
const NEAR_MARGIN_LOGICAL: f64 = 40.0;

const POLL_NEAR_MS: u32 = 16; // ~60 Hz when cursor is near the island
const POLL_FAR_MS: u32 = 250; // 4 Hz when cursor is far away

const ISLAND_SUBCLASS_ID: usize = 3001;
const ISLAND_TIMER_ID: usize = 3002;

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct PillRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RegionBox {
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    dia: i32,
}

impl RegionBox {
    fn from_pill(rect: PillRect, dpi: u32) -> Option<Self> {
        let scale = dpi as f64 / 96.0;
        let x1 = (rect.x * scale).floor() as i32;
        let y1 = (rect.y * scale).floor() as i32;
        let x2 = ((rect.x + rect.width) * scale).ceil() as i32;
        let y2 = ((rect.y + rect.height) * scale).ceil() as i32;
        if x2 <= x1 || y2 <= y1 {
            return None;
        }
        let r_px = (rect.radius * scale).round().max(0.0) as i32;
        Some(Self {
            x1,
            y1,
            x2,
            y2,
            dia: r_px * 2,
        })
    }

    fn size(self) -> (i32, i32) {
        (self.x2 - self.x1, self.y2 - self.y1)
    }
}

struct IslandState {
    window_rect: RECT,
    dpi: u32,
    pill_rect: PillRect,
    last_region: Option<RegionBox>,
    is_near: bool,
    click_through: bool,
    hovered: bool,
}

static ISLAND_HWND: AtomicIsize = AtomicIsize::new(0);
static GLASS_MODE: AtomicBool = AtomicBool::new(false);
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static LAST_REGION_LOG: Mutex<Option<String>> = Mutex::new(None);
static STATE: Mutex<IslandState> = Mutex::new(IslandState {
    window_rect: RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    },
    dpi: 96,
    pill_rect: PillRect {
        x: 130.0,
        y: 6.0,
        width: 220.0,
        height: 34.0,
        radius: 17.0,
    },
    last_region: None,
    is_near: false,
    click_through: true,
    hovered: false,
});

pub fn init(app: AppHandle, hwnd: HWND) {
    let _ = APP_HANDLE.set(app);
    ISLAND_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

    focus::apply_no_activate(hwnd);
    let glass = GLASS_MODE.load(Ordering::SeqCst);
    set_click_through(hwnd, !glass);
    if let Ok(mut guard) = STATE.lock() {
        guard.click_through = !glass;
    }
    reposition();
    if glass {
        apply_current_region_now(hwnd);
    }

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
    let raw = ISLAND_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);

    let Some(mon) = monitor::resolve_primary_monitor(hwnd) else {
        logger::warn("island::reposition: primary monitor unavailable");
        return;
    };

    let width_px = mon.scale_logical(ISLAND_LOGICAL_WIDTH);
    let height_px = mon.scale_logical(ISLAND_LOGICAL_HEIGHT);
    let (x, y) = if let Some(bar_rect) = appbar::last_bar_rect() {
        let bar_center_x = bar_rect.left + (bar_rect.right - bar_rect.left) / 2;
        (bar_center_x - width_px / 2, bar_rect.bottom)
    } else {
        let mon_width = mon.bounds.right - mon.bounds.left;
        (
            mon.bounds.left + (mon_width - width_px) / 2,
            mon.bounds.top + mon.bar_height_px(),
        )
    };

    if let Err(e) = unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            width_px,
            height_px,
            appbar::show_flags(),
        )
    } {
        logger::error(format!("island::reposition: SetWindowPos failed: {e}"));
        return;
    }

    let new_rect = RECT {
        left: x,
        top: y,
        right: x + width_px,
        bottom: y + height_px,
    };

    if let Ok(mut guard) = STATE.lock() {
        guard.window_rect = new_rect;
        guard.dpi = mon.dpi;
    }

    if GLASS_MODE.load(Ordering::SeqCst) {
        reassert_region();
    }

    logger::info(format!(
        "Island positioned: rect=({}, {}, {}, {}) size={}x{} dpi={}",
        new_rect.left, new_rect.top, new_rect.right, new_rect.bottom, width_px, height_px, mon.dpi
    ));
}

pub fn set_glass_mode(enabled: bool) {
    let prev = GLASS_MODE.swap(enabled, Ordering::SeqCst);
    let raw = ISLAND_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);

    if enabled {
        // In Glass mode, the window region clips the island to the pill, so clicks outside
        // already pass through without WS_EX_LAYERED | WS_EX_TRANSPARENT (which can block blur).
        set_click_through(hwnd, false);
        if let Ok(mut guard) = STATE.lock() {
            guard.click_through = false;
            if !prev {
                guard.last_region = None;
            }
        }
        apply_current_region_now(hwnd);
    } else if prev {
        // Cozy mode: clear window region and restore layered click-through toggling.
        unsafe {
            let _ = SetWindowRgn(hwnd, HRGN::default(), true);
        }
        if let Ok(mut log_guard) = LAST_REGION_LOG.lock() {
            *log_guard = None;
        }
        let want_ct = if let Ok(mut guard) = STATE.lock() {
            guard.last_region = None;
            let ct = !guard.hovered;
            guard.click_through = ct;
            ct
        } else {
            true
        };
        set_click_through(hwnd, want_ct);
    }
}

pub fn reassert_region() {
    if !GLASS_MODE.load(Ordering::SeqCst) {
        return;
    }
    let raw = ISLAND_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    if let Ok(mut guard) = STATE.lock() {
        guard.last_region = None;
    }
    apply_current_region_now(HWND(raw as *mut std::ffi::c_void));
}

pub fn current_region_size() -> (i32, i32) {
    if let Ok(guard) = STATE.lock() {
        if let Some(r) = guard.last_region {
            return r.size();
        }
        if let Some(r) = RegionBox::from_pill(guard.pill_rect, guard.dpi) {
            return r.size();
        }
    }
    (0, 0)
}

fn apply_round_rect_region(hwnd: HWND, r: RegionBox) {
    let hrgn = unsafe { CreateRoundRectRgn(r.x1, r.y1, r.x2, r.y2, r.dia, r.dia) };
    if hrgn.is_invalid() {
        logger::warn(format!(
            "island: CreateRoundRectRgn({}, {}, {}, {}, {}) failed",
            r.x1, r.y1, r.x2, r.y2, r.dia
        ));
        return;
    }
    // The OS owns hrgn on success (non-zero return); only delete on failure.
    let res = unsafe { SetWindowRgn(hwnd, hrgn, true) };
    if res == 0 {
        let _ = unsafe { DeleteObject(hrgn) };
        logger::warn(format!(
            "island: SetWindowRgn({}, {}, {}, {}, {}) failed",
            r.x1, r.y1, r.x2, r.y2, r.dia
        ));
        return;
    }

    let mut box_rect = RECT::default();
    let rgn_type = unsafe { GetWindowRgnBox(hwnd, &mut box_rect) };
    let bad = rgn_type == RGN_ERROR
        || rgn_type == NULLREGION
        || (box_rect.left - r.x1).abs() > 1
        || (box_rect.top - r.y1).abs() > 1
        || (box_rect.right - r.x2).abs() > 1
        || (box_rect.bottom - r.y2).abs() > 1;
    let line = if bad {
        format!(
            "island region MISSING: type={} box=({},{},{},{}) expected=({},{},{},{})",
            rgn_type.0,
            box_rect.left,
            box_rect.top,
            box_rect.right,
            box_rect.bottom,
            r.x1,
            r.y1,
            r.x2,
            r.y2
        )
    } else {
        format!(
            "island region ok: box=({},{},{},{}) expected=({},{},{},{}) dia={}",
            box_rect.left,
            box_rect.top,
            box_rect.right,
            box_rect.bottom,
            r.x1,
            r.y1,
            r.x2,
            r.y2,
            r.dia
        )
    };
    let should_log = if let Ok(mut guard) = LAST_REGION_LOG.lock() {
        if guard.as_deref() == Some(line.as_str()) {
            false
        } else {
            *guard = Some(line.clone());
            true
        }
    } else {
        true
    };
    if should_log {
        if bad {
            logger::warn(line);
        } else {
            logger::info(line);
        }
    }
}

fn apply_current_region_now(hwnd: HWND) {
    let next = {
        let Ok(mut guard) = STATE.lock() else {
            return;
        };
        let Some(r) = RegionBox::from_pill(guard.pill_rect, guard.dpi) else {
            return;
        };
        if guard.last_region == Some(r) {
            return;
        }
        guard.last_region = Some(r);
        r
    };
    apply_round_rect_region(hwnd, next);
}

/// Hides the island and stops cursor polling while a fullscreen app is up.
/// Showing it again is done by `reposition`; this only restarts the timer.
pub fn set_suspended(suspend: bool) {
    let raw = ISLAND_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);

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
    let glass = GLASS_MODE.load(Ordering::SeqCst);
    if let Ok(mut state) = STATE.lock() {
        state.is_near = false;
        state.hovered = false;
        state.click_through = !glass;
    }
    if !glass {
        set_click_through(hwnd, true);
    }
    if let Some(app) = APP_HANDLE.get() {
        if let Err(e) = app.emit_to("island", "island-hover", false) {
            logger::warn(format!("island: emit_to('island-hover') failed: {e}"));
        }
    }
}

pub fn update_pill_rect(rect: PillRect) {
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

    let next_region = if let Ok(mut guard) = STATE.lock() {
        guard.pill_rect = rect;
        if GLASS_MODE.load(Ordering::SeqCst) {
            match RegionBox::from_pill(rect, guard.dpi) {
                Some(r) if guard.last_region != Some(r) => {
                    guard.last_region = Some(r);
                    Some(r)
                }
                _ => None,
            }
        } else {
            None
        }
    } else {
        None
    };

    if let Some(region) = next_region {
        let raw = ISLAND_HWND.load(Ordering::SeqCst);
        if raw != 0 {
            if let Some(app) = APP_HANDLE.get() {
                let _ = app.run_on_main_thread(move || {
                    if GLASS_MODE.load(Ordering::SeqCst) {
                        apply_round_rect_region(HWND(raw as *mut std::ffi::c_void), region);
                    }
                });
            }
        }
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

        let in_pill = if near {
            let p = state.pill_rect;
            let p_left = wr.left + (p.x * scale).floor() as i32;
            let p_top = wr.top + (p.y * scale).floor() as i32;
            let p_right = wr.left + ((p.x + p.width) * scale).ceil() as i32;
            let p_bottom = wr.top + ((p.y + p.height) * scale).ceil() as i32;
            pt.x >= p_left && pt.x < p_right && pt.y >= p_top && pt.y < p_bottom
        } else {
            false
        };

        // Do not snap open or intercept a drag if the user started dragging a window outside the pill.
        let want_hover = if !state.hovered && in_pill && lbutton_down {
            false
        } else {
            in_pill
        };

        let glass = GLASS_MODE.load(Ordering::SeqCst);
        let ct_change = if glass {
            None
        } else {
            let want_click_through = !want_hover;
            if want_click_through != state.click_through {
                state.click_through = want_click_through;
                Some(want_click_through)
            } else {
                None
            }
        };

        let hover_change = if want_hover != state.hovered {
            state.hovered = want_hover;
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
