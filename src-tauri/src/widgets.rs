use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewUrl};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LBUTTON, VK_MENU, VK_RBUTTON,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetCursorPos, GetSystemMetrics, GetWindow,
    GetWindowLongPtrW, GetWindowRect, IsWindow, IsWindowVisible, KillTimer,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_HWNDPARENT,
    GWL_EXSTYLE, GW_OWNER, HWND_BOTTOM, MA_NOACTIVATE, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, SET_WINDOW_POS_FLAGS, SM_SWAPBUTTON, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, WINDOWPOS,
    WM_DPICHANGED, WM_NCDESTROY, WM_POWERBROADCAST, WM_TIMER,
    WM_WINDOWPOSCHANGING, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};

use crate::config::{CardSize, WidgetPosition, WidgetsConfig};
use crate::{config, focus, logger, monitor, webview_visibility};

pub const WIDGET_LOGICAL_WIDTH: f64 = 320.0;
pub const WIDGET_TOP_OFFSET_LOGICAL: f64 = 120.0;
pub const WIDGET_STACK_GAP_LOGICAL: f64 = 16.0;
pub const WIDGET_CARD_RADIUS_LOGICAL: f64 = 20.0;
pub const DEFAULT_CLOCK_LOGICAL_HEIGHT: f64 = 136.0;
pub const DEFAULT_NOW_PLAYING_LOGICAL_HEIGHT: f64 = 180.0;
pub const DEFAULT_SYSTEM_LOGICAL_HEIGHT: f64 = 128.0;
pub const DEFAULT_BATTERIES_LOGICAL_HEIGHT: f64 = 158.0;
pub const DEFAULT_POMODORO_LOGICAL_HEIGHT: f64 = 162.0;
pub const DEFAULT_NOTES_LOGICAL_HEIGHT: f64 = 120.0;
pub const DEFAULT_WEATHER_LOGICAL_HEIGHT: f64 = 156.0;

/// Edit Widgets mode: positions and Notes sizes snap to this grid (Alt held: no snapping).
pub const EDIT_GRID_LOGICAL: f64 = 8.0;
/// Edit Widgets mode: a dropped or resized card keeps this distance from work-area edges
/// (the work area already excludes the bar and the taskbar).
pub const EDIT_SAFE_MARGIN_LOGICAL: f64 = 12.0;
pub const DRAG_THRESHOLD_LOGICAL: f64 = 5.0;

const MIN_LOGICAL_WIDTH: f64 = 120.0;
const MAX_LOGICAL_WIDTH: f64 = 640.0;
const MIN_LOGICAL_HEIGHT: f64 = 40.0;
const MAX_LOGICAL_HEIGHT: f64 = 900.0;

const NEAR_MARGIN_LOGICAL: f64 = 40.0;
const POLL_DRAG_MS: u32 = 10;
const POLL_NEAR_MS: u32 = 16;
const POLL_FAR_MS: u32 = 250;

const OWNER_HEALTH_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const SHELL_DEFVIEW_GRACE: Duration = Duration::from_secs(4);
const RECOVERY_POLL_FAST: Duration = Duration::from_millis(200);
const RECOVERY_POLL_SLOW: Duration = Duration::from_millis(1000);
const RECOVERY_FAST_WINDOW: Duration = Duration::from_secs(5);

const WIDGET_SUBCLASS_ID: usize = 5001;
const WIDGET_TIMER_ID: usize = 5002;

/// Registry of desktop widgets. Adding a new widget later only requires adding a variant here,
/// a config slot in `WidgetsConfig`, and a card component in the frontend — all window lifecycle,
/// desktop-shell ownership, hit-testing, snapping, clamping, and drag logic are shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetId {
    Clock,
    NowPlaying,
    System,
    Batteries,
    Pomodoro,
    Notes,
    Weather,
}

impl WidgetId {
    pub const ALL: [WidgetId; 7] = [
        WidgetId::Clock,
        WidgetId::NowPlaying,
        WidgetId::System,
        WidgetId::Batteries,
        WidgetId::Pomodoro,
        WidgetId::Notes,
        WidgetId::Weather,
    ];

    pub const NATIVE_ALL: [WidgetId; 7] = Self::ALL;

    /// Returns `true` for widgets hosted in native Direct2D layered windows (`src-tauri/src/ui/`).
    /// Every widget is native since N7a; the WebView2 host branches stay until N8b removes them.
    pub const fn is_native(self) -> bool {
        true
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Clock => "clock",
            Self::NowPlaying => "now_playing",
            Self::System => "system",
            Self::Batteries => "batteries",
            Self::Pomodoro => "pomodoro",
            Self::Notes => "notes",
            Self::Weather => "weather",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Clock => "Margin Clock",
            Self::NowPlaying => "Margin Now Playing",
            Self::System => "Margin System",
            Self::Batteries => "Margin Batteries",
            Self::Pomodoro => "Margin Focus Timer",
            Self::Notes => "Margin Notes",
            Self::Weather => "Margin Weather",
        }
    }

    pub const fn default_logical_size(self) -> (f64, f64) {
        match self {
            Self::Clock => (WIDGET_LOGICAL_WIDTH, DEFAULT_CLOCK_LOGICAL_HEIGHT),
            Self::NowPlaying => (WIDGET_LOGICAL_WIDTH, DEFAULT_NOW_PLAYING_LOGICAL_HEIGHT),
            Self::System => (WIDGET_LOGICAL_WIDTH, DEFAULT_SYSTEM_LOGICAL_HEIGHT),
            Self::Batteries => (WIDGET_LOGICAL_WIDTH, DEFAULT_BATTERIES_LOGICAL_HEIGHT),
            Self::Pomodoro => (WIDGET_LOGICAL_WIDTH, DEFAULT_POMODORO_LOGICAL_HEIGHT),
            Self::Notes => (WIDGET_LOGICAL_WIDTH, DEFAULT_NOTES_LOGICAL_HEIGHT),
            Self::Weather => (WIDGET_LOGICAL_WIDTH, DEFAULT_WEATHER_LOGICAL_HEIGHT),
        }
    }

    pub const fn default_visible(self) -> bool {
        match self {
            Self::Clock
            | Self::System
            | Self::Batteries
            | Self::Pomodoro
            | Self::Notes
            | Self::Weather => true,
            Self::NowPlaying => false,
        }
    }

    pub const fn bit(self) -> u8 {
        match self {
            Self::Clock => 1 << 0,
            Self::NowPlaying => 1 << 1,
            Self::System => 1 << 2,
            Self::Batteries => 1 << 3,
            Self::Pomodoro => 1 << 4,
            Self::Notes => 1 << 5,
            Self::Weather => 1 << 6,
        }
    }

    pub const fn default_column(self) -> usize {
        match self {
            Self::Clock | Self::NowPlaying => 0,
            Self::System | Self::Batteries | Self::Weather => 1,
            Self::Pomodoro | Self::Notes => 2,
        }
    }

    pub const fn default_row(self) -> usize {
        match self {
            Self::Clock | Self::System | Self::Pomodoro => 0,
            Self::NowPlaying | Self::Batteries | Self::Notes => 1,
            Self::Weather => 2,
        }
    }

    pub fn default_column_predecessors(self) -> Vec<WidgetId> {
        let col = self.default_column();
        let row = self.default_row();
        WidgetId::ALL
            .iter()
            .copied()
            .filter(|w| w.default_column() == col && w.default_row() < row)
            .collect()
    }

    pub fn has_default_column_dependents(self) -> bool {
        let col = self.default_column();
        let row = self.default_row();
        WidgetId::ALL
            .iter()
            .any(|w| w.default_column() == col && w.default_row() > row)
    }

    const fn to_ref_data(self) -> usize {
        match self {
            Self::Clock => 1,
            Self::NowPlaying => 2,
            Self::System => 3,
            Self::Batteries => 4,
            Self::Pomodoro => 5,
            Self::Notes => 6,
            Self::Weather => 7,
        }
    }

    const fn from_ref_data(data: usize) -> Option<Self> {
        match data {
            1 => Some(Self::Clock),
            2 => Some(Self::NowPlaying),
            3 => Some(Self::System),
            4 => Some(Self::Batteries),
            5 => Some(Self::Pomodoro),
            6 => Some(Self::Notes),
            7 => Some(Self::Weather),
            _ => None,
        }
    }
}

