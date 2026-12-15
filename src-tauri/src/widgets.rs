use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetWindow, IsWindow, SetWindowLongPtrW, GWLP_HWNDPARENT, GW_OWNER,
    HWND_BOTTOM, MA_NOACTIVATE, SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SWP_NOZORDER,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT,
};

use crate::app::AppHandle;
#[cfg(test)]
use crate::config::WidgetsConfig;
use crate::monitor;

pub const SYSTEM_LOGICAL_WIDTH: f64 = 272.0;
pub const DEFAULT_SYSTEM_LOGICAL_HEIGHT: f64 = 128.0;
pub const BATTERIES_LOGICAL_WIDTH: f64 = 272.0;
pub const DEFAULT_BATTERIES_LOGICAL_HEIGHT: f64 = 100.0;
pub const NOTES_LOGICAL_WIDTH: f64 = 280.0;
pub const WEATHER_LOGICAL_WIDTH: f64 = 272.0;
pub const DEFAULT_WEATHER_LOGICAL_HEIGHT: f64 = 176.0;

/// Edit Dashboard mode: positions and sizes snap to this grid (Alt held: no snapping).
pub const EDIT_GRID_LOGICAL: f64 = 8.0;
/// Edit Dashboard mode: a dropped surface keeps this distance from work-area edges
/// (the work area already excludes the bar and the taskbar).
pub const EDIT_SAFE_MARGIN_LOGICAL: f64 = 12.0;
pub const DRAG_THRESHOLD_LOGICAL: f64 = 5.0;

