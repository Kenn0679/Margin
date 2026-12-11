use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::Deserialize;
use tauri::{AppHandle, Emitter};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowLongPtrW, KillTimer, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, GWL_EXSTYLE, HWND_TOPMOST, SW_HIDE, WM_NCDESTROY, WM_TIMER, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

use crate::config::BarEdge;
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

struct IslandState {
    window_rect: RECT,
    dpi: u32,
    pill_rect: PillRect,
    is_near: bool,
    click_through: bool,
    hovered: bool,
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
    pill_rect: PillRect {
        x: 185.0,
        y: 4.0,
        width: 110.0,
        height: 30.0,
        radius: 15.0,
    },
    is_near: false,
    click_through: true,
    hovered: false,
    suspended: false,
});

/// Anchor strip that the island sits directly below.
/// For a top bar this is the bar itself (falling back to the top of the primary monitor before
/// the first AppBar reposition). For other edges the island stays horizontally centred on the
/// full monitor bounds at the top of the work area (so a top-docked taskbar is not covered).
/// Note: vertical offset (4px under a top bar, 12px otherwise) is applied inside the island UI
/// via `.island-stage`, so `top = anchor.bottom` directly with no double gap.
fn island_anchor(mon: &monitor::MonitorInfo, edge: BarEdge, last_bar: Option<RECT>) -> RECT {
    match edge {
        BarEdge::Top => last_bar.unwrap_or(RECT {
            left: mon.bounds.left,
            top: mon.bounds.top,
            right: mon.bounds.right,
            bottom: mon.bounds.top + mon.bar_height_px(),
        }),
        BarEdge::Bottom | BarEdge::Left | BarEdge::Right => RECT {
            left: mon.bounds.left,
            top: mon.work.top,
            right: mon.bounds.right,
            bottom: mon.work.top,
        },
    }
}

/// Physical rect of the transparent click-through island window for a given anchor strip.
fn island_rect(anchor: RECT, mon: &monitor::MonitorInfo) -> RECT {
    let width_px = mon.scale_logical(ISLAND_LOGICAL_WIDTH);
    let height_px = mon.scale_logical(ISLAND_LOGICAL_HEIGHT);
    let center_x = anchor.left + (anchor.right - anchor.left) / 2;
    let left = center_x - width_px / 2;
    let top = anchor.bottom;
    RECT {
        left,
        top,
        right: left + width_px,
        bottom: top + height_px,
    }
}

fn compute_island_rect(
    mon: &monitor::MonitorInfo,
    edge: BarEdge,
    last_bar: Option<RECT>,
) -> RECT {
    let anchor = island_anchor(mon, edge, last_bar);
    island_rect(anchor, mon)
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

/// Repositions the island only when its computed rect or DPI changed (used after work-area
/// notifications where the bar itself did not move).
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
    let primary_edge = crate::config::effective_edge(&mon.name);
    let new_rect = compute_island_rect(&mon, primary_edge, appbar::primary_bar_rect());
    if !force && new_rect == prev_rect && mon.dpi == prev_dpi {
        return;
    }

    let width_px = new_rect.right - new_rect.left;
    let height_px = new_rect.bottom - new_rect.top;

    if let Err(e) = unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            new_rect.left,
            new_rect.top,
            width_px,
            height_px,
            appbar::primary_show_flags(),
        )
    } {
        logger::error(format!("island::reposition: SetWindowPos failed: {e}"));
        return;
    }

    if let Ok(mut guard) = STATE.lock() {
        guard.window_rect = new_rect;
        guard.dpi = mon.dpi;
    }

    logger::info(format!(
        "Island positioned: primary={} edge={} rect=({}, {}, {}, {}) size={}x{} dpi={}",
        mon.name,
        primary_edge.as_str(),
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
                    state.hovered = false;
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

    if let Ok(mut guard) = STATE.lock() {
        guard.pill_rect = rect;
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

        let want_click_through = !want_hover;
        let ct_change = if want_click_through != state.click_through {
            state.click_through = want_click_through;
            Some(want_click_through)
        } else {
            None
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn island_top_edge_matches_bar_and_fallback() {
        monitor::set_bar_logical_height(38);
        let mon = monitor::MonitorInfo {
            name: "DISPLAY1".to_string(),
            bounds: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            work: RECT {
                left: 0,
                top: 38,
                right: 1920,
                bottom: 1032,
            },
            dpi: 96,
            is_primary: true,
        };
        let bar = RECT {
            left: 48,
            top: 0,
            right: 1920,
            bottom: 38,
        };

        // With explicit bar rect (e.g. left taskbar pushes bar.left to 48)
        assert_eq!(
            compute_island_rect(&mon, BarEdge::Top, Some(bar)),
            RECT {
                left: 744,
                top: 38,
                right: 1224,
                bottom: 238
            }
        );

        // Fallback when last_bar is None
        assert_eq!(
            compute_island_rect(&mon, BarEdge::Top, None),
            RECT {
                left: 720,
                top: 38,
                right: 1200,
                bottom: 238
            }
        );
    }

    #[test]
    fn island_non_top_edges_center_on_monitor_at_work_top() {
        // Primary monitor with a 48px top-docked taskbar and a left bar shrinking work.left.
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
                bottom: 1080,
            },
            dpi: 96,
            is_primary: true,
        };
        let bar_left = RECT {
            left: 0,
            top: 48,
            right: 38,
            bottom: 1080,
        };
        let bar_right = RECT {
            left: 1882,
            top: 48,
            right: 1920,
            bottom: 1080,
        };
        let bar_bottom = RECT {
            left: 0,
            top: 1042,
            right: 1920,
            bottom: 1080,
        };

        for (edge, bar) in [
            (BarEdge::Bottom, Some(bar_bottom)),
            (BarEdge::Left, Some(bar_left)),
            (BarEdge::Right, Some(bar_right)),
            (BarEdge::Left, None),
        ] {
            // Centered on mon.bounds (center_x = 960), top at work.top (48)
            assert_eq!(
                compute_island_rect(&mon, edge, bar),
                RECT {
                    left: 720,
                    top: 48,
                    right: 1200,
                    bottom: 248
                },
                "edge={edge:?}"
            );
        }
    }

    #[test]
    fn island_non_top_edge_with_negative_monitor_origin() {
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
                top: -1080,
                right: -38,
                bottom: -48,
            },
            dpi: 96,
            is_primary: true,
        };
        assert_eq!(
            compute_island_rect(&mon, BarEdge::Right, None),
            RECT {
                left: -1200,
                top: -1080,
                right: -720,
                bottom: -880
            }
        );
    }
}