pub fn active_mask_for_config(cfg: &WidgetsConfig) -> u8 {
    // Zen Rail shows no desktop cards; saved positions stay in config for Canvas.
    if !cfg.cards_shown() {
        return 0;
    }
    let mut mask = 0u8;
    for id in WidgetId::ALL {
        if cfg.is_widget_enabled(id.key()) {
            mask |= id.bit();
        }
    }
    mask
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct CardHitRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPlacement {
    pub monitor_name: String,
    pub rect: RECT,
    pub dpi: u32,
    pub used_fallback: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DragFrame {
    pub monitor_name: String,
    pub logical_x: i32,
    pub logical_y: i32,
    pub rect: RECT,
    pub dpi: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SanitizedCardLayout {
    pub width: f64,
    pub height: f64,
    pub radius: f64,
    pub visible: bool,
}

/// Validates and normalizes logical dimensions for a single widget card.
pub fn sanitize_card_layout(
    width: f64,
    height: f64,
    radius: f64,
    visible: bool,
) -> Option<SanitizedCardLayout> {
    if !visible {
        let clean_w = if width.is_finite() && width > 0.0 {
            width.ceil().clamp(MIN_LOGICAL_WIDTH, MAX_LOGICAL_WIDTH)
        } else {
            WIDGET_LOGICAL_WIDTH
        };
        let clean_h = if height.is_finite() && height > 0.0 {
            height.ceil().clamp(MIN_LOGICAL_HEIGHT, MAX_LOGICAL_HEIGHT)
        } else {
            DEFAULT_NOW_PLAYING_LOGICAL_HEIGHT
        };
        let clean_r = if radius.is_finite() && radius >= 0.0 {
            radius
        } else {
            WIDGET_CARD_RADIUS_LOGICAL
        };
        return Some(SanitizedCardLayout {
            width: clean_w,
            height: clean_h,
            radius: clean_r,
            visible: false,
        });
    }

    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }

    let clean_w = width.ceil().clamp(MIN_LOGICAL_WIDTH, MAX_LOGICAL_WIDTH);
    let clean_h = height.ceil().clamp(MIN_LOGICAL_HEIGHT, MAX_LOGICAL_HEIGHT);
    let clean_r = if radius.is_finite() && radius >= 0.0 {
        radius
    } else {
        WIDGET_CARD_RADIUS_LOGICAL
    };

    Some(SanitizedCardLayout {
        width: clean_w,
        height: clean_h,
        radius: clean_r,
        visible: true,
    })
}

pub fn effective_work_area(mon: &monitor::MonitorInfo) -> RECT {
    if mon.work.right > mon.work.left && mon.work.bottom > mon.work.top {
        mon.work
    } else {
        mon.bounds
    }
}

fn scale_offset(logical: f64, dpi: u32) -> i32 {
    ((logical * dpi.max(1) as f64) / 96.0).round() as i32
}

/// Maps a 0-based default column index to its signed horizontal column offset from the centre:
/// 0 -> 0 (centre), 1 -> +1 (16px to the right), 2 -> -1 (16px to the left), 3 -> +2, 4 -> -2, ...
pub const fn default_column_offset(column_index: usize) -> i32 {
    if column_index == 0 {
        0
    } else if column_index % 2 == 1 {
        column_index.div_ceil(2) as i32
    } else {
        -((column_index / 2) as i32)
    }
}

/// Computes the default physical screen rectangle for any column index and preceding row heights
/// on `mon`. Column 0 sits horizontally centred; column 1 sits 16 logical px to its right;
/// column 2 sits 16 logical px to its left; further columns alternate outward. Row 0 in every
/// column starts 120 logical px below the work area top, and subsequent rows stack 16 logical px
/// below the preceding cards in that column.
pub fn compute_default_slot_rect(
    column_index: usize,
    preceding_logical_heights: &[f64],
    mon: &monitor::MonitorInfo,
    logical_w: f64,
    logical_h: f64,
) -> RECT {
    let area = effective_work_area(mon);
    let width_px = mon.scale_logical(logical_w);
    let height_px = mon.scale_logical(logical_h);
    let col_width_px = mon.scale_logical(WIDGET_LOGICAL_WIDTH);
    let gap_px = scale_offset(WIDGET_STACK_GAP_LOGICAL, mon.dpi);

    let top_offset_logical = WIDGET_TOP_OFFSET_LOGICAL
        + preceding_logical_heights
            .iter()
            .map(|h| h.max(MIN_LOGICAL_HEIGHT) + WIDGET_STACK_GAP_LOGICAL)
            .sum::<f64>();
    let top_offset_px = scale_offset(top_offset_logical, mon.dpi);

    let center_x = area.left + (area.right - area.left) / 2;
    let center_col_left = center_x - col_width_px / 2;
    let col_offset = default_column_offset(column_index);
    let raw_left = center_col_left + col_offset * (col_width_px + gap_px);
    let raw_top = area.top + top_offset_px;

    let max_left = (area.right - width_px).max(area.left);
    let max_top = (area.bottom - height_px).max(area.top);
    let left = raw_left.clamp(area.left, max_left);
    let top = raw_top.clamp(area.top, max_top);

    RECT {
        left,
        top,
        right: left + width_px,
        bottom: top + height_px,
    }
}

/// Computes the default physical screen rectangle for `id` on `mon`.
pub fn compute_default_widget_rect(
    id: WidgetId,
    mon: &monitor::MonitorInfo,
    logical_w: f64,
    logical_h: f64,
    preceding_logical_heights: &[f64],
) -> RECT {
    compute_default_slot_rect(
        id.default_column(),
        preceding_logical_heights,
        mon,
        logical_w,
        logical_h,
    )
}

/// Clamps logical `(x, y)` (relative to `mon`'s work area origin) to integer logical px so that
/// the resulting card is always fully inside `mon`'s work area in both logical and physical px.
pub fn clamp_logical_to_work_area(
    x: f64,
    y: f64,
    card_w: f64,
    card_h: f64,
    mon: &monitor::MonitorInfo,
) -> (i32, i32) {
    let area = effective_work_area(mon);
    let scale = mon.dpi.max(1) as f64 / 96.0;
    let work_w = ((area.right - area.left) as f64 / scale).max(0.0);
    let work_h = ((area.bottom - area.top) as f64 / scale).max(0.0);

    let max_x_f = (work_w - card_w).max(0.0);
    let max_y_f = (work_h - card_h).max(0.0);

    let mut cx = x.clamp(0.0, max_x_f).round() as i32;
    let mut cy = y.clamp(0.0, max_y_f).round() as i32;

    let width_px = mon.scale_logical(card_w);
    let height_px = mon.scale_logical(card_h);
    let max_left_px = (area.right - width_px).max(area.left);
    let max_top_px = (area.bottom - height_px).max(area.top);

    // Guard against 1px fractional-DPI rounding pushing the right/bottom edge outside `area`.
    while cx > 0 && area.left + scale_offset(cx as f64, mon.dpi) > max_left_px {
        cx -= 1;
    }
    while cy > 0 && area.top + scale_offset(cy as f64, mon.dpi) > max_top_px {
        cy -= 1;
    }

    (cx.max(0), cy.max(0))
}

/// Converts work-area-relative logical coordinates `(x, y)` on `mon` into a physical `RECT`.
/// When `clamp_to_work` is true, clamps the physical rect inside `mon`'s work area.
pub fn logical_pos_to_physical_rect(
    mon: &monitor::MonitorInfo,
    x: f64,
    y: f64,
    logical_w: f64,
    logical_h: f64,
    clamp_to_work: bool,
) -> RECT {
    let area = effective_work_area(mon);
    let width_px = mon.scale_logical(logical_w);
    let height_px = mon.scale_logical(logical_h);
    let mut left = area.left + scale_offset(x, mon.dpi);
    let mut top = area.top + scale_offset(y, mon.dpi);

    if clamp_to_work {
        let max_left = (area.right - width_px).max(area.left);
        let max_top = (area.bottom - height_px).max(area.top);
        left = left.clamp(area.left, max_left);
        top = top.clamp(area.top, max_top);
    }

    RECT {
        left,
        top,
        right: left + width_px,
        bottom: top + height_px,
    }
}

/// Resolves the physical placement for widget `id` given its optional saved config position and
/// the currently connected monitors.
/// - If `saved` names a connected monitor: uses `saved.(x, y)` clamped inside that monitor's work area.
/// - If `saved` names an unplugged monitor: falls back to the primary monitor at the default place
///   (`used_fallback = true`), without mutating the saved values.
/// - If `saved` is `None`: uses the primary monitor at the default place.
pub fn resolve_widget_placement(
    id: WidgetId,
    saved: Option<&WidgetPosition>,
    logical_w: f64,
    logical_h: f64,
    preceding_logical_heights: &[f64],
    monitors: &[monitor::MonitorInfo],
) -> Option<ResolvedPlacement> {
    let primary = monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())?;

    if let Some(pos) = saved {
        if let Some(mon) = monitors.iter().find(|m| m.name == pos.monitor) {
            let rect = logical_pos_to_physical_rect(
                mon,
                pos.x as f64,
                pos.y as f64,
                logical_w,
                logical_h,
                true,
            );
            return Some(ResolvedPlacement {
                monitor_name: mon.name.clone(),
                rect,
                dpi: mon.dpi,
                used_fallback: false,
            });
        }

        let rect = compute_default_widget_rect(
            id,
            primary,
            logical_w,
            logical_h,
            preceding_logical_heights,
        );
        return Some(ResolvedPlacement {
            monitor_name: primary.name.clone(),
            rect,
            dpi: primary.dpi,
            used_fallback: true,
        });
    }

    let rect = compute_default_widget_rect(
        id,
        primary,
        logical_w,
        logical_h,
        preceding_logical_heights,
    );
    Some(ResolvedPlacement {
        monitor_name: primary.name.clone(),
        rect,
        dpi: primary.dpi,
        used_fallback: false,
    })
}

/// Finds the monitor whose bounds contain `pt`, or the closest monitor if `pt` lies outside all.
pub fn monitor_at_point(
    monitors: &[monitor::MonitorInfo],
    pt: POINT,
) -> Option<&monitor::MonitorInfo> {
    if let Some(found) = monitors.iter().find(|m| {
        pt.x >= m.bounds.left
            && pt.x < m.bounds.right
            && pt.y >= m.bounds.top
            && pt.y < m.bounds.bottom
    }) {
        return Some(found);
    }

    monitors.iter().min_by_key(|m| {
        let max_x = (m.bounds.right - 1).max(m.bounds.left);
        let max_y = (m.bounds.bottom - 1).max(m.bounds.top);
        let cx = pt.x.clamp(m.bounds.left, max_x) as i64;
        let cy = pt.y.clamp(m.bounds.top, max_y) as i64;
        let dx = pt.x as i64 - cx;
        let dy = pt.y as i64 - cy;
        dx * dx + dy * dy
    })
}

/// Rounds a logical coordinate or length to the nearest `EDIT_GRID_LOGICAL` (8px) step.
pub fn snap_to_grid(v: f64) -> f64 {
    (v / EDIT_GRID_LOGICAL).round() * EDIT_GRID_LOGICAL
}

/// Places a card on one axis of its work area for a drop in Edit Widgets mode: snaps `raw` to the
/// 8px grid (unless `snap` is false) and keeps the card at least `EDIT_SAFE_MARGIN_LOGICAL` from
/// both edges, staying on the grid when it can. A card too big for the margins sits at the margin.
pub fn place_on_axis(raw: f64, size: f64, extent: f64, snap: bool) -> f64 {
    let min = EDIT_SAFE_MARGIN_LOGICAL;
    let max = (extent - EDIT_SAFE_MARGIN_LOGICAL - size).max(min);
    if !snap {
        return raw.clamp(min, max);
    }
    let lo = (min / EDIT_GRID_LOGICAL).ceil() * EDIT_GRID_LOGICAL;
    let hi = (max / EDIT_GRID_LOGICAL).floor() * EDIT_GRID_LOGICAL;
    if lo > hi {
        return min;
    }
    snap_to_grid(raw).clamp(lo, hi)
}

/// Notes size for a resize drag: snapped to the 8px grid (unless `snap` is false), kept within
/// 240x160..520x440 and within the room left before the safe margin (`avail_w`, `avail_h`), but
/// never below the minimum.
pub fn notes_size_after_resize(
    raw_w: f64,
    raw_h: f64,
    avail_w: f64,
    avail_h: f64,
    snap: bool,
) -> (f64, f64) {
    let (min_w, min_h) = config::NOTES_MIN_SIZE;
    let (max_w, max_h) = config::NOTES_MAX_SIZE;
    let fit = |raw: f64, min: u32, max: u32, avail: f64| {
        let (min, max) = (min as f64, max as f64);
        let v = if snap { snap_to_grid(raw) } else { raw.round() };
        // `min`/`max` are grid multiples, so a clamped grid value stays on the grid.
        let room = if snap { (avail / EDIT_GRID_LOGICAL).floor() * EDIT_GRID_LOGICAL } else { avail.floor() };
        v.clamp(min, max).min(room.max(min))
    };
    (fit(raw_w, min_w, max_w, avail_w), fit(raw_h, min_h, max_h, avail_h))
}

/// Scale step (100, 125 or 150) for a fixed-layout card resized to `raw_w` logical px wide: the
/// step nearest the dragged width, lowered while the scaled card would not fit the room left
/// before the safe margin. Never below 100.
pub fn scale_step_after_resize(
    base_w: f64,
    base_h: f64,
    raw_w: f64,
    avail_w: f64,
    avail_h: f64,
) -> u32 {
    if base_w <= 0.0 || !raw_w.is_finite() {
        return 100;
    }
    let wanted = raw_w / base_w * 100.0;
    let steps = config::CARD_SCALE_STEPS;
    let mut idx = steps
        .iter()
        .enumerate()
        .min_by(|a, b| {
            let da = (*a.1 as f64 - wanted).abs();
            let db = (*b.1 as f64 - wanted).abs();
            da.total_cmp(&db)
        })
        .map_or(0, |(i, _)| i);
    while idx > 0 {
        let f = steps[idx] as f64 / 100.0;
        if base_w * f <= avail_w + 0.5 && base_h * f <= avail_h + 0.5 {
            break;
        }
        idx -= 1;
    }
    steps[idx]
}

/// Returns true once the cursor has moved at least `DRAG_THRESHOLD_LOGICAL` logical px from `start`.
pub fn exceeds_drag_threshold(start: POINT, current: POINT, dpi: u32) -> bool {
    let scale = dpi.max(1) as f64 / 96.0;
    let dx = (current.x - start.x) as f64 / scale;
    let dy = (current.y - start.y) as f64 / scale;
    dx * dx + dy * dy >= DRAG_THRESHOLD_LOGICAL * DRAG_THRESHOLD_LOGICAL
}

/// Computes the dragged widget's target monitor, logical work-area coordinates, and physical rect
/// for a pointer sample `pt`.
/// - During active drag (`finalize = false`), allows the card to cross monitor boundaries smoothly
///   without clamping to work-area edges, while still scaling to the target monitor's DPI and
///   snapping to the 8px grid (unless `alt_held`).
/// - On release (`finalize = true`), places the card inside the target monitor's work area with
///   the 12px safe margin, on the grid unless `alt_held`.
#[allow(clippy::too_many_arguments)]
pub fn compute_drag_frame(
    pt: POINT,
    anchor_logical_x: f64,
    anchor_logical_y: f64,
    card_w: f64,
    card_h: f64,
    monitors: &[monitor::MonitorInfo],
    alt_held: bool,
    finalize: bool,
) -> Option<DragFrame> {
    let mon = monitor_at_point(monitors, pt)?;
    let area = effective_work_area(mon);
    let scale = mon.dpi.max(1) as f64 / 96.0;
    let work_w = ((area.right - area.left) as f64 / scale).max(0.0);
    let work_h = ((area.bottom - area.top) as f64 / scale).max(0.0);

    let raw_x = (pt.x - area.left) as f64 / scale - anchor_logical_x;
    let raw_y = (pt.y - area.top) as f64 / scale - anchor_logical_y;
    let snap = !alt_held;

    if finalize {
        let placed_x = place_on_axis(raw_x, card_w, work_w, snap);
        let placed_y = place_on_axis(raw_y, card_h, work_h, snap);
        // Integer logical px, and a guard against fractional-DPI rounding past the work area.
        let (clamped_x, clamped_y) =
            clamp_logical_to_work_area(placed_x, placed_y, card_w, card_h, mon);
        let rect = logical_pos_to_physical_rect(
            mon,
            clamped_x as f64,
            clamped_y as f64,
            card_w,
            card_h,
            true,
        );
        Some(DragFrame {
            monitor_name: mon.name.clone(),
            logical_x: clamped_x,
            logical_y: clamped_y,
            rect,
            dpi: mon.dpi,
        })
    } else {
        let (x, y) = if snap {
            (snap_to_grid(raw_x), snap_to_grid(raw_y))
        } else {
            (raw_x, raw_y)
        };
        let rect = logical_pos_to_physical_rect(mon, x, y, card_w, card_h, false);
        Some(DragFrame {
            monitor_name: mon.name.clone(),
            logical_x: x.round() as i32,
            logical_y: y.round() as i32,
            rect,
            dpi: mon.dpi,
        })
    }
}

/// Card rect, logical size, saved size and saved position for a resize-drag sample `pt`.
/// The card's top-left (`origin`, physical px) stays put; Notes resizes freely on the 8px grid
/// (unless `alt_held`), other cards step between 100%, 125% and 150%. Both keep the 12px safe
/// margin on the right and bottom of `mon`'s work area.
pub fn compute_resize_frame(
    id: WidgetId,
    start: ResizeStart,
    origin: POINT,
    start_cursor: POINT,
    pt: POINT,
    mon: &monitor::MonitorInfo,
    alt_held: bool,
) -> (RECT, f64, f64, CardSize, WidgetPosition) {
    let area = effective_work_area(mon);
    let scale = mon.dpi.max(1) as f64 / 96.0;
    let x = ((origin.x - area.left) as f64 / scale).round().max(0.0);
    let y = ((origin.y - area.top) as f64 / scale).round().max(0.0);
    let work_w = (area.right - area.left) as f64 / scale;
    let work_h = (area.bottom - area.top) as f64 / scale;
    let avail_w = work_w - EDIT_SAFE_MARGIN_LOGICAL - x;
    let avail_h = work_h - EDIT_SAFE_MARGIN_LOGICAL - y;
    let raw_w = start.start_w + (pt.x - start_cursor.x) as f64 / scale;
    let raw_h = start.start_h + (pt.y - start_cursor.y) as f64 / scale;

    let (w, h, size) = if id == WidgetId::Notes {
        let (w, h) = notes_size_after_resize(raw_w, raw_h, avail_w, avail_h, !alt_held);
        (
            w,
            h,
            CardSize::Free {
                width: w as u32,
                height: h as u32,
            },
        )
    } else {
        let pct = scale_step_after_resize(start.base_w, start.base_h, raw_w, avail_w, avail_h);
        let f = pct as f64 / 100.0;
        (start.base_w * f, start.base_h * f, CardSize::Scale(pct))
    };
    let rect = RECT {
        left: origin.x,
        top: origin.y,
        right: origin.x + mon.scale_logical(w),
        bottom: origin.y + mon.scale_logical(h),
    };
    let pos = WidgetPosition {
        monitor: mon.name.clone(),
        x: x as i32,
        y: y as i32,
    };
    (rect, w, h, size, pos)
}

/// Tests whether physical screen point `pt` falls inside a rounded rectangle card (all four
/// corners rounded with radius `card.radius`) inside window rectangle `wr`.
pub fn point_in_rounded_rect(pt: POINT, wr: RECT, card: CardHitRect, scale: f64) -> bool {
    if card.width <= 0.0 || card.height <= 0.0 || scale <= 0.0 {
        return false;
    }

    let left = wr.left as f64 + card.x * scale;
    let top = wr.top as f64 + card.y * scale;
    let right = wr.left as f64 + (card.x + card.width) * scale;
    let bottom = wr.top as f64 + (card.y + card.height) * scale;

    if pt.x < left.floor() as i32
        || pt.x >= right.ceil() as i32
        || pt.y < top.floor() as i32
        || pt.y >= bottom.ceil() as i32
    {
        return false;
    }

    let r = (card.radius * scale)
        .min((right - left) * 0.5)
        .min((bottom - top) * 0.5)
        .max(0.0);
    if r <= 0.0 {
        return true;
    }

    let px = pt.x as f64 + 0.5;
    let py = pt.y as f64 + 0.5;

    let cx = if px < left + r {
        left + r
    } else if px > right - r {
        right - r
    } else {
        return true;
    };

    let cy = if py < top + r {
        top + r
    } else if py > bottom - r {
        bottom - r
    } else {
        return true;
    };

    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy <= r * r
}

pub fn point_in_any_card(pt: POINT, wr: RECT, cards: &[CardHitRect], scale: f64) -> bool {
    cards
        .iter()
        .any(|card| point_in_rounded_rect(pt, wr, *card, scale))
}

/// Decides `(in_card, click_through)` for the current cursor sample.
/// Passes through transparent corners and does not intercept a desktop marquee drag
/// that started outside the card.
pub fn decide_click_through(
    was_in_card: bool,
    pt: POINT,
    wr: RECT,
    cards: &[CardHitRect],
    scale: f64,
    near: bool,
    lbutton_down: bool,
) -> (bool, bool) {
    let raw_in_card = near && point_in_any_card(pt, wr, cards, scale);
    let effective_in_card = if !was_in_card && raw_in_card && lbutton_down {
        false
    } else {
        raw_in_card
    };
    (effective_in_card, !effective_in_card)
}

/// Toggles only `WS_EX_NOACTIVATE` in `ex_style` for Notes text-input focus mode,
/// leaving every other extended style bit (including `WS_EX_TOOLWINDOW` and click-through
/// `WS_EX_LAYERED | WS_EX_TRANSPARENT`) untouched.
pub fn compute_no_activate_ex_style(ex_style: isize, allow_activate: bool) -> isize {
    let no_activate = WS_EX_NOACTIVATE.0 as isize;
    if allow_activate {
        ex_style & !no_activate
    } else {
        ex_style | no_activate
    }
}

/// Returns `Some(MA_NOACTIVATE)` when `WM_MOUSEACTIVATE` on the Notes window must
/// suppress activation, or `None` when text-input focus mode is active.
pub fn notes_mouse_activate_override(allow_activate: bool) -> Option<u32> {
    if allow_activate {
        None
    } else {
        Some(MA_NOACTIVATE)
    }
}

/// Computes the desired `GWL_EXSTYLE` for a desktop widget window:
/// - Always `WS_EX_TOOLWINDOW` (no taskbar/Alt+Tab).
/// - `WS_EX_NOACTIVATE` unless `allow_activate` is true (Notes text-input focus mode).
/// - Never `WS_EX_APPWINDOW` or `WS_EX_TOPMOST`.
/// - Toggles `WS_EX_TRANSPARENT | WS_EX_LAYERED` for click-through on transparent regions.
pub fn compute_widget_ex_style_for(
    ex_style: isize,
    click_through: bool,
    allow_activate: bool,
) -> isize {
    let always_on = WS_EX_TOOLWINDOW.0 as isize;
    let always_off = (WS_EX_APPWINDOW.0 | WS_EX_TOPMOST.0) as isize;
    let no_activate = WS_EX_NOACTIVATE.0 as isize;
    let ct_bits = (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize;

    let mut base = (ex_style | always_on) & !always_off;
    if allow_activate {
        base &= !no_activate;
    } else {
        base |= no_activate;
    }
    if click_through {
        base | ct_bits
    } else {
        base & !ct_bits
    }
}

/// Computes the desired `GWL_EXSTYLE` for a standard non-activating desktop widget window.
#[cfg(test)]
pub fn compute_widget_ex_style(ex_style: isize, click_through: bool) -> isize {
    compute_widget_ex_style_for(ex_style, click_through, false)
}

/// Pure clamp applied on `WM_WINDOWPOSCHANGING`: pins any Z-order move to `HWND_BOTTOM`
/// (above its desktop shell owner, below normal app windows), and forces `SWP_NOACTIVATE`
/// unless `allow_activate` is true (Notes text-input focus mode).
pub fn clamp_widget_windowpos_for(
    flags: SET_WINDOW_POS_FLAGS,
    insert_after: HWND,
    allow_activate: bool,
) -> (SET_WINDOW_POS_FLAGS, HWND) {
    let clamped_flags = if allow_activate {
        flags
    } else {
        flags | SWP_NOACTIVATE
    };
    let clamped_insert_after = if (clamped_flags & SWP_NOZORDER) == SET_WINDOW_POS_FLAGS(0) {
        HWND_BOTTOM
    } else {
        insert_after
    };
    (clamped_flags, clamped_insert_after)
}

/// Pure clamp applied on `WM_WINDOWPOSCHANGING` for a standard non-activating widget.
#[cfg(test)]
pub fn clamp_widget_windowpos(
    flags: SET_WINDOW_POS_FLAGS,
    insert_after: HWND,
) -> (SET_WINDOW_POS_FLAGS, HWND) {
    clamp_widget_windowpos_for(flags, insert_after, false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAction {
    WaitForShell,
    Healthy,
    ReownExisting,
    RecreateWindow,
}

/// Decides how to recover (or verify) a widget window given current window/owner state
/// and the resolved desktop shell host.
pub fn decide_recovery_action(
    window_alive: bool,
    current_owner: isize,
    shell_host: isize,
    reown_succeeded: Option<bool>,
) -> RecoveryAction {
    if shell_host == 0 {
        return RecoveryAction::WaitForShell;
    }
    if !window_alive {
        return RecoveryAction::RecreateWindow;
    }
    if current_owner == shell_host {
        return RecoveryAction::Healthy;
    }
    if reown_succeeded == Some(false) {
        return RecoveryAction::RecreateWindow;
    }
    RecoveryAction::ReownExisting
}

pub fn make_widget_label(id: WidgetId, seq: u64) -> String {
    format!("widgets-{}-{seq}", id.key())
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DesktopShellHost {
    pub(crate) hwnd: HWND,
    pub(crate) has_defview: bool,
    pub(crate) desc: &'static str,
}

/// Resolves the top-level desktop shell window that currently hosts `SHELLDLL_DefView`.
///
/// Read-only: never sends `0x052C`, never calls `SetParent`, and never modifies Explorer windows.
pub(crate) unsafe fn find_desktop_shell_host() -> Option<DesktopShellHost> {
    let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok();
    if let Some(pm) = progman {
        if !pm.0.is_null()
            && FindWindowExW(pm, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok()
        {
            return Some(DesktopShellHost {
                hwnd: pm,
                has_defview: true,
                desc: "Progman (direct SHELLDLL_DefView host)",
            });
        }
    }

    let mut worker = HWND::default();
    while let Ok(w) = FindWindowExW(HWND::default(), worker, w!("WorkerW"), PCWSTR::null()) {
        if w.0.is_null() {
            break;
        }
        if FindWindowExW(w, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok() {
            return Some(DesktopShellHost {
                hwnd: w,
                has_defview: true,
                desc: "WorkerW (top-level SHELLDLL_DefView host)",
            });
        }
        worker = w;
    }

    progman
        .filter(|pm| !pm.0.is_null())
        .map(|pm| DesktopShellHost {
            hwnd: pm,
            has_defview: false,
            desc: "Progman (fallback; SHELLDLL_DefView not yet found)",
        })
}

fn is_primary_mouse_button_down() -> bool {
    let vk = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 {
        VK_RBUTTON
    } else {
        VK_LBUTTON
    };
    (unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000) != 0
}

fn is_alt_down() -> bool {
    (unsafe { GetAsyncKeyState(VK_MENU.0 as i32) } as u16 & 0x8000) != 0
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WidgetCmd {
    Startup,
    SetActiveMask(u8),
    Reposition { target: Option<WidgetId>, force: bool },
    SavePosition {
        id: WidgetId,
        pos: WidgetPosition,
        size: Option<CardSize>,
    },
    ShellRestarted,
    WindowDestroyed(WidgetId),
    CheckOwnership,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerAction {
    Idle,
    Reconcile {
        destroy_mask: u8,
        recover: bool,
    },
    Reposition {
        target: Option<WidgetId>,
        force: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WorkerState {
    started: bool,
    active_mask: u8,
    needs_recovery: bool,
}

impl WorkerState {
    fn new(initial_active_mask: u8) -> Self {
        Self {
            started: false,
            active_mask: initial_active_mask,
            needs_recovery: false,
        }
    }

    /// Processes a batch of queued commands and decides the next worker action.
    /// Returns `None` when shutdown was requested.
    fn apply_batch(&mut self, cmds: &[WidgetCmd], existing_mask: u8) -> Option<WorkerAction> {
        let prev_mask = self.active_mask;
        let mut run_recovery = self.needs_recovery;
        let mut reposition_requested = false;
        let mut reposition_target: Option<WidgetId> = None;
        let mut reposition_all = false;
        let mut force_reposition = false;

        for cmd in cmds {
            match cmd {
                WidgetCmd::Shutdown => return None,
                WidgetCmd::SavePosition { .. } => {}
                WidgetCmd::Startup => {
                    self.started = true;
                    if self.active_mask != 0 {
                        run_recovery = true;
                    }
                }
                WidgetCmd::SetActiveMask(next) => {
                    self.active_mask = *next;
                    if *next == 0 {
                        self.needs_recovery = false;
                        run_recovery = false;
                        reposition_requested = false;
                        reposition_target = None;
                        reposition_all = false;
                        force_reposition = false;
                    }
                }
                WidgetCmd::ShellRestarted
                | WidgetCmd::WindowDestroyed(_)
                | WidgetCmd::CheckOwnership => {
                    if self.active_mask != 0 && self.started {
                        run_recovery = true;
                    }
                }
                WidgetCmd::Reposition { target, force } => {
                    if self.active_mask != 0 && self.started {
                        if !reposition_requested {
                            reposition_requested = true;
                            reposition_target = *target;
                            reposition_all = target.is_none();
                        } else if target.is_none() || reposition_target != *target {
                            reposition_all = true;
                            reposition_target = None;
                        }
                        force_reposition |= *force;
                    }
                }
            }
        }

        let destroy_mask = existing_mask & !self.active_mask;

        if self.active_mask == 0 {
            self.needs_recovery = false;
            return Some(if destroy_mask != 0 {
                WorkerAction::Reconcile {
                    destroy_mask,
                    recover: false,
                }
            } else {
                WorkerAction::Idle
            });
        }

        if !self.started {
            return Some(if destroy_mask != 0 {
                WorkerAction::Reconcile {
                    destroy_mask,
                    recover: false,
                }
            } else {
                WorkerAction::Idle
            });
        }

        let missing_active = (self.active_mask & !existing_mask) != 0;
        let newly_enabled = (self.active_mask & !prev_mask) != 0;
        let recover = run_recovery || newly_enabled || missing_active;

        if destroy_mask != 0 || recover {
            Some(WorkerAction::Reconcile {
                destroy_mask,
                recover,
            })
        } else if reposition_requested {
            Some(WorkerAction::Reposition {
                target: if reposition_all {
                    None
                } else {
                    reposition_target
                },
                force: force_reposition,
            })
        } else {
            Some(WorkerAction::Idle)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragPhase {
    Pending,
    Dragging,
}

#[derive(Debug, Clone)]
struct ActiveDrag {
    widget: WidgetId,
    hwnd: isize,
    phase: DragPhase,
    start_cursor: POINT,
    start_dpi: u32,
    anchor_logical_x: f64,
    anchor_logical_y: f64,
    logical_w: f64,
    logical_h: f64,
    monitors: Vec<monitor::MonitorInfo>,
    /// Set when WM_DPICHANGED fires during drag so the next tick always re-applies SetWindowPos.
    dpi_dirty: bool,
    /// `Some` when the bottom-right handle is dragged (resize) instead of the card (move).
    resize: Option<ResizeStart>,
}

/// Card size when a resize drag began; the card's top-left stays put while resizing.
#[derive(Debug, Clone, Copy)]
pub struct ResizeStart {
    /// Unscaled content size (the card's size at 100%).
    pub base_w: f64,
    pub base_h: f64,
    /// Card size (logical px) when the drag began.
    pub start_w: f64,
    pub start_h: f64,
}

/// Card size steps (percent) by `WidgetId::to_ref_data() - 1`; read lock-free by the UI thread.
static CARD_SCALE_PCT: [AtomicU32; 7] = [const { AtomicU32::new(100) }; 7];
/// Notes free size as `width << 32 | height` in logical px; 0 = automatic height.
static NOTES_SIZE: AtomicU64 = AtomicU64::new(0);

/// The card's content scale (1.0, 1.25 or 1.5). Notes always reports 1.0: it resizes freely.
pub fn card_scale(id: WidgetId) -> f64 {
    if id == WidgetId::Notes {
        return 1.0;
    }
    CARD_SCALE_PCT[id.to_ref_data() - 1].load(Ordering::SeqCst) as f64 / 100.0
}

/// The Notes card's saved free size in logical px, or `None` for its automatic height.
pub fn notes_size() -> Option<(f64, f64)> {
    let v = NOTES_SIZE.load(Ordering::SeqCst);
    (v != 0).then_some(((v >> 32) as f64, (v & 0xFFFF_FFFF) as f64))
}

fn set_card_size_runtime(id: WidgetId, size: Option<CardSize>) -> bool {
    match (id, size) {
        (WidgetId::Notes, Some(CardSize::Free { width, height })) => {
            let v = (u64::from(width) << 32) | u64::from(height);
            NOTES_SIZE.swap(v, Ordering::SeqCst) != v
        }
        (WidgetId::Notes, _) => NOTES_SIZE.swap(0, Ordering::SeqCst) != 0,
        (_, size) => {
            let pct = match size {
                Some(CardSize::Scale(p)) => p,
                _ => 100,
            };
            CARD_SCALE_PCT[id.to_ref_data() - 1].swap(pct, Ordering::SeqCst) != pct
        }
    }
}

/// Loads every card's saved size from `cfg`; returns true when any size changed.
pub fn store_card_sizes(cfg: &WidgetsConfig) -> bool {
    let mut changed = false;
    for id in WidgetId::ALL {
        changed |= set_card_size_runtime(id, cfg.card_size(id.key()));
    }
    changed
}

#[derive(Debug, Clone)]
struct WidgetInstance {
    label: Option<String>,
    hwnd: isize,
    expected_owner: isize,
    window_rect: RECT,
    monitor_name: String,
    dpi: u32,
    logical_w: f64,
    logical_h: f64,
    radius: f64,
    content_visible: bool,
    saved_pos: Option<WidgetPosition>,
    is_near: bool,
    in_card: bool,
    click_through: bool,
    last_owner_check: Instant,
}

impl WidgetInstance {
    fn new(id: WidgetId, saved_pos: Option<WidgetPosition>) -> Self {
        let (w, h) = id.default_logical_size();
        Self {
            label: None,
            hwnd: 0,
            expected_owner: 0,
            window_rect: RECT::default(),
            monitor_name: String::new(),
            dpi: 96,
            logical_w: w,
            logical_h: h,
            radius: WIDGET_CARD_RADIUS_LOGICAL,
            content_visible: id.default_visible(),
            saved_pos,
            is_near: false,
            in_card: false,
            click_through: true,
            last_owner_check: Instant::now(),
        }
    }

    fn hit_card(&self) -> CardHitRect {
        CardHitRect {
            x: 0.0,
            y: 0.0,
            width: self.logical_w,
            height: self.logical_h,
            radius: self.radius,
        }
    }

    fn reset_window_runtime(&mut self, reset_visibility: bool) {
        self.label = None;
        self.hwnd = 0;
        self.expected_owner = 0;
        self.window_rect = RECT::default();
        self.monitor_name.clear();
        self.dpi = 96;
        self.is_near = false;
        self.in_card = false;
        self.click_through = true;
        if reset_visibility {
            self.content_visible = false;
        }
    }
}

struct WidgetsManagerState {
    instances: BTreeMap<WidgetId, WidgetInstance>,
    hwnd_to_id: HashMap<isize, WidgetId>,
    active_drag: Option<ActiveDrag>,
}

impl WidgetsManagerState {
    fn new(cfg: &WidgetsConfig) -> Self {
        let mut instances = BTreeMap::new();
        for id in WidgetId::ALL {
            instances.insert(id, WidgetInstance::new(id, cfg.position(id.key())));
        }
        Self {
            instances,
            hwnd_to_id: HashMap::new(),
            active_drag: None,
        }
    }

    fn preceding_logical_heights(&self, id: WidgetId) -> Vec<f64> {
        id.default_column_predecessors()
            .into_iter()
            .map(|pred| {
                self.instances
                    .get(&pred)
                    .map(|c| c.logical_h)
                    .unwrap_or_else(|| pred.default_logical_size().1)
            })
            .collect()
    }

}

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static CMD_TX: OnceLock<mpsc::Sender<WidgetCmd>> = OnceLock::new();
static STATE: OnceLock<Mutex<WidgetsManagerState>> = OnceLock::new();
static ACTIVE_MASK: AtomicU8 = AtomicU8::new(0);
/// Zen Rail chips that need live data (System, Batteries, Weather bits), so samplers run without cards.
static RAIL_MASK: AtomicU8 = AtomicU8::new(0);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static INITIAL_TRIGGERED: AtomicBool = AtomicBool::new(false);
static LABEL_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn is_widget_active(id: WidgetId) -> bool {
    (ACTIVE_MASK.load(Ordering::SeqCst) & id.bit()) != 0
}

pub fn rail_mask_for_config(cfg: &WidgetsConfig) -> u8 {
    [WidgetId::System, WidgetId::Batteries, WidgetId::Weather]
        .into_iter()
        .filter(|id| cfg.rail_chip_active(id.key()))
        .fold(0, |m, id| m | id.bit())
}

fn rail_needs(id: WidgetId) -> bool {
    (RAIL_MASK.load(Ordering::SeqCst) & id.bit()) != 0
}

fn any_widget_active() -> bool {
    ACTIVE_MASK.load(Ordering::SeqCst) != 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SamplerActivity {
    active: bool,
    paused: bool,
}

fn decide_sampler_activity(
    shutting_down: bool,
    widget_enabled: bool,
    hwnd_exists: bool,
    monitor_name: &str,
    monitor_is_fullscreen: impl FnOnce(&str) -> bool,
) -> SamplerActivity {
    if shutting_down || !widget_enabled || !hwnd_exists {
        return SamplerActivity {
            active: false,
            paused: false,
        };
    }
    let paused = !monitor_name.is_empty() && monitor_is_fullscreen(monitor_name);
    SamplerActivity {
        active: true,
        paused,
    }
}

fn sync_sampler_activity() {
    let shutting_down = SHUTTING_DOWN.load(Ordering::SeqCst);
    let (
        sys_enabled,
        sys_hwnd,
        sys_monitor,
        bat_enabled,
        bat_hwnd,
        bat_monitor,
        weather_exists,
        native_monitors,
    ) = if shutting_down {
        (
            false,
            false,
            String::new(),
            false,
            false,
            String::new(),
            false,
            Vec::new(),
        )
    } else {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        let (sys_hwnd, sys_monitor) = guard
            .instances
            .get(&WidgetId::System)
            .map(|i| (i.hwnd != 0, i.monitor_name.clone()))
            .unwrap_or((false, String::new()));
        let (bat_hwnd, bat_monitor) = guard
            .instances
            .get(&WidgetId::Batteries)
            .map(|i| (i.hwnd != 0, i.monitor_name.clone()))
            .unwrap_or((false, String::new()));
        let wx = is_widget_active(WidgetId::Weather)
            && guard
                .instances
                .get(&WidgetId::Weather)
                .is_some_and(|i| i.hwnd != 0);
        let mut nat = Vec::with_capacity(WidgetId::NATIVE_ALL.len());
        for id in WidgetId::NATIVE_ALL {
            if let Some(inst) = guard.instances.get(&id) {
                if inst.hwnd != 0 {
                    nat.push((id, inst.monitor_name.clone()));
                }
            }
        }
        (
            is_widget_active(WidgetId::System),
            sys_hwnd,
            sys_monitor,
            is_widget_active(WidgetId::Batteries),
            bat_hwnd,
            bat_monitor,
            wx,
            nat,
        )
    };

    let mut sys = decide_sampler_activity(
        shutting_down,
        sys_enabled,
        sys_hwnd,
        &sys_monitor,
        crate::appbar::is_monitor_fullscreen,
    );
    let mut bat = decide_sampler_activity(
        shutting_down,
        bat_enabled,
        bat_hwnd,
        &bat_monitor,
        crate::appbar::is_monitor_fullscreen,
    );
    // Zen Rail chips live in the primary bar: sample for them, paused while it is fullscreen.
    let rail_monitor = if rail_needs(WidgetId::System) || rail_needs(WidgetId::Batteries) {
        crate::monitor::resolve_primary_monitor(HWND::default())
            .map(|m| m.name)
            .unwrap_or_default()
    } else {
        String::new()
    };
    for (id, activity) in [(WidgetId::System, &mut sys), (WidgetId::Batteries, &mut bat)] {
        if !activity.active && rail_needs(id) {
            *activity = decide_sampler_activity(
                shutting_down,
                true,
                true,
                &rail_monitor,
                crate::appbar::is_monitor_fullscreen,
            );
        }
    }

    crate::system_stats::set_state(sys.active, sys.paused);
    crate::batteries::set_state(bat.active, bat.paused);
    crate::weather::set_active(!shutting_down && (weather_exists || rail_needs(WidgetId::Weather)));

    if !shutting_down && !native_monitors.is_empty() {
        let paused_states: Vec<(WidgetId, bool)> = native_monitors
            .into_iter()
            .map(|(id, mon)| {
                let paused = !mon.is_empty() && crate::appbar::is_monitor_fullscreen(&mon);
                (id, paused)
            })
            .collect();
        if let Some(app) = APP_HANDLE.get() {
            let _ = app.run_on_main_thread(move || {
                crate::ui::widgets::sync_fullscreen_paused_on_main_thread(&paused_states);
            });
        }
    }
}

/// Re-evaluates whether CPU/RAM and battery samplers should pause or resume after a monitor's
/// fullscreen state changes.
pub fn on_fullscreen_changed() {
    sync_sampler_activity();
}

fn state_lock() -> &'static Mutex<WidgetsManagerState> {
    STATE.get_or_init(|| Mutex::new(WidgetsManagerState::new(&WidgetsConfig::default())))
}

fn send_cmd(cmd: WidgetCmd) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) && !matches!(cmd, WidgetCmd::Shutdown) {
        return;
    }
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(cmd);
    }
}

pub fn init(app: AppHandle, initial_cfg: WidgetsConfig) {
    let _ = APP_HANDLE.set(app.clone());
    let initial_mask = active_mask_for_config(&initial_cfg);
    ACTIVE_MASK.store(initial_mask, Ordering::SeqCst);
    RAIL_MASK.store(rail_mask_for_config(&initial_cfg), Ordering::SeqCst);
    store_card_sizes(&initial_cfg);

    let _ = STATE.set(Mutex::new(WidgetsManagerState::new(&initial_cfg)));

    let (tx, rx) = mpsc::channel::<WidgetCmd>();
    if CMD_TX.set(tx).is_err() {
        return;
    }

    if let Err(e) = thread::Builder::new()
        .name("margin-widgets".to_string())
        .spawn(move || {
            run_widgets_worker(app, rx, initial_mask);
        })
    {
        logger::error(format!("widgets: failed to spawn worker thread: {e}"));
    }
}

/// Cancels any active drag without holding a lock across Win32 calls.
/// Returns `Some((widget, hwnd, was_dragging))` if a drag was active.
pub(crate) fn cancel_active_drag(reason: &str) -> Option<(WidgetId, isize, bool)> {
    let cancelled = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        let drag = guard.active_drag.take()?;
        if let Some(inst) = guard.instances.get_mut(&drag.widget) {
            inst.is_near = false;
        }
        (drag.widget, drag.hwnd, drag.phase == DragPhase::Dragging)
    };

    logger::info(format!(
        "widgets: cancelled drag for '{}' (reason={reason})",
        cancelled.0.key()
    ));

    // Restore normal polling interval asynchronously on the main thread if the window is alive.
    let (id, raw_hwnd, _) = cancelled;
    if raw_hwnd != 0 {
        if let Some(app) = APP_HANDLE.get() {
            let _ = app.run_on_main_thread(move || {
                if id.is_native() {
                    crate::ui::widgets::set_native_drag_timer_on_main_thread(id, false, 0);
                } else {
                    let hwnd = HWND(raw_hwnd as *mut c_void);
                    if unsafe { IsWindow(hwnd).as_bool() } {
                        let _ = unsafe { SetTimer(hwnd, WIDGET_TIMER_ID, POLL_NEAR_MS, None) };
                        sync_cursor_click_through(hwnd, id);
                    }
                }
            });
        }
    }

    Some(cancelled)
}

/// Applies updated `[widgets]` config from hot reload or tray edits.
pub fn apply_config(cfg: &WidgetsConfig) {
    let next_mask = active_mask_for_config(cfg);
    let prev_mask = ACTIVE_MASK.swap(next_mask, Ordering::SeqCst);
    let next_rail = rail_mask_for_config(cfg);
    let rail_changed = RAIL_MASK.swap(next_rail, Ordering::SeqCst) != next_rail;

    let (positions_changed, drag_conflict_reason) = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        let mut changed = false;
        let mut drag_conflict: Option<&'static str> = None;

        if let Some(ref drag) = guard.active_drag {
            if (next_mask & drag.widget.bit()) == 0 {
                drag_conflict = Some("disabled");
            } else {
                let dragged_id = drag.widget;
                let prev_saved = guard
                    .instances
                    .get(&dragged_id)
                    .and_then(|i| i.saved_pos.clone());
                let next_saved = cfg.position(dragged_id.key());
                if prev_saved != next_saved {
                    drag_conflict = Some("config reloaded");
                }
            }
        }

        for id in WidgetId::ALL {
            let next_pos = cfg.position(id.key());
            if let Some(inst) = guard.instances.get_mut(&id) {
                if inst.saved_pos != next_pos {
                    inst.saved_pos = next_pos;
                    changed = true;
                }
            }
        }

        (changed, drag_conflict)
    };

    if let Some(reason) = drag_conflict_reason {
        let _ = cancel_active_drag(reason);
    }

    if prev_mask != next_mask {
        logger::info(format!(
            "widgets: active mask changed {prev_mask:#06b} -> {next_mask:#06b}"
        ));
        // Stop samplers immediately when their widget is disabled, without waiting for window destroy.
        let needed = next_mask | next_rail;
        if (needed & WidgetId::System.bit()) == 0 {
            crate::system_stats::set_active(false);
        }
        if (needed & WidgetId::Batteries.bit()) == 0 {
            crate::batteries::set_active(false);
        }
        if (needed & WidgetId::Weather.bit()) == 0 {
            crate::weather::set_active(false);
        }
        send_cmd(WidgetCmd::SetActiveMask(next_mask));
        if next_mask != 0 && (positions_changed || drag_conflict_reason.is_some()) {
            send_cmd(WidgetCmd::Reposition {
                target: None,
                force: true,
            });
        }
    } else if next_mask != 0
        && (positions_changed || drag_conflict_reason.is_some())
    {
        send_cmd(WidgetCmd::Reposition {
            target: None,
            force: positions_changed || drag_conflict_reason.is_some(),
        });
    }
    if rail_changed {
        sync_sampler_activity();
    }
}

pub fn trigger_initial_create() {
    if INITIAL_TRIGGERED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        send_cmd(WidgetCmd::Startup);
    }
}

pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.active_drag = None;
    }
    crate::system_stats::set_active(false);
    crate::batteries::set_active(false);
    crate::weather::set_active(false);
    send_cmd(WidgetCmd::Shutdown);
}

pub fn window_labels_with_keys() -> Vec<(&'static str, String)> {
    let mask = ACTIVE_MASK.load(Ordering::SeqCst);
    if mask == 0 {
        return Vec::new();
    }
    let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .instances
        .iter()
        .filter(|(&id, inst)| (mask & id.bit()) != 0 && inst.hwnd != 0)
        .filter_map(|(&id, inst)| inst.label.clone().map(|label| (id.key(), label)))
        .collect()
}

pub fn all_hwnds() -> Vec<isize> {
    let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .instances
        .values()
        .map(|inst| inst.hwnd)
        .filter(|&h| h != 0)
        .collect()
}

pub fn request_reposition(target: Option<WidgetId>) {
    if !any_widget_active() {
        return;
    }
    send_cmd(WidgetCmd::Reposition {
        target,
        force: false,
    });
}

pub fn on_display_or_workarea_changed() {
    if !any_widget_active() {
        return;
    }
    let _ = cancel_active_drag("display or work area changed");
    send_cmd(WidgetCmd::Reposition {
        target: None,
        force: true,
    });
}

pub fn on_shell_restarted() {
    if !any_widget_active() {
        return;
    }
    let _ = cancel_active_drag("shell restarted");
    send_cmd(WidgetCmd::ShellRestarted);
}

pub fn update_widget_layout(id: WidgetId, width: f64, height: f64, radius: f64, visible: bool) {
    if !is_widget_active(id) {
        return;
    }
    let Some(next) = sanitize_card_layout(width, height, radius, visible) else {
        return;
    };

    let (reposition_target, cancel_drag_because_hidden) = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        let is_dragged = guard
            .active_drag
            .as_ref()
            .is_some_and(|d| d.widget == id);

        let mut cancel_hidden = false;
        if is_dragged && !next.visible {
            cancel_hidden = true;
        } else if let Some(ref mut drag) = guard.active_drag {
            if drag.widget == id {
                drag.logical_w = next.width;
                drag.logical_h = next.height;
            }
        }

        let Some(inst) = guard.instances.get_mut(&id) else {
            return;
        };

        let height_changed = (inst.logical_h - next.height).abs() > 0.01;
        let changed = (inst.logical_w - next.width).abs() > 0.01
            || height_changed
            || (inst.radius - next.radius).abs() > 0.01
            || inst.content_visible != next.visible;

        if !changed {
            return;
        }

        inst.logical_w = next.width;
        inst.logical_h = next.height;
        inst.radius = next.radius;
        inst.content_visible = next.visible;

        if is_dragged && next.visible {
            // Live drag loop picks up the updated size on the next tick.
            (None, false)
        } else if id.has_default_column_dependents() && height_changed {
            // Unsaved widgets stacked below this card in its default column depend on its height.
            (Some(None), cancel_hidden)
        } else {
            (Some(Some(id)), cancel_hidden)
        }
    };

    if cancel_drag_because_hidden {
        let _ = cancel_active_drag("widget hidden");
    }

    if let Some(target) = reposition_target {
        request_reposition(target);
    }
}

/// Drag initialization for a native desktop widget card (move, or resize when `resize`).
/// Only allowed in Edit Widgets mode. Returns the live HWND on success without holding
/// `state_lock()`.
fn begin_drag_state(id: WidgetId, offset_x: f64, offset_y: f64, resize: bool) -> Option<isize> {
    if SHUTTING_DOWN.load(Ordering::SeqCst)
        || !is_widget_active(id)
        || !crate::edit_mode::is_active()
    {
        return None;
    }

    if !is_primary_mouse_button_down() {
        return None;
    }

    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return None;
    }

    let monitors = monitor::enumerate_monitors();
    if monitors.is_empty() {
        return None;
    }

    let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    if guard.active_drag.is_some() {
        return None;
    }
    let inst = guard.instances.get_mut(&id)?;
    if inst.hwnd == 0 || !inst.content_visible {
        return None;
    }

    let scale = inst.dpi.max(1) as f64 / 96.0;
    let fallback_anchor_x = ((pt.x - inst.window_rect.left) as f64 / scale).clamp(0.0, inst.logical_w);
    let fallback_anchor_y = ((pt.y - inst.window_rect.top) as f64 / scale).clamp(0.0, inst.logical_h);

    let (anchor_x, anchor_y, start_cursor) =
        if offset_x.is_finite() && offset_y.is_finite() {
            let ax = offset_x.clamp(0.0, inst.logical_w);
            let ay = offset_y.clamp(0.0, inst.logical_h);
            let expected = POINT {
                x: inst.window_rect.left + scale_offset(ax, inst.dpi),
                y: inst.window_rect.top + scale_offset(ay, inst.dpi),
            };
            if (expected.x - pt.x).abs() <= 64 && (expected.y - pt.y).abs() <= 64 {
                (ax, ay, expected)
            } else {
                (fallback_anchor_x, fallback_anchor_y, pt)
            }
        } else {
            (fallback_anchor_x, fallback_anchor_y, pt)
        };

    let hwnd = inst.hwnd;
    let start_dpi = inst.dpi;
    let logical_w = inst.logical_w;
    let logical_h = inst.logical_h;
    inst.is_near = true;
    inst.in_card = true;
    inst.click_through = false;

    guard.active_drag = Some(ActiveDrag {
        widget: id,
        hwnd,
        phase: DragPhase::Pending,
        start_cursor,
        start_dpi,
        anchor_logical_x: anchor_x,
        anchor_logical_y: anchor_y,
        logical_w,
        logical_h,
        monitors,
        dpi_dirty: false,
        resize: resize.then(|| {
            let s = card_scale(id);
            ResizeStart {
                base_w: logical_w / s,
                base_h: logical_h / s,
                start_w: logical_w,
                start_h: logical_h,
            }
        }),
    });

    Some(hwnd)
}

/// Starts a move (or, with `resize`, a bottom-right resize) on the main UI thread for a native
/// Direct2D widget card in Edit Widgets mode.
pub(crate) fn start_native_drag_on_main_thread(
    id: WidgetId,
    offset_x: f64,
    offset_y: f64,
    resize: bool,
) {
    if begin_drag_state(id, offset_x, offset_y, resize).is_some() {
        crate::ui::widgets::set_native_drag_timer_on_main_thread(id, true, POLL_DRAG_MS);
    }
}

/// Advances or finalizes an active drag for a native widget card on the main UI thread.
pub(crate) fn step_native_drag_on_main_thread(hwnd: HWND, id: WidgetId) {
    let is_active_hwnd = {
        let Ok(guard) = state_lock().lock() else {
            return;
        };
        guard
            .instances
            .get(&id)
            .is_some_and(|inst| inst.hwnd == hwnd.0 as isize)
    };

    if SHUTTING_DOWN.load(Ordering::SeqCst) || !is_widget_active(id) || !is_active_hwnd {
        crate::ui::widgets::set_native_drag_timer_on_main_thread(id, false, 0);
        return;
    }

    match step_drag_on_main_thread(hwnd, id) {
        DragTickOutcome::NotDraggingThisWidget => {
            crate::ui::widgets::set_native_drag_timer_on_main_thread(id, false, 0);
        }
        DragTickOutcome::KeepWaiting | DragTickOutcome::NoOp => {}
        DragTickOutcome::CancelNoMove => {
            crate::ui::widgets::set_native_drag_timer_on_main_thread(id, false, 0);
        }
        DragTickOutcome::CancelAndReposition => {
            crate::ui::widgets::set_native_drag_timer_on_main_thread(id, false, 0);
            reposition_widget_on_main_thread(id, true);
        }
        DragTickOutcome::Move {
            rect,
            dpi,
            logical_w,
            logical_h,
        } => {
            crate::ui::widgets::sync_native_widget_bounds_on_main_thread(
                id, rect, logical_w, logical_h, dpi, false, false,
            );
        }
        DragTickOutcome::Commit {
            rect,
            dpi,
            logical_w,
            logical_h,
            pos,
            size,
        } => {
            crate::ui::widgets::sync_native_widget_bounds_on_main_thread(
                id, rect, logical_w, logical_h, dpi, false, false,
            );
            crate::ui::widgets::set_native_drag_timer_on_main_thread(id, false, 0);
            sync_sampler_activity();
            logger::info(format!(
                "Widget '{}' dropped: monitor={} logical=({}, {}) size={size:?}",
                id.key(),
                pos.monitor,
                pos.x,
                pos.y
            ));
            send_cmd(WidgetCmd::SavePosition { id, pos, size });
        }
    }
}

/// Handles `WM_DPICHANGED` for a native widget window on the main UI thread.
pub(crate) fn on_native_dpi_changed(id: WidgetId) {
    let dragged = if let Ok(mut guard) = state_lock().lock() {
        if let Some(ref mut drag) = guard.active_drag {
            if drag.widget == id {
                drag.dpi_dirty = true;
                true
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };
    if !dragged {
        logger::info(format!(
            "WM_DPICHANGED received for native widget '{}'; scheduling reposition",
            id.key()
        ));
        request_reposition(Some(id));
    }
}

/// Handles unexpected destruction (`WM_NCDESTROY`, e.g. Explorer restart) of a native widget HWND.
pub(crate) fn on_native_window_destroyed(id: WidgetId, raw: isize) {
    let was_active = {
        if let Ok(mut guard) = state_lock().lock() {
            guard.hwnd_to_id.remove(&raw);
            if guard.active_drag.as_ref().is_some_and(|d| d.widget == id) {
                guard.active_drag = None;
            }
            if let Some(inst) = guard.instances.get_mut(&id) {
                if inst.hwnd == raw {
                    inst.reset_window_runtime(false);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        }
    };

    if was_active {
        sync_sampler_activity();
        if !SHUTTING_DOWN.load(Ordering::SeqCst) && is_widget_active(id) {
            logger::info(format!(
                "widgets: native '{}' HWND {:#x} destroyed (likely Explorer restart); scheduling recreation",
                id.key(),
                raw as usize
            ));
            send_cmd(WidgetCmd::WindowDestroyed(id));
        }
    }
}

fn run_on_main_thread_sync<T, F>(app: &AppHandle, f: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return None;
    }
    let (tx, rx) = mpsc::sync_channel::<T>(1);
    if let Err(e) = app.run_on_main_thread(move || {
        let result = f();
        let _ = tx.send(result);
    }) {
        logger::warn(format!("widgets: run_on_main_thread failed: {e}"));
        return None;
    }
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(val) => Some(val),
        Err(e) => {
            logger::warn(format!("widgets: main thread dispatch did not complete: {e}"));
            None
        }
    }
}

fn build_widget_window(
    app: &AppHandle,
    id: WidgetId,
    label: &str,
    logical_w: f64,
    logical_h: f64,
) -> Result<tauri::WebviewWindow, tauri::Error> {
    let url = format!("index.html?view=widgets&widget={}&label={label}", id.key());
    crate::webview_config::window_builder(app, label, WebviewUrl::App(url.into()))
        .title(id.title())
        .inner_size(logical_w, logical_h)
        .position(0.0, 0.0)
        .decorations(false)
        .resizable(false)
        .skip_taskbar(true)
        .always_on_top(false)
        .focused(false)
        .focusable(false)
        .transparent(true)
        .visible(false)
        .shadow(false)
        .build()
}

fn apply_widget_ex_style_for(
    hwnd: HWND,
    click_through: bool,
    allow_activate: bool,
    frame_changed: bool,
) {
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_style = compute_widget_ex_style_for(ex_style, click_through, allow_activate);
        if new_style != ex_style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_style);
            if frame_changed {
                let _ = SetWindowPos(
                    hwnd,
                    HWND::default(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
    }
}

pub(crate) fn current_owner_raw(hwnd: HWND) -> isize {
    unsafe { GetWindow(hwnd, GW_OWNER) }
        .map(|h| h.0 as isize)
        .unwrap_or(0)
}

pub(crate) fn bind_owner_on_main_thread(hwnd: HWND, host: HWND) -> bool {
    unsafe {
        if host.0.is_null() || !IsWindow(host).as_bool() {
            return false;
        }
        if current_owner_raw(hwnd) != host.0 as isize {
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, host.0 as isize);
        }
        current_owner_raw(hwnd) == host.0 as isize
    }
}

fn apply_window_rect(hwnd: HWND, rect: RECT, show: bool) -> bool {
    let width_px = (rect.right - rect.left).max(1);
    let height_px = (rect.bottom - rect.top).max(1);
    let flags = if show {
        SWP_NOACTIVATE | SWP_SHOWWINDOW
    } else {
        SWP_NOACTIVATE
    };

    if let Err(e) = unsafe {
        SetWindowPos(
            hwnd,
            HWND_BOTTOM,
            rect.left,
            rect.top,
            width_px,
            height_px,
            flags,
        )
    } {
        logger::error(format!("widgets: SetWindowPos failed: {e}"));
        return false;
    }

    // If crossing a DPI boundary triggered Wry's WM_DPICHANGED handler to nudge the window rect,
    // lock in our exact target rect once more.
    let mut actual = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut actual) }.is_ok() && actual != rect {
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                HWND_BOTTOM,
                rect.left,
                rect.top,
                width_px,
                height_px,
                SWP_NOACTIVATE,
            )
        };
    }

    true
}

fn reposition_widget_on_main_thread(id: WidgetId, force: bool) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) || !is_widget_active(id) {
        return;
    }

    let monitors = monitor::enumerate_monitors();
    if monitors.is_empty() {
        logger::warn(format!("widgets::reposition({}): no monitors available", id.key()));
        return;
    }

    let snapshot = {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if guard
            .active_drag
            .as_ref()
            .is_some_and(|d| d.widget == id && d.phase == DragPhase::Dragging)
        {
            return;
        }
        let preceding_heights = guard.preceding_logical_heights(id);
        let Some(inst) = guard.instances.get(&id) else {
            return;
        };
        (
            inst.label.clone(),
            inst.hwnd,
            inst.window_rect,
            inst.dpi,
            inst.logical_w,
            inst.logical_h,
            inst.content_visible,
            inst.saved_pos.clone(),
            preceding_heights,
        )
    };

    let (
        label,
        raw_hwnd,
        prev_rect,
        prev_dpi,
        logical_w,
        logical_h,
        content_visible,
        saved_pos,
        preceding_heights,
    ) = snapshot;

    if raw_hwnd == 0 {
        return;
    }
    let hwnd = HWND(raw_hwnd as *mut c_void);
    if !unsafe { IsWindow(hwnd).as_bool() } {
        return;
    }

    let Some(resolved) = resolve_widget_placement(
        id,
        saved_pos.as_ref(),
        logical_w,
        logical_h,
        &preceding_heights,
        &monitors,
    ) else {
        return;
    };

    let currently_visible = unsafe { IsWindowVisible(hwnd).as_bool() };

    if id.is_native() {
        if !content_visible {
            if currently_visible {
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
            let monitor_changed = {
                let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
                if let Some(inst) = guard.instances.get_mut(&id) {
                    let changed = inst.monitor_name != resolved.monitor_name;
                    inst.window_rect = resolved.rect;
                    inst.dpi = resolved.dpi;
                    inst.monitor_name = resolved.monitor_name;
                    changed
                } else {
                    false
                }
            };
            if monitor_changed {
                sync_sampler_activity();
            }
            return;
        }

        if !force && currently_visible && resolved.rect == prev_rect && resolved.dpi == prev_dpi {
            return;
        }

        if !crate::ui::widgets::sync_native_widget_bounds_on_main_thread(
            id,
            resolved.rect,
            logical_w,
            logical_h,
            resolved.dpi,
            !currently_visible,
            force || !currently_visible,
        ) {
            return;
        }

        let monitor_changed = {
            let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
            if let Some(inst) = guard.instances.get_mut(&id) {
                let changed = inst.monitor_name != resolved.monitor_name;
                inst.window_rect = resolved.rect;
                inst.dpi = resolved.dpi;
                inst.monitor_name = resolved.monitor_name.clone();
                changed
            } else {
                false
            }
        };

        if monitor_changed {
            sync_sampler_activity();
        }

        let width_px = resolved.rect.right - resolved.rect.left;
        let height_px = resolved.rect.bottom - resolved.rect.top;
        logger::info(format!(
            "Native widget '{}' positioned: monitor={} fallback={} rect=({}, {}, {}, {}) size={}x{} dpi={}",
            id.key(),
            resolved.monitor_name,
            resolved.used_fallback,
            resolved.rect.left,
            resolved.rect.top,
            resolved.rect.right,
            resolved.rect.bottom,
            width_px,
            height_px,
            resolved.dpi
        ));
        return;
    }

    if !content_visible {
        if let (Some(app), Some(ref lbl)) = (APP_HANDLE.get(), &label) {
            webview_visibility::hide_window(app, lbl, hwnd);
        } else if currently_visible {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        if currently_visible {
            apply_widget_ex_style_for(hwnd, true, false, false);
        }
        if force || resolved.rect != prev_rect || resolved.dpi != prev_dpi {
            let _ = apply_window_rect(hwnd, resolved.rect, false);
        }
        let monitor_changed = {
            let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
            if let Some(inst) = guard.instances.get_mut(&id) {
                let changed = inst.monitor_name != resolved.monitor_name;
                inst.window_rect = resolved.rect;
                inst.dpi = resolved.dpi;
                inst.monitor_name = resolved.monitor_name;
                inst.in_card = false;
                inst.is_near = false;
                inst.click_through = true;
                changed
            } else {
                false
            }
        };
        if monitor_changed && matches!(id, WidgetId::System | WidgetId::Batteries) {
            sync_sampler_activity();
        }
        let _ = unsafe { SetTimer(hwnd, WIDGET_TIMER_ID, POLL_FAR_MS, None) };
        return;
    }

    if !force && currently_visible && resolved.rect == prev_rect && resolved.dpi == prev_dpi {
        if let (Some(app), Some(ref lbl)) = (APP_HANDLE.get(), &label) {
            webview_visibility::sync_visible(app, lbl, hwnd, true, false);
        }
        sync_cursor_click_through(hwnd, id);
        return;
    }

    if !apply_window_rect(hwnd, resolved.rect, !currently_visible) {
        return;
    }

    if let (Some(app), Some(ref lbl)) = (APP_HANDLE.get(), &label) {
        webview_visibility::sync_visible(app, lbl, hwnd, true, force || !currently_visible);
    }

    let monitor_changed = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(inst) = guard.instances.get_mut(&id) {
            let changed = inst.monitor_name != resolved.monitor_name;
            inst.window_rect = resolved.rect;
            inst.dpi = resolved.dpi;
            inst.monitor_name = resolved.monitor_name.clone();
            changed
        } else {
            false
        }
    };

    if monitor_changed && matches!(id, WidgetId::System | WidgetId::Batteries) {
        sync_sampler_activity();
    }

    sync_cursor_click_through(hwnd, id);

    let width_px = resolved.rect.right - resolved.rect.left;
    let height_px = resolved.rect.bottom - resolved.rect.top;
    logger::info(format!(
        "Widget '{}' positioned: monitor={} fallback={} rect=({}, {}, {}, {}) size={}x{} dpi={}",
        id.key(),
        resolved.monitor_name,
        resolved.used_fallback,
        resolved.rect.left,
        resolved.rect.top,
        resolved.rect.right,
        resolved.rect.bottom,
        width_px,
        height_px,
        resolved.dpi
    ));
}

enum DragTickOutcome {
    NotDraggingThisWidget,
    KeepWaiting,
    NoOp,
    CancelNoMove,
    CancelAndReposition,
    Move {
        rect: RECT,
        dpi: u32,
        logical_w: f64,
        logical_h: f64,
    },
    Commit {
        rect: RECT,
        dpi: u32,
        logical_w: f64,
        logical_h: f64,
        pos: WidgetPosition,
        size: Option<CardSize>,
    },
}

fn step_drag_on_main_thread(hwnd: HWND, id: WidgetId) -> DragTickOutcome {
    if SHUTTING_DOWN.load(Ordering::SeqCst)
        || !is_widget_active(id)
        || !crate::edit_mode::is_active()
    {
        let was_this = {
            let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
            if guard.active_drag.as_ref().is_some_and(|d| d.widget == id) {
                guard.active_drag = None;
                true
            } else {
                false
            }
        };
        return if was_this {
            DragTickOutcome::CancelAndReposition
        } else {
            DragTickOutcome::NotDraggingThisWidget
        };
    }

    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return DragTickOutcome::NoOp;
    }
    let lbutton_down = is_primary_mouse_button_down();
    let alt_held = is_alt_down();

    let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    let matches = guard
        .active_drag
        .as_ref()
        .is_some_and(|d| d.widget == id && d.hwnd == hwnd.0 as isize);
    if !matches {
        return DragTickOutcome::NotDraggingThisWidget;
    }

    let state = &mut *guard;
    let drag = state.active_drag.as_mut().expect("checked above");

    if !lbutton_down && drag.phase == DragPhase::Pending {
        state.active_drag = None;
        return DragTickOutcome::CancelNoMove;
    }
    if lbutton_down && drag.phase == DragPhase::Pending {
        if !exceeds_drag_threshold(drag.start_cursor, pt, drag.start_dpi) {
            return DragTickOutcome::KeepWaiting;
        }
        drag.phase = DragPhase::Dragging;
    }

    if let Some(rs) = drag.resize {
        let Some(inst) = state.instances.get_mut(&id) else {
            state.active_drag = None;
            return DragTickOutcome::CancelAndReposition;
        };
        let origin = POINT {
            x: inst.window_rect.left,
            y: inst.window_rect.top,
        };
        let Some(mon) = monitor_at_point(&drag.monitors, origin) else {
            return DragTickOutcome::NoOp;
        };
        let (rect, w, h, size, pos) =
            compute_resize_frame(id, rs, origin, drag.start_cursor, pt, mon, alt_held);
        let dpi = mon.dpi;
        set_card_size_runtime(id, Some(size));
        let unchanged = inst.window_rect == rect && inst.dpi == dpi;
        inst.window_rect = rect;
        inst.dpi = dpi;
        inst.logical_w = w;
        inst.logical_h = h;
        drag.logical_w = w;
        drag.logical_h = h;
        if !lbutton_down {
            inst.saved_pos = Some(pos.clone());
            state.active_drag = None;
            return DragTickOutcome::Commit {
                rect,
                dpi,
                logical_w: w,
                logical_h: h,
                pos,
                size: Some(size),
            };
        }
        if unchanged {
            return DragTickOutcome::NoOp;
        }
        return DragTickOutcome::Move {
            rect,
            dpi,
            logical_w: w,
            logical_h: h,
        };
    }

    if !lbutton_down {

        let logical_w = drag.logical_w;
        let logical_h = drag.logical_h;
        let frame_opt = compute_drag_frame(
            pt,
            drag.anchor_logical_x,
            drag.anchor_logical_y,
            logical_w,
            logical_h,
            &drag.monitors,
            alt_held,
            true,
        );
        state.active_drag = None;

        let Some(frame) = frame_opt else {
            return DragTickOutcome::CancelAndReposition;
        };

        let pos = WidgetPosition {
            monitor: frame.monitor_name.clone(),
            x: frame.logical_x,
            y: frame.logical_y,
        };
        if let Some(inst) = state.instances.get_mut(&id) {
            inst.saved_pos = Some(pos.clone());
            inst.window_rect = frame.rect;
            inst.dpi = frame.dpi;
            inst.monitor_name = frame.monitor_name;
        }
        return DragTickOutcome::Commit {
            rect: frame.rect,
            dpi: frame.dpi,
            logical_w,
            logical_h,
            pos,
            size: None,
        };
    }

    let logical_w = drag.logical_w;
    let logical_h = drag.logical_h;
    let frame_opt = compute_drag_frame(
        pt,
        drag.anchor_logical_x,
        drag.anchor_logical_y,
        logical_w,
        logical_h,
        &drag.monitors,
        alt_held,
        false,
    );
    let dpi_dirty = drag.dpi_dirty;
    drag.dpi_dirty = false;

    let Some(frame) = frame_opt else {
        return DragTickOutcome::NoOp;
    };

    if let Some(inst) = state.instances.get_mut(&id) {
        if !dpi_dirty && inst.window_rect == frame.rect && inst.dpi == frame.dpi {
            return DragTickOutcome::NoOp;
        }
        inst.window_rect = frame.rect;
        inst.dpi = frame.dpi;
        inst.monitor_name = frame.monitor_name;
    }

    DragTickOutcome::Move {
        rect: frame.rect,
        dpi: frame.dpi,
        logical_w,
        logical_h,
    }
}

