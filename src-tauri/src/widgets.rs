use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use crate::app::AppHandle;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LBUTTON, VK_MENU, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetCursorPos, GetSystemMetrics, GetWindow, IsWindow,
    IsWindowVisible, SetWindowLongPtrW, ShowWindow, GWLP_HWNDPARENT, GW_OWNER, HWND_BOTTOM,
    MA_NOACTIVATE, SET_WINDOW_POS_FLAGS, SM_SWAPBUTTON, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT,
};

use crate::config::{CardSize, WidgetPosition, WidgetsConfig};
use crate::{config, logger, monitor};

pub const WIDGET_LOGICAL_WIDTH: f64 = 320.0;
pub const WIDGET_TOP_OFFSET_LOGICAL: f64 = 120.0;
pub const WIDGET_STACK_GAP_LOGICAL: f64 = 16.0;
pub const WIDGET_CARD_RADIUS_LOGICAL: f64 = crate::ui::tokens::radii::WIDGET_CARD as f64;
pub const DEFAULT_CLOCK_LOGICAL_HEIGHT: f64 = 136.0;
pub const DEFAULT_NOW_PLAYING_LOGICAL_HEIGHT: f64 = 180.0;
pub const SYSTEM_LOGICAL_WIDTH: f64 = 272.0;
pub const DEFAULT_SYSTEM_LOGICAL_HEIGHT: f64 = 128.0;
pub const BATTERIES_LOGICAL_WIDTH: f64 = 272.0;
pub const DEFAULT_BATTERIES_LOGICAL_HEIGHT: f64 = 100.0;
pub const DEFAULT_POMODORO_LOGICAL_HEIGHT: f64 = 162.0;
pub const NOTES_LOGICAL_WIDTH: f64 = 280.0;
pub const DEFAULT_NOTES_LOGICAL_HEIGHT: f64 = 220.0;
pub const WEATHER_LOGICAL_WIDTH: f64 = 272.0;
pub const DEFAULT_WEATHER_LOGICAL_HEIGHT: f64 = 176.0;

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

const POLL_DRAG_MS: u32 = 10;