/// Registry of desktop widget data sections shared by Dashboard and Zen Rail.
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DragFrame {
    pub monitor_name: String,
    pub logical_x: i32,
    pub logical_y: i32,
    pub rect: RECT,
    pub dpi: u32,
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

/// Clamps logical `(x, y)` (relative to `mon`'s work area origin) to integer logical px so that
/// the resulting surface is always fully inside `mon`'s work area in both logical and physical px.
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

/// Places a surface on one axis of its work area for a drop in Edit Dashboard mode: snaps `raw` to
/// the 8px grid (unless `snap` is false) and keeps the surface at least `EDIT_SAFE_MARGIN_LOGICAL`
/// from both edges, staying on the grid when it can.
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

/// Returns true once the cursor has moved at least `DRAG_THRESHOLD_LOGICAL` logical px from `start`.
pub fn exceeds_drag_threshold(start: POINT, current: POINT, dpi: u32) -> bool {
    let scale = dpi.max(1) as f64 / 96.0;
    let dx = (current.x - start.x) as f64 / scale;
    let dy = (current.y - start.y) as f64 / scale;
    dx * dx + dy * dy >= DRAG_THRESHOLD_LOGICAL * DRAG_THRESHOLD_LOGICAL
}

/// Computes the dragged surface's target monitor, logical work-area coordinates, and physical rect
/// for a pointer sample `pt`.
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
    // Dropped surfaces keep their 12px margin from the Dock too, on whichever edge it is.
    let clear = crate::dock::clear_of_dock(area, &mon.name);
    let scale = mon.dpi.max(1) as f64 / 96.0;
    let (lo_x, lo_y) = (
        (clear.left - area.left) as f64 / scale,
        (clear.top - area.top) as f64 / scale,
    );
    let work_w = ((clear.right - clear.left) as f64 / scale).max(0.0);
    let work_h = ((clear.bottom - clear.top) as f64 / scale).max(0.0);

    let raw_x = (pt.x - area.left) as f64 / scale - anchor_logical_x;
    let raw_y = (pt.y - area.top) as f64 / scale - anchor_logical_y;
    let snap = !alt_held;

    if finalize {
        let placed_x = lo_x + place_on_axis(raw_x - lo_x, card_w, work_w, snap);
        let placed_y = lo_y + place_on_axis(raw_y - lo_y, card_h, work_h, snap);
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

pub fn compute_no_activate_ex_style(ex_style: isize, allow_activate: bool) -> isize {
    let no_activate = WS_EX_NOACTIVATE.0 as isize;
    if allow_activate {
        ex_style & !no_activate
    } else {
        ex_style | no_activate
    }
}

/// Returns `Some(MA_NOACTIVATE)` when `WM_MOUSEACTIVATE` on a desktop-pinned window must
/// suppress activation, or `None` when text-input focus mode is active.
pub fn notes_mouse_activate_override(allow_activate: bool) -> Option<u32> {
    if allow_activate {
        None
    } else {
        Some(MA_NOACTIVATE)
    }
}

/// Computes the desired `GWL_EXSTYLE` for a desktop-pinned window:
/// - Always `WS_EX_TOOLWINDOW` (no taskbar/Alt+Tab).
/// - `WS_EX_NOACTIVATE` unless `allow_activate` is true.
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

#[cfg(test)]
pub fn compute_widget_ex_style(ex_style: isize, click_through: bool) -> isize {
    compute_widget_ex_style_for(ex_style, click_through, false)
}

/// Pure clamp applied on `WM_WINDOWPOSCHANGING`: pins any Z-order move to `HWND_BOTTOM`
/// (above its desktop shell owner, below normal app windows), and forces `SWP_NOACTIVATE`
/// unless `allow_activate` is true.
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

#[cfg(test)]
pub fn clamp_widget_windowpos(
    flags: SET_WINDOW_POS_FLAGS,
    insert_after: HWND,
) -> (SET_WINDOW_POS_FLAGS, HWND) {
    clamp_widget_windowpos_for(flags, insert_after, false)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct DesktopShellHost {
    pub(crate) hwnd: HWND,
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
            return Some(DesktopShellHost { hwnd: pm });
        }
    }

    let mut worker = HWND::default();
    while let Ok(w) = FindWindowExW(HWND::default(), worker, w!("WorkerW"), PCWSTR::null()) {
        if w.0.is_null() {
            break;
        }
        if FindWindowExW(w, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok() {
            return Some(DesktopShellHost { hwnd: w });
        }
        worker = w;
    }

    progman
        .filter(|pm| !pm.0.is_null())
        .map(|pm| DesktopShellHost { hwnd: pm })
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

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static PROVIDER_SOURCES: Mutex<ProviderSources> = Mutex::new(ProviderSources {
    canvas: None,
    popup: None,
    chips: Vec::new(),
});
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SamplerActivity {
    active: bool,
    paused: bool,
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
        SamplerActivity {
            active: self.total > 0,
            paused: self.total > 0 && self.unpaused == 0,
        }
    }
}

/// Fullscreen on a surface's monitor pauses it, except while Edit Dashboard shows it on top.
fn card_monitor_paused(
    monitor_name: &str,
    editing: bool,
    is_fullscreen: impl FnOnce(&str) -> bool,
) -> bool {
    !editing && !monitor_name.is_empty() && is_fullscreen(monitor_name)
}

fn provider_subscribers(
    id: WidgetId,
    sources: &ProviderSources,
    enabled: bool,
    editing: bool,
    fullscreen: impl Fn(&str) -> bool,
) -> SubscriberCount {
    let mut count = SubscriberCount::default();
    if !enabled {
        return count;
    }
    let bit = id.bit();
    let activities = sources
        .canvas
        .iter()
        .map(|source| (source, editing))
        .chain(
            sources
                .popup
                .iter()
                .chain(&sources.chips)
                .map(|source| (source, false)),
        );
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

fn sync_sampler_activity() {
    let sources = PROVIDER_SOURCES.lock().unwrap_or_else(|p| p.into_inner());
    let shutting_down = SHUTTING_DOWN.load(Ordering::SeqCst);
    let config = crate::config::current_payload().config.widgets;
    let editing = crate::edit_mode::is_active();
    let activity = |id: WidgetId| {
        provider_subscribers(
            id,
            &sources,
            !shutting_down && config.is_widget_active(id.key()),
            editing,
            crate::appbar::is_monitor_fullscreen,
        )
        .activity()
    };
    let sys = activity(WidgetId::System);
    let bat = activity(WidgetId::Batteries);
    let wx = activity(WidgetId::Weather);
    crate::system_stats::set_state(sys.active, sys.paused);
    crate::batteries::set_state(bat.active, bat.paused);
    crate::weather::set_active(wx.active && !wx.paused);
}

pub fn init(app: AppHandle) {
    let _ = APP_HANDLE.set(app);
}

pub fn apply_config() {
    sync_sampler_activity();
}

pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    sync_sampler_activity();
}

/// Re-evaluates whether CPU/RAM, battery and weather samplers should pause or resume after a
/// monitor's fullscreen state changes.
pub fn on_fullscreen_changed() {
    sync_sampler_activity();
    request_dashboard_refresh();
}

pub fn on_display_or_workarea_changed() {
    request_dashboard_refresh();
}

pub fn on_shell_restarted() {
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

#[cfg(test)]
mod tests {
    use std::ffi::c_void;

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

        let (x0, y0) = clamp_logical_to_work_area(-50.0, -25.0, 320.0, 136.0, &mon);
        assert_eq!((x0, y0), (0, 0));

        let (x1, y1) = clamp_logical_to_work_area(5000.0, 5000.0, 320.0, 136.0, &mon);
        let rc = logical_pos_to_physical_rect(&mon, x1 as f64, y1 as f64, 320.0, 136.0, false);
        assert!(rc.left >= mon.work.left);
        assert!(rc.top >= mon.work.top);
        assert!(
            rc.right <= mon.work.right,
            "right {} > {}",
            rc.right,
            mon.work.right
        );
        assert!(
            rc.bottom <= mon.work.bottom,
            "bottom {} > {}",
            rc.bottom,
            mon.work.bottom
        );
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
        assert!(!exceeds_drag_threshold(start, POINT { x: 504, y: 500 }, 96));
        assert!(exceeds_drag_threshold(start, POINT { x: 505, y: 500 }, 96));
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

        let active_style = compute_widget_ex_style_for(initial, false, true) as u32;
        assert_ne!(active_style & WS_EX_TOOLWINDOW.0, 0);
        assert_eq!(active_style & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(active_style & WS_EX_APPWINDOW.0, 0);
        assert_eq!(active_style & WS_EX_TOPMOST.0, 0);
        assert_eq!(active_style & WS_EX_TRANSPARENT.0, 0);

        let inactive_style = compute_widget_ex_style_for(active_style as isize, false, false) as u32;
        assert_ne!(inactive_style & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(inactive_style & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(inactive_style & WS_EX_APPWINDOW.0, 0);
        assert_eq!(inactive_style & WS_EX_TOPMOST.0, 0);

        let fake_top = HWND(0x1234 as *mut c_void);
        let (flags_active, after_active) =
            clamp_widget_windowpos_for(SET_WINDOW_POS_FLAGS(0), fake_top, true);
        assert_eq!((flags_active & SWP_NOACTIVATE).0, 0);
        assert_eq!(after_active, HWND_BOTTOM);

        let (flags_noz, after_noz) = clamp_widget_windowpos_for(SWP_NOZORDER, fake_top, true);
        assert_eq!((flags_noz & SWP_NOACTIVATE).0, 0);
        assert_eq!(after_noz, fake_top);
    }

    #[test]
    fn notes_no_activate_toggle_preserves_toolwindow_and_click_through_bits_only() {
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

        let off_card_typing =
            (WS_EX_TOOLWINDOW.0 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize;
        let off_card_restored = compute_no_activate_ex_style(off_card_typing, false) as u32;
        assert_eq!(
            off_card_restored,
            WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0
        );
        assert_eq!(off_card_restored & WS_EX_APPWINDOW.0, 0);
    }

    #[test]
    fn zen_rail_hides_every_card_and_keeps_samplers_for_its_chips() {
        let mut cfg = WidgetsConfig::default();
        assert_eq!(rail_mask_for_config(&cfg), 0, "dashboard needs no chip samplers");
        cfg.mode = crate::config::DesktopMode::ZenRail;
        assert_eq!(
            rail_mask_for_config(&cfg),
            WidgetId::System.bit() | WidgetId::Batteries.bit() | WidgetId::Weather.bit()
        );
        cfg.rail.batteries = false;
        cfg.rail.weather = false;
        assert_eq!(rail_mask_for_config(&cfg), WidgetId::System.bit());
    }

    #[test]
    fn edit_mode_bypasses_fullscreen_suppression_of_cards() {
        assert!(card_monitor_paused("DISPLAY2", false, |_| true));
        assert!(!card_monitor_paused("DISPLAY2", true, |_| true));
        assert!(!card_monitor_paused("", false, |_| true));
        assert!(!card_monitor_paused("DISPLAY2", false, |_| false));
    }

    #[test]
    fn provider_subscriptions_follow_chips_popup_and_fullscreen_per_display() {
        let id = WidgetId::System;
        let fullscreen = |monitor: &str| monitor == "DISPLAY2";
        let mut sources = ProviderSources {
            canvas: None,
            popup: Some(("DISPLAY2".into(), id.bit() | WidgetId::Notes.bit())),
            chips: vec![("DISPLAY1".into(), id.bit())],
        };
        let count = |sources: &ProviderSources, enabled, editing| {
            provider_subscribers(id, sources, enabled, editing, fullscreen)
        };
        assert_eq!(
            count(&sources, true, false),
            SubscriberCount {
                total: 2,
                unpaused: 1
            }
        );
        assert_eq!(count(&sources, false, false), SubscriberCount::default());
        sources.popup = None;
        assert_eq!(
            count(&sources, true, false),
            SubscriberCount {
                total: 1,
                unpaused: 1
            }
        );

        sources.chips[0].0 = "DISPLAY2".into();
        assert_eq!(
            count(&sources, true, false).activity(),
            SamplerActivity {
                active: true,
                paused: true
            }
        );
        assert_eq!(count(&sources, true, true).unpaused, 0);
        sources.canvas = Some(("DISPLAY2".into(), id.bit()));
        assert_eq!(
            count(&sources, true, true),
            SubscriberCount {
                total: 2,
                unpaused: 1
            }
        );
        sources.chips.clear();
        sources.canvas = None;
        assert_eq!(
            count(&sources, true, false).activity(),
            SamplerActivity {
                active: false,
                paused: false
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

        let monitors = [primary_1080p()];
        let pt = POINT {
            x: 503,
            y: 38 + 301,
        };
        let live = compute_drag_frame(pt, 0.0, 0.0, 320.0, 136.0, &monitors, false, false).unwrap();
        assert_eq!((live.logical_x, live.logical_y), (504, 304));
        assert_eq!((live.rect.left, live.rect.top), (504, 38 + 304));
        let raw = compute_drag_frame(pt, 0.0, 0.0, 320.0, 136.0, &monitors, true, false).unwrap();
        assert_eq!((raw.logical_x, raw.logical_y), (503, 301));
        let dropped =
            compute_drag_frame(pt, 0.0, 0.0, 320.0, 136.0, &monitors, false, true).unwrap();
        assert_eq!((dropped.logical_x, dropped.logical_y), (504, 304));
    }

    #[test]
    fn edit_mode_drop_clamps_to_12px_safe_margins_on_the_grid() {
        assert_eq!(place_on_axis(-40.0, 320.0, 1000.0, true), 16.0);
        assert_eq!(place_on_axis(5.0, 320.0, 1000.0, true), 16.0);
        assert_eq!(place_on_axis(900.0, 320.0, 1000.0, true), 664.0);
        assert_eq!(place_on_axis(301.0, 320.0, 1000.0, true), 304.0);
        assert_eq!(place_on_axis(-40.0, 320.0, 1000.0, false), 12.0);
        assert_eq!(place_on_axis(900.0, 320.0, 1000.0, false), 668.0);
        assert_eq!(place_on_axis(301.5, 320.0, 1000.0, false), 301.5);
        assert_eq!(place_on_axis(50.0, 990.0, 1000.0, true), 12.0);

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
        assert_eq!((frame.logical_x, frame.logical_y), (1200, 624));
        let margin_px = (12.0f64 * 1.25).floor() as i32;
        assert!(frame.rect.right <= mon.work.right - margin_px);
        assert!(frame.rect.bottom <= mon.work.bottom - margin_px);
        assert!(frame.rect.left >= mon.work.left + margin_px);
    }
}