fn sync_cursor_click_through(hwnd: HWND, id: WidgetId) {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }

    let lbutton_down = is_primary_mouse_button_down();

    let (timer_change, ct_change) = {
        let Ok(mut guard) = state_lock().lock() else {
            return;
        };

        let another_widget_dragging = guard
            .active_drag
            .as_ref()
            .is_some_and(|d| d.widget != id);
        let this_widget_dragging = guard
            .active_drag
            .as_ref()
            .is_some_and(|d| d.widget == id);

        let Some(state) = guard.instances.get_mut(&id) else {
            return;
        };

        if !state.content_visible || another_widget_dragging {
            let timer_change = if state.is_near {
                state.is_near = false;
                Some(POLL_FAR_MS)
            } else {
                None
            };
            state.in_card = false;
            let ct_change = if !state.click_through {
                state.click_through = true;
                Some(true)
            } else {
                None
            };
            (timer_change, ct_change)
        } else if this_widget_dragging {
            let ct_change = if state.click_through {
                state.click_through = false;
                Some(false)
            } else {
                None
            };
            (None, ct_change)
        } else {
            let wr = state.window_rect;
            if wr.right <= wr.left || wr.bottom <= wr.top {
                return;
            }

            let scale = state.dpi.max(1) as f64 / 96.0;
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

            let card = state.hit_card();
            let (in_card, want_click_through) = decide_click_through(
                state.in_card,
                pt,
                wr,
                &[card],
                scale,
                near,
                lbutton_down,
            );
            state.in_card = in_card;

            let ct_change = if want_click_through != state.click_through {
                state.click_through = want_click_through;
                Some(want_click_through)
            } else {
                None
            };

            (timer_change, ct_change)
        }
    };

    if let Some(interval_ms) = timer_change {
        let res = unsafe { SetTimer(hwnd, WIDGET_TIMER_ID, interval_ms, None) };
        if res == 0 {
            logger::warn(format!("widgets: SetTimer({interval_ms}ms) failed"));
        }
    }

    if let Some(enable_ct) = ct_change {
        apply_widget_ex_style_for(hwnd, enable_ct, false, false);
    }
}