const SHELL_DEFVIEW_GRACE: Duration = Duration::from_secs(4);
const RECOVERY_POLL_FAST: Duration = Duration::from_millis(200);
const RECOVERY_POLL_SLOW: Duration = Duration::from_millis(1000);
const RECOVERY_FAST_WINDOW: Duration = Duration::from_secs(5);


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
            Self::System => (SYSTEM_LOGICAL_WIDTH, DEFAULT_SYSTEM_LOGICAL_HEIGHT),
            Self::Batteries => (BATTERIES_LOGICAL_WIDTH, DEFAULT_BATTERIES_LOGICAL_HEIGHT),
            Self::Pomodoro => (WIDGET_LOGICAL_WIDTH, DEFAULT_POMODORO_LOGICAL_HEIGHT),
            Self::Notes => (NOTES_LOGICAL_WIDTH, DEFAULT_NOTES_LOGICAL_HEIGHT),
            Self::Weather => (WEATHER_LOGICAL_WIDTH, DEFAULT_WEATHER_LOGICAL_HEIGHT),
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
            Self::Clock | Self::NowPlaying | Self::Pomodoro => 0,
            Self::System | Self::Batteries => 1,
            Self::Weather | Self::Notes => 2,
        }
    }

    pub const fn default_row(self) -> usize {
        match self {
            Self::Clock | Self::System | Self::Weather => 0,
            Self::NowPlaying | Self::Batteries | Self::Notes => 1,
            Self::Pomodoro => 2,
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
}

pub fn active_mask_for_config(cfg: &WidgetsConfig) -> u8 {
    // Zen Rail shows no desktop cards; saved positions stay in config for Canvas.
    if !cfg.cards_shown() {
        return 0;
    }
    let mut mask = 0u8;
    for id in WidgetId::ALL {
        let on_dashboard = cfg.dashboard.enabled
            && matches!(id, WidgetId::Weather | WidgetId::System | WidgetId::Batteries | WidgetId::Notes);
        if !on_dashboard && cfg.is_widget_enabled(id.key()) {
            mask |= id.bit();
        }
    }
    mask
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
    let right_aligned = match id {
        WidgetId::System | WidgetId::Batteries => true,
        WidgetId::Weather | WidgetId::Notes => false,
        _ => {
            return compute_default_slot_rect(
                id.default_column(),
                preceding_logical_heights,
                mon,
                logical_w,
                logical_h,
            )
        }
    };
    let area = effective_work_area(mon);
    let work_width = f64::from(area.right - area.left) * 96.0 / f64::from(mon.dpi.max(1));
    let x = if right_aligned {
        work_width - logical_w - 16.0
    } else {
        16.0
    };
    let y = 16.0
        + preceding_logical_heights
            .iter()
            .map(|&height| {
                (height / EDIT_GRID_LOGICAL).ceil() * EDIT_GRID_LOGICAL + WIDGET_STACK_GAP_LOGICAL
            })
            .sum::<f64>();
    logical_pos_to_physical_rect(mon, x, y, logical_w, logical_h, true)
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

/// Search the edges of occupied rectangles for the closest available position.
fn avoid_widget_overlap(preferred: RECT, area: RECT, occupied: &[RECT], gap: i32) -> RECT {
    let width = preferred.right - preferred.left;
    let height = preferred.bottom - preferred.top;
    let max_x = (area.right - width).max(area.left);
    let max_y = (area.bottom - height).max(area.top);
    let x = preferred.left.clamp(area.left, max_x);
    let y = preferred.top.clamp(area.top, max_y);
    let rect = |left, top| RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    };
    let anchor = rect(x, y);
    let clear = |candidate| {
        occupied
            .iter()
            .all(|other| !crate::dock::rects_overlap(candidate, *other))
    };
    if clear(anchor) {
        return anchor;
    }
    for gutter in [gap, 0] {
        let mut xs = vec![x, area.left, max_x];
        let mut ys = vec![y, area.top, max_y];
        for other in occupied {
            xs.extend([other.left - width - gutter, other.right + gutter]);
            ys.extend([other.top - height - gutter, other.bottom + gutter]);
        }
        let nearest = xs
            .iter()
            .filter(|&&nx| (area.left..=max_x).contains(&nx))
            .flat_map(|&nx| {
                ys.iter()
                    .filter(move |&&ny| (area.top..=max_y).contains(&ny))
                    .map(move |&ny| rect(nx, ny))
            })
            .filter(|&candidate| clear(candidate))
            .min_by_key(|candidate| {
                let dx = i64::from(candidate.left) - i64::from(x);
                let dy = i64::from(candidate.top) - i64::from(y);
                dx * dx + dy * dy
            });
        if let Some(nearest) = nearest {
            return nearest;
        }
    }
    anchor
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
    // Dropped cards keep their 12px margin from the Dock too, on whichever edge it is.
    let clear = crate::dock::clear_of_dock(area, &mon.name);
    let scale = mon.dpi.max(1) as f64 / 96.0;
    let (lo_x, lo_y) = ((clear.left - area.left) as f64 / scale, (clear.top - area.top) as f64 / scale);
    let work_w = ((clear.right - clear.left) as f64 / scale).max(0.0);
    let work_h = ((clear.bottom - clear.top) as f64 / scale).max(0.0);

    let raw_x = (pt.x - area.left) as f64 / scale - anchor_logical_x;
    let raw_y = (pt.y - area.top) as f64 / scale - anchor_logical_y;
    let snap = !alt_held;

    if finalize {
        let placed_x = lo_x + place_on_axis(raw_x - lo_x, card_w, work_w, snap);
        let placed_y = lo_y + place_on_axis(raw_y - lo_y, card_h, work_h, snap);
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
    let clear = crate::dock::clear_of_dock(area, &mon.name);
    let work_w = (clear.right - area.left) as f64 / scale;
    let work_h = (clear.bottom - area.top) as f64 / scale;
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
                WidgetCmd::ShellRestarted | WidgetCmd::WindowDestroyed(_) => {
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
/// Notes free size as `width << 32 | height` in logical px; 0 = default size.
static NOTES_SIZE: AtomicU64 = AtomicU64::new(0);

/// The card's content scale (1.0, 1.25 or 1.5). Notes always reports 1.0: it resizes freely.
pub fn card_scale(id: WidgetId) -> f64 {
    if id == WidgetId::Notes {
        return 1.0;
    }
    CARD_SCALE_PCT[id.to_ref_data() - 1].load(Ordering::SeqCst) as f64 / 100.0
}

/// The Notes card's saved free size in logical px, or `None` for its default size.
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
    last_owner_check: Instant,
}

impl WidgetInstance {
    fn new(id: WidgetId, saved_pos: Option<WidgetPosition>) -> Self {
        let (w, h) = id.default_logical_size();
        Self {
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
            last_owner_check: Instant::now(),
        }
    }

    fn reset_window_runtime(&mut self, reset_visibility: bool) {
        self.hwnd = 0;
        self.expected_owner = 0;
        self.window_rect = RECT::default();
        self.monitor_name.clear();
        self.dpi = 96;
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
            .filter(|&pred| is_widget_active(pred))
            .map(|pred| {
                self.instances
                    .get(&pred)
                    .map(|c| c.logical_h)
                    .unwrap_or_else(|| pred.default_logical_size().1)
            })
            .collect()
    }

    fn occupied_on(
        &self,
        id: WidgetId,
        mon: &monitor::MonitorInfo,
        reserve_saved: bool,
    ) -> Vec<RECT> {
        self.instances
            .iter()
            .filter_map(|(&peer, instance)| {
                if peer == id || !is_widget_active(peer) || !instance.content_visible {
                    return None;
                }
                if instance.hwnd != 0 && instance.monitor_name == mon.name {
                    return Some(instance.window_rect);
                }
                let saved = instance
                    .saved_pos
                    .as_ref()
                    .filter(|pos| reserve_saved && pos.monitor == mon.name)?;
                Some(logical_pos_to_physical_rect(
                    mon,
                    saved.x as f64,
                    saved.y as f64,
                    instance.logical_w,
                    instance.logical_h,
                    true,
                ))
            })
            .collect()
    }

    fn place_card(
        &self,
        id: WidgetId,
        logical_w: f64,
        logical_h: f64,
        monitors: &[monitor::MonitorInfo],
    ) -> Option<ResolvedPlacement> {
        let instance = self.instances.get(&id)?;
        let saved = instance.saved_pos.as_ref();
        let mut resolved = resolve_widget_placement(
            id,
            saved,
            logical_w,
            logical_h,
            &self.preceding_logical_heights(id),
            monitors,
        )?;
        let mon = monitors
            .iter()
            .find(|mon| mon.name == resolved.monitor_name)?;
        // Keep an existing automatic placement anchored during normal desktop updates.
        if saved.is_none()
            && instance.hwnd != 0
            && instance.monitor_name == mon.name
            && instance.dpi == mon.dpi
        {
            let previous = instance.window_rect;
            resolved.rect = RECT {
                left: previous.left,
                top: previous.top,
                right: previous.left + mon.scale_logical(logical_w),
                bottom: previous.top + mon.scale_logical(logical_h),
            };
        }
        let area = crate::dock::clear_of_dock(effective_work_area(mon), &mon.name);
        let occupied = self.occupied_on(id, mon, saved.is_none());
        resolved.rect = avoid_widget_overlap(
            resolved.rect,
            area,
            &occupied,
            mon.scale_logical(WIDGET_STACK_GAP_LOGICAL),
        );
        Some(resolved)
    }

}

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static CMD_TX: OnceLock<mpsc::Sender<WidgetCmd>> = OnceLock::new();
static STATE: OnceLock<Mutex<WidgetsManagerState>> = OnceLock::new();
static ACTIVE_MASK: AtomicU8 = AtomicU8::new(0);
static PROVIDER_SOURCES: Mutex<ProviderSources> = Mutex::new(ProviderSources {
    canvas: None, popup: None, chips: Vec::new(),
});
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static INITIAL_TRIGGERED: AtomicBool = AtomicBool::new(false);

pub fn is_widget_active(id: WidgetId) -> bool {
    (ACTIVE_MASK.load(Ordering::SeqCst) & id.bit()) != 0
}

#[cfg(test)]
fn rail_mask_for_config(cfg: &WidgetsConfig) -> u8 {
    [WidgetId::System, WidgetId::Batteries, WidgetId::Weather]
        .into_iter()
        .filter(|id| cfg.rail_chip_active(id.key()))
        .fold(0, |m, id| m | id.bit())
}

#[derive(Default, PartialEq, Eq)]
struct ProviderSources {
    canvas: Option<(String, u8)>,
    popup: Option<(String, u8)>,
    chips: Vec<(String, u8)>,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct SubscriberCount {
    total: usize,
    unpaused: usize,
}

impl SubscriberCount {
    fn add(&mut self, activity: SamplerActivity) {
        self.total += usize::from(activity.active);
        self.unpaused += usize::from(activity.active && !activity.paused);
    }

    fn activity(&self) -> SamplerActivity {
        SamplerActivity { active: self.total > 0, paused: self.total > 0 && self.unpaused == 0 }
    }
}

fn provider_subscribers(
    id: WidgetId,
    sources: &ProviderSources,
    standalone: SamplerActivity,
    enabled: bool,
    editing: bool,
    fullscreen: impl Fn(&str) -> bool,
) -> SubscriberCount {
    let mut count = SubscriberCount::default();
    if !enabled {
        return count;
    }
    count.add(standalone);
    let bit = id.bit();
    let activities = sources.canvas.iter().map(|source| (source, editing))
        .chain(sources.popup.iter().chain(&sources.chips).map(|source| (source, false)));
    for ((monitor, mask), can_edit) in activities {
        count.add(SamplerActivity {
            active: *mask & bit != 0,
            paused: card_monitor_paused(monitor, can_edit, &fullscreen),
        });
    }
    count
}

pub(crate) fn sync_dashboard_subscribers_on_main_thread() {
    let mut chips = crate::bar::rail_provider_sources();
    chips.sort_unstable();
    let sources = ProviderSources {
        canvas: crate::ui::dashboard::provider_source(),
        popup: crate::rail::dashboard_provider_source(),
        chips,
    };
    {
        let mut current = PROVIDER_SOURCES.lock().unwrap_or_else(|p| p.into_inner());
        if *current == sources {
            return;
        }
        *current = sources;
    }
    sync_sampler_activity();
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

/// Fullscreen on a card's monitor pauses it, except while Edit Widgets shows every card on top.
fn card_monitor_paused(
    monitor_name: &str,
    editing: bool,
    is_fullscreen: impl FnOnce(&str) -> bool,
) -> bool {
    !editing && !monitor_name.is_empty() && is_fullscreen(monitor_name)
}

fn sync_sampler_activity() {
    // Serialize publishing against new subscription snapshots and worker lifecycle changes.
    let sources = PROVIDER_SOURCES.lock().unwrap_or_else(|p| p.into_inner());
    let shutting_down = SHUTTING_DOWN.load(Ordering::SeqCst);
    let config = crate::config::current_payload().config.widgets;
    let editing = crate::edit_mode::is_active();
    let fullscreen = |m: &str| card_monitor_paused(m, editing, crate::appbar::is_monitor_fullscreen);
    let native_monitors: Vec<_> = {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.instances.iter().filter(|(_, instance)| instance.hwnd != 0)
            .map(|(&id, instance)| (id, instance.monitor_name.clone())).collect()
    };
    let activity = |id| {
        let native = native_monitors.iter().find(|(native_id, _)| *native_id == id);
        let name = native.map_or("", |(_, name)| name.as_str());
        let standalone = decide_sampler_activity(shutting_down, is_widget_active(id), native.is_some(), name, fullscreen);
        provider_subscribers(
            id, &sources, standalone, !shutting_down && config.is_widget_active(id.key()),
            editing, crate::appbar::is_monitor_fullscreen,
        ).activity()
    };
    let sys = activity(WidgetId::System);
    let bat = activity(WidgetId::Batteries);
    let wx = activity(WidgetId::Weather);
    crate::system_stats::set_state(sys.active, sys.paused);
    crate::batteries::set_state(bat.active, bat.paused);
    crate::weather::set_active(wx.active && !wx.paused);
    drop(sources);

    if !shutting_down && !native_monitors.is_empty() {
        let paused_states: Vec<(WidgetId, bool)> = native_monitors
            .into_iter()
            .map(|(id, mon)| {
                (id, fullscreen(&mon))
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
    request_dashboard_refresh();
}

fn request_dashboard_refresh() {
    if let Some(app) = APP_HANDLE.get() {
        let _ = app.run_on_main_thread(|| {
            crate::ui::dashboard::refresh_canvas();
            crate::rail::refresh_dashboard_anchor();
        });
    }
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
    let _ = APP_HANDLE.set(app);
    let initial_mask = active_mask_for_config(&initial_cfg);
    ACTIVE_MASK.store(initial_mask, Ordering::SeqCst);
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
                crate::ui::widgets::set_native_drag_timer_on_main_thread(id, false, 0);
            });
        }
    }

    Some(cancelled)
}

/// Applies updated `[widgets]` config from hot reload or tray edits.
pub fn apply_config(cfg: &WidgetsConfig) {
    let next_mask = active_mask_for_config(cfg);
    let prev_mask = ACTIVE_MASK.swap(next_mask, Ordering::SeqCst);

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
    sync_sampler_activity();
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
    sync_sampler_activity();
    send_cmd(WidgetCmd::Shutdown);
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
    request_dashboard_refresh();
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
    request_dashboard_refresh();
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
            mut pos,
            size,
        } => {
            let monitors = monitor::enumerate_monitors();
            let rect = if let Some(mon) = monitors.iter().find(|mon| mon.name == pos.monitor) {
                finish_widget_placement(id, rect, mon, &mut pos)
            } else {
                rect
            };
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

fn finish_widget_placement(
    id: WidgetId,
    rect: RECT,
    mon: &monitor::MonitorInfo,
    pos: &mut WidgetPosition,
) -> RECT {
    let mut state = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    let occupied = state.occupied_on(id, mon, false);
    let work = crate::dock::clear_of_dock(effective_work_area(mon), &mon.name);
    let margin = mon.scale_logical(EDIT_SAFE_MARGIN_LOGICAL);
    let area = RECT {
        left: work.left + margin,
        top: work.top + margin,
        right: work.right - margin,
        bottom: work.bottom - margin,
    };
    let placed = avoid_widget_overlap(
        rect,
        area,
        &occupied,
        mon.scale_logical(WIDGET_STACK_GAP_LOGICAL),
    );
    if placed != rect {
        let inverse_scale = 96.0 / f64::from(mon.dpi);
        pos.x = (f64::from(placed.left - work.left) * inverse_scale).round() as i32;
        pos.y = (f64::from(placed.top - work.top) * inverse_scale).round() as i32;
        if let Some(instance) = state.instances.get_mut(&id) {
            instance.window_rect = placed;
            instance.saved_pos = Some(pos.clone());
        }
    }
    placed
}

/// Edit Widgets: moves every enabled card that sits on another monitor onto `target`, keeping its
/// work-area offset, on the 8px grid with the 12px margin (clear of the Dock band) and clear of
/// cards already there. Cards already on `target` stay put. Positions persist (main thread).
pub(crate) fn gather_cards_on_main_thread(target: &monitor::MonitorInfo) {
    let monitors = monitor::enumerate_monitors();
    let moves: Vec<(WidgetId, f64, f64, f64, f64)> = {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if guard.active_drag.is_some() {
            return;
        }
        guard
            .instances
            .iter()
            .filter(|(&id, inst)| {
                is_widget_active(id)
                    && inst.hwnd != 0
                    && !inst.monitor_name.is_empty()
                    && inst.monitor_name != target.name
            })
            .filter_map(|(&id, inst)| {
                let src = monitors.iter().find(|m| m.name == inst.monitor_name)?;
                let area = effective_work_area(src);
                let s = src.dpi.max(1) as f64 / 96.0;
                Some((
                    id,
                    (inst.window_rect.left - area.left) as f64 / s,
                    (inst.window_rect.top - area.top) as f64 / s,
                    inst.logical_w,
                    inst.logical_h,
                ))
            })
            .collect()
    };
    if moves.is_empty() {
        return;
    }
    let area = effective_work_area(target);
    for (id, x, y, w, h) in moves {
        // Same placement as a drop at that offset on `target`.
        let pt = POINT {
            x: area.left + scale_offset(x, target.dpi),
            y: area.top + scale_offset(y, target.dpi),
        };
        let Some(frame) =
            compute_drag_frame(pt, 0.0, 0.0, w, h, std::slice::from_ref(target), false, true)
        else {
            continue;
        };
        let mut pos = WidgetPosition {
            monitor: target.name.clone(),
            x: frame.logical_x,
            y: frame.logical_y,
        };
        let rect = finish_widget_placement(id, frame.rect, target, &mut pos);
        {
            let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
            if let Some(inst) = guard.instances.get_mut(&id) {
                inst.window_rect = rect;
                inst.monitor_name = target.name.clone();
                inst.dpi = target.dpi;
                inst.saved_pos = Some(pos.clone());
            }
        }
        crate::ui::widgets::sync_native_widget_bounds_on_main_thread(id, rect, w, h, target.dpi, false, true);
        logger::info(format!(
            "Widget '{}' moved for editing: monitor={} logical=({}, {})",
            id.key(),
            pos.monitor,
            pos.x,
            pos.y
        ));
        send_cmd(WidgetCmd::SavePosition { id, pos, size: None });
    }
    sync_sampler_activity();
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
    if crate::app::is_main_thread() {
        return Some(f());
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

fn reposition_widget_on_main_thread(id: WidgetId, force: bool) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) || !is_widget_active(id) {
        return;
    }

    let monitors = monitor::enumerate_monitors();
    if monitors.is_empty() {
        logger::warn(format!("widgets::reposition({}): no monitors available", id.key()));
        return;
    }

    let (raw_hwnd, prev_rect, prev_dpi, logical_w, logical_h, content_visible, resolved) = {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if guard
            .active_drag
            .as_ref()
            .is_some_and(|d| d.widget == id && d.phase == DragPhase::Dragging)
        {
            return;
        }
        let Some(inst) = guard.instances.get(&id) else {
            return;
        };
        let Some(resolved) = guard.place_card(id, inst.logical_w, inst.logical_h, &monitors) else {
            return;
        };
        (
            inst.hwnd,
            inst.window_rect,
            inst.dpi,
            inst.logical_w,
            inst.logical_h,
            inst.content_visible,
            resolved,
        )
    };

    if raw_hwnd == 0 {
        return;
    }
    let hwnd = HWND(raw_hwnd as *mut c_void);
    if !unsafe { IsWindow(hwnd).as_bool() } {
        return;
    }

    let currently_visible = unsafe { IsWindowVisible(hwnd).as_bool() };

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

fn existing_window_mask() -> u8 {
    let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut mask = 0u8;
    for id in WidgetId::ALL {
        if guard
            .instances
            .get(&id)
            .is_some_and(|inst| inst.hwnd != 0)
        {
            mask |= id.bit();
        }
    }
    mask
}

fn destroy_widget_window(app: &AppHandle, id: WidgetId, reason: &str, reset_visibility: bool) {
    let old_hwnd = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if guard.active_drag.as_ref().is_some_and(|d| d.widget == id) {
            guard.active_drag = None;
        }
        let Some(inst) = guard.instances.get_mut(&id) else {
            return;
        };
        let old_hwnd = inst.hwnd;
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
        old_hwnd
    };

    sync_sampler_activity();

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

    let existing_raw = {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        let Some(inst) = guard.instances.get(&id) else {
            return true;
        };
        inst.hwnd
    };

    let window_alive = existing_raw != 0
        && unsafe { IsWindow(HWND(existing_raw as *mut c_void)).as_bool() };

    if window_alive {
        let host_raw = host.hwnd.0 as isize;
        let check_res = run_on_main_thread_sync(app, move || {
            let hwnd = HWND(existing_raw as *mut c_void);
            let owner_before = current_owner_raw(hwnd);
            let action = decide_recovery_action(true, owner_before, host_raw, None);
            match action {
                RecoveryAction::Healthy => {
                    reposition_widget_on_main_thread(id, true);
                    (true, owner_before)
                }
                RecoveryAction::ReownExisting => {
                    let ok = bind_owner_on_main_thread(hwnd, HWND(host_raw as *mut c_void));
                    let owner_after = current_owner_raw(hwnd);
                    if ok {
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
        let (resolved, height_differs) = {
            let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
            let inst = guard.instances.get_mut(&id)?;
            let height_differs = (inst.logical_h - curr_h).abs() > 0.01;
            inst.logical_w = curr_w;
            inst.logical_h = curr_h;
            (
                guard.place_card(id, curr_w, curr_h, &monitors)?,
                height_differs,
            )
        };

        let paused = card_monitor_paused(
            &resolved.monitor_name,
            crate::edit_mode::is_active(),
            crate::appbar::is_monitor_fullscreen,
        );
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
                inst.hwnd = raw_hwnd;
                inst.expected_owner = effective_owner;
                inst.window_rect = resolved.rect;
                inst.monitor_name = resolved.monitor_name;
                inst.dpi = resolved.dpi;
                inst.logical_w = actual_w;
                inst.logical_h = actual_h;
                inst.radius = WIDGET_CARD_RADIUS_LOGICAL;
                inst.content_visible = actual_visible;
                inst.last_owner_check = Instant::now();
            }
        }

        Some((raw_hwnd, effective_owner, owned, false, height_differs))
    });

    match create_res.flatten() {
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
    }
}

fn ensure_active_widgets_pinned(app: &AppHandle, host: DesktopShellHost) -> bool {
    let mut all_ok = true;
    for id in [
        WidgetId::Weather,
        WidgetId::Notes,
        WidgetId::System,
        WidgetId::Batteries,
        WidgetId::Clock,
        WidgetId::NowPlaying,
        WidgetId::Pomodoro,
    ] {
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

    #[test]
    fn crowded_canvas_uses_free_slots_and_keeps_clear_anchors() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 650,
            bottom: 450,
        };
        let occupied = [
            RECT {
                left: 0,
                top: 0,
                right: 320,
                bottom: 160,
            },
            RECT {
                left: 330,
                top: 0,
                right: 650,
                bottom: 160,
            },
        ];
        let preferred = RECT {
            left: 165,
            top: 33,
            right: 485,
            bottom: 193,
        };
        let placed = avoid_widget_overlap(preferred, area, &occupied, 16);
        assert_eq!(
            placed,
            RECT {
                left: 165,
                top: 176,
                right: 485,
                bottom: 336
            }
        );
        assert_eq!(avoid_widget_overlap(placed, area, &occupied, 16), placed);
        let squeezed = RECT {
            bottom: 320,
            ..area
        };
        assert_eq!(
            avoid_widget_overlap(preferred, squeezed, &occupied, 16).top,
            160
        );
    }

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
    fn clean_canvas_anchors_four_cards_to_the_work_area_edges() {
        let mon = primary_1080p();
        let rect = |id: WidgetId, previous: &[f64]| {
            let (w, h) = id.default_logical_size();
            compute_default_widget_rect(id, &mon, w, h, previous)
        };
        let weather = rect(WidgetId::Weather, &[]);
        let notes = rect(WidgetId::Notes, &[DEFAULT_WEATHER_LOGICAL_HEIGHT]);
        let system = rect(WidgetId::System, &[]);
        let power = rect(WidgetId::Batteries, &[DEFAULT_SYSTEM_LOGICAL_HEIGHT]);
        assert_eq!(
            (weather.left, weather.top, weather.right - weather.left),
            (16, 54, 272)
        );
        assert_eq!(
            (
                notes.left,
                notes.top - weather.bottom,
                notes.bottom - notes.top
            ),
            (16, 16, 220)
        );
        assert_eq!((system.right, power.right), (1904, 1904));
        assert_eq!(system.top, weather.top);
        assert_eq!(power.top - system.bottom, 16);
        assert_eq!(
            WidgetId::Notes.default_column_predecessors(),
            vec![WidgetId::Weather]
        );
        assert_eq!(
            WidgetId::Batteries.default_column_predecessors(),
            vec![WidgetId::System]
        );
        let all = [weather, notes, system, power];
        for (i, &a) in all.iter().enumerate() {
            for &b in &all[i + 1..] {
                assert!(!crate::dock::rects_overlap(a, b));
            }
        }
        let clock = rect(WidgetId::Clock, &[]);
        let media = rect(WidgetId::NowPlaying, &[DEFAULT_CLOCK_LOGICAL_HEIGHT]);
        assert_eq!(clock.left, 800);
        assert_eq!(media.top - clock.bottom, 16);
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
        assert_eq!(sys_hi.right, -24);
        assert_eq!(sys_hi.top, -1080 + 24);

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
            WidgetId::System.bit() | WidgetId::Batteries.bit() | WidgetId::Notes.bit() | WidgetId::Weather.bit()
        );

        cfg.clock.enabled = true;
        cfg.now_playing.enabled = true;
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
    fn edit_mode_bypasses_fullscreen_suppression_of_cards() {
        // A fullscreen game on the card's monitor pauses it in View mode...
        assert!(card_monitor_paused("DISPLAY2", false, |_| true));
        // ...but never while editing, so the cards paint and stay usable over it.
        assert!(!card_monitor_paused("DISPLAY2", true, |_| true));
        assert!(!card_monitor_paused("", false, |_| true));
        assert!(!card_monitor_paused("DISPLAY2", false, |_| false));
    }

    #[test]
    fn provider_subscriptions_follow_chips_popup_and_fullscreen_per_display() {
        let id = WidgetId::System;
        let standalone = SamplerActivity { active: false, paused: false };
        let fullscreen = |monitor: &str| monitor == "DISPLAY2";
        let mut sources = ProviderSources {
            canvas: None,
            popup: Some(("DISPLAY2".into(), id.bit() | WidgetId::Notes.bit())),
            chips: vec![("DISPLAY1".into(), id.bit())],
        };
        let count = |sources: &ProviderSources, enabled, editing| {
            provider_subscribers(id, sources, standalone, enabled, editing, fullscreen)
        };
        assert_eq!(count(&sources, true, false), SubscriberCount { total: 2, unpaused: 1 });
        assert_eq!(count(&sources, false, false), SubscriberCount::default());
        sources.popup = None;
        assert_eq!(count(&sources, true, false), SubscriberCount { total: 1, unpaused: 1 });

        sources.chips[0].0 = "DISPLAY2".into();
        assert_eq!(count(&sources, true, false).activity(), SamplerActivity { active: true, paused: true });
        assert_eq!(count(&sources, true, true).unpaused, 0);
        sources.canvas = Some(("DISPLAY2".into(), id.bit()));
        assert_eq!(count(&sources, true, true), SubscriberCount { total: 2, unpaused: 1 });
        sources.chips.clear();
        sources.canvas = None;
        assert_eq!(count(&sources, true, false).activity(), standalone);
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