fn check_owner_health_if_due(hwnd: HWND, id: WidgetId) {
    let (should_check, expected_owner) = {
        let Ok(mut guard) = state_lock().lock() else {
            return;
        };
        if guard.active_drag.is_some() {
            return;
        }
        let Some(state) = guard.instances.get_mut(&id) else {
            return;
        };
        if state.last_owner_check.elapsed() < OWNER_HEALTH_CHECK_INTERVAL {
            (false, 0)
        } else {
            state.last_owner_check = Instant::now();
            (true, state.expected_owner)
        }
    };

    if !should_check {
        return;
    }

    let owner = unsafe { GetWindow(hwnd, GW_OWNER) }.unwrap_or_default();
    let owner_valid = !owner.0.is_null() && unsafe { IsWindow(owner).as_bool() };
    let owner_matches = expected_owner == 0 || owner.0 as isize == expected_owner;

    if !owner_valid || !owner_matches {
        logger::info(format!(
            "widgets({}): owner health check detected drift (owner={:#x}, valid={owner_valid}, expected={:#x}); scheduling recovery",
            id.key(),
            owner.0 as usize,
            expected_owner as usize
        ));
        send_cmd(WidgetCmd::CheckOwnership);
    }
}

fn on_timer_tick(hwnd: HWND, id: WidgetId) {
    let is_active_hwnd = {
        let Ok(guard) = state_lock().lock() else {
            return;
        };
        guard
            .instances
            .get(&id)
            .is_some_and(|inst| inst.hwnd == hwnd.0 as isize)
    };

    if SHUTTING_DOWN.load(Ordering::SeqCst) || !is_widget_active(id) || !is_active_hwnd {
        let _ = unsafe { KillTimer(hwnd, WIDGET_TIMER_ID) };
        return;
    }

    match step_drag_on_main_thread(hwnd, id) {
        DragTickOutcome::NotDraggingThisWidget => {
            sync_cursor_click_through(hwnd, id);
            check_owner_health_if_due(hwnd, id);
        }
        DragTickOutcome::KeepWaiting | DragTickOutcome::NoOp => {}
        DragTickOutcome::CancelNoMove => {
            let _ = unsafe { SetTimer(hwnd, WIDGET_TIMER_ID, POLL_NEAR_MS, None) };
            sync_cursor_click_through(hwnd, id);
        }
        DragTickOutcome::CancelAndReposition => {
            let _ = unsafe { SetTimer(hwnd, WIDGET_TIMER_ID, POLL_NEAR_MS, None) };
            reposition_widget_on_main_thread(id, true);
        }
        DragTickOutcome::Move { rect, .. } => {
            let _ = apply_window_rect(hwnd, rect, false);
        }
        DragTickOutcome::Commit { rect, pos, .. } => {
            let _ = apply_window_rect(hwnd, rect, false);
            let _ = unsafe { SetTimer(hwnd, WIDGET_TIMER_ID, POLL_NEAR_MS, None) };
            sync_cursor_click_through(hwnd, id);
            if matches!(id, WidgetId::System | WidgetId::Batteries) {
                sync_sampler_activity();
            }
            logger::info(format!(
                "Widget '{}' dropped: monitor={} logical=({}, {})",
                id.key(),
                pos.monitor,
                pos.x,
                pos.y
            ));
            send_cmd(WidgetCmd::SavePosition {
                id,
                pos,
                size: None,
            });
        }
    }
}

unsafe extern "system" fn widget_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    dwrefdata: usize,
) -> LRESULT {
    match msg {
        WM_WINDOWPOSCHANGING => {
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            if lparam.0 != 0 {
                let wp = &mut *(lparam.0 as *mut WINDOWPOS);
                let (flags, insert_after) =
                    clamp_widget_windowpos_for(wp.flags, wp.hwndInsertAfter, false);
                wp.flags = flags;
                wp.hwndInsertAfter = insert_after;
            }
            return res;
        }
        WM_DPICHANGED => {
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            if let Some(id) = WidgetId::from_ref_data(dwrefdata) {
                let dragged = {
                    if let Ok(mut guard) = state_lock().lock() {
                        if let Some(ref mut drag) = guard.active_drag {
                            if drag.widget == id {
                                drag.dpi_dirty = true;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if !dragged {
                    logger::info(format!(
                        "WM_DPICHANGED received for widget '{}' HWND {:#x}; scheduling reposition",
                        id.key(),
                        hwnd.0 as usize
                    ));
                    request_reposition(Some(id));
                }
            }
            return res;
        }
        WM_TIMER if wparam.0 == WIDGET_TIMER_ID => {
            if let Some(id) = WidgetId::from_ref_data(dwrefdata) {
                on_timer_tick(hwnd, id);
            }
            return LRESULT(0);
        }
        WM_POWERBROADCAST => {
            let ev = wparam.0 as u32;
            if WidgetId::from_ref_data(dwrefdata) == Some(WidgetId::Weather)
                && (ev == PBT_APMRESUMEAUTOMATIC || ev == PBT_APMRESUMESUSPEND)
            {
                crate::weather::on_system_resume();
            }
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, WIDGET_TIMER_ID);
            let _ = RemoveWindowSubclass(hwnd, Some(widget_subclass_proc), uidsubclass);
            let raw = hwnd.0 as isize;
            let destroyed_id = WidgetId::from_ref_data(dwrefdata);
            let (was_active, destroyed_label) = {
                if let Ok(mut guard) = state_lock().lock() {
                    let id = destroyed_id.or_else(|| guard.hwnd_to_id.get(&raw).copied());
                    if let Some(id) = id {
                        guard.hwnd_to_id.remove(&raw);
                        if guard.active_drag.as_ref().is_some_and(|d| d.widget == id) {
                            guard.active_drag = None;
                        }
                        if let Some(inst) = guard.instances.get_mut(&id) {
                            if inst.hwnd == raw {
                                let lbl = inst.label.clone();
                                inst.reset_window_runtime(false);
                                (Some(id), lbl)
                            } else {
                                (None, None)
                            }
                        } else {
                            (None, None)
                        }
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                }
            };
            if let Some(ref lbl) = destroyed_label {
                webview_visibility::forget(lbl);
            }
            if let Some(id) = was_active {
                sync_sampler_activity();
                if !SHUTTING_DOWN.load(Ordering::SeqCst) && is_widget_active(id) {
                    logger::info(format!(
                        "widgets: '{}' HWND {:#x} destroyed (likely Explorer restart); scheduling recreation",
                        id.key(),
                        raw as usize
                    ));
                    send_cmd(WidgetCmd::WindowDestroyed(id));
                }
            }
        }
        _ => {}
    }

    DefSubclassProc(hwnd, msg, wparam, lparam)
}

fn existing_window_mask() -> u8 {
    let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut mask = 0u8;
    for id in WidgetId::ALL {
        if guard
            .instances
            .get(&id)
            .is_some_and(|inst| inst.hwnd != 0 || inst.label.is_some())
        {
            mask |= id.bit();
        }
    }
    mask
}

fn destroy_widget_window(app: &AppHandle, id: WidgetId, reason: &str, reset_visibility: bool) {
    let (old_hwnd, old_label) = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if guard.active_drag.as_ref().is_some_and(|d| d.widget == id) {
            guard.active_drag = None;
        }
        let Some(inst) = guard.instances.get_mut(&id) else {
            return;
        };
        let old_hwnd = inst.hwnd;
        let old_label = inst.label.clone();
        inst.reset_window_runtime(reset_visibility);
        if reset_visibility {
            let (dw, dh) = id.default_logical_size();
            inst.logical_w = dw;
            inst.logical_h = dh;
            inst.content_visible = id.default_visible();
        }
        if old_hwnd != 0 {
            guard.hwnd_to_id.remove(&old_hwnd);
        }
        (old_hwnd, old_label)
    };

    sync_sampler_activity();

    if id.is_native() {
        if old_hwnd != 0 {
            logger::info(format!(
                "widgets: destroying native '{}' window (hwnd={:#x}, reason={reason})",
                id.key(),
                old_hwnd as usize
            ));
            let _ = run_on_main_thread_sync(app, move || {
                crate::ui::widgets::destroy_native_widget_on_main_thread(id);
            });
        }
        return;
    }

    if old_hwnd != 0 {
        let app_for_hide = app.clone();
        let label_for_hide = old_label.clone();
        let _ = run_on_main_thread_sync(app, move || {
            let hwnd = HWND(old_hwnd as *mut c_void);
            if unsafe { IsWindow(hwnd).as_bool() } {
                let _ = unsafe { KillTimer(hwnd, WIDGET_TIMER_ID) };
                if let Some(ref lbl) = label_for_hide {
                    webview_visibility::hide_window(&app_for_hide, lbl, hwnd);
                } else {
                    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
                }
            }
        });
    }

    if let Some(label) = old_label {
        if let Some(win) = app.get_webview_window(&label) {
            logger::info(format!(
                "widgets: destroying '{}' window '{label}' (hwnd={:#x}, reason={reason})",
                id.key(),
                old_hwnd as usize
            ));
            if let Err(e) = win.destroy() {
                logger::warn(format!("widgets: failed to destroy '{label}': {e}"));
            }
        }
        webview_visibility::forget(&label);
    }
}

fn destroy_masked_windows(app: &AppHandle, mask: u8, reason: &str) {
    for id in WidgetId::ALL {
        if (mask & id.bit()) != 0 {
            destroy_widget_window(app, id, reason, true);
        }
    }
}

/// Ensures a single widget window exists, is owned by `host`, is pinned at `HWND_BOTTOM`,
/// and is positioned according to its config/default. Returns `true` when healthy.
fn ensure_widget_pinned(app: &AppHandle, id: WidgetId, host: DesktopShellHost) -> bool {
    if SHUTTING_DOWN.load(Ordering::SeqCst) || !is_widget_active(id) {
        return true;
    }

    let (existing_raw, logical_w, logical_h) = {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        let Some(inst) = guard.instances.get(&id) else {
            return true;
        };
        (inst.hwnd, inst.logical_w, inst.logical_h)
    };

    let window_alive = existing_raw != 0
        && unsafe { IsWindow(HWND(existing_raw as *mut c_void)).as_bool() };

    if window_alive {
        let host_raw = host.hwnd.0 as isize;
        let check_res = run_on_main_thread_sync(app, move || {
            let hwnd = HWND(existing_raw as *mut c_void);
            let owner_before = current_owner_raw(hwnd);
            let action = decide_recovery_action(true, owner_before, host_raw, None);
            let click_through = state_lock()
                .lock()
                .ok()
                .and_then(|g| g.instances.get(&id).map(|i| i.click_through))
                .unwrap_or(true);
            let allow_activate = false;
            match action {
                RecoveryAction::Healthy => {
                    if !id.is_native() {
                        apply_widget_ex_style_for(hwnd, click_through, allow_activate, true);
                    }
                    reposition_widget_on_main_thread(id, true);
                    (true, owner_before)
                }
                RecoveryAction::ReownExisting => {
                    let ok = bind_owner_on_main_thread(hwnd, HWND(host_raw as *mut c_void));
                    let owner_after = current_owner_raw(hwnd);
                    if ok {
                        if !id.is_native() {
                            apply_widget_ex_style_for(hwnd, click_through, allow_activate, true);
                        }
                        reposition_widget_on_main_thread(id, true);
                    }
                    (ok, owner_after)
                }
                _ => (false, owner_before),
            }
        });

        match check_res {
            Some((true, owner_after)) => {
                if let Ok(mut guard) = state_lock().lock() {
                    if let Some(inst) = guard.instances.get_mut(&id) {
                        inst.expected_owner = owner_after;
                        inst.last_owner_check = Instant::now();
                    }
                }
                sync_sampler_activity();
                logger::info(format!(
                    "widgets: pinned existing '{}' HWND {:#x} to shell host {:#x} ({})",
                    id.key(),
                    existing_raw as usize,
                    host.hwnd.0 as usize,
                    host.desc
                ));
                return true;
            }
            Some((false, owner_after)) => {
                logger::warn(format!(
                    "widgets: failed to re-own existing '{}' HWND {:#x} to host {:#x} (effective owner={:#x}); recreating window",
                    id.key(),
                    existing_raw as usize,
                    host.hwnd.0 as usize,
                    owner_after as usize
                ));
                destroy_widget_window(app, id, "re-own failed", false);
            }
            None => {
                return false;
            }
        }
    } else if existing_raw != 0 {
        destroy_widget_window(app, id, "stale handle", false);
    }

    if SHUTTING_DOWN.load(Ordering::SeqCst) || !is_widget_active(id) {
        return true;
    }

    if id.is_native() {
        let host_raw = host.hwnd.0 as isize;
        let create_res = run_on_main_thread_sync(app, move || {
            if SHUTTING_DOWN.load(Ordering::SeqCst) || !is_widget_active(id) {
                return Some((0isize, 0isize, false, true, false));
            }
            let monitors = monitor::enumerate_monitors();
            if monitors.is_empty() {
                return None;
            }
            let (curr_w, curr_h) = crate::ui::widgets::current_logical_size_for(id);
            let (saved_pos, preceding_heights, height_differs) = {
                let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
                let preceding = guard.preceding_logical_heights(id);
                let saved = guard.instances.get(&id).and_then(|i| i.saved_pos.clone());
                let prev_h = guard
                    .instances
                    .get(&id)
                    .map_or(id.default_logical_size().1, |i| i.logical_h);
                if let Some(inst) = guard.instances.get_mut(&id) {
                    inst.logical_w = curr_w;
                    inst.logical_h = curr_h;
                }
                (saved, preceding, (prev_h - curr_h).abs() > 0.01)
            };

            let resolved = resolve_widget_placement(
                id,
                saved_pos.as_ref(),
                curr_w,
                curr_h,
                &preceding_heights,
                &monitors,
            )?;
            let paused = !resolved.monitor_name.is_empty()
                && crate::appbar::is_monitor_fullscreen(&resolved.monitor_name);
            let cfg = config::current_payload().config;
            let (hwnd, effective_owner, actual_w, actual_h, actual_visible) =
                crate::ui::widgets::create_native_widget_on_main_thread(
                    id,
                    HWND(host_raw as *mut c_void),
                    resolved.rect,
                    resolved.dpi,
                    &cfg,
                    paused,
                )?;
            let raw_hwnd = hwnd.0 as isize;
            let owned = effective_owner == host_raw;

            {
                let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
                guard.hwnd_to_id.insert(raw_hwnd, id);
                if let Some(inst) = guard.instances.get_mut(&id) {
                    inst.label = None;
                    inst.hwnd = raw_hwnd;
                    inst.expected_owner = effective_owner;
                    inst.window_rect = resolved.rect;
                    inst.monitor_name = resolved.monitor_name;
                    inst.dpi = resolved.dpi;
                    inst.logical_w = actual_w;
                    inst.logical_h = actual_h;
                    inst.radius = WIDGET_CARD_RADIUS_LOGICAL;
                    inst.content_visible = actual_visible;
                    inst.is_near = false;
                    inst.in_card = false;
                    inst.click_through = true;
                    inst.last_owner_check = Instant::now();
                }
            }

            Some((raw_hwnd, effective_owner, owned, false, height_differs))
        });

        return match create_res.flatten() {
            Some((_, _, _, true, _)) => {
                sync_sampler_activity();
                true
            }
            Some((raw_hwnd, effective_owner, owned, false, height_differs)) => {
                sync_sampler_activity();
                if height_differs && id.has_default_column_dependents() {
                    request_reposition(None);
                }
                if owned {
                    logger::info(format!(
                        "widgets: created native '{}' HWND {:#x}, owned by {:#x} ({})",
                        id.key(),
                        raw_hwnd as usize,
                        effective_owner as usize,
                        host.desc
                    ));
                } else {
                    logger::warn(format!(
                        "widgets: created native '{}' HWND {:#x}, requested owner {:#x} but effective GW_OWNER={:#x}",
                        id.key(),
                        raw_hwnd as usize,
                        host_raw as usize,
                        effective_owner as usize
                    ));
                }
                owned
            }
            None => {
                sync_sampler_activity();
                false
            }
        };
    }

    // Create a fresh widget window on the worker thread (never inside a Win32 message handler
    // and never holding any lock).
    let seq = LABEL_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let label = make_widget_label(id, seq);

    let win = match build_widget_window(app, id, &label, logical_w, logical_h) {
        Ok(w) => w,
        Err(e) => {
            logger::error(format!("widgets: failed to build window '{label}': {e}"));
            return false;
        }
    };

    if SHUTTING_DOWN.load(Ordering::SeqCst) || !is_widget_active(id) {
        let _ = win.destroy();
        return true;
    }

    let raw_hwnd = match win.hwnd() {
        Ok(h) => h.0 as isize,
        Err(e) => {
            logger::error(format!("widgets: failed to get HWND for '{label}': {e}"));
            let _ = win.destroy();
            return false;
        }
    };

    let host_raw = host.hwnd.0 as isize;
    let label_for_main = label.clone();
    let setup_res = run_on_main_thread_sync(app, move || {
        if SHUTTING_DOWN.load(Ordering::SeqCst) || !is_widget_active(id) {
            return (false, 0, true);
        }

        let hwnd = HWND(raw_hwnd as *mut c_void);
        let host_hwnd = HWND(host_raw as *mut c_void);

        if id != WidgetId::Notes {
            focus::apply_no_activate(hwnd);
        }
        apply_widget_ex_style_for(hwnd, true, false, true);

        let owned = bind_owner_on_main_thread(hwnd, host_hwnd);
        let effective_owner = current_owner_raw(hwnd);

        let installed = unsafe {
            SetWindowSubclass(
                hwnd,
                Some(widget_subclass_proc),
                WIDGET_SUBCLASS_ID,
                id.to_ref_data(),
            )
            .as_bool()
        };
        if !installed {
            logger::error(format!(
                "widgets: SetWindowSubclass failed on '{label_for_main}' HWND {:#x}",
                raw_hwnd as usize
            ));
        }

        let timer_res = unsafe { SetTimer(hwnd, WIDGET_TIMER_ID, POLL_FAR_MS, None) };
        if timer_res == 0 {
            logger::warn(format!(
                "widgets: SetTimer failed on '{label_for_main}' HWND {:#x}",
                raw_hwnd as usize
            ));
        }

        {
            let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
            guard.hwnd_to_id.insert(raw_hwnd, id);
            if let Some(inst) = guard.instances.get_mut(&id) {
                inst.label = Some(label_for_main.clone());
                inst.hwnd = raw_hwnd;
                inst.expected_owner = effective_owner;
                inst.is_near = false;
                inst.in_card = false;
                inst.click_through = true;
                inst.last_owner_check = Instant::now();
            }
        }

        reposition_widget_on_main_thread(id, true);
        (owned, effective_owner, false)
    });

    match setup_res {
        Some((_, _, true)) => {
            let _ = win.destroy();
            webview_visibility::forget(&label);
            sync_sampler_activity();
            true
        }
        Some((owned, effective_owner, false)) => {
            sync_sampler_activity();
            if owned {
                logger::info(format!(
                    "widgets: created '{label}' HWND {:#x}, owned by {:#x} ({})",
                    raw_hwnd as usize,
                    effective_owner as usize,
                    host.desc
                ));
            } else {
                logger::warn(format!(
                    "widgets: created '{label}' HWND {:#x}, requested owner {:#x} but effective GW_OWNER={:#x}",
                    raw_hwnd as usize,
                    host_raw as usize,
                    effective_owner as usize
                ));
            }
            owned
        }
        None => {
            let _ = win.destroy();
            webview_visibility::forget(&label);
            sync_sampler_activity();
            false
        }
    }
}

fn ensure_active_widgets_pinned(app: &AppHandle, host: DesktopShellHost) -> bool {
    let mut all_ok = true;
    for id in WidgetId::ALL {
        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            return true;
        }
        if !is_widget_active(id) {
            continue;
        }
        if !ensure_widget_pinned(app, id, host) {
            all_ok = false;
        }
    }
    all_ok
}

fn run_widgets_worker(app: AppHandle, rx: mpsc::Receiver<WidgetCmd>, initial_active_mask: u8) {
    let mut worker_state = WorkerState::new(initial_active_mask);
    let mut recovery_started_at: Option<Instant> = None;
    let mut batch: Vec<WidgetCmd> = Vec::with_capacity(8);

    loop {
        let first = if worker_state.needs_recovery {
            let elapsed = recovery_started_at
                .map(|t| t.elapsed())
                .unwrap_or(Duration::ZERO);
            let poll = if elapsed < RECOVERY_FAST_WINDOW {
                RECOVERY_POLL_FAST
            } else {
                RECOVERY_POLL_SLOW
            };
            match rx.recv_timeout(poll) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };

        batch.clear();
        if let Some(cmd) = first {
            batch.push(cmd);
        }
        while let Ok(next) = rx.try_recv() {
            batch.push(next);
        }

        // Persist any completed drag positions off the main thread (never holding any widgets lock).
        for cmd in &batch {
            if let WidgetCmd::SavePosition { id, pos, size } = cmd {
                if let Err(e) = config::save_widget_layout(id.key(), pos, *size) {
                    logger::warn(format!(
                        "widgets: failed to save position for '{}': {e}",
                        id.key()
                    ));
                }
            }
        }

        let existing_mask = existing_window_mask();
        let Some(action) = worker_state.apply_batch(&batch, existing_mask) else {
            break;
        };

        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            break;
        }

        match action {
            WorkerAction::Idle => {
                if worker_state.active_mask == 0 {
                    recovery_started_at = None;
                }
            }
            WorkerAction::Reconcile {
                destroy_mask,
                recover,
            } => {
                if destroy_mask != 0 {
                    destroy_masked_windows(&app, destroy_mask, "disabled");
                }
                if worker_state.active_mask == 0 {
                    recovery_started_at = None;
                    continue;
                }
                if recover {
                    let started = *recovery_started_at.get_or_insert_with(Instant::now);
                    let host_opt = unsafe { find_desktop_shell_host() };
                    match host_opt {
                        Some(host)
                            if host.has_defview || started.elapsed() >= SHELL_DEFVIEW_GRACE =>
                        {
                            if !host.has_defview {
                                logger::warn(format!(
                                    "widgets: SHELLDLL_DefView not found after {:?}; proceeding with {}",
                                    started.elapsed(),
                                    host.desc
                                ));
                            }
                            if ensure_active_widgets_pinned(&app, host) {
                                worker_state.needs_recovery = false;
                                recovery_started_at = None;
                            } else {
                                worker_state.needs_recovery = true;
                            }
                        }
                        Some(host) => {
                            logger::info(format!(
                                "widgets: waiting for SHELLDLL_DefView before pinning (saw {:#x}: {})",
                                host.hwnd.0 as usize, host.desc
                            ));
                            worker_state.needs_recovery = true;
                        }
                        None => {
                            worker_state.needs_recovery = true;
                        }
                    }
                }
            }
            WorkerAction::Reposition { target, force } => {
                let ids: Vec<WidgetId> = match target {
                    Some(id) if is_widget_active(id) => vec![id],
                    Some(_) => Vec::new(),
                    None => WidgetId::ALL
                        .iter()
                        .copied()
                        .filter(|&id| is_widget_active(id))
                        .collect(),
                };
                if !ids.is_empty() {
                    let _ = run_on_main_thread_sync(&app, move || {
                        for id in ids {
                            reposition_widget_on_main_thread(id, force);
                        }
                    });
                }
            }
        }
    }

    sync_sampler_activity();
    logger::info("widgets: worker stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_mon(
        name: &str,
        bounds: RECT,
        work: RECT,
        dpi: u32,
        is_primary: bool,
    ) -> monitor::MonitorInfo {
        monitor::MonitorInfo {
            name: name.to_string(),
            bounds,
            work,
            dpi,
            is_primary,
        }
    }

    fn primary_1080p() -> monitor::MonitorInfo {
        make_mon(
            "DISPLAY1",
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            RECT {
                left: 0,
                top: 38,
                right: 1920,
                bottom: 1032,
            },
            96,
            true,
        )
    }

    #[test]
    fn default_widget_rects_match_multi_column_non_overlapping_layout_and_extend_left() {
        let mon = primary_1080p();

        let clock = compute_default_widget_rect(WidgetId::Clock, &mon, 320.0, 136.0, &[]);
        assert_eq!(
            clock,
            RECT {
                left: 800,
                top: 158, // 38 + 120
                right: 1120,
                bottom: 294, // 158 + 136
            }
        );

        let now_playing =
            compute_default_widget_rect(WidgetId::NowPlaying, &mon, 320.0, 180.0, &[136.0]);
        assert_eq!(
            now_playing,
            RECT {
                left: 800,
                top: 310, // 158 + 136 + 16
                right: 1120,
                bottom: 490,
            }
        );

        // Second column (System then Batteries): 16px to the right of centre column, same top.
        let system = compute_default_widget_rect(WidgetId::System, &mon, 320.0, 128.0, &[]);
        assert_eq!(
            system,
            RECT {
                left: 1136, // 1120 + 16
                top: 158,   // same top as Clock
                right: 1456,
                bottom: 286,
            }
        );

        let batteries =
            compute_default_widget_rect(WidgetId::Batteries, &mon, 320.0, 158.0, &[128.0]);
        assert_eq!(
            batteries,
            RECT {
                left: 1136,
                top: 302, // 158 + 128 + 16
                right: 1456,
                bottom: 460,
            }
        );

        // Third column (Pomodoro): 16px to the left of centre column, same top.
        assert_eq!(default_column_offset(0), 0);
        assert_eq!(default_column_offset(1), 1);
        assert_eq!(default_column_offset(2), -1);
        assert_eq!(default_column_offset(3), 2);
        assert_eq!(default_column_offset(4), -2);

        let pomodoro =
            compute_default_widget_rect(WidgetId::Pomodoro, &mon, 320.0, 162.0, &[]);
        assert_eq!(
            pomodoro,
            RECT {
                left: 464, // 800 - 16 - 320
                top: 158,  // same top as Clock and System
                right: 784, // 800 - 16
                bottom: 320, // 158 + 162
            }
        );
        let notes =
            compute_default_widget_rect(WidgetId::Notes, &mon, 320.0, 120.0, &[162.0]);
        assert_eq!(WidgetId::Notes.default_column(), 2);
        assert_eq!(WidgetId::Notes.default_row(), 1);
        assert_eq!(
            WidgetId::Notes.default_column_predecessors(),
            vec![WidgetId::Pomodoro]
        );
        assert!(WidgetId::Pomodoro.has_default_column_dependents());
        assert_eq!(notes.left, 464);
        assert_eq!(notes.top, 320 + 16);

        // Weather sits below Batteries in the right column (column 1, row 2).
        let weather = compute_default_widget_rect(
            WidgetId::Weather,
            &mon,
            320.0,
            DEFAULT_WEATHER_LOGICAL_HEIGHT,
            &[128.0, 158.0],
        );
        assert_eq!(WidgetId::Weather.default_column(), 1);
        assert_eq!(WidgetId::Weather.default_row(), 2);
        assert_eq!(
            WidgetId::Weather.default_column_predecessors(),
            vec![WidgetId::System, WidgetId::Batteries]
        );
        assert!(WidgetId::Batteries.has_default_column_dependents());
        assert!(!WidgetId::Weather.has_default_column_dependents());
        assert_eq!(weather.left, 1136);
        assert_eq!(weather.top, 460 + 16); // below Batteries (bottom 460) + 16px gap
        assert_eq!(weather.right, 1456);
        assert_eq!(weather.bottom, 476 + DEFAULT_WEATHER_LOGICAL_HEIGHT as i32);

        // Pairwise non-overlap across all 7 slots.
        let all_rects = [
            clock,
            now_playing,
            system,
            batteries,
            pomodoro,
            notes,
            weather,
        ];
        for i in 0..all_rects.len() {
            for j in (i + 1)..all_rects.len() {
                let a = all_rects[i];
                let b = all_rects[j];
                let overlaps = a.left < b.right
                    && a.right > b.left
                    && a.top < b.bottom
                    && a.bottom > b.top;
                assert!(!overlaps, "rects {i} ({a:?}) and {j} ({b:?}) overlap");
            }
        }
    }

    #[test]
    fn default_widget_rect_handles_side_bar_high_dpi_negative_origin_and_degenerate_work_area() {
        let mon = make_mon(
            "DISPLAY1",
            RECT {
                left: -1920,
                top: -1080,
                right: 0,
                bottom: 0,
            },
            RECT {
                left: -1863,
                top: -1080,
                right: 0,
                bottom: -72,
            },
            144,
            true,
        );
        let clock_hi = compute_default_widget_rect(WidgetId::Clock, &mon, 320.0, 136.0, &[]);
        assert_eq!(
            clock_hi,
            RECT {
                left: -1172,
                top: -900,
                right: -692,
                bottom: -696,
            }
        );
        // At 150% DPI (144), 16 logical px gap = 24 physical px.
        let sys_hi = compute_default_widget_rect(WidgetId::System, &mon, 320.0, 128.0, &[]);
        assert_eq!(sys_hi.left - clock_hi.right, 24);
        assert_eq!(sys_hi.top, clock_hi.top);

        let degenerate = make_mon(
            "DISPLAY1",
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            RECT::default(),
            96,
            true,
        );
        assert_eq!(
            compute_default_widget_rect(WidgetId::Clock, &degenerate, 320.0, 136.0, &[]),
            RECT {
                left: 800,
                top: 120,
                right: 1120,
                bottom: 256,
            }
        );
    }

    #[test]
    fn clamping_keeps_card_fully_inside_work_area_including_fractional_dpi() {
        // 1920x1080 at 125% DPI (120) with 38px top bar (48px physical) and 60px taskbar.
        let mon = make_mon(
            "DISPLAY1",
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            RECT {
                left: 0,
                top: 48,
                right: 1920,
                bottom: 1020,
            },
            120,
            true,
        );

        // Past top-left clamps to (0, 0).
        let (x0, y0) = clamp_logical_to_work_area(-50.0, -25.0, 320.0, 136.0, &mon);
        assert_eq!((x0, y0), (0, 0));

        // Past bottom-right clamps so physical rect fits completely inside work area.
        let (x1, y1) = clamp_logical_to_work_area(5000.0, 5000.0, 320.0, 136.0, &mon);
        let rc = logical_pos_to_physical_rect(&mon, x1 as f64, y1 as f64, 320.0, 136.0, false);
        assert!(rc.left >= mon.work.left);
        assert!(rc.top >= mon.work.top);
        assert!(rc.right <= mon.work.right, "right {} > {}", rc.right, mon.work.right);
        assert!(rc.bottom <= mon.work.bottom, "bottom {} > {}", rc.bottom, mon.work.bottom);
    }

    #[test]
    fn monitor_fallback_uses_primary_default_when_unplugged_and_returns_on_replug() {
        let m1 = primary_1080p();
        let m2 = make_mon(
            "DISPLAY2",
            RECT {
                left: 1920,
                top: 0,
                right: 4480,
                bottom: 1440,
            },
            RECT {
                left: 1920,
                top: 57,
                right: 4480,
                bottom: 1380,
            },
            144, // 150%
            false,
        );

        let saved = WidgetPosition {
            monitor: "DISPLAY2".to_string(),
            x: 100,
            y: 80,
        };

        // Both monitors connected -> placed on DISPLAY2 at saved logical offset relative to its work area.
        let connected = resolve_widget_placement(
            WidgetId::Clock,
            Some(&saved),
            320.0,
            136.0,
            &[],
            &[m1.clone(), m2.clone()],
        )
        .expect("resolved");
        assert_eq!(connected.monitor_name, "DISPLAY2");
        assert!(!connected.used_fallback);
        assert_eq!(connected.dpi, 144);
        assert_eq!(
            connected.rect,
            RECT {
                left: 1920 + 150, // 100 * 1.5
                top: 57 + 120,    // 80 * 1.5
                right: 1920 + 150 + 480,
                bottom: 57 + 120 + 204,
            }
        );

        // DISPLAY2 unplugged -> falls back to DISPLAY1 default placement (saved value untouched!).
        let unplugged = resolve_widget_placement(
            WidgetId::Clock,
            Some(&saved),
            320.0,
            136.0,
            &[],
            std::slice::from_ref(&m1),
        )
        .expect("fallback");
        assert_eq!(unplugged.monitor_name, "DISPLAY1");
        assert!(unplugged.used_fallback);
        assert_eq!(
            unplugged.rect,
            compute_default_widget_rect(WidgetId::Clock, &m1, 320.0, 136.0, &[])
        );

        // DISPLAY2 plugged back in -> returns to exact saved position!
        let replugged =
            resolve_widget_placement(WidgetId::Clock, Some(&saved), 320.0, 136.0, &[], &[m1, m2])
                .expect("replugged");
        assert_eq!(replugged, connected);
    }

    #[test]
    fn resolution_or_workarea_shrink_clamps_on_screen_without_changing_saved_position() {
        let saved = WidgetPosition {
            monitor: "DISPLAY1".to_string(),
            x: 1500,
            y: 800,
        };

        let shrunk = make_mon(
            "DISPLAY1",
            RECT {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 720,
            },
            RECT {
                left: 0,
                top: 38,
                right: 1280,
                bottom: 680,
            },
            96,
            true,
        );

        let clamped = resolve_widget_placement(
            WidgetId::Clock,
            Some(&saved),
            320.0,
            136.0,
            &[],
            &[shrunk],
        )
        .expect("clamped");
        assert_eq!(clamped.rect.right, 1280);
        assert_eq!(clamped.rect.bottom, 680);
        assert_eq!(clamped.rect.left, 1280 - 320);
        assert_eq!(clamped.rect.top, 680 - 136);

        // When monitor returns to 1920x1080, original saved position is restored!
        let restored = resolve_widget_placement(
            WidgetId::Clock,
            Some(&saved),
            320.0,
            136.0,
            &[],
            &[primary_1080p()],
        )
        .expect("restored");
        assert_eq!(restored.rect.left, 1500);
        assert_eq!(restored.rect.top, 38 + 800);
    }

    #[test]
    fn cross_monitor_mixed_dpi_drag_scales_cleanly_and_keeps_safe_margin_on_release() {
        let m1 = primary_1080p();
        let m2 = make_mon(
            "DISPLAY2",
            RECT {
                left: 1920,
                top: 0,
                right: 4480,
                bottom: 1440,
            },
            RECT {
                left: 1920,
                top: 57,
                right: 4480,
                bottom: 1380,
            },
            144, // 150%
            false,
        );
        let monitors = [m1, m2];

        // Cursor just inside DISPLAY2 (1950, 80) while anchor is (160, 68).
        // Live drag (finalize=false): card straddles seam without hard clamp, scaled to 150% (480x204).
        let live = compute_drag_frame(
            POINT { x: 1950, y: 80 },
            160.0,
            68.0,
            320.0,
            136.0,
            &monitors,
            true, // Alt held -> no snap
            false,
        )
        .expect("live frame");
        assert_eq!(live.monitor_name, "DISPLAY2");
        assert_eq!(live.dpi, 144);
        assert_eq!(live.rect.right - live.rect.left, 480);
        assert_eq!(live.rect.bottom - live.rect.top, 204);
        assert!(live.rect.left < 1920, "live drag should cross seam smoothly");

        // On release (finalize=true): clamped fully inside DISPLAY2 work area!
        let dropped = compute_drag_frame(
            POINT { x: 1950, y: 80 },
            160.0,
            68.0,
            320.0,
            136.0,
            &monitors,
            true,
            true,
        )
        .expect("dropped frame");
        // Inside DISPLAY2 with the 12px safe margin (Alt held, so off the grid): 12 * 1.5 = 18px.
        assert_eq!(dropped.monitor_name, "DISPLAY2");
        assert_eq!(dropped.logical_x, 12);
        assert_eq!(dropped.logical_y, 12);
        assert_eq!(dropped.rect.left, 1920 + 18);
        assert_eq!(dropped.rect.top, 57 + 18);
        assert_eq!(dropped.rect.right, 1920 + 18 + 480);
        assert_eq!(dropped.rect.bottom, 57 + 18 + 204);
    }

    #[test]
    fn drag_threshold_requires_minimum_logical_distance_across_dpi() {
        let start = POINT { x: 500, y: 500 };
        // At 100% DPI (96), 4px is below 5px threshold; 5px meets it.
        assert!(!exceeds_drag_threshold(start, POINT { x: 504, y: 500 }, 96));
        assert!(exceeds_drag_threshold(start, POINT { x: 505, y: 500 }, 96));
        // At 200% DPI (192), 5 logical px = 10 physical px.
        assert!(!exceeds_drag_threshold(start, POINT { x: 509, y: 500 }, 192));
        assert!(exceeds_drag_threshold(start, POINT { x: 510, y: 500 }, 192));
    }

    #[test]
    fn rounded_card_hit_test_passes_through_corners() {
        let wr = RECT {
            left: 800,
            top: 158,
            right: 1120,
            bottom: 294,
        };
        let cards = [CardHitRect {
            x: 0.0,
            y: 0.0,
            width: 320.0,
            height: 136.0,
            radius: 20.0,
        }];

        assert!(point_in_any_card(POINT { x: 960, y: 226 }, wr, &cards, 1.0));
        assert!(!point_in_any_card(POINT { x: 801, y: 159 }, wr, &cards, 1.0));
        assert!(!point_in_any_card(POINT { x: 1118, y: 292 }, wr, &cards, 1.0));
    }

    #[test]
    fn decide_click_through_does_not_steal_desktop_drag_entering_card() {
        let wr = RECT {
            left: 800,
            top: 158,
            right: 1120,
            bottom: 294,
        };
        let cards = [CardHitRect {
            x: 0.0,
            y: 0.0,
            width: 320.0,
            height: 136.0,
            radius: 20.0,
        }];
        let inside = POINT { x: 960, y: 200 };

        assert_eq!(
            decide_click_through(false, inside, wr, &cards, 1.0, true, true),
            (false, true)
        );
        assert_eq!(
            decide_click_through(false, inside, wr, &cards, 1.0, true, false),
            (true, false)
        );
        assert_eq!(
            decide_click_through(true, inside, wr, &cards, 1.0, true, true),
            (true, false)
        );
    }

    #[test]
    fn widget_ex_style_sets_toolwindow_noactivate_and_never_appwindow_or_topmost() {
        let initial = (WS_EX_APPWINDOW.0 | WS_EX_TOPMOST.0) as isize;

        let ct_on = compute_widget_ex_style(initial, true) as u32;
        assert_ne!(ct_on & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(ct_on & WS_EX_NOACTIVATE.0, 0);
        assert_ne!(ct_on & WS_EX_TRANSPARENT.0, 0);
        assert_ne!(ct_on & WS_EX_LAYERED.0, 0);
        assert_eq!(ct_on & WS_EX_APPWINDOW.0, 0);
        assert_eq!(ct_on & WS_EX_TOPMOST.0, 0);

        let ct_off = compute_widget_ex_style(ct_on as isize, false) as u32;
        assert_ne!(ct_off & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(ct_off & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(ct_off & WS_EX_TRANSPARENT.0, 0);
        assert_eq!(ct_off & WS_EX_LAYERED.0, 0);
        assert_eq!(ct_off & WS_EX_APPWINDOW.0, 0);
        assert_eq!(ct_off & WS_EX_TOPMOST.0, 0);
    }

    #[test]
    fn clamp_widget_windowpos_forces_noactivate_and_hwnd_bottom_on_zorder_changes() {
        let fake_top = HWND(0x1234 as *mut c_void);

        let (flags, after) = clamp_widget_windowpos(SET_WINDOW_POS_FLAGS(0), fake_top);
        assert_ne!((flags & SWP_NOACTIVATE).0, 0);
        assert_eq!(after, HWND_BOTTOM);

        let (flags2, after2) = clamp_widget_windowpos(SWP_NOZORDER, fake_top);
        assert_ne!((flags2 & SWP_NOACTIVATE).0, 0);
        assert_eq!(after2, fake_top);
    }

    #[test]
    fn notes_focus_mode_toggles_noactivate_while_preserving_toolwindow_and_hwnd_bottom() {
        let initial = (WS_EX_APPWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0) as isize;

        // Entering Notes text input: clears WS_EX_NOACTIVATE, keeps WS_EX_TOOLWINDOW,
        // and never enables WS_EX_APPWINDOW or WS_EX_TOPMOST.
        let active_style = compute_widget_ex_style_for(initial, false, true) as u32;
        assert_ne!(active_style & WS_EX_TOOLWINDOW.0, 0);
        assert_eq!(active_style & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(active_style & WS_EX_APPWINDOW.0, 0);
        assert_eq!(active_style & WS_EX_TOPMOST.0, 0);
        assert_eq!(active_style & WS_EX_TRANSPARENT.0, 0);

        // Leaving Notes text input: restores WS_EX_NOACTIVATE immediately.
        let inactive_style = compute_widget_ex_style_for(active_style as isize, false, false) as u32;
        assert_ne!(inactive_style & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(inactive_style & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(inactive_style & WS_EX_APPWINDOW.0, 0);
        assert_eq!(inactive_style & WS_EX_TOPMOST.0, 0);

        // While active, WM_WINDOWPOSCHANGING permits activation (no forced SWP_NOACTIVATE)
        // while STILL clamping any Z-order move to HWND_BOTTOM (below app windows).
        let fake_top = HWND(0x1234 as *mut c_void);
        let (flags_active, after_active) =
            clamp_widget_windowpos_for(SET_WINDOW_POS_FLAGS(0), fake_top, true);
        assert_eq!((flags_active & SWP_NOACTIVATE).0, 0);
        assert_eq!(after_active, HWND_BOTTOM);

        // When SWP_NOZORDER is set, Z-order is untouched and activation still allowed.
        let (flags_noz, after_noz) = clamp_widget_windowpos_for(SWP_NOZORDER, fake_top, true);
        assert_eq!((flags_noz & SWP_NOACTIVATE).0, 0);
        assert_eq!(after_noz, fake_top);
    }

    #[test]
    fn notes_no_activate_toggle_preserves_toolwindow_and_click_through_bits_only() {
        // Click-through OFF (cursor over card): only WS_EX_NOACTIVATE flips; WS_EX_TOOLWINDOW
        // and any other style bits remain intact, and WS_EX_APPWINDOW never appears.
        let over_card = (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize;
        let typing = compute_no_activate_ex_style(over_card, true) as u32;
        assert_eq!(typing, WS_EX_TOOLWINDOW.0);
        assert_eq!(typing & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(typing & WS_EX_APPWINDOW.0, 0);
        assert_eq!(notes_mouse_activate_override(true), None);

        let after_escape = compute_no_activate_ex_style(typing as isize, false) as u32;
        assert_eq!(after_escape, over_card as u32);
        assert_ne!(after_escape & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(after_escape & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(after_escape & WS_EX_APPWINDOW.0, 0);
        assert_eq!(notes_mouse_activate_override(false), Some(MA_NOACTIVATE));

        // Click-through ON (cursor moved off card before Escape or click elsewhere):
        // toggling WS_EX_NOACTIVATE preserves WS_EX_LAYERED | WS_EX_TRANSPARENT too.
        let off_card_typing =
            (WS_EX_TOOLWINDOW.0 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize;
        let off_card_restored =
            compute_no_activate_ex_style(off_card_typing, false) as u32;
        assert_eq!(
            off_card_restored,
            WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0
        );
        assert_eq!(off_card_restored & WS_EX_APPWINDOW.0, 0);
    }

    #[test]
    fn decide_recovery_action_handles_both_reown_and_recreate_paths() {
        assert_eq!(
            decide_recovery_action(false, 0, 0, None),
            RecoveryAction::WaitForShell
        );
        assert_eq!(
            decide_recovery_action(true, 0, 0, None),
            RecoveryAction::WaitForShell
        );
        assert_eq!(
            decide_recovery_action(false, 0, 0x100, None),
            RecoveryAction::RecreateWindow
        );
        assert_eq!(
            decide_recovery_action(true, 0x100, 0x100, None),
            RecoveryAction::Healthy
        );
        assert_eq!(
            decide_recovery_action(true, 0, 0x200, None),
            RecoveryAction::ReownExisting
        );
        assert_eq!(
            decide_recovery_action(true, 0, 0x200, Some(false)),
            RecoveryAction::RecreateWindow
        );
    }

    #[test]
    fn sanitize_card_layout_rejects_invalid_visible_and_handles_hidden() {
        assert!(sanitize_card_layout(0.0, 100.0, 20.0, true).is_none());
        assert!(sanitize_card_layout(f64::NAN, 100.0, 20.0, true).is_none());

        let vis = sanitize_card_layout(320.0, 135.4, 20.0, true).expect("valid visible");
        assert_eq!(vis.width, 320.0);
        assert_eq!(vis.height, 136.0);
        assert!(vis.visible);

        let hidden = sanitize_card_layout(0.0, 0.0, 20.0, false).expect("hidden allowed");
        assert!(!hidden.visible);
    }

    #[test]
    fn worker_state_handles_per_widget_enable_disable_and_partial_recovery() {
        let all_mask = WidgetId::Clock.bit()
            | WidgetId::NowPlaying.bit()
            | WidgetId::System.bit()
            | WidgetId::Batteries.bit()
            | WidgetId::Pomodoro.bit()
            | WidgetId::Notes.bit()
            | WidgetId::Weather.bit();

        let mut st = WorkerState::new(0);
        assert_eq!(
            st.apply_batch(&[WidgetCmd::Startup], 0),
            Some(WorkerAction::Idle)
        );
        assert!(!st.needs_recovery);

        assert_eq!(
            st.apply_batch(
                &[
                    WidgetCmd::ShellRestarted,
                    WidgetCmd::Reposition {
                        target: None,
                        force: true
                    },
                    WidgetCmd::CheckOwnership,
                ],
                0
            ),
            Some(WorkerAction::Idle)
        );

        // Enable Clock + System only -> recovers active widgets.
        let clock_sys = WidgetId::Clock.bit() | WidgetId::System.bit();
        assert_eq!(
            st.apply_batch(&[WidgetCmd::SetActiveMask(clock_sys)], 0),
            Some(WorkerAction::Reconcile {
                destroy_mask: 0,
                recover: true,
            })
        );

        // If only Clock exists when Clock + System are active -> still recovers missing System.
        assert_eq!(
            st.apply_batch(
                &[WidgetCmd::Reposition {
                    target: Some(WidgetId::Clock),
                    force: false
                }],
                WidgetId::Clock.bit()
            ),
            Some(WorkerAction::Reconcile {
                destroy_mask: 0,
                recover: true,
            })
        );

        // Once both active windows exist, targeted reposition targets only that widget.
        assert_eq!(
            st.apply_batch(
                &[WidgetCmd::Reposition {
                    target: Some(WidgetId::Clock),
                    force: false
                }],
                clock_sys
            ),
            Some(WorkerAction::Reposition {
                target: Some(WidgetId::Clock),
                force: false
            })
        );

        // Disabling ONLY System destroys ONLY System without triggering recovery of Clock.
        assert_eq!(
            st.apply_batch(&[WidgetCmd::SetActiveMask(WidgetId::Clock.bit())], clock_sys),
            Some(WorkerAction::Reconcile {
                destroy_mask: WidgetId::System.bit(),
                recover: false,
            })
        );

        // Enabling all 4 while Clock exists triggers recovery without destroying Clock.
        assert_eq!(
            st.apply_batch(&[WidgetCmd::SetActiveMask(all_mask)], WidgetId::Clock.bit()),
            Some(WorkerAction::Reconcile {
                destroy_mask: 0,
                recover: true,
            })
        );

        // Two different targets in one batch coalesce to None (all active).
        assert_eq!(
            st.apply_batch(
                &[
                    WidgetCmd::Reposition {
                        target: Some(WidgetId::Clock),
                        force: false
                    },
                    WidgetCmd::Reposition {
                        target: Some(WidgetId::NowPlaying),
                        force: true
                    },
                ],
                all_mask
            ),
            Some(WorkerAction::Reposition {
                target: None,
                force: true
            })
        );

        // Master disable destroys all existing windows and clears needs_recovery.
        st.needs_recovery = true;
        assert_eq!(
            st.apply_batch(&[WidgetCmd::SetActiveMask(0)], all_mask),
            Some(WorkerAction::Reconcile {
                destroy_mask: all_mask,
                recover: false,
            })
        );
        assert!(!st.needs_recovery);

        // Shutdown returns None.
        assert_eq!(st.apply_batch(&[WidgetCmd::Shutdown], all_mask), None);
    }

    #[test]
    fn active_mask_respects_master_and_per_widget_flags() {
        let mut cfg = WidgetsConfig::default();
        assert_eq!(
            active_mask_for_config(&cfg),
            WidgetId::Clock.bit()
                | WidgetId::NowPlaying.bit()
                | WidgetId::System.bit()
                | WidgetId::Batteries.bit()
                | WidgetId::Pomodoro.bit()
                | WidgetId::Notes.bit()
                | WidgetId::Weather.bit()
        );

        cfg.system.enabled = false;
        cfg.batteries.enabled = false;
        cfg.pomodoro.enabled = false;
        cfg.notes.enabled = false;
        cfg.weather.enabled = false;
        assert_eq!(
            active_mask_for_config(&cfg),
            WidgetId::Clock.bit() | WidgetId::NowPlaying.bit()
        );

        cfg.enabled = false;
        assert_eq!(active_mask_for_config(&cfg), 0);
    }

    #[test]
    fn zen_rail_hides_every_card_and_keeps_samplers_for_its_chips() {
        let mut cfg = WidgetsConfig::default();
        assert_ne!(active_mask_for_config(&cfg), 0);
        assert_eq!(rail_mask_for_config(&cfg), 0, "canvas needs no chip samplers");
        cfg.layout_mode = crate::config::LayoutMode::ZenRail;
        assert_eq!(active_mask_for_config(&cfg), 0);
        assert_eq!(
            rail_mask_for_config(&cfg),
            WidgetId::System.bit() | WidgetId::Batteries.bit() | WidgetId::Weather.bit()
        );
        cfg.rail.batteries = false;
        cfg.weather.enabled = false;
        assert_eq!(rail_mask_for_config(&cfg), WidgetId::System.bit());
    }

    #[test]
    fn decide_sampler_activity_pauses_only_when_widgets_monitor_is_fullscreen() {
        let is_fs = |mon: &str| mon == "DISPLAY1";

        // Disabled, missing window, or shutting down -> inactive (never paused).
        assert_eq!(
            decide_sampler_activity(true, true, true, "DISPLAY1", is_fs),
            SamplerActivity {
                active: false,
                paused: false,
            }
        );
        assert_eq!(
            decide_sampler_activity(false, false, true, "DISPLAY1", is_fs),
            SamplerActivity {
                active: false,
                paused: false,
            }
        );
        assert_eq!(
            decide_sampler_activity(false, true, false, "DISPLAY1", is_fs),
            SamplerActivity {
                active: false,
                paused: false,
            }
        );

        // Active on fullscreen monitor -> paused.
        assert_eq!(
            decide_sampler_activity(false, true, true, "DISPLAY1", is_fs),
            SamplerActivity {
                active: true,
                paused: true,
            }
        );

        // Active on another non-fullscreen monitor -> running.
        assert_eq!(
            decide_sampler_activity(false, true, true, "DISPLAY2", is_fs),
            SamplerActivity {
                active: true,
                paused: false,
            }
        );

        // Unpositioned empty monitor name -> running (never spuriously paused).
        assert_eq!(
            decide_sampler_activity(false, true, true, "", is_fs),
            SamplerActivity {
                active: true,
                paused: false,
            }
        );
    }

    #[test]
    fn every_widget_is_native() {
        assert!(WidgetId::Clock.is_native());
        assert!(WidgetId::NowPlaying.is_native());
        assert!(WidgetId::System.is_native());
        assert!(WidgetId::Batteries.is_native());
        assert!(WidgetId::Pomodoro.is_native());
        assert!(WidgetId::Weather.is_native());
        assert!(WidgetId::Notes.is_native());
        assert_eq!(WidgetId::NATIVE_ALL, WidgetId::ALL);
    }

    #[test]
    fn edit_mode_grid_snapping_rounds_to_8px_and_alt_keeps_raw_position() {
        assert_eq!(snap_to_grid(0.0), 0.0);
        assert_eq!(snap_to_grid(3.9), 0.0);
        assert_eq!(snap_to_grid(4.0), 8.0);
        assert_eq!(snap_to_grid(203.0), 200.0);
        assert_eq!(snap_to_grid(-5.0), -8.0);

        // Live drag on a 1080p 100% monitor (work area top 38): the card origin lands on the grid
        // relative to the work area, without clamping; Alt keeps the raw pointer position.
        let monitors = [primary_1080p()];
        let pt = POINT { x: 503, y: 38 + 301 };
        let live = compute_drag_frame(pt, 0.0, 0.0, 320.0, 136.0, &monitors, false, false).unwrap();
        assert_eq!((live.logical_x, live.logical_y), (504, 304));
        assert_eq!((live.rect.left, live.rect.top), (504, 38 + 304));
        let raw = compute_drag_frame(pt, 0.0, 0.0, 320.0, 136.0, &monitors, true, false).unwrap();
        assert_eq!((raw.logical_x, raw.logical_y), (503, 301));
        // Dropping keeps the snapped grid position when it is inside the margins.
        let dropped = compute_drag_frame(pt, 0.0, 0.0, 320.0, 136.0, &monitors, false, true).unwrap();
        assert_eq!((dropped.logical_x, dropped.logical_y), (504, 304));
    }

    #[test]
    fn edit_mode_drop_clamps_to_12px_safe_margins_on_the_grid() {
        // 1000px axis, 320px card: allowed origin 12..668; on the grid that is 16..664.
        assert_eq!(place_on_axis(-40.0, 320.0, 1000.0, true), 16.0);
        assert_eq!(place_on_axis(5.0, 320.0, 1000.0, true), 16.0);
        assert_eq!(place_on_axis(900.0, 320.0, 1000.0, true), 664.0);
        assert_eq!(place_on_axis(301.0, 320.0, 1000.0, true), 304.0);
        // Alt: exact margins, no grid.
        assert_eq!(place_on_axis(-40.0, 320.0, 1000.0, false), 12.0);
        assert_eq!(place_on_axis(900.0, 320.0, 1000.0, false), 668.0);
        assert_eq!(place_on_axis(301.5, 320.0, 1000.0, false), 301.5);
        // A card bigger than the room between the margins sits at the left/top margin.
        assert_eq!(place_on_axis(50.0, 990.0, 1000.0, true), 12.0);

        // Full drop on a 125% monitor: pointer far outside the bottom-right corner.
        let mon = make_mon(
            "DISPLAY1",
            RECT { left: 0, top: 0, right: 1920, bottom: 1080 },
            RECT { left: 0, top: 48, right: 1920, bottom: 1020 },
            120,
            true,
        );
        let frame = compute_drag_frame(
            POINT { x: 5000, y: 5000 },
            0.0,
            0.0,
            320.0,
            136.0,
            std::slice::from_ref(&mon),
            false,
            true,
        )
        .unwrap();
        // Work area is 1536 x 777.6 logical: max x = 1536-12-320 = 1204 -> grid 1200;
        // max y = 777.6-12-136 = 629.6 -> grid 624.
        assert_eq!((frame.logical_x, frame.logical_y), (1200, 624));
        let margin_px = (12.0f64 * 1.25).floor() as i32;
        assert!(frame.rect.right <= mon.work.right - margin_px);
        assert!(frame.rect.bottom <= mon.work.bottom - margin_px);
        assert!(frame.rect.left >= mon.work.left + margin_px);
    }

    #[test]
    fn edit_mode_resize_limits_notes_free_size_and_steps_other_cards() {
        // Notes: grid, 240x160..520x440, never past the room before the safe margin.
        assert_eq!(notes_size_after_resize(333.0, 251.0, 2000.0, 2000.0, true), (336.0, 248.0));
        assert_eq!(notes_size_after_resize(100.0, 50.0, 2000.0, 2000.0, true), (240.0, 160.0));
        assert_eq!(notes_size_after_resize(900.0, 900.0, 2000.0, 2000.0, true), (520.0, 440.0));
        assert_eq!(notes_size_after_resize(333.4, 251.4, 2000.0, 2000.0, false), (333.0, 251.0));
        assert_eq!(notes_size_after_resize(500.0, 400.0, 301.0, 205.0, true), (296.0, 200.0));
        // Less room than the minimum still keeps the minimum size.
        assert_eq!(notes_size_after_resize(500.0, 400.0, 100.0, 100.0, true), (240.0, 160.0));

        // Other cards: nearest of 100/125/150, lowered until it fits.
        let (bw, bh) = (320.0, 136.0);
        assert_eq!(scale_step_after_resize(bw, bh, 330.0, 2000.0, 2000.0), 100);
        assert_eq!(scale_step_after_resize(bw, bh, 395.0, 2000.0, 2000.0), 125);
        assert_eq!(scale_step_after_resize(bw, bh, 2000.0, 2000.0, 2000.0), 150);
        assert_eq!(scale_step_after_resize(bw, bh, 100.0, 2000.0, 2000.0), 100);
        assert_eq!(scale_step_after_resize(bw, bh, 480.0, 420.0, 2000.0), 125);
        assert_eq!(scale_step_after_resize(bw, bh, 480.0, 300.0, 2000.0), 100);
        assert_eq!(scale_step_after_resize(bw, bh, 480.0, 2000.0, 180.0), 125);

        // Full resize frames keep the top-left, persist the position and the size kind.
        let mon = primary_1080p();
        let origin = POINT { x: 400, y: 38 + 200 };
        let notes_start = ResizeStart { base_w: 320.0, base_h: 120.0, start_w: 320.0, start_h: 120.0 };
        let (rect, w, h, size, pos) = compute_resize_frame(
            WidgetId::Notes,
            notes_start,
            origin,
            POINT { x: 720, y: 358 },
            POINT { x: 781, y: 459 },
            &mon,
            false,
        );
        assert_eq!((w, h), (384.0, 224.0));
        assert_eq!(size, CardSize::Free { width: 384, height: 224 });
        assert_eq!(rect, RECT { left: 400, top: 238, right: 784, bottom: 462 });
        assert_eq!(pos, WidgetPosition { monitor: "DISPLAY1".to_string(), x: 400, y: 200 });

        let clock_start = ResizeStart { base_w: 320.0, base_h: 136.0, start_w: 320.0, start_h: 136.0 };
        let (rect, w, h, size, _) = compute_resize_frame(
            WidgetId::Clock,
            clock_start,
            origin,
            POINT { x: 720, y: 374 },
            POINT { x: 800, y: 374 },
            &mon,
            false,
        );
        assert_eq!(size, CardSize::Scale(125));
        assert_eq!((w, h), (400.0, 170.0));
        assert_eq!((rect.right - rect.left, rect.bottom - rect.top), (400, 170));
    }

    #[test]
    fn card_sizes_load_from_config_into_runtime_scale_and_notes_size() {
        let mut cfg = WidgetsConfig::default();
        store_card_sizes(&cfg);
        cfg.set_card_size("weather", CardSize::Scale(150));
        cfg.set_card_size("notes", CardSize::Free { width: 360, height: 280 });
        assert!(store_card_sizes(&cfg));
        assert_eq!(card_scale(WidgetId::Weather), 1.5);
        assert_eq!(card_scale(WidgetId::Clock), 1.0);
        assert_eq!(card_scale(WidgetId::Notes), 1.0);
        assert_eq!(notes_size(), Some((360.0, 280.0)));
        assert!(!store_card_sizes(&cfg), "unchanged config reports no change");
        assert!(store_card_sizes(&WidgetsConfig::default()));
        assert_eq!(card_scale(WidgetId::Weather), 1.0);
        assert_eq!(notes_size(), None);
    }
}
