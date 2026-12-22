use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::app::AppHandle;
use windows::core::w;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass, ABE_BOTTOM,
    ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_FULLSCREENAPP,
    ABN_POSCHANGED, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, KillTimer,
    RegisterWindowMessageW, SetTimer, SetWindowPos, CHILDID_SELF, EVENT_OBJECT_CLOAKED,
    EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE,
    EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
    EVENT_SYSTEM_MOVESIZEEND, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, GW_HWNDPREV, HWND_BOTTOM, HWND_NOTOPMOST,
    HWND_TOP, HWND_TOPMOST, OBJID_WINDOW, SET_WINDOW_POS_FLAGS, SM_CXPADDEDBORDER, SM_CXSIZEFRAME,
    SM_CYSIZEFRAME, SPI_SETWORKAREA, SWP_HIDEWINDOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WINDOWPOS,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_NCDESTROY,
    WM_SETTINGCHANGE, WM_TIMER, WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WS_CAPTION,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_MAXIMIZE, WS_THICKFRAME,
};

use crate::config::{BarConfig, BarEdge, DockVisibility};
use crate::monitor::MonitorInfo;
use crate::{guard, logger, monitor};

const APPBAR_SUBCLASS_ID: usize = 1001;
const APPBAR_HOST_SUBCLASS_ID: usize = 1002;
const FULLSCREEN_RECHECK_TIMER_ID: usize = 4001;
const SMART_HIDE_POLL_TIMER_ID: usize = 4002;
const FULLSCREEN_RECHECK_MS: u32 = 100;
const DISPLAY_CHANGE_COALESCE_MS: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconcileReason {
    Startup,
    DisplayChange,
    ConfigChanged,
    Shutdown,
}

#[derive(Debug, Clone)]
struct BarEntry {
    label: String,
    monitor_name: String,
    hwnd: isize,
    is_primary: bool,
    bounds: RECT,
    work: RECT,
    dpi: u32,
    logical_height: u32,
    registered: bool,
    registered_edge: Option<BarEdge>,
    last_rect: Option<RECT>,
    repositioning: bool,
    fullscreen_reveal: bool,
    fullscreen: bool,
    deciding_hwnd: isize,
    smart_hide: crate::dock::AutoHide,
    smart_shown: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingBar {
    pub monitor_name: String,
    pub edge: BarEdge,
    pub bounds: RECT,
    pub dpi: u32,
    pub logical_height: u32,
    pub is_primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarAdd {
    pub monitor: MonitorInfo,
    pub edge: BarEdge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarMove {
    pub monitor: MonitorInfo,
    pub edge: BarEdge,
    pub edge_changed: bool,
    pub primary_changed: bool,
    pub geometry_changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcilePlan {
    pub to_remove: Vec<String>,
    pub to_add: Vec<BarAdd>,
    pub to_move: Vec<BarMove>,
    pub unchanged: Vec<String>,
    pub unmatched_overrides: Vec<String>,
}

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static HOST_HWND: AtomicIsize = AtomicIsize::new(0);
static BARS: OnceLock<Mutex<HashMap<isize, BarEntry>>> = OnceLock::new();
static MONITOR_FULLSCREEN: OnceLock<Mutex<HashMap<String, TrackedMonitorFullscreen>>> =
    OnceLock::new();
static CALLBACK_MSG: AtomicU32 = AtomicU32::new(0);
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
static FOREGROUND_HOOK: AtomicIsize = AtomicIsize::new(0);
static MOVESIZE_HOOK: AtomicIsize = AtomicIsize::new(0);
static MINIMIZE_HOOK: AtomicIsize = AtomicIsize::new(0);
static CLOAK_HOOK: AtomicIsize = AtomicIsize::new(0);
static LOCATION_HOOK: AtomicIsize = AtomicIsize::new(0);
static LOCATION_PID: AtomicU32 = AtomicU32::new(0);
static LOCATION_RECHECK_PENDING: AtomicBool = AtomicBool::new(false);
static SMART_HIDE_POLL_MS: AtomicU32 = AtomicU32::new(0);
static TOP_WATCHERS: OnceLock<Mutex<TopWindowWatchers>> = OnceLock::new();
static NEAR_FULLSCREEN_LOGGED: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static RECONCILE_TX: OnceLock<mpsc::Sender<ReconcileReason>> = OnceLock::new();
static BAR_LABEL_SEQ: AtomicU64 = AtomicU64::new(0);
static INITIAL_RECONCILE_TRIGGERED: AtomicBool = AtomicBool::new(false);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

thread_local! {
    static ZORDER_FIXING: Cell<bool> = const { Cell::new(false) };
}

struct PidWatcherHooks {
    destroy_hide: isize,
    location: isize,
    cloaked: isize,
}

#[derive(Default)]
struct TopWindowWatchers {
    hwnds: HashSet<isize>,
    by_pid: HashMap<u32, PidWatcherHooks>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrackedMonitorFullscreen {
    bounds: RECT,
    dpi: u32,
    fullscreen: bool,
    deciding_hwnd: isize,
}

fn top_watchers_lock() -> &'static Mutex<TopWindowWatchers> {
    TOP_WATCHERS.get_or_init(|| Mutex::new(TopWindowWatchers::default()))
}

fn bars_lock() -> &'static Mutex<HashMap<isize, BarEntry>> {
    BARS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn monitor_fullscreen_lock() -> &'static Mutex<HashMap<String, TrackedMonitorFullscreen>> {
    MONITOR_FULLSCREEN.get_or_init(|| Mutex::new(HashMap::new()))
}

fn sync_tracked_monitors(
    tracked: &mut HashMap<String, TrackedMonitorFullscreen>,
    monitors: &[MonitorInfo],
) -> bool {
    let mut removed_fullscreen = false;
    let connected: HashSet<&str> = monitors.iter().map(|m| m.name.as_str()).collect();
    tracked.retain(|name, entry| {
        let keep = connected.contains(name.as_str());
        if !keep && entry.fullscreen {
            removed_fullscreen = true;
        }
        keep
    });

    for mon in monitors {
        tracked
            .entry(mon.name.clone())
            .and_modify(|e| {
                e.bounds = mon.bounds;
                e.dpi = mon.dpi;
            })
            .or_insert(TrackedMonitorFullscreen {
                bounds: mon.bounds,
                dpi: mon.dpi,
                fullscreen: false,
                deciding_hwnd: 0,
            });
    }
    removed_fullscreen
}

fn lookup_monitor_fullscreen(
    tracked: &HashMap<String, TrackedMonitorFullscreen>,
    monitor_name: &str,
) -> Option<bool> {
    if monitor_name.is_empty() {
        return Some(false);
    }
    tracked.get(monitor_name).map(|e| e.fullscreen)
}

fn edge_to_abe(edge: BarEdge) -> u32 {
    match edge {
        BarEdge::Top => ABE_TOP,
        BarEdge::Bottom => ABE_BOTTOM,
        BarEdge::Left => ABE_LEFT,
        BarEdge::Right => ABE_RIGHT,
    }
}

fn make_abd(hwnd: HWND, edge: BarEdge) -> APPBARDATA {
    APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        uCallbackMessage: CALLBACK_MSG.load(Ordering::Relaxed),
        uEdge: edge_to_abe(edge),
        rc: RECT::default(),
        lParam: LPARAM(0),
    }
}

fn make_bar_label(monitor_name: &str) -> String {
    let seq = BAR_LABEL_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let sanitized: String = monitor_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = if sanitized.is_empty() {
        "monitor"
    } else {
        sanitized.as_str()
    };
    format!("bar-{stem}-{seq}")
}

/// Which connected monitors receive a Margin AppBar.
/// Kept internal for now; exposing a `"primary" | "secondary" | "both"` config option later
/// only requires threading that setting into `plan_bar_reconcile_for_mode`.
use crate::config::BarMonitorsMode;

/// Pure monitor filter: selects the subset of connected monitors that should host a bar.
pub fn filter_bar_monitors(monitors: &[MonitorInfo], mode: BarMonitorsMode) -> Vec<MonitorInfo> {
    match mode {
        BarMonitorsMode::Primary => monitors.iter().filter(|m| m.is_primary).cloned().collect(),
        BarMonitorsMode::Secondary if monitors.iter().any(|monitor| !monitor.is_primary) => {
            monitors.iter().filter(|m| !m.is_primary).cloned().collect()
        }
        BarMonitorsMode::Secondary => monitors.to_vec(),
        BarMonitorsMode::Both => monitors.to_vec(),
    }
}

/// Pure reconciliation planner: given the currently managed bars, the connected monitors,
/// and the bar config, computes which bars to remove, add, move/reconfigure, or leave unchanged,
/// plus any per-monitor config overrides that match no connected monitor.
pub fn plan_bar_reconcile(
    existing: &[ExistingBar],
    monitors: &[MonitorInfo],
    bar_cfg: &BarConfig,
) -> ReconcilePlan {
    plan_bar_reconcile_for_mode(existing, monitors, bar_cfg, bar_cfg.monitors)
}

pub fn plan_bar_reconcile_for_mode(
    existing: &[ExistingBar],
    monitors: &[MonitorInfo],
    bar_cfg: &BarConfig,
    mode: BarMonitorsMode,
) -> ReconcilePlan {
    let existing_by_name: HashMap<&str, &ExistingBar> = existing
        .iter()
        .map(|b| (b.monitor_name.as_str(), b))
        .collect();
    let connected_names: HashSet<&str> = monitors.iter().map(|m| m.name.as_str()).collect();
    let target_monitors = filter_bar_monitors(monitors, mode);
    let target_names: HashSet<&str> = target_monitors.iter().map(|m| m.name.as_str()).collect();

    let mut to_remove: Vec<String> = existing
        .iter()
        .filter(|b| !target_names.contains(b.monitor_name.as_str()))
        .map(|b| b.monitor_name.clone())
        .collect();
    to_remove.sort();

    let mut to_add = Vec::new();
    let mut to_move = Vec::new();
    let mut unchanged = Vec::new();

    for mon in &target_monitors {
        let edge = bar_cfg.effective_edge(&mon.name);
        match existing_by_name.get(mon.name.as_str()) {
            None => {
                to_add.push(BarAdd {
                    monitor: mon.clone(),
                    edge,
                });
            }
            Some(prev) => {
                let edge_changed = prev.edge != edge;
                let primary_changed = prev.is_primary != mon.is_primary;
                let geometry_changed = prev.bounds != mon.bounds
                    || prev.dpi != mon.dpi
                    || prev.logical_height != bar_cfg.height;
                if edge_changed || primary_changed || geometry_changed {
                    to_move.push(BarMove {
                        monitor: mon.clone(),
                        edge,
                        edge_changed,
                        primary_changed,
                        geometry_changed,
                    });
                } else {
                    unchanged.push(mon.name.clone());
                }
            }
        }
    }

    let unmatched_overrides: Vec<String> = bar_cfg
        .monitor
        .keys()
        .filter(|name| !connected_names.contains(name.as_str()))
        .cloned()
        .collect();

    ReconcilePlan {
        to_remove,
        to_add,
        to_move,
        unchanged,
        unmatched_overrides,
    }
}

/// Builds the initial AppBar rectangle along `edge` of `bounds` with thickness `thickness_px`.
fn propose_bar_rect(bounds: RECT, edge: BarEdge, thickness_px: i32) -> RECT {
    let t = thickness_px.max(1);
    match edge {
        BarEdge::Top => RECT {
            left: bounds.left,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.top + t,
        },
        BarEdge::Bottom => RECT {
            left: bounds.left,
            top: bounds.bottom - t,
            right: bounds.right,
            bottom: bounds.bottom,
        },
        BarEdge::Left => RECT {
            left: bounds.left,
            top: bounds.top,
            right: bounds.left + t,
            bottom: bounds.bottom,
        },
        BarEdge::Right => RECT {
            left: bounds.right - t,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.bottom,
        },
    }
}

/// Clamps `queried` (returned by `ABM_QUERYPOS`) back to `thickness_px` along `edge`,
/// falling back to `propose_bar_rect` if the resulting rect is degenerate.
/// Returns `(rect, fell_back)`.
fn finalize_bar_rect(
    queried: RECT,
    bounds: RECT,
    edge: BarEdge,
    thickness_px: i32,
) -> (RECT, bool) {
    let t = thickness_px.max(1);
    let mut rc = queried;
    match edge {
        BarEdge::Top => rc.bottom = rc.top + t,
        BarEdge::Bottom => rc.top = rc.bottom - t,
        BarEdge::Left => rc.right = rc.left + t,
        BarEdge::Right => rc.left = rc.right - t,
    }
    if rc.right <= rc.left || rc.bottom <= rc.top {
        (propose_bar_rect(bounds, edge, t), true)
    } else {
        (rc, false)
    }
}

pub fn init(app: AppHandle, host_hwnd: HWND) {
    let _ = APP_HANDLE.set(app);
    HOST_HWND.store(host_hwnd.0 as isize, Ordering::SeqCst);

    let cb_msg = unsafe { RegisterWindowMessageW(w!("MarginAppBarCallback")) };
    if cb_msg == 0 {
        logger::error("RegisterWindowMessageW(MarginAppBarCallback) failed");
    }
    CALLBACK_MSG.store(cb_msg, Ordering::SeqCst);

    let tb_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    if tb_msg == 0 {
        logger::warn("RegisterWindowMessageW(TaskbarCreated) failed");
    }
    TASKBAR_CREATED_MSG.store(tb_msg, Ordering::SeqCst);

    if !host_hwnd.0.is_null() {
        let installed = unsafe {
            SetWindowSubclass(
                host_hwnd,
                Some(host_subclass_proc),
                APPBAR_HOST_SUBCLASS_ID,
                0,
            )
            .as_bool()
        };
        if !installed {
            logger::error("SetWindowSubclass for AppBar host failed");
        } else {
            logger::info(format!(
                "AppBar host subclass installed on HWND {:#x}",
                host_hwnd.0 as usize
            ));
        }
    }

    install_foreground_hook();
    install_ctrl_c_handler();
    start_reconciler(app);
}

pub fn trigger_initial_reconcile() {
    if INITIAL_RECONCILE_TRIGGERED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        request_reconcile(ReconcileReason::Startup);
    }
}

pub fn request_reconcile(reason: ReconcileReason) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) && reason != ReconcileReason::Shutdown {
        return;
    }
    if let Some(tx) = RECONCILE_TX.get() {
        let _ = tx.send(reason);
    }
}

fn start_reconciler(app: AppHandle) {
    let (tx, rx) = mpsc::channel::<ReconcileReason>();
    if RECONCILE_TX.set(tx).is_err() {
        return;
    }

    thread::Builder::new()
        .name("margin-bar-reconciler".to_string())
        .spawn(move || {
            while let Ok(first) = rx.recv() {
                if first == ReconcileReason::Shutdown || SHUTTING_DOWN.load(Ordering::SeqCst) {
                    break;
                }

                let mut reason = first;
                if reason == ReconcileReason::DisplayChange {
                    // Windows frequently emits several WM_DISPLAYCHANGE notifications in a burst
                    // during plug/unplug/primary swap; coalesce them briefly before reconciling.
                    let deadline = Instant::now() + Duration::from_millis(DISPLAY_CHANGE_COALESCE_MS);
                    loop {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        match rx.recv_timeout(remaining) {
                            Ok(ReconcileReason::Shutdown) => return,
                            Ok(ReconcileReason::DisplayChange) => continue,
                            Ok(other) => {
                                reason = other;
                                break;
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => break,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        }
                    }
                } else {
                    while let Ok(next) = rx.try_recv() {
                        match next {
                            ReconcileReason::Shutdown => return,
                            ReconcileReason::DisplayChange => {
                                reason = ReconcileReason::DisplayChange;
                            }
                            _ => {}
                        }
                    }
                }

                reconcile_bars(&app, reason);
            }
        })
        .ok();
}

fn run_on_main_thread_sync<F>(app: &AppHandle, f: F) -> bool
where
    F: FnOnce() + Send + 'static,
{
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return false;
    }
    if crate::app::is_main_thread() {
        f();
        return true;
    }
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    if let Err(e) = app.run_on_main_thread(move || {
        f();
        let _ = tx.send(());
    }) {
        logger::warn(format!("appbar: run_on_main_thread failed: {e}"));
        return false;
    }
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(()) => true,
        Err(e) => {
            logger::warn(format!("appbar: main thread dispatch did not complete: {e}"));
            false
        }
    }
}

fn snapshot_existing_bars() -> Vec<ExistingBar> {
    let guard = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .values()
        .map(|entry| ExistingBar {
            monitor_name: entry.monitor_name.clone(),
            edge: entry.registered_edge.unwrap_or(BarEdge::Top),
            bounds: entry.bounds,
            dpi: entry.dpi,
            logical_height: entry.logical_height,
            is_primary: entry.is_primary,
        })
        .collect()
}

/// Whether the Topbar should reserve Windows AppBar work area under `mode`.
///
/// Under `smart_hide`, the Topbar never reserves work area: while hidden it is released, and when
/// shown over a window (hover-hold or Alt+B) it overlays cleanly without pushing windows down or
/// causing a work-area shuffle.
pub fn should_reserve_appbar(mode: DockVisibility) -> bool {
    mode == DockVisibility::AlwaysShow
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarSmartHideZones {
    pub bar: RECT,
    pub strip: RECT,
    pub hot: RECT,
    pub needs_dwell: bool,
}

/// Computes the Topbar's edge trigger strip, hover-hold hot zone, and stacked-monitor dwell guard
/// reusing the Dock's canonical edge-rotation and shared-edge math.
pub fn bar_smart_hide_zones(
    monitors: &[MonitorInfo],
    idx: usize,
    bar: RECT,
    edge: BarEdge,
) -> BarSmartHideZones {
    let m = &monitors[idx];
    let slots: Vec<crate::dock::MonitorSlot> = monitors
        .iter()
        .map(|mon| crate::dock::MonitorSlot {
            name: mon.name.clone(),
            bounds: crate::dock::to_bottom(edge, mon.bounds),
            work: crate::dock::to_bottom(edge, mon.work),
            dpi: mon.dpi,
            primary: mon.is_primary,
        })
        .collect();
    let canon_bounds = slots[idx].bounds;
    let canon_bar = crate::dock::to_bottom(edge, bar);
    let scale = crate::ui::DpiScale::from_dpi(m.dpi);
    let needs_dwell = crate::dock::has_monitor_below(&slots, idx, canon_bar.left, canon_bar.right);
    let strip_h = scale.dip_to_px(if needs_dwell {
        crate::dock::STRIP_SHARED_DIP
    } else {
        crate::dock::STRIP_EDGE_DIP
    });
    let canon_strip = RECT {
        left: canon_bar.left,
        top: canon_bounds.bottom - strip_h,
        right: canon_bar.right,
        bottom: canon_bounds.bottom,
    };
    let margin = scale.dip_to_px(crate::dock::HOT_MARGIN_DIP);
    let canon_hot = RECT {
        left: canon_bar.left,
        top: canon_bar.top - margin,
        right: canon_bar.right,
        bottom: canon_bounds.bottom,
    };
    BarSmartHideZones {
        bar,
        strip: crate::dock::from_bottom(edge, canon_strip),
        hot: crate::dock::from_bottom(edge, canon_hot),
        needs_dwell,
    }
}

/// Pure Topbar visibility decision reusing `dock::AutoHide`, with Alt+B summon and open-popover
/// overrides.
pub fn decide_bar_visibility(
    autohide: &mut crate::dock::AutoHide,
    sample: &crate::dock::Sample,
    now: Instant,
    summoned: bool,
    popup_open: bool,
) -> crate::dock::Decision {
    if summoned {
        *autohide = crate::dock::AutoHide::default();
        return crate::dock::Decision {
            shown: true,
            poll_ms: None,
        };
    }
    let mut decision = autohide.update(sample, now);
    if popup_open && !sample.fullscreen {
        decision.shown = true;
    }
    decision
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopbarIslandDecision {
    pub topbar_shown: bool,
    pub island_shown: bool,
    pub poll_ms: Option<u32>,
}

/// Shared per-monitor visibility decision for the Topbar and (on its host monitor) the Island.
/// On the Island's host monitor, `island_shown` always equals `topbar_shown` — one shared decision,
/// never two. Opening either a bar popover or the Island Panel/popover holds BOTH shown until closed.
pub fn decide_monitor_bar_and_island_visibility(
    autohide: &mut crate::dock::AutoHide,
    sample: &crate::dock::Sample,
    now: Instant,
    summoned: bool,
    bar_popup_open: bool,
    hosts_island: bool,
    island_popup_or_panel_open: bool,
) -> TopbarIslandDecision {
    let hold_open = bar_popup_open || (hosts_island && island_popup_or_panel_open);
    let decision = decide_bar_visibility(autohide, sample, now, summoned, hold_open);
    TopbarIslandDecision {
        topbar_shown: decision.shown,
        island_shown: hosts_island && decision.shown,
        poll_ms: decision.poll_ms,
    }
}

fn notification_holds_island(shown: bool, hosts_island: bool, fullscreen: bool, toast_open: bool) -> bool {
    shown || (hosts_island && !fullscreen && toast_open)
}

fn active_bar_hwnds_with_extra(extra: Option<isize>) -> Vec<isize> {
    let guard = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut hwnds: Vec<isize> = guard
        .values()
        .filter(|e| e.registered && e.hwnd != 0)
        .map(|e| e.hwnd)
        .collect();
    if let Some(h) = extra {
        if h != 0 && !hwnds.contains(&h) {
            hwnds.push(h);
        }
    }
    hwnds.sort_unstable();
    hwnds
}

fn sync_guard_state(extra_hwnd: Option<isize>) -> bool {
    let hwnds = active_bar_hwnds_with_extra(extra_hwnd);
    guard::update_bar_hwnds(&hwnds)
}

fn reconcile_bars(app: &AppHandle, reason: ReconcileReason) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }

    let monitors = monitor::enumerate_monitors();
    {
        let mut tracked = monitor_fullscreen_lock()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        sync_tracked_monitors(&mut tracked, &monitors);
    }
    let bar_cfg = crate::config::current_bar_config();

    if matches!(
        reason,
        ReconcileReason::Startup | ReconcileReason::DisplayChange
    ) {
        logger::info(format!(
            "monitors enumerated ({reason:?}): count={}",
            monitors.len()
        ));
        for mon in &monitors {
            let role = if mon.is_primary { "primary" } else { "secondary" };
            let eff_edge = bar_cfg.effective_edge(&mon.name);
            logger::info(format!(
                "monitor {} [{}] bounds=({}, {}, {}, {}) size={}x{} dpi={} edge={}",
                mon.name,
                role,
                mon.bounds.left,
                mon.bounds.top,
                mon.bounds.right,
                mon.bounds.bottom,
                mon.bounds.right - mon.bounds.left,
                mon.bounds.bottom - mon.bounds.top,
                mon.dpi,
                eff_edge.as_str()
            ));
        }
    }

    let existing = snapshot_existing_bars();
    let plan = plan_bar_reconcile(&existing, &monitors, &bar_cfg);

    for name in &plan.unmatched_overrides {
        logger::info(format!(
            "monitor override '{name}' matches no connected monitor; keeping and ignoring"
        ));
    }

    // Update primary monitor name in config so primary_edge is accurate for newly created windows
    // and for the island.
    let selected = filter_bar_monitors(&monitors, bar_cfg.monitors);
    let primary_name = selected.iter().find(|m| m.is_primary).or_else(|| selected.first())
        .map(|m| m.name.as_str());
    let primary_payload_update = crate::config::set_primary_monitor(primary_name);

    // 1. Remove bars for monitors that no longer host a bar (disconnected or demoted from primary;
    // ABM_REMOVE on main thread before destroying window).
    for mon_name in &plan.to_remove {
        let removed_target = {
            let guard = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
            guard
                .values()
                .find(|e| e.monitor_name == *mon_name)
                .map(|e| (e.hwnd, e.label.clone()))
        };
        let Some((raw_hwnd, label)) = removed_target else {
            continue;
        };

        logger::info(format!(
            "removing bar for monitor {mon_name} (label={label}, hwnd={:#x})",
            raw_hwnd as usize
        ));

        let _ = run_on_main_thread_sync(app, move || {
            unregister_bar(HWND(raw_hwnd as *mut c_void));
        });
        sync_guard_state(None);
        let _ = run_on_main_thread_sync(app, move || {
            crate::bar::destroy_bar_window(HWND(raw_hwnd as *mut c_void));
        });
    }

    // 2. Add native Direct2D bar windows on the main UI thread (never holding any lock across
    // main-thread dispatch).
    if !plan.to_add.is_empty() {
        let initial_payload = crate::config::current_payload();
        for add in &plan.to_add {
            if SHUTTING_DOWN.load(Ordering::SeqCst) {
                return;
            }
            let label = make_bar_label(&add.monitor.name);
            let created_hwnd = Arc::new(AtomicIsize::new(0));
            let created_out = created_hwnd.clone();
            let mon_create = add.monitor.clone();
            let edge_create = add.edge;
            let payload_create = initial_payload.clone();

            let created_ok = run_on_main_thread_sync(app, move || {
                if let Some(hwnd) =
                    crate::bar::create_bar_window(&mon_create, edge_create, &payload_create)
                {
                    created_out.store(hwnd.0 as isize, Ordering::SeqCst);
                }
            });

            let raw_hwnd = created_hwnd.load(Ordering::SeqCst);
            if !created_ok || raw_hwnd == 0 {
                logger::error(format!(
                    "failed to create native bar window '{label}' for monitor {}",
                    add.monitor.name
                ));
                continue;
            }

            // Persist the new HWND to margin-guard's state file BEFORE ABM_NEW so even an
            // immediate crash after registration will be cleaned up; no record, no reservation.
            let reserve = should_reserve_appbar(initial_payload.config.dock.visibility)
                && sync_guard_state(Some(raw_hwnd));

            let mon = add.monitor.clone();
            let edge = add.edge;
            let logical_height = bar_cfg.height;
            let label_for_main = label.clone();

            let ok = run_on_main_thread_sync(app, move || {
                let hwnd = HWND(raw_hwnd as *mut c_void);

                let installed = unsafe {
                    SetWindowSubclass(hwnd, Some(bar_subclass_proc), APPBAR_SUBCLASS_ID, 0)
                        .as_bool()
                };
                if !installed {
                    logger::error(format!(
                        "SetWindowSubclass failed for bar '{label_for_main}' HWND {:#x}",
                        raw_hwnd as usize
                    ));
                } else {
                    logger::info(format!(
                        "AppBar subclass installed on '{label_for_main}' ({}) HWND {:#x}",
                        mon.name, raw_hwnd as usize
                    ));
                }

                {
                    let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
                    map.insert(
                        raw_hwnd,
                        BarEntry {
                            label: label_for_main,
                            monitor_name: mon.name.clone(),
                            hwnd: raw_hwnd,
                            is_primary: mon.is_primary,
                            bounds: mon.bounds,
                            work: mon.work,
                            dpi: mon.dpi,
                            logical_height,
                            registered: false,
                            registered_edge: None,
                            last_rect: None,
                            repositioning: false,
                            fullscreen_reveal: false,
                            fullscreen: false,
                            deciding_hwnd: 0,
                            smart_hide: crate::dock::AutoHide::default(),
                            smart_shown: true,
                        },
                    );
                }

                if reserve {
                    register_abm_new(hwnd, edge);
                }
                reposition_bar(hwnd, true);
            });

            if !ok {
                let _ = run_on_main_thread_sync(app, move || {
                    crate::bar::destroy_bar_window(HWND(raw_hwnd as *mut c_void));
                });
            }
        }
    }

    // 3. Move / reconfigure existing bars whose edge, bounds, DPI, height, or primary status changed.
    if !plan.to_move.is_empty() {
        let moves = plan.to_move.clone();
        let logical_height = bar_cfg.height;
        let _ = run_on_main_thread_sync(app, move || {
            for mv in moves {
                let target_hwnd = {
                    let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(entry) = map
                        .values_mut()
                        .find(|e| e.monitor_name == mv.monitor.name)
                    {
                        entry.is_primary = mv.monitor.is_primary;
                        entry.bounds = mv.monitor.bounds;
                        entry.work = mv.monitor.work;
                        entry.dpi = mv.monitor.dpi;
                        entry.logical_height = logical_height;
                        Some(entry.hwnd)
                    } else {
                        None
                    }
                };
                if let Some(raw_hwnd) = target_hwnd {
                    reposition_bar(HWND(raw_hwnd as *mut c_void), true);
                }
            }
        });
    }

    // 4. On display changes, verify unchanged bars too (e.g. if a taskbar moved onto that monitor).
    if reason == ReconcileReason::DisplayChange && !plan.unchanged.is_empty() {
        let unchanged = plan.unchanged.clone();
        let _ = run_on_main_thread_sync(app, move || {
            for mon_name in unchanged {
                let target_hwnd = {
                    let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
                    map.values()
                        .find(|e| e.monitor_name == mon_name)
                        .map(|e| e.hwnd)
                };
                if let Some(raw_hwnd) = target_hwnd {
                    reposition_bar(HWND(raw_hwnd as *mut c_void), false);
                }
            }
        });
    }

    // 5 & 6. Notify native Island if primary monitor's effective edge changed, re-check foreground
    // first so a primary swap onto a fullscreen monitor does not briefly flash the island, then
    // sync island suspension and position.
    let _ = run_on_main_thread_sync(app, move || {
        if let Some(payload) = primary_payload_update {
            crate::island::apply_config(&payload);
        }
        check_foreground();
        crate::island::set_suspended(primary_is_fullscreen());
        crate::island::reposition();
    });

    crate::widgets::on_display_or_workarea_changed();
    crate::dock::on_display_changed();

    sync_guard_state(None);
}

#[cfg(test)]
pub fn primary_bar_rect() -> Option<RECT> {
    let guard = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .values()
        .find(|e| e.is_primary)
        .and_then(|e| e.last_rect)
}

pub fn primary_is_fullscreen() -> bool {
    let guard = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .values()
        .min_by_key(|e| (!e.is_primary, &e.monitor_name))
        .map(|e| e.fullscreen)
        .unwrap_or(false)
}

pub(crate) fn island_monitor_name() -> Option<String> {
    bars_lock().lock().unwrap_or_else(|p| p.into_inner()).values()
        .min_by_key(|e| (!e.is_primary, &e.monitor_name)).map(|entry| entry.monitor_name.clone())
}

/// Returns whether a fullscreen window is currently covering `monitor_name`, using the
/// existing event-driven fullscreen state tracked for all connected monitors.
pub fn is_monitor_fullscreen(monitor_name: &str) -> bool {
    if monitor_name.is_empty() {
        return false;
    }
    if let Some(fs) = lookup_monitor_fullscreen(
        &monitor_fullscreen_lock()
            .lock()
            .unwrap_or_else(|p| p.into_inner()),
        monitor_name,
    ) {
        return fs;
    }
    let guard = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .values()
        .find(|e| e.monitor_name == monitor_name)
        .map(|e| e.fullscreen)
        .unwrap_or(false)
}

thread_local! {
    static TEMPORARY_TOPBAR: std::cell::Cell<HWND> = const { std::cell::Cell::new(HWND(std::ptr::null_mut())) };
}

pub(crate) fn summon_topbar(mon: &MonitorInfo) -> HWND {
    let existing = {
        let mut bars = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        bars.values_mut().find(|entry| entry.monitor_name == mon.name).and_then(|entry| {
            let (edge, rect) = entry.registered_edge.zip(entry.last_rect)?;
            entry.fullscreen_reveal = true;
            Some((entry.hwnd, edge, rect))
        })
    };
    let (hwnd, edge, rect) = if let Some((raw, edge, rect)) = existing {
        (HWND(raw as *mut c_void), edge, rect)
    } else {
        let payload = crate::config::current_payload();
        let edge = payload.config.bar.effective_edge(&mon.name);
        let Some(hwnd) = crate::bar::create_bar_window(mon, edge, &payload) else {
            return HWND::default();
        };
        TEMPORARY_TOPBAR.set(hwnd);
        let thickness = crate::ui::DpiScale::from_dpi(mon.dpi).dip_to_px(payload.config.bar.height as f32);
        (hwnd, edge, propose_bar_rect(mon.bounds, edge, thickness))
    };
    crate::bar::sync_bar_rect(hwnd, rect, mon.bounds, mon.dpi, edge, mon.is_primary, false);
    raise_overlay(hwnd);
    evaluate_bar_smart_hide();
    hwnd
}

pub(crate) fn dismiss_summoned_topbar() {
    let temporary = TEMPORARY_TOPBAR.replace(HWND::default());
    if !temporary.is_invalid() {
        crate::bar::destroy_bar_window(temporary);
    }
    let changes = {
        let mut bars = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        bars.values_mut().filter_map(|entry| {
            std::mem::take(&mut entry.fullscreen_reveal).then_some((entry.hwnd, entry.fullscreen))
        }).collect::<Vec<_>>()
    };
    for (raw, fullscreen) in changes {
        let hwnd = HWND(raw as *mut c_void);
        if fullscreen {
            crate::bar::hide_bar_window(hwnd);
        } else {
            reposition_bar(hwnd, true);
        }
    }
    evaluate_bar_smart_hide();
}

pub(crate) fn raise_overlay(hwnd: HWND) {
    if let Err(err) = unsafe {
        SetWindowPos(
            hwnd, topmost_raise_target(hwnd), 0, 0, 0, 0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        )
    } {
        logger::warn(format!("fullscreen overlay raise failed: {err}"));
    }
}

/// SetWindowPos flags for a bar given its fullscreen hidden state.
/// Restore the normal topmost band, below the app that a summon explicitly raised over.
pub(crate) fn restore_overlay_order(hwnd: HWND, foreground: HWND) {
    if hwnd == foreground || !unsafe { IsWindow(hwnd).as_bool() } || !is_window_topmost(foreground) {
        return;
    }
    let _ = unsafe {
        SetWindowPos(hwnd, foreground, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE)
    };
}

pub fn show_flags_for(fullscreen: bool) -> SET_WINDOW_POS_FLAGS {
    if fullscreen {
        SWP_NOACTIVATE
    } else {
        SWP_NOACTIVATE | SWP_SHOWWINDOW
    }
}

/// Returns `(hwnd_insert_after, flags)` for positioning the island window.
/// When shown (`!fullscreen`), raises the island to the top of the topmost band without
/// activating or stealing focus (using `HWND_TOP` when already `WS_EX_TOPMOST` so Windows
/// actually promotes it above other topmost windows like the Margin bars).
/// When hidden for primary fullscreen, leaves visibility and z-order untouched.
pub fn island_window_pos_params(
    island_hwnd: HWND,
    fullscreen: bool,
) -> (HWND, SET_WINDOW_POS_FLAGS) {
    if fullscreen {
        (HWND::default(), SWP_NOACTIVATE | SWP_NOZORDER)
    } else {
        (topmost_raise_target(island_hwnd), SWP_NOACTIVATE | SWP_SHOWWINDOW)
    }
}

fn topmost_raise_target(hwnd: HWND) -> HWND {
    if is_window_topmost(hwnd) { HWND_TOP } else { HWND_TOPMOST }
}

fn is_window_topmost(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    (ex_style & WS_EX_TOPMOST.0) != 0
}

/// Returns true if `candidate` currently sits strictly above `reference` in Win32 z-order.
/// Walks upward (`GW_HWNDPREV`) from `reference`, which is short because `reference` is topmost.
fn is_window_above(candidate: HWND, reference: HWND) -> bool {
    if candidate.0.is_null() || reference.0.is_null() || candidate == reference {
        return false;
    }
    let mut cur = reference;
    for _ in 0..512 {
        match unsafe { GetWindow(cur, GW_HWNDPREV) } {
            Ok(prev) if !prev.0.is_null() => {
                if prev == candidate {
                    return true;
                }
                if prev == cur {
                    break;
                }
                cur = prev;
            }
            _ => break,
        }
    }
    false
}

fn is_island_shown_and_topmost(island_hwnd: HWND) -> bool {
    !island_hwnd.0.is_null()
        && unsafe { IsWindow(island_hwnd).as_bool() }
        && unsafe { IsWindowVisible(island_hwnd).as_bool() }
        && is_window_topmost(island_hwnd)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarZOrderAction {
    Keep,
    InsertAfterIsland,
}

struct BarZOrderContext {
    island_hwnd: isize,
    bar_hwnd: isize,
    island_shown_and_topmost: bool,
    bar_is_topmost: bool,
    bar_visible_or_showing: bool,
    flags: SET_WINDOW_POS_FLAGS,
    insert_after: isize,
}

fn decide_bar_zorder_action(
    ctx: &BarZOrderContext,
    insert_after_is_above_island: impl FnOnce() -> bool,
    bar_is_currently_above_island: impl FnOnce() -> bool,
) -> BarZOrderAction {
    if ctx.island_hwnd == 0
        || ctx.bar_hwnd == 0
        || ctx.bar_hwnd == ctx.island_hwnd
        || !ctx.island_shown_and_topmost
        || !ctx.bar_is_topmost
        || !ctx.bar_visible_or_showing
    {
        return BarZOrderAction::Keep;
    }

    if (ctx.flags & SWP_NOZORDER).0 != 0 {
        return if bar_is_currently_above_island() {
            BarZOrderAction::InsertAfterIsland
        } else {
            BarZOrderAction::Keep
        };
    }

    // Never interfere with explicit demotions or already-correct placement.
    if ctx.insert_after == ctx.island_hwnd
        || ctx.insert_after == HWND_BOTTOM.0 as isize
        || ctx.insert_after == HWND_NOTOPMOST.0 as isize
    {
        return BarZOrderAction::Keep;
    }

    if ctx.insert_after == HWND_TOPMOST.0 as isize
        || ctx.insert_after == HWND_TOP.0 as isize
        || insert_after_is_above_island()
    {
        BarZOrderAction::InsertAfterIsland
    } else {
        BarZOrderAction::Keep
    }
}

fn place_bar_below_island(bar_hwnd: HWND, island_hwnd: HWND) {
    let entered = ZORDER_FIXING.with(|flag| {
        if flag.get() {
            false
        } else {
            flag.set(true);
            true
        }
    });
    if !entered {
        return;
    }
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            ZORDER_FIXING.with(|flag| flag.set(false));
        }
    }
    let _guard = ResetGuard;

    if let Err(e) = unsafe {
        SetWindowPos(
            bar_hwnd,
            island_hwnd,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    } {
        logger::warn(format!(
            "appbar: failed to place bar HWND {:#x} below island HWND {:#x}: {e}",
            bar_hwnd.0 as usize, island_hwnd.0 as usize
        ));
    }
}

/// Keeps a Margin bar below the island during `WM_WINDOWPOSCHANGING` without extra `SetWindowPos`
/// calls, preventing any bar raise (from our code, Explorer, or user interaction) from
/// covering the island.
fn clamp_bar_windowpos_changing(bar_hwnd: HWND, lparam: LPARAM) {
    if lparam.0 == 0 {
        return;
    }
    let island_raw = HOST_HWND.load(Ordering::SeqCst);
    let island_hwnd = HWND(island_raw as *mut c_void);
    let wp = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };
    let flags = wp.flags;
    let bar_visible_or_showing = (flags & SWP_HIDEWINDOW).0 == 0
        && (unsafe { IsWindowVisible(bar_hwnd).as_bool() } || (flags & SWP_SHOWWINDOW).0 != 0);

    let ctx = BarZOrderContext {
        island_hwnd: island_raw,
        bar_hwnd: bar_hwnd.0 as isize,
        island_shown_and_topmost: is_island_shown_and_topmost(island_hwnd),
        bar_is_topmost: is_window_topmost(bar_hwnd),
        bar_visible_or_showing,
        flags,
        insert_after: wp.hwndInsertAfter.0 as isize,
    };

    let insert_after_hwnd = wp.hwndInsertAfter;
    let action = decide_bar_zorder_action(
        &ctx,
        || is_window_above(insert_after_hwnd, island_hwnd),
        || is_window_above(bar_hwnd, island_hwnd),
    );
    if action == BarZOrderAction::InsertAfterIsland {
        wp.hwndInsertAfter = island_hwnd;
        wp.flags = SET_WINDOW_POS_FLAGS(wp.flags.0 & !SWP_NOZORDER.0);
    }
}

/// Backstop on `WM_WINDOWPOSCHANGED` for cases that bypassed `WM_WINDOWPOSCHANGING`
/// (e.g. `SWP_NOSENDCHANGING` or a bar that was just promoted to `WS_EX_TOPMOST`).
fn fix_bar_above_island_if_needed(bar_hwnd: HWND) {
    let island_raw = HOST_HWND.load(Ordering::SeqCst);
    if island_raw == 0 || island_raw == bar_hwnd.0 as isize {
        return;
    }
    let island_hwnd = HWND(island_raw as *mut c_void);
    if !is_island_shown_and_topmost(island_hwnd) {
        return;
    }
    if !unsafe { IsWindowVisible(bar_hwnd).as_bool() } || !is_window_topmost(bar_hwnd) {
        return;
    }
    if is_window_above(bar_hwnd, island_hwnd) {
        place_bar_below_island(bar_hwnd, island_hwnd);
    }
}

/// Ensures every currently visible Margin bar sits below the island in z-order.
/// No-op when the island is hidden (e.g. during primary fullscreen) or already above all bars.
pub fn ensure_bars_below_island() {
    let island_raw = HOST_HWND.load(Ordering::SeqCst);
    if island_raw == 0 {
        return;
    }
    let island_hwnd = HWND(island_raw as *mut c_void);
    if primary_is_fullscreen() || !is_island_shown_and_topmost(island_hwnd) {
        return;
    }

    let bar_hwnds: Vec<isize> = {
        let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.keys()
            .copied()
            .filter(|&h| h != 0 && h != island_raw)
            .collect()
    };

    for raw in bar_hwnds {
        let bar_hwnd = HWND(raw as *mut c_void);
        if unsafe { IsWindow(bar_hwnd).as_bool() }
            && unsafe { IsWindowVisible(bar_hwnd).as_bool() }
            && is_window_topmost(bar_hwnd)
            && is_window_above(bar_hwnd, island_hwnd)
        {
            place_bar_below_island(bar_hwnd, island_hwnd);
        }
    }
}

fn ensure_appbar_registered(hwnd: HWND, edge: BarEdge) {
    let already = {
        let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.get(&(hwnd.0 as isize)).is_some_and(|e| e.registered)
    };
    if already {
        return;
    }
    // Recorded-first pattern: persist HWND in margin-guard state before ABM_NEW.
    if !sync_guard_state(Some(hwnd.0 as isize)) {
        return;
    }
    register_abm_new(hwnd, edge);
}

fn release_appbar_reservation(hwnd: HWND) {
    let key = hwnd.0 as isize;
    let release_edge = {
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.get_mut(&key).and_then(|entry| {
            if entry.registered {
                entry.registered = false;
                Some((entry.registered_edge.unwrap_or(BarEdge::Top), entry.monitor_name.clone()))
            } else {
                None
            }
        })
    };
    if let Some((edge, mon_name)) = release_edge {
        let mut abd = make_abd(hwnd, edge);
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
        sync_guard_state(None);
        logger::info(format!(
            "AppBar reservation released for {} HWND {:#x} (smart_hide)",
            mon_name, key as usize
        ));
    }
}

fn register_abm_new(hwnd: HWND, edge: BarEdge) {
    let mut abd = make_abd(hwnd, edge);
    let ok = unsafe { SHAppBarMessage(ABM_NEW, &mut abd) } != 0;
    {
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = map.get_mut(&(hwnd.0 as isize)) {
            entry.registered = true;
        }
    }
    if ok {
        logger::info(format!(
            "ABM_NEW succeeded for HWND {:#x} (callback_msg={})",
            hwnd.0 as usize, abd.uCallbackMessage
        ));
    } else {
        logger::warn(format!(
            "ABM_NEW returned 0 for HWND {:#x} (may already be registered)",
            hwnd.0 as usize
        ));
    }
}

struct RepositionGuard(isize);

impl Drop for RepositionGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = bars_lock().lock() {
            if let Some(entry) = map.get_mut(&self.0) {
                entry.repositioning = false;
            }
        }
    }
}

pub fn reposition_bar(hwnd: HWND, force: bool) {
    let key = hwnd.0 as isize;
    let acquired = {
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        match map.get_mut(&key) {
            Some(entry) if !entry.repositioning => {
                entry.repositioning = true;
                true
            }
            _ => false,
        }
    };
    if !acquired {
        return;
    }

    let _guard = RepositionGuard(key);
    if let Err(msg) = reposition_bar_inner(hwnd, force) {
        logger::error(msg);
    }
}

fn skip_if_rect_unchanged(
    force: bool,
    edge_changed: bool,
    prev_rect: Option<RECT>,
    target: RECT,
    current_rect: impl FnOnce() -> Option<RECT>,
    on_unchanged: impl FnOnce(),
) -> bool {
    if !force && !edge_changed {
        if let Some(prev) = prev_rect {
            if prev == target && current_rect() == Some(target) {
                on_unchanged();
                return true;
            }
        }
    }
    false
}

fn reposition_bar_inner(hwnd: HWND, force: bool) -> Result<(), String> {
    let key = hwnd.0 as isize;
    let (monitor_name, prev_registered, prev_edge, prev_rect) = {
        let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        let Some(entry) = map.get(&key) else {
            return Ok(());
        };
        (
            entry.monitor_name.clone(),
            entry.registered,
            entry.registered_edge,
            entry.last_rect,
        )
    };

    let Some(mon) = monitor::resolve_monitor_by_name(&monitor_name, hwnd) else {
        logger::warn(format!(
            "reposition_bar: monitor {monitor_name} currently unavailable; skipping"
        ));
        return Ok(());
    };

    let edge = crate::config::effective_edge(&mon.name);
    let visibility = crate::config::current_payload().config.dock.visibility;
    let reserve = should_reserve_appbar(visibility);
    let edge_changed = prev_edge.is_some() && prev_edge != Some(edge);
    let thickness_px = mon.bar_height_px();

    if !reserve {
        if prev_registered {
            release_appbar_reservation(hwnd);
        }
        let bar_rc = propose_bar_rect(mon.bounds, edge, thickness_px);
        let is_primary = mon.is_primary;
        let (hidden, reveal) = {
            let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
            if let Some(entry) = map.get_mut(&key) {
                entry.registered_edge = Some(edge);
                entry.last_rect = Some(bar_rc);
                entry.bounds = mon.bounds;
                entry.work = mon.work;
                entry.dpi = mon.dpi;
                entry.is_primary = is_primary;
                entry.logical_height = monitor::bar_logical_height() as u32;
                let h = (entry.fullscreen || !entry.smart_shown) && !entry.fullscreen_reveal;
                (h, entry.fullscreen_reveal)
            } else {
                (false, false)
            }
        };
        let width = (bar_rc.right - bar_rc.left).max(1);
        let height = (bar_rc.bottom - bar_rc.top).max(1);
        if !hidden {
            crate::bar::sync_bar_rect(hwnd, bar_rc, mon.bounds, mon.dpi, edge, is_primary, false);
        }
        if let Err(e) = unsafe {
            SetWindowPos(
                hwnd,
                if reveal { topmost_raise_target(hwnd) } else { HWND_TOPMOST },
                bar_rc.left,
                bar_rc.top,
                width,
                height,
                show_flags_for(hidden),
            )
        } {
            return Err(format!("SetWindowPos failed for {}: {e}", mon.name));
        }
        if hidden {
            crate::bar::sync_bar_rect(hwnd, bar_rc, mon.bounds, mon.dpi, edge, is_primary, true);
        }
        if island_monitor_name().as_deref() == Some(mon.name.as_str()) {
            crate::island::reposition();
        }
        crate::widgets::on_display_or_workarea_changed();
        crate::dock::on_display_changed();
        evaluate_bar_smart_hide();
        return Ok(());
    }

    if edge_changed && prev_registered {
        let old_edge = prev_edge.unwrap_or(edge);
        let mut remove_abd = make_abd(hwnd, old_edge);
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut remove_abd);
        }
        {
            let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
            if let Some(entry) = map.get_mut(&key) {
                entry.registered = false;
                entry.last_rect = None;
                entry.registered_edge = None;
            }
        }
        logger::info(format!(
            "AppBar edge changed on {} ({} -> {}); released old reservation and re-registering",
            mon.name,
            old_edge.as_str(),
            edge.as_str()
        ));
        ensure_appbar_registered(hwnd, edge);
    } else if !prev_registered {
        ensure_appbar_registered(hwnd, edge);
    }

    let mut abd = make_abd(hwnd, edge);
    abd.rc = propose_bar_rect(mon.bounds, edge, thickness_px);

    unsafe {
        SHAppBarMessage(ABM_QUERYPOS, &mut abd);
    }
    let queried = abd.rc;
    let (final_rc, fell_back) = finalize_bar_rect(queried, mon.bounds, edge, thickness_px);
    if fell_back {
        logger::warn(format!(
            "ABM_QUERYPOS returned degenerate rect ({}, {}, {}, {}) for monitor={} edge={}; falling back to monitor bounds",
            queried.left,
            queried.top,
            queried.right,
            queried.bottom,
            mon.name,
            edge.as_str()
        ));
    }
    abd.rc = final_rc;

    let is_primary = mon.is_primary;
    let effective_prev_rect = if edge_changed { None } else { prev_rect };
    if skip_if_rect_unchanged(
        force,
        edge_changed,
        effective_prev_rect,
        abd.rc,
        || {
            let mut cur = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut cur) }.ok().map(|()| cur)
        },
        || {
            let hidden = {
                let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
                if let Some(entry) = map.get_mut(&key) {
                    entry.bounds = mon.bounds;
                    entry.work = mon.work;
                    entry.dpi = mon.dpi;
                    entry.is_primary = is_primary;
                    entry.logical_height = monitor::bar_logical_height() as u32;
                    entry.fullscreen && !entry.fullscreen_reveal
                } else {
                    false
                }
            };
            if hidden {
                crate::bar::hide_bar_window(hwnd);
            } else {
                crate::bar::sync_bar_rect(hwnd, abd.rc, mon.bounds, mon.dpi, edge, is_primary, false);
            }
            if island_monitor_name().as_deref() == Some(mon.name.as_str()) {
                // The work area may still have changed (e.g. async SPI_SETWORKAREA after an
                // edge switch or a taskbar move); let the island re-check its position.
                crate::island::reposition_if_moved();
            }
        },
    ) {
        return Ok(());
    }

    unsafe {
        SHAppBarMessage(ABM_SETPOS, &mut abd);
    }

    let (hidden, reveal) = {
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = map.get_mut(&key) {
            entry.registered_edge = Some(edge);
            (entry.fullscreen && !entry.fullscreen_reveal, entry.fullscreen_reveal)
        } else {
            (false, false)
        }
    };

    let width = (abd.rc.right - abd.rc.left).max(1);
    let height = (abd.rc.bottom - abd.rc.top).max(1);

    // Sync the native layered surface BEFORE SetWindowPos reveals the window so edge switches
    // and fullscreen recovery never flash a stale frame.
    if !hidden {
        crate::bar::sync_bar_rect(hwnd, abd.rc, mon.bounds, mon.dpi, edge, is_primary, false);
    }

    if let Err(e) = unsafe {
        SetWindowPos(
            hwnd,
            if reveal { topmost_raise_target(hwnd) } else { HWND_TOPMOST },
            abd.rc.left,
            abd.rc.top,
            width,
            height,
            show_flags_for(hidden),
        )
    } {
        return Err(format!("SetWindowPos failed for {}: {e}", mon.name));
    }

    if hidden {
        crate::bar::sync_bar_rect(hwnd, abd.rc, mon.bounds, mon.dpi, edge, is_primary, true);
    }

    {
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = map.get_mut(&key) {
            entry.last_rect = Some(abd.rc);
            entry.bounds = mon.bounds;
            entry.work = mon.work;
            entry.dpi = mon.dpi;
            entry.is_primary = is_primary;
            entry.logical_height = monitor::bar_logical_height() as u32;
        }
    }

    if island_monitor_name().as_deref() == Some(mon.name.as_str()) {
        crate::island::reposition();
    }
    crate::widgets::on_display_or_workarea_changed();
    crate::dock::on_display_changed();

    logger::info(format!(
        "AppBar positioned: monitor={} primary={} edge={} rect=({}, {}, {}, {}) size={}x{} dpi={} bounds=({}, {}, {}, {})",
        mon.name,
        is_primary,
        edge.as_str(),
        abd.rc.left,
        abd.rc.top,
        abd.rc.right,
        abd.rc.bottom,
        width,
        height,
        mon.dpi,
        mon.bounds.left,
        mon.bounds.top,
        mon.bounds.right,
        mon.bounds.bottom
    ));

    Ok(())
}

fn set_bar_fullscreen(hwnd: HWND, entering: bool, via: &'static str, subject: HWND) {
    let key = hwnd.0 as isize;
    let Some((monitor_name, is_primary, mon_rc, work_rc, dpi)) = ({
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.get_mut(&key).map(|entry| {
            entry.fullscreen = entering;
            (
                entry.monitor_name.clone(),
                entry.is_primary,
                entry.bounds,
                entry.work,
                entry.dpi,
            )
        })
    }) else {
        return;
    };

    {
        let mut tracked = monitor_fullscreen_lock()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let state = tracked.entry(monitor_name.clone()).or_insert(TrackedMonitorFullscreen {
            bounds: mon_rc,
            dpi,
            fullscreen: false,
            deciding_hwnd: 0,
        });
        state.bounds = mon_rc;
        state.dpi = dpi;
        state.fullscreen = entering;
        if entering {
            state.deciding_hwnd = subject.0 as isize;
        }
    }

    let class = if subject.0.is_null() {
        String::new()
    } else {
        window_class_name(subject)
    };
    let (style, exstyle, rect) = if subject.0.is_null() {
        (0usize, 0usize, RECT::default())
    } else {
        let s = unsafe { GetWindowLongPtrW(subject, GWL_STYLE) } as usize;
        let ex = unsafe { GetWindowLongPtrW(subject, GWL_EXSTYLE) } as usize;
        let mut rc = RECT::default();
        let _ = unsafe { GetWindowRect(subject, &mut rc) };
        (s, ex, rc)
    };

    logger::info(format!(
        "fullscreen={entering} monitor={monitor_name} primary={is_primary} via={via} hwnd={:#x} class={class} style={style:#x} exstyle={exstyle:#x} rect=({},{},{},{}) mon=({},{},{},{}) work=({},{},{},{})",
        subject.0 as usize,
        rect.left,
        rect.top,
        rect.right,
        rect.bottom,
        mon_rc.left,
        mon_rc.top,
        mon_rc.right,
        mon_rc.bottom,
        work_rc.left,
        work_rc.top,
        work_rc.right,
        work_rc.bottom,
    ));

    let hosts_island = island_monitor_name().as_deref() == Some(monitor_name.as_str());
    if hosts_island {
        crate::island::set_suspended(entering);
    }
    if entering && crate::overlay::target().as_deref() != Some(monitor_name.as_str()) {
        crate::bar::hide_bar_window(hwnd);
    } else {
        reposition_bar(hwnd, true);
        if hosts_island {
            // Backstop: ensure the island is restored even if bar reposition returned early.
            crate::island::reposition_if_moved();
        }
    }
    evaluate_bar_smart_hide();
    crate::dock::on_windows_changed();
    crate::widgets::on_fullscreen_changed();
}

fn unregister_bar(hwnd: HWND) {
    let key = hwnd.0 as isize;
    if key == 0 {
        return;
    }

    let removed = {
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.remove(&key)
    };

    let Some(entry) = removed else {
        return;
    };

    if entry.registered {
        let edge = entry.registered_edge.unwrap_or(BarEdge::Top);
        let mut abd = make_abd(hwnd, edge);
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
        logger::info(format!(
            "ABM_REMOVE called for {} HWND {:#x}",
            entry.monitor_name, key as usize
        ));
    }

    let _ = unsafe { RemoveWindowSubclass(hwnd, Some(bar_subclass_proc), APPBAR_SUBCLASS_ID) };
}

pub fn unregister_all() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    request_reconcile(ReconcileReason::Shutdown);
    uninstall_foreground_hook();

    let entries: Vec<(isize, String, bool, BarEdge)> = {
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.drain()
            .map(|(hwnd, e)| {
                (
                    hwnd,
                    e.monitor_name,
                    e.registered,
                    e.registered_edge.unwrap_or(BarEdge::Top),
                )
            })
            .collect()
    };

    for (raw_hwnd, mon_name, registered, edge) in entries {
        if raw_hwnd == 0 || !registered {
            continue;
        }
        let hwnd = HWND(raw_hwnd as *mut c_void);
        let mut abd = make_abd(hwnd, edge);
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
        logger::info(format!(
            "ABM_REMOVE called for {} HWND {:#x}",
            mon_name, raw_hwnd as usize
        ));
    }

    {
        let mut tracked = monitor_fullscreen_lock()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        tracked.clear();
    }

    guard::update_bar_hwnds(&[]);
}

/// Panic-hook variant of [`unregister_all`]: uses `try_lock()` so a panic while holding
/// `bars_lock()` never deadlocks the process before `margin-guard` can take over.
pub fn unregister_all_on_panic() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    let entries: Vec<(isize, bool, BarEdge)> = match bars_lock().try_lock() {
        Ok(mut map) => map
            .drain()
            .map(|(hwnd, e)| (hwnd, e.registered, e.registered_edge.unwrap_or(BarEdge::Top)))
            .collect(),
        Err(_) => return,
    };
    for (raw_hwnd, registered, edge) in entries {
        if raw_hwnd == 0 || !registered {
            continue;
        }
        let hwnd = HWND(raw_hwnd as *mut c_void);
        let mut abd = make_abd(hwnd, edge);
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
    }
}

fn install_foreground_hook() {
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(foreground_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    if hook.is_invalid() {
        logger::warn("SetWinEventHook(EVENT_SYSTEM_FOREGROUND) failed");
    } else {
        FOREGROUND_HOOK.store(hook.0 as isize, Ordering::SeqCst);
        logger::info("Installed EVENT_SYSTEM_FOREGROUND WinEvent hook");
    }

    let movesize = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_MOVESIZEEND,
            EVENT_SYSTEM_MOVESIZEEND,
            None,
            Some(window_lifecycle_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    if movesize.is_invalid() {
        logger::warn("SetWinEventHook(EVENT_SYSTEM_MOVESIZEEND) failed");
    } else {
        MOVESIZE_HOOK.store(movesize.0 as isize, Ordering::SeqCst);
    }

    let minimize = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_MINIMIZESTART,
            EVENT_SYSTEM_MINIMIZEEND,
            None,
            Some(window_lifecycle_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    if minimize.is_invalid() {
        logger::warn("SetWinEventHook(EVENT_SYSTEM_MINIMIZESTART..END) failed");
    } else {
        MINIMIZE_HOOK.store(minimize.0 as isize, Ordering::SeqCst);
    }

    // Adapted from PixelPerch (MIT, (c) Rover1218)
    let cloak = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_CLOAKED,
            EVENT_OBJECT_UNCLOAKED,
            None,
            Some(cloak_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    if cloak.is_invalid() {
        logger::warn("SetWinEventHook(EVENT_OBJECT_CLOAKED..UNCLOAKED) failed");
    } else {
        CLOAK_HOOK.store(cloak.0 as isize, Ordering::SeqCst);
    }
}

fn unhook_raw(raw: isize) {
    if raw != 0 {
        let _ = unsafe { UnhookWinEvent(HWINEVENTHOOK(raw as *mut c_void)) };
    }
}

fn unhook_pid_watcher(hooks: PidWatcherHooks) {
    unhook_raw(hooks.destroy_hide);
    unhook_raw(hooks.location);
    unhook_raw(hooks.cloaked);
}

fn uninstall_foreground_hook() {
    unhook_raw(FOREGROUND_HOOK.swap(0, Ordering::SeqCst));
    unhook_raw(MOVESIZE_HOOK.swap(0, Ordering::SeqCst));
    unhook_raw(MINIMIZE_HOOK.swap(0, Ordering::SeqCst));
    unhook_raw(CLOAK_HOOK.swap(0, Ordering::SeqCst));
    LOCATION_PID.store(0, Ordering::SeqCst);
    unhook_raw(LOCATION_HOOK.swap(0, Ordering::SeqCst));

    let drained: Vec<PidWatcherHooks> = {
        let mut state = top_watchers_lock()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        state.hwnds.clear();
        state.by_pid.drain().map(|(_, h)| h).collect()
    };
    for hooks in drained {
        unhook_pid_watcher(hooks);
    }
}

fn install_pid_watcher(pid: u32) -> PidWatcherHooks {
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    let destroy_hide = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_DESTROY,
            EVENT_OBJECT_HIDE,
            None,
            Some(top_window_event_proc),
            pid,
            0,
            flags,
        )
    };
    let location = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_LOCATIONCHANGE,
            EVENT_OBJECT_LOCATIONCHANGE,
            None,
            Some(top_window_event_proc),
            pid,
            0,
            flags,
        )
    };
    let cloaked = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_CLOAKED,
            EVENT_OBJECT_CLOAKED,
            None,
            Some(top_window_event_proc),
            pid,
            0,
            flags,
        )
    };
    PidWatcherHooks {
        destroy_hide: if destroy_hide.is_invalid() {
            0
        } else {
            destroy_hide.0 as isize
        },
        location: if location.is_invalid() {
            0
        } else {
            location.0 as isize
        },
        cloaked: if cloaked.is_invalid() {
            0
        } else {
            cloaked.0 as isize
        },
    }
}

/// Watches the processes owning each managed monitor's deciding top window for close/hide,
/// move/resize, and cloak events so fullscreen state updates even when focus is on another
/// monitor and no foreground change involves the bar's monitor.
/// Must never be called while holding `bars_lock()`.
fn retarget_top_window_watchers(deciding_hwnds: &[isize]) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }

    let own_pid = unsafe { GetCurrentProcessId() };
    let mut desired_hwnds = HashSet::with_capacity(deciding_hwnds.len());
    let mut desired_pids = HashSet::with_capacity(deciding_hwnds.len());
    for &raw in deciding_hwnds {
        if raw == 0 {
            continue;
        }
        desired_hwnds.insert(raw);
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(HWND(raw as *mut c_void), Some(&mut pid));
        }
        if pid != 0 && pid != own_pid {
            desired_pids.insert(pid);
        }
    }

    let (to_unhook, to_install): (Vec<PidWatcherHooks>, Vec<u32>) = {
        let mut state = top_watchers_lock()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        state.hwnds = desired_hwnds;

        let stale_pids: Vec<u32> = state
            .by_pid
            .keys()
            .copied()
            .filter(|pid| !desired_pids.contains(pid))
            .collect();
        let removed: Vec<PidWatcherHooks> = stale_pids
            .into_iter()
            .filter_map(|pid| state.by_pid.remove(&pid))
            .collect();
        let added: Vec<u32> = desired_pids
            .into_iter()
            .filter(|pid| !state.by_pid.contains_key(pid))
            .collect();
        (removed, added)
    };

    for hooks in to_unhook {
        unhook_pid_watcher(hooks);
    }

    for pid in to_install {
        let hooks = install_pid_watcher(pid);
        if hooks.destroy_hide == 0 && hooks.location == 0 && hooks.cloaked == 0 {
            continue;
        }
        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            unhook_pid_watcher(hooks);
            return;
        }
        let replaced = {
            let mut state = top_watchers_lock()
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            state.by_pid.insert(pid, hooks)
        };
        if let Some(old) = replaced {
            unhook_pid_watcher(old);
        }
    }
}

fn refresh_top_window_watchers_from_bars() {
    let mut deciding: Vec<isize> = {
        let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.values()
            .map(|e| e.deciding_hwnd)
            .filter(|&h| h != 0)
            .collect()
    };
    {
        let tracked = monitor_fullscreen_lock()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        for entry in tracked.values() {
            if entry.deciding_hwnd != 0 && !deciding.contains(&entry.deciding_hwnd) {
                deciding.push(entry.deciding_hwnd);
            }
        }
    }
    retarget_top_window_watchers(&deciding);
}

fn retarget_location_hook(fg: HWND) {
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(fg, Some(&mut pid));
    }
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return;
    }
    if pid == LOCATION_PID.load(Ordering::SeqCst) {
        return;
    }

    let prev = LOCATION_HOOK.swap(0, Ordering::SeqCst);
    unhook_raw(prev);

    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_LOCATIONCHANGE,
            EVENT_OBJECT_NAMECHANGE,
            None,
            Some(location_event_proc),
            pid,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    if hook.is_invalid() {
        LOCATION_PID.store(0, Ordering::SeqCst);
        logger::warn(format!(
            "SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE) failed for pid {pid}"
        ));
    } else {
        LOCATION_HOOK.store(hook.0 as isize, Ordering::SeqCst);
        LOCATION_PID.store(pid, Ordering::SeqCst);
        let class = window_class_name(fg);
        logger::info(format!("location hook -> pid {pid} (class {class})"));
    }
}

fn is_foreground_window_move(id_object: i32, id_child: i32, hwnd: isize, fg: isize) -> bool {
    id_object == OBJID_WINDOW.0 && id_child == CHILDID_SELF as i32 && hwnd != 0 && hwnd == fg
}

fn is_window_lifecycle_event(event: u32, id_object: i32, id_child: i32, hwnd: isize) -> bool {
    id_object == OBJID_WINDOW.0
        && id_child == CHILDID_SELF as i32
        && hwnd != 0
        && matches!(
            event,
            EVENT_SYSTEM_MOVESIZEEND | EVENT_SYSTEM_MINIMIZESTART | EVENT_SYSTEM_MINIMIZEEND
        )
}

fn is_cloak_window_event(event: u32, id_object: i32, id_child: i32, hwnd: isize) -> bool {
    id_object == OBJID_WINDOW.0
        && id_child == CHILDID_SELF as i32
        && hwnd != 0
        && matches!(event, EVENT_OBJECT_CLOAKED | EVENT_OBJECT_UNCLOAKED)
}

fn is_tracked_top_window_event(
    event: u32,
    id_object: i32,
    id_child: i32,
    hwnd: isize,
    is_tracked: impl FnOnce(isize) -> bool,
) -> bool {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd == 0 {
        return false;
    }
    if !matches!(
        event,
        EVENT_OBJECT_DESTROY
            | EVENT_OBJECT_HIDE
            | EVENT_OBJECT_LOCATIONCHANGE
            | EVENT_OBJECT_CLOAKED
    ) {
        return false;
    }
    is_tracked(hwnd)
}

fn timer_host_hwnd() -> Option<HWND> {
    let host = HOST_HWND.load(Ordering::SeqCst);
    if host != 0 {
        return Some(HWND(host as *mut c_void));
    }
    let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
    map.keys().next().map(|&h| HWND(h as *mut c_void))
}

fn schedule_fullscreen_recheck() {
    if LOCATION_RECHECK_PENDING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let Some(host_hwnd) = timer_host_hwnd() else {
        LOCATION_RECHECK_PENDING.store(false, Ordering::SeqCst);
        return;
    };
    if unsafe {
        SetTimer(
            host_hwnd,
            FULLSCREEN_RECHECK_TIMER_ID,
            FULLSCREEN_RECHECK_MS,
            None,
        )
    } == 0
    {
        LOCATION_RECHECK_PENDING.store(false, Ordering::SeqCst);
        logger::warn("appbar: SetTimer(FULLSCREEN_RECHECK_TIMER_ID) failed");
    }
}

unsafe extern "system" fn window_lifecycle_event_proc(
    _h_win_event_hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if is_window_lifecycle_event(event, id_object, id_child, hwnd.0 as isize) {
        schedule_fullscreen_recheck();
    }
}

// Adapted from PixelPerch (MIT, (c) Rover1218)
unsafe extern "system" fn cloak_event_proc(
    _h_win_event_hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if !is_cloak_window_event(event, id_object, id_child, hwnd.0 as isize) {
        return;
    }
    if GetAncestor(hwnd, GA_ROOT) != hwnd {
        return;
    }
    crate::dock::on_cloak_changed();
    let tracked = top_watchers_lock()
        .lock()
        .map(|state| state.hwnds.contains(&(hwnd.0 as isize)))
        .unwrap_or(false);
    if tracked {
        schedule_fullscreen_recheck();
    }
}

unsafe extern "system" fn top_window_event_proc(
    _h_win_event_hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    let matched = is_tracked_top_window_event(event, id_object, id_child, hwnd.0 as isize, |raw| {
        top_watchers_lock()
            .lock()
            .map(|state| state.hwnds.contains(&raw))
            .unwrap_or(false)
    });
    if matched {
        schedule_fullscreen_recheck();
    }
}

unsafe extern "system" fn location_event_proc(
    _h_win_event_hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    let fg = GetForegroundWindow();
    if !is_foreground_window_move(id_object, id_child, hwnd.0 as isize, fg.0 as isize) {
        return;
    }
    match event {
        EVENT_OBJECT_LOCATIONCHANGE => {
            schedule_fullscreen_recheck();
        }
        EVENT_OBJECT_NAMECHANGE => {
            crate::active_window::on_name_change(hwnd);
        }
        _ => {}
    }
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len > 0 {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        String::new()
    }
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            size_of::<u32>() as u32,
        )
    };
    res.is_ok() && cloaked != 0
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowCandidate {
    hwnd: isize,
    is_own: bool,
    visible: bool,
    minimized: bool,
    cloaked: bool,
    rect: RECT,
    ex_style: u32,
    style: u32,
    class: String,
    process: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FullscreenDecision {
    deciding_hwnd: isize,
    fullscreen: bool,
}

fn is_shell_window_class(class: &str) -> bool {
    matches!(
        class,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "ApplicationManager_DesktopShellWindow"
            | "Windows.UI.Core.CoreWindow"
            | "Shell_InputSwitchTopLevelWindow"
            | "Shell_Dim"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "ForegroundStaging"
            | "tooltips_class32"
    ) || class.starts_with("ShellHandwritingCanvas")
}

fn is_overlay_window_class(class: &str) -> bool {
    matches!(class, "CEF-OSC-WIDGET" | "Nvidia ShadowPlay")
}

fn is_overlay_ex_style(ex_style: u32) -> bool {
    let topmost = (ex_style & WS_EX_TOPMOST.0) != 0;
    let tool = (ex_style & WS_EX_TOOLWINDOW.0) != 0;
    let app = (ex_style & WS_EX_APPWINDOW.0) != 0;
    let transparent = (ex_style & WS_EX_TRANSPARENT.0) != 0;
    let layered = (ex_style & WS_EX_LAYERED.0) != 0;
    let noactivate = (ex_style & WS_EX_NOACTIVATE.0) != 0;

    if transparent && (topmost || layered) {
        return true;
    }
    if topmost && noactivate {
        return true;
    }
    if tool && !app {
        return true;
    }
    false
}

/// The screen snipping overlay covers every monitor but is not a fullscreen app.
fn is_capture_tool(process: &str) -> bool {
    process.eq_ignore_ascii_case("ScreenClippingHost")
}

/// Game or capture overlay processes that must never count as deciding application windows.
fn is_overlay_process(process: &str) -> bool {
    is_capture_tool(process)
        || process.eq_ignore_ascii_case("GameBar")
        || process.eq_ignore_ascii_case("XboxGameBar")
        || process.eq_ignore_ascii_case("NVIDIA Overlay")
        || process.eq_ignore_ascii_case("NVIDIA Share")
        || process.eq_ignore_ascii_case("RTSS")
        || process.eq_ignore_ascii_case("Overwolf")
        || process.eq_ignore_ascii_case("DiscordOverlay")
}

fn is_capture_tool_window(hwnd: HWND) -> bool {
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid != 0 && is_capture_tool(&crate::active_window::process_stem(pid))
}

fn is_real_app_window(win: &WindowCandidate) -> bool {
    if win.hwnd == 0 || win.is_own {
        return false;
    }
    if !win.visible || win.minimized || win.cloaked {
        return false;
    }
    if win.rect.right <= win.rect.left || win.rect.bottom <= win.rect.top {
        return false;
    }
    if is_shell_window_class(&win.class) || is_overlay_window_class(&win.class) {
        return false;
    }
    if is_overlay_ex_style(win.ex_style) {
        return false;
    }
    if is_overlay_process(&win.process) {
        return false;
    }
    true
}

fn rect_covers_bounds(rc: RECT, bounds: RECT) -> bool {
    rc.left <= bounds.left
        && rc.top <= bounds.top
        && rc.right >= bounds.right
        && rc.bottom >= bounds.bottom
}

fn rect_center_in_bounds(rc: RECT, bounds: RECT) -> bool {
    let x = rc.left + (rc.right - rc.left) / 2;
    let y = rc.top + (rc.bottom - rc.top) / 2;
    x >= bounds.left && x < bounds.right && y >= bounds.top && y < bounds.bottom
}

fn window_on_monitor(win: &WindowCandidate, bounds: RECT) -> bool {
    rect_covers_bounds(win.rect, bounds) || rect_center_in_bounds(win.rect, bounds)
}

/// A captioned window can use maximized geometry without setting WS_MAXIMIZE.
/// Its outer rectangle extends beyond each edge by up to the invisible resize frame.
fn has_maximized_frame(win: &WindowCandidate, bounds: RECT, dpi: u32) -> bool {
    let framed_caption = WS_CAPTION.0 | WS_THICKFRAME.0;
    let r = win.rect;
    if win.style & framed_caption != framed_caption
        || r.left >= bounds.left
        || r.top >= bounds.top
        || r.right <= bounds.right
        || r.bottom <= bounds.bottom
    {
        return false;
    }

    let (frame_x, frame_y) = unsafe {
        let padding = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        (
            GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + padding,
            GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + padding,
        )
    };
    r.left >= bounds.left - frame_x
        && r.top >= bounds.top - frame_y
        && r.right <= bounds.right + frame_x
        && r.bottom <= bounds.bottom + frame_y
}

/// A borderless fullscreen popup can be translated by the reserved AppBar band while retaining
/// the display's width and height. Also allow one physical pixel of rounding on its edges.
/// A maximized app with a caption or resize frame is never fullscreen, even when
/// `work == bounds` (taskbar hidden and no AppBar) causes its outer frame overhang to cover `bounds`.
fn window_covers_monitor(
    win: &WindowCandidate,
    bounds: RECT,
    dpi: u32,
    bar: Option<(BarEdge, RECT)>,
) -> bool {
    if is_ordinary_maximized(win.style) || has_maximized_frame(win, bounds, dpi) {
        return false;
    }
    if rect_covers_bounds(win.rect, bounds) {
        return true;
    }
    use windows::Win32::UI::WindowsAndMessaging::WS_POPUP;
    if win.style & WS_POPUP.0 == 0 || win.style & (WS_CAPTION.0 | WS_MAXIMIZE.0) != 0 {
        return false;
    }
    let covers_with_rounding = |r: RECT| {
        r.left <= bounds.left + 1 && r.top <= bounds.top + 1
            && r.right >= bounds.right - 1 && r.bottom >= bounds.bottom - 1
    };
    if covers_with_rounding(win.rect) {
        return true;
    }
    let Some((edge, bar)) = bar else { return false };
    let r = win.rect;
    let (dx, dy) = match edge {
        BarEdge::Top if r.top.abs_diff(bar.bottom) <= 1 => (0, bar.bottom - bounds.top),
        BarEdge::Bottom if r.bottom.abs_diff(bar.top) <= 1 => (0, bar.top - bounds.bottom),
        BarEdge::Left if r.left.abs_diff(bar.right) <= 1 => (bar.right - bounds.left, 0),
        BarEdge::Right if r.right.abs_diff(bar.left) <= 1 => (bar.left - bounds.right, 0),
        _ => return false,
    };
    covers_with_rounding(RECT {
        left: r.left - dx, top: r.top - dy, right: r.right - dx, bottom: r.bottom - dy,
    })
}

/// Decides which real application window governs `bounds` and whether that monitor is in
/// fullscreen. If `fg` is a real application window on this monitor, it decides; otherwise
/// (focus is elsewhere, or nothing useful is in front), the topmost real application window
/// on this monitor in top-to-bottom `z_order` decides.
fn decide_monitor_fullscreen(
    bounds: RECT,
    dpi: u32,
    bar: Option<(BarEdge, RECT)>,
    fg: Option<&WindowCandidate>,
    z_order: &[WindowCandidate],
) -> FullscreenDecision {
    if let Some(fg_win) = fg {
        if is_real_app_window(fg_win) && window_on_monitor(fg_win, bounds) {
            return FullscreenDecision {
                deciding_hwnd: fg_win.hwnd,
                fullscreen: window_covers_monitor(fg_win, bounds, dpi, bar),
            };
        }
    }

    for win in z_order {
        if is_real_app_window(win) && window_on_monitor(win, bounds) {
            return FullscreenDecision {
                deciding_hwnd: win.hwnd,
                fullscreen: window_covers_monitor(win, bounds, dpi, bar),
            };
        }
    }

    FullscreenDecision {
        deciding_hwnd: 0,
        fullscreen: false,
    }
}

/// Inspects a Win32 top-level window into a `WindowCandidate`, short-circuiting before
/// DWM/process queries whenever cheap checks already disqualify it.
/// Must never be called while holding `bars_lock()`.
fn inspect_window_candidate(
    target: HWND,
    own_hwnds: &HashSet<isize>,
    own_pid: u32,
) -> Option<WindowCandidate> {
    if target.0.is_null() {
        return None;
    }
    let raw = target.0 as isize;
    if own_hwnds.contains(&raw) {
        return None;
    }
    if !unsafe { IsWindowVisible(target).as_bool() } || unsafe { IsIconic(target).as_bool() } {
        return None;
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(target, &mut rect) }.is_err() {
        return None;
    }
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return None;
    }
    let ex_style = unsafe { GetWindowLongPtrW(target, GWL_EXSTYLE) } as u32;
    if is_overlay_ex_style(ex_style) {
        return None;
    }
    let class = window_class_name(target);
    if is_shell_window_class(&class) || is_overlay_window_class(&class) {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(target, Some(&mut pid));
    }
    if pid != 0 && pid == own_pid {
        return None;
    }
    if is_window_cloaked(target) {
        return None;
    }
    let process = if pid != 0 {
        crate::active_window::process_stem(pid)
    } else {
        String::new()
    };
    Some(WindowCandidate {
        hwnd: raw,
        is_own: false,
        visible: true,
        minimized: false,
        cloaked: false,
        rect,
        ex_style,
        style: unsafe { GetWindowLongPtrW(target, GWL_STYLE) } as u32,
        class,
        process,
    })
}

/// Enumerates top-level windows in top-to-bottom Win32 z-order until every monitor rect in
/// `bounds_list` has found its topmost qualifying real application window.
/// Must never be called while holding `bars_lock()`.
fn enumerate_top_windows_for_bounds(
    bounds_list: &[RECT],
    own_hwnds: &HashSet<isize>,
    own_pid: u32,
) -> Vec<WindowCandidate> {
    if bounds_list.is_empty() {
        return Vec::new();
    }

    struct EnumState<'a> {
        own_hwnds: &'a HashSet<isize>,
        own_pid: u32,
        bounds_list: &'a [RECT],
        resolved: Vec<bool>,
        candidates: Vec<WindowCandidate>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = &mut *(lparam.0 as *mut EnumState<'_>);
        let Some(cand) = inspect_window_candidate(hwnd, state.own_hwnds, state.own_pid) else {
            return BOOL(1);
        };
        if !is_real_app_window(&cand) {
            return BOOL(1);
        }
        let mut matched_any = false;
        for (i, &bounds) in state.bounds_list.iter().enumerate() {
            if !state.resolved[i] && window_on_monitor(&cand, bounds) {
                state.resolved[i] = true;
                matched_any = true;
            }
        }
        if matched_any {
            state.candidates.push(cand);
            if state.resolved.iter().all(|&done| done) {
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    let mut state = EnumState {
        own_hwnds,
        own_pid,
        bounds_list,
        resolved: vec![false; bounds_list.len()],
        candidates: Vec::with_capacity(bounds_list.len()),
    };
    let _ = unsafe { EnumWindows(Some(enum_proc), LPARAM(&mut state as *mut _ as isize)) };
    state.candidates
}

/// Explorer broadcasts ABN_FULLSCREENAPP to every registered AppBar regardless of monitor.
/// Decide whether an entering notification applies to THIS monitor's bar.
fn abn_entering_applies_to_bar(
    fg_covers_this: bool,
    fg_on_this: bool,
    fg_covers_any_other: bool,
) -> bool {
    fg_covers_this || (!fg_covers_any_other && fg_on_this)
}

fn abn_should_show(entering: bool, still_covered: bool) -> bool {
    !entering && !still_covered
}

/// A maximized app may draw its own title bar while keeping the native resize frame.
fn is_ordinary_maximized(style: u32) -> bool {
    style & WS_MAXIMIZE.0 != 0
        && (style & WS_CAPTION.0 == WS_CAPTION.0 || style & WS_THICKFRAME.0 != 0)
}

fn log_near_fullscreen_once(target: HWND, work: RECT, own_hwnds: &HashSet<isize>) {
    if target.0.is_null() || own_hwnds.contains(&(target.0 as isize)) {
        return;
    }
    if !unsafe { IsWindowVisible(target).as_bool() } || unsafe { IsIconic(target).as_bool() } {
        return;
    }
    let class = window_class_name(target);
    if is_shell_window_class(&class) || is_overlay_window_class(&class) {
        return;
    }
    if is_window_cloaked(target) {
        return;
    }
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(target, &mut rc) }.is_err() {
        return;
    }
    let covers_work = rc.left <= work.left
        && rc.top <= work.top
        && rc.right >= work.right
        && rc.bottom >= work.bottom;
    if !covers_work {
        return;
    }
    // An ordinary maximized window covers the work area too; it is not a near miss.
    let style = unsafe { GetWindowLongPtrW(target, GWL_STYLE) } as u32;
    if is_ordinary_maximized(style) {
        return;
    }
    let set = NEAR_FULLSCREEN_LOGGED.get_or_init(|| Mutex::new(HashSet::new()));
    let newly_logged = set
        .lock()
        .map(|mut g| g.insert(target.0 as isize))
        .unwrap_or(false);
    if newly_logged {
        logger::info(format!(
            "near-fullscreen not hidden: hwnd={:#x} class={class} style={style:#x} rect=({},{},{},{})",
            target.0 as usize, rc.left, rc.top, rc.right, rc.bottom
        ));
    }
}

struct MonitorFullscreenSnapshot {
    bar_hwnd: Option<isize>,
    bar: Option<(BarEdge, RECT)>,
    monitor_name: String,
    bounds: RECT,
    work: RECT,
    dpi: u32,
    fullscreen: bool,
}

/// Returns `true` if `raw` is any of Margin's own top-level windows (bars, tooltip, island, or
/// desktop widgets). Never holds `bars_lock()` while calling into other modules.
pub fn is_own_hwnd(raw: isize) -> bool {
    if raw == 0 {
        return false;
    }
    if HOST_HWND.load(Ordering::SeqCst) == raw
        || crate::island::hwnd() == raw
        || crate::bar::tooltip_hwnd() == raw
    {
        return true;
    }
    let is_bar = bars_lock()
        .lock()
        .map(|map| map.contains_key(&raw))
        .unwrap_or(false);
    is_bar
}

fn snapshot_monitors_for_fullscreen() -> (Vec<MonitorFullscreenSnapshot>, HashSet<isize>) {
    let (mut snaps, bar_monitors, mut own) = {
        let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        let own: HashSet<isize> = map.keys().copied().collect();
        let mut bar_monitors = HashSet::with_capacity(map.len());
        let snaps: Vec<MonitorFullscreenSnapshot> = map
            .values()
            .map(|e| {
                bar_monitors.insert(e.monitor_name.clone());
                MonitorFullscreenSnapshot {
                    bar_hwnd: Some(e.hwnd),
                    bar: e.registered_edge.zip(e.last_rect),
                    monitor_name: e.monitor_name.clone(),
                    bounds: e.bounds,
                    work: e.work,
                    dpi: e.dpi,
                    fullscreen: e.fullscreen,
                }
            })
            .collect();
        (snaps, bar_monitors, own)
    };
    {
        let tracked = monitor_fullscreen_lock()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        for (name, entry) in tracked.iter() {
            if !bar_monitors.contains(name) {
                snaps.push(MonitorFullscreenSnapshot {
                    bar_hwnd: None,
                    bar: None,
                    monitor_name: name.clone(),
                    bounds: entry.bounds,
                    work: entry.bounds,
                    dpi: entry.dpi,
                    fullscreen: entry.fullscreen,
                });
            }
        }
    }
    let host = HOST_HWND.load(Ordering::SeqCst);
    if host != 0 {
        own.insert(host);
    }
    let tip = crate::bar::tooltip_hwnd();
    if tip != 0 {
        own.insert(tip);
    }
    (snaps, own)
}

/// Foreground change, a move or resize of the foreground window, or a window lifecycle event:
/// the bars and the Dock re-check what covers them.
fn evaluate_foreground(hint: HWND, via: &'static str) {
    evaluate_foreground_bars(hint, via);
    crate::dock::on_windows_changed();
    crate::ui::visualizer::refresh();
}

/// Visible frame of the foreground app window (not Margin's own windows, the desktop, shell
/// surfaces or overlays), for the Dock's overlap test.
pub fn foreground_app_rect() -> Option<RECT> {
    let fg = unsafe { GetForegroundWindow() };
    let own_pid = unsafe { GetCurrentProcessId() };
    let cand = inspect_window_candidate(fg, &HashSet::new(), own_pid)?;
    if !is_real_app_window(&cand) {
        return None;
    }
    let mut frame = RECT::default();
    // The window rect includes invisible resize borders; the DWM frame is what the user sees.
    let ok = unsafe {
        DwmGetWindowAttribute(
            fg,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut frame as *mut RECT as *mut c_void,
            size_of::<RECT>() as u32,
        )
    };
    Some(if ok.is_ok() && frame.right > frame.left && frame.bottom > frame.top { frame } else { cand.rect })
}

fn evaluate_foreground_bars(hint: HWND, via: &'static str) {
    let (monitors, own_hwnds) = snapshot_monitors_for_fullscreen();

    let fg = unsafe { GetForegroundWindow() };
    let target = if !fg.0.is_null() { fg } else { hint };

    if !target.0.is_null() {
        // Explorer's helper window takes focus for a few ms during window switches; it says
        // nothing about what is on screen.
        if window_class_name(target) == "ApplicationManager_DesktopShellWindow" {
            if via == "foreground" {
                return;
            }
        } else {
            // Leave bars as they were, so snipping a fullscreen video does not bring them back.
            if is_capture_tool_window(target) {
                return;
            }

            if via == "foreground" {
                crate::active_window::on_foreground(target);
            } else {
                crate::active_window::verify_tracked_alive_or_sync(fg);
            }

            retarget_location_hook(target);
        }
    } else if via == "foreground" {
        crate::active_window::clear_active_app();
        let _ = crate::app::AppHandle.run_on_main_thread(|| crate::explorer_preview::foreground(Default::default()));
    } else {
        crate::active_window::verify_tracked_alive_or_sync(fg);
    }

    if monitors.is_empty() {
        retarget_top_window_watchers(&[]);
        crate::wallpaper::visibility_changed(Vec::new());
        return;
    }

    let own_pid = unsafe { GetCurrentProcessId() };
    let fg_candidate = if target.0.is_null() {
        None
    } else {
        inspect_window_candidate(target, &own_hwnds, own_pid)
    };

    let undecided_bounds: Vec<RECT> = monitors
        .iter()
        .filter(|mon| {
            !fg_candidate
                .as_ref()
                .is_some_and(|w| is_real_app_window(w) && window_on_monitor(w, mon.bounds))
        })
        .map(|mon| mon.bounds)
        .collect();

    let z_order = if undecided_bounds.is_empty() {
        Vec::new()
    } else {
        enumerate_top_windows_for_bounds(&undecided_bounds, &own_hwnds, own_pid)
    };

    let mut deciding_hwnds = Vec::with_capacity(monitors.len());
    let mut wallpaper_covered = Vec::new();
    let mut barless_fullscreen_changed = false;
    for mon in monitors {
        let decision = decide_monitor_fullscreen(
            mon.bounds, mon.dpi, mon.bar, fg_candidate.as_ref(), &z_order,
        );
        let decided_by_fg = decision.deciding_hwnd != 0
            && fg_candidate
                .as_ref()
                .is_some_and(|w| w.hwnd == decision.deciding_hwnd);
        let deciding_window = if decided_by_fg { fg_candidate.as_ref() }
            else { z_order.iter().find(|window| window.hwnd == decision.deciding_hwnd) };
        let maximized_frame = deciding_window
            .is_some_and(|window| has_maximized_frame(window, mon.bounds, mon.dpi));
        if maximized_frame || deciding_window.is_some_and(|window| window.style & WS_MAXIMIZE.0 != 0) {
            wallpaper_covered.push(mon.monitor_name.clone());
        }

        if let Some(bar_hwnd) = mon.bar_hwnd {
            if !decision.fullscreen && decided_by_fg && !maximized_frame {
                log_near_fullscreen_once(target, mon.work, &own_hwnds);
            }

            {
                let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
                if let Some(entry) = map.get_mut(&bar_hwnd) {
                    entry.deciding_hwnd = decision.deciding_hwnd;
                }
            }
            {
                let mut tracked = monitor_fullscreen_lock()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                tracked
                    .entry(mon.monitor_name.clone())
                    .and_modify(|e| {
                        e.bounds = mon.bounds;
                        e.dpi = mon.dpi;
                        e.deciding_hwnd = decision.deciding_hwnd;
                        e.fullscreen = decision.fullscreen;
                    })
                    .or_insert(TrackedMonitorFullscreen {
                        bounds: mon.bounds,
                        dpi: mon.dpi,
                        fullscreen: decision.fullscreen,
                        deciding_hwnd: decision.deciding_hwnd,
                    });
            }

            if decision.deciding_hwnd != 0 {
                deciding_hwnds.push(decision.deciding_hwnd);
            }

            if decision.fullscreen != mon.fullscreen {
                let subject = if decision.deciding_hwnd != 0 {
                    HWND(decision.deciding_hwnd as *mut c_void)
                } else {
                    target
                };
                let effective_via = if decided_by_fg { via } else { "zorder" };
                set_bar_fullscreen(
                    HWND(bar_hwnd as *mut c_void),
                    decision.fullscreen,
                    effective_via,
                    subject,
                );
            }
        } else {
            {
                let mut tracked = monitor_fullscreen_lock()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if let Some(entry) = tracked.get_mut(&mon.monitor_name) {
                    entry.deciding_hwnd = decision.deciding_hwnd;
                    entry.fullscreen = decision.fullscreen;
                }
            }

            if decision.deciding_hwnd != 0 {
                deciding_hwnds.push(decision.deciding_hwnd);
            }

            if decision.fullscreen != mon.fullscreen {
                barless_fullscreen_changed = true;
                let effective_via = if decided_by_fg { via } else { "zorder" };
                logger::info(format!(
                    "fullscreen={} monitor={} primary=false via={} hwnd={:#x}",
                    decision.fullscreen,
                    mon.monitor_name,
                    effective_via,
                    decision.deciding_hwnd as usize
                ));
            }
        }
    }

    retarget_top_window_watchers(&deciding_hwnds);
    crate::wallpaper::visibility_changed(wallpaper_covered);
    if barless_fullscreen_changed {
        crate::dock::on_windows_changed();
        crate::widgets::on_fullscreen_changed();
    }
    crate::dock::invalidate_covers_cache();
    evaluate_bar_smart_hide();
}

/// Evaluates Topbar `smart_hide` visibility across all active bars on the main UI thread.
pub fn evaluate_bar_smart_hide() {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }
    let payload = crate::config::current_payload();
    let mode = payload.config.dock.visibility;
    let slide_ms = payload.config.dock.speed.slide_ms();
    let monitors = monitor::enumerate_monitors();
    let fg_rect = foreground_app_rect();
    let cursor = crate::dock::cursor_position();
    let summoned = crate::overlay::target();
    let now = Instant::now();

    let island_mon = island_monitor_name();
    let island_hold = crate::island::has_open_popover_or_panel();
    let toast_open = crate::ui::panels::notifications::toast_expanded().is_some();
    let mut min_poll: Option<u32> = None;
    let mut actions: Vec<(HWND, bool, bool)> = Vec::new();
    let mut island_action: Option<(bool, bool)> = None;
    let mut island_preload = None;
    {
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        for entry in map.values_mut() {
            let Some(idx) = monitors.iter().position(|m| m.name == entry.monitor_name) else {
                continue;
            };
            let mon = &monitors[idx];
            let edge = entry
                .registered_edge
                .unwrap_or_else(|| payload.config.bar.effective_edge(&mon.name));
            let bar_rect = entry
                .last_rect
                .unwrap_or_else(|| propose_bar_rect(mon.bounds, edge, mon.bar_height_px()));
            let zones = bar_smart_hide_zones(&monitors, idx, bar_rect, edge);
            let smart = mode == DockVisibility::SmartHide;
            let overlapped = fg_rect.is_some_and(|r| crate::dock::overlaps_visibly(r, bar_rect))
                || (smart && crate::dock::any_window_covers_edge(mon.work, bar_rect, edge));
            let summoned_this = entry.fullscreen_reveal
                || summoned.as_deref() == Some(entry.monitor_name.as_str());
            let hosts_island = island_mon.as_deref() == Some(entry.monitor_name.as_str());
            let bar_popup_open = crate::bar::bar_has_open_popover(entry.hwnd, mon.bounds);
            let sample = crate::dock::Sample {
                mode,
                fullscreen: entry.fullscreen,
                overlapped,
                cursor,
                strip: zones.strip,
                hot: zones.hot,
                needs_dwell: zones.needs_dwell,
                was_shown: entry.smart_shown,
            };
            let decision = decide_monitor_bar_and_island_visibility(
                &mut entry.smart_hide,
                &sample,
                now,
                summoned_this,
                bar_popup_open,
                hosts_island,
                island_hold,
            );
            entry.smart_shown = decision.topbar_shown;
            if let Some(ms) = decision.poll_ms {
                min_poll = Some(min_poll.map_or(ms, |cur| cur.min(ms)));
            }
            let instant_fs_hide = entry.fullscreen && !summoned_this;
            actions.push((
                HWND(entry.hwnd as *mut c_void),
                decision.topbar_shown,
                instant_fs_hide,
            ));
            if hosts_island {
                island_action = Some((notification_holds_island(decision.island_shown, hosts_island,
                    entry.fullscreen, toast_open), instant_fs_hide));
                let in_strip = cursor.is_some_and(|pt| {
                    pt.x >= sample.strip.left && pt.x < sample.strip.right
                        && pt.y >= sample.strip.top && pt.y < sample.strip.bottom
                });
                if smart && !sample.fullscreen && !sample.was_shown && in_strip {
                    island_preload = Some(crate::island::compute_island_rect(mon));
                }
            }
        }
    }

    for (hwnd, shown, instant_fullscreen_hide) in actions {
        if instant_fullscreen_hide {
            crate::bar::hide_bar_window(hwnd);
        } else {
            crate::bar::set_bar_shown(hwnd, shown, slide_ms);
        }
    }
    crate::ui::comp_window::prepare_liquid_at_edge(
        HWND(crate::island::hwnd() as *mut c_void), island_preload,
    );
    if let Some((shown, instant_fullscreen_hide)) = island_action {
        crate::island::set_smart_hide_shown(shown, if instant_fullscreen_hide { 0 } else { slide_ms });
    }

    if let Some(host) = timer_host_hwnd() {
        let want = min_poll.unwrap_or(0);
        let prev = SMART_HIDE_POLL_MS.swap(want, Ordering::SeqCst);
        if want != prev {
            unsafe {
                if want > 0 {
                    let _ = SetTimer(host, SMART_HIDE_POLL_TIMER_ID, want, None);
                } else {
                    let _ = KillTimer(host, SMART_HIDE_POLL_TIMER_ID);
                }
            }
        }
    }
}

/// Applies `[dock] visibility` changes immediately: releases or re-registers AppBar reservations
/// and re-evaluates Topbar `smart_hide`.
pub fn apply_visibility_config(_visibility: DockVisibility) {
    let hwnds: Vec<isize> = {
        let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.keys().copied().collect()
    };
    for raw in hwnds {
        reposition_bar(HWND(raw as *mut c_void), true);
    }
    evaluate_bar_smart_hide();
}

unsafe extern "system" fn foreground_event_proc(
    _h_win_event_hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if event != EVENT_SYSTEM_FOREGROUND {
        return;
    }
    evaluate_foreground(hwnd, "foreground");
}

/// A fullscreen app that was already in front at startup raises no focus event.
pub fn check_foreground() {
    evaluate_foreground(HWND::default(), "foreground");
}

fn install_ctrl_c_handler() {
    unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> BOOL {
        crate::dock::restore_windows_taskbar();
        logger::info("Console control event received; removing AppBars");
        unregister_all();
        BOOL(0)
    }

    if let Err(e) = unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), true) } {
        logger::warn(format!("SetConsoleCtrlHandler failed: {e}"));
    }
}

fn handle_taskbar_created() {
    logger::info("TaskbarCreated received; re-registering all AppBars");
    crate::systray::explorer_restarted();
    let bars_to_restore: Vec<(isize, String)> = {
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.values_mut()
            .map(|entry| {
                entry.last_rect = None;
                entry.registered_edge = None;
                entry.registered = false;
                entry.fullscreen = false;
                entry.fullscreen_reveal = false;
                entry.deciding_hwnd = 0;
                (entry.hwnd, entry.monitor_name.clone())
            })
            .collect()
    };

    let had_barless_fullscreen = {
        let mut tracked = monitor_fullscreen_lock()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut any = false;
        for entry in tracked.values_mut() {
            if entry.fullscreen {
                any = true;
            }
            entry.fullscreen = false;
            entry.deciding_hwnd = 0;
        }
        any
    };

    let fg = unsafe { GetForegroundWindow() };
    let reserve = should_reserve_appbar(crate::config::current_payload().config.dock.visibility);
    if reserve {
        for (raw_hwnd, mon_name) in &bars_to_restore {
            let hwnd = HWND(*raw_hwnd as *mut c_void);
            let edge = crate::config::effective_edge(mon_name);
            ensure_appbar_registered(hwnd, edge);
        }
    }
    for (raw_hwnd, _) in &bars_to_restore {
        let hwnd = HWND(*raw_hwnd as *mut c_void);
        // A restarted shell will not send the matching "leaving fullscreen" notification.
        set_bar_fullscreen(hwnd, false, "shell-restart", fg);
    }

    if bars_to_restore.is_empty() {
        crate::island::set_suspended(false);
        crate::island::reposition();
    }
    if had_barless_fullscreen {
        crate::widgets::on_fullscreen_changed();
    }

    check_foreground();
    crate::widgets::on_shell_restarted();
    // The dock re-hooks the new taskbar process.
    crate::dock::on_display_changed();
}

fn handle_workarea_change() {
    let hwnds: Vec<isize> = {
        let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.keys().copied().collect()
    };

    for raw_hwnd in hwnds {
        reposition_bar(HWND(raw_hwnd as *mut c_void), false);
    }
    crate::island::reposition_if_moved();
    crate::widgets::on_display_or_workarea_changed();
    crate::dock::on_display_changed();
}

/// Global broadcast message handler installed on the permanent host window (the island).
unsafe extern "system" fn host_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    _dwrefdata: usize,
) -> LRESULT {
    let tb_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    if tb_msg != 0 && msg == tb_msg {
        handle_taskbar_created();
        return LRESULT(0);
    }

    match msg {
        WM_TIMER if wparam.0 == FULLSCREEN_RECHECK_TIMER_ID => {
            let _ = KillTimer(hwnd, FULLSCREEN_RECHECK_TIMER_ID);
            LOCATION_RECHECK_PENDING.store(false, Ordering::SeqCst);
            evaluate_foreground(HWND::default(), "location");
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == SMART_HIDE_POLL_TIMER_ID => {
            evaluate_bar_smart_hide();
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE => {
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            logger::info("WM_DISPLAYCHANGE received; scheduling monitor reconciliation");
            request_reconcile(ReconcileReason::DisplayChange);
            return res;
        }
        WM_SETTINGCHANGE => {
            if wparam.0 == SPI_SETWORKAREA.0 as usize {
                let res = DefSubclassProc(hwnd, msg, wparam, lparam);
                logger::info("WM_SETTINGCHANGE(SPI_SETWORKAREA) received; verifying AppBar positions");
                handle_workarea_change();
                return res;
            }
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, FULLSCREEN_RECHECK_TIMER_ID);
            let _ = KillTimer(hwnd, SMART_HIDE_POLL_TIMER_ID);
            LOCATION_RECHECK_PENDING.store(false, Ordering::SeqCst);
            SMART_HIDE_POLL_MS.store(0, Ordering::SeqCst);
            let _ = RemoveWindowSubclass(hwnd, Some(host_subclass_proc), uidsubclass);
        }
        _ => {}
    }

    DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// Per-bar AppBar message handler installed on each bar HWND.
unsafe extern "system" fn bar_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    _dwrefdata: usize,
) -> LRESULT {
    let cb_msg = CALLBACK_MSG.load(Ordering::Relaxed);

    if cb_msg != 0 && msg == cb_msg {
        match wparam.0 as u32 {
            ABN_POSCHANGED => {
                logger::info(format!(
                    "ABN_POSCHANGED received for HWND {:#x}; repositioning bar",
                    hwnd.0 as usize
                ));
                reposition_bar(hwnd, false);
            }
            ABN_FULLSCREENAPP => {
                let entering = lparam.0 != 0;
                let key = hwnd.0 as isize;
                let (monitors, own_hwnds) = snapshot_monitors_for_fullscreen();
                let Some(this_bar) = monitors.iter().find(|b| b.bar_hwnd == Some(key)) else {
                    return LRESULT(0);
                };

                let fg = GetForegroundWindow();
                if is_capture_tool_window(fg) {
                    logger::info("ABN_FULLSCREENAPP ignored: screen capture tool in front");
                    return LRESULT(0);
                }

                let own_pid = GetCurrentProcessId();
                let fg_cand = inspect_window_candidate(fg, &own_hwnds, own_pid);
                let fg_real = fg_cand.as_ref().filter(|w| is_real_app_window(w));
                // Explorer's entering notification can otherwise override the geometry decision.
                if entering
                    && fg_real.is_some_and(|w| has_maximized_frame(w, this_bar.bounds, this_bar.dpi))
                {
                    schedule_fullscreen_recheck();
                    return LRESULT(0);
                }
                let fg_covers_this = fg_real.is_some_and(|w| {
                    window_covers_monitor(w, this_bar.bounds, this_bar.dpi, this_bar.bar)
                });
                let fg_on_this =
                    fg_real.is_some_and(|w| window_on_monitor(w, this_bar.bounds));
                // Check all connected monitors (not only those hosting a bar) so a fullscreen app
                // on a barless secondary monitor does not hide the primary bar or Island.
                let fg_covers_any_other = fg_real.is_some_and(|w| {
                    monitor::enumerate_monitors().iter().any(|other| {
                        other.name != this_bar.monitor_name
                            && rect_covers_bounds(w.rect, other.bounds)
                    })
                });
                if entering {
                    if abn_entering_applies_to_bar(
                        fg_covers_this,
                        fg_on_this,
                        fg_covers_any_other,
                    ) {
                        if let Some(fg_win) = fg_real {
                            let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
                            if let Some(entry) = map.get_mut(&key) {
                                entry.deciding_hwnd = fg_win.hwnd;
                            }
                        }
                        if !this_bar.fullscreen {
                            set_bar_fullscreen(hwnd, true, "abn", fg);
                        }
                        if fg_real.is_some() {
                            refresh_top_window_watchers_from_bars();
                        }
                    } else if fg_covers_any_other {
                        schedule_fullscreen_recheck();
                    }
                } else if this_bar.fullscreen {
                    let z_order = if fg_on_this {
                        Vec::new()
                    } else {
                        enumerate_top_windows_for_bounds(&[this_bar.bounds], &own_hwnds, own_pid)
                    };
                    let decision = decide_monitor_fullscreen(
                        this_bar.bounds, this_bar.dpi, this_bar.bar, fg_cand.as_ref(), &z_order,
                    );
                    let still_covered = decision.fullscreen;
                    {
                        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
                        if let Some(entry) = map.get_mut(&key) {
                            entry.deciding_hwnd = decision.deciding_hwnd;
                        }
                    }
                    if abn_should_show(entering, still_covered) {
                        set_bar_fullscreen(hwnd, false, "abn", fg);
                    } else {
                        logger::info(format!(
                            "ABN_FULLSCREENAPP(false) ignored for HWND {:#x}: monitor still covered",
                            hwnd.0 as usize
                        ));
                    }
                    refresh_top_window_watchers_from_bars();
                } else if monitors.iter().any(|m| m.bar_hwnd.is_none() && m.fullscreen) {
                    schedule_fullscreen_recheck();
                }
            }
            other => {
                logger::info(format!("AppBar callback notification: {other}"));
            }
        }
        return LRESULT(0);
    }

    match msg {
        WM_WINDOWPOSCHANGING => {
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            clamp_bar_windowpos_changing(hwnd, lparam);
            return res;
        }
        WM_WINDOWPOSCHANGED => {
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            fix_bar_above_island_if_needed(hwnd);
            return res;
        }
        WM_DPICHANGED => {
            // Let the window update its own scale factor first, then enforce our AppBar rect.
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            logger::info(format!(
                "WM_DPICHANGED received for HWND {:#x}; repositioning bar for updated DPI",
                hwnd.0 as usize
            ));
            reposition_bar(hwnd, true);
            return res;
        }
        WM_NCDESTROY => {
            unregister_bar(hwnd);
            let _ = RemoveWindowSubclass(hwnd, Some(bar_subclass_proc), uidsubclass);
        }
        _ => {}
    }

    DefSubclassProc(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        abn_entering_applies_to_bar, abn_should_show, bars_lock, decide_monitor_fullscreen,
        filter_bar_monitors, finalize_bar_rect, is_capture_tool, is_cloak_window_event, is_foreground_window_move,
        is_ordinary_maximized, is_real_app_window, is_tracked_top_window_event,
        is_window_lifecycle_event, lookup_monitor_fullscreen, plan_bar_reconcile,
        plan_bar_reconcile_for_mode, primary_bar_rect, propose_bar_rect, skip_if_rect_unchanged,
        sync_tracked_monitors, BarAdd, BarEntry, BarMonitorsMode, BarMove, ExistingBar,
        FullscreenDecision, ReconcilePlan, TrackedMonitorFullscreen, WindowCandidate,
        EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE,
        EVENT_OBJECT_UNCLOAKED,
        EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND,
        WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT,
    };
    use crate::config::{BarConfig, BarEdge, MonitorBarOverride};
    use crate::monitor::MonitorInfo;
    use windows::Win32::Foundation::RECT;

    fn mon(name: &str, left: i32, top: i32, right: i32, bottom: i32, dpi: u32, is_primary: bool) -> MonitorInfo {
        MonitorInfo {
            name: name.to_string(),
            bounds: RECT { left, top, right, bottom },
            work: RECT { left, top, right, bottom: bottom - 48 },
            dpi,
            is_primary,
        }
    }

    #[test]
    fn bar_rect_math_for_all_four_edges() {
        let bounds = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let t = 38;

        // Top
        let proposed = propose_bar_rect(bounds, BarEdge::Top, t);
        assert_eq!(proposed, RECT { left: 0, top: 0, right: 1920, bottom: 38 });
        let queried = RECT { left: 0, top: 40, right: 1920, bottom: 38 };
        assert_eq!(
            finalize_bar_rect(queried, bounds, BarEdge::Top, t),
            (RECT { left: 0, top: 40, right: 1920, bottom: 78 }, false)
        );
        assert_eq!(
            finalize_bar_rect(RECT::default(), bounds, BarEdge::Top, t),
            (proposed, true)
        );

        // Bottom
        let proposed = propose_bar_rect(bounds, BarEdge::Bottom, t);
        assert_eq!(proposed, RECT { left: 0, top: 1042, right: 1920, bottom: 1080 });
        let queried = RECT { left: 0, top: 1042, right: 1920, bottom: 1032 };
        assert_eq!(
            finalize_bar_rect(queried, bounds, BarEdge::Bottom, t),
            (RECT { left: 0, top: 994, right: 1920, bottom: 1032 }, false)
        );
        assert_eq!(
            finalize_bar_rect(RECT::default(), bounds, BarEdge::Bottom, t),
            (proposed, true)
        );

        // Left
        let proposed = propose_bar_rect(bounds, BarEdge::Left, t);
        assert_eq!(proposed, RECT { left: 0, top: 0, right: 38, bottom: 1080 });
        let queried = RECT { left: 60, top: 0, right: 38, bottom: 1032 };
        assert_eq!(
            finalize_bar_rect(queried, bounds, BarEdge::Left, t),
            (RECT { left: 60, top: 0, right: 98, bottom: 1032 }, false)
        );
        assert_eq!(
            finalize_bar_rect(RECT::default(), bounds, BarEdge::Left, t),
            (proposed, true)
        );

        // Right
        let proposed = propose_bar_rect(bounds, BarEdge::Right, t);
        assert_eq!(proposed, RECT { left: 1882, top: 0, right: 1920, bottom: 1080 });
        let queried = RECT { left: 1882, top: 0, right: 1860, bottom: 1032 };
        assert_eq!(
            finalize_bar_rect(queried, bounds, BarEdge::Right, t),
            (RECT { left: 1822, top: 0, right: 1860, bottom: 1032 }, false)
        );
        assert_eq!(
            finalize_bar_rect(RECT::default(), bounds, BarEdge::Right, t),
            (proposed, true)
        );
    }

    #[test]
    fn bar_rect_math_with_negative_monitor_origin() {
        let bounds = RECT {
            left: -1920,
            top: -1080,
            right: 0,
            bottom: 0,
        };
        let t = 44;

        let top = propose_bar_rect(bounds, BarEdge::Top, t);
        assert_eq!(top, RECT { left: -1920, top: -1080, right: 0, bottom: -1036 });
        assert_eq!(
            finalize_bar_rect(
                RECT { left: -1920, top: -1040, right: 0, bottom: -1036 },
                bounds,
                BarEdge::Top,
                t,
            ),
            (RECT { left: -1920, top: -1040, right: 0, bottom: -996 }, false)
        );
        assert_eq!(finalize_bar_rect(RECT::default(), bounds, BarEdge::Top, t), (top, true));

        let bottom = propose_bar_rect(bounds, BarEdge::Bottom, t);
        assert_eq!(bottom, RECT { left: -1920, top: -44, right: 0, bottom: 0 });
        assert_eq!(
            finalize_bar_rect(
                RECT { left: -1920, top: -44, right: 0, bottom: -48 },
                bounds,
                BarEdge::Bottom,
                t,
            ),
            (RECT { left: -1920, top: -92, right: 0, bottom: -48 }, false)
        );
        assert_eq!(finalize_bar_rect(RECT::default(), bounds, BarEdge::Bottom, t), (bottom, true));

        let left = propose_bar_rect(bounds, BarEdge::Left, t);
        assert_eq!(left, RECT { left: -1920, top: -1080, right: -1876, bottom: 0 });
        assert_eq!(
            finalize_bar_rect(
                RECT { left: -1860, top: -1080, right: -1876, bottom: -48 },
                bounds,
                BarEdge::Left,
                t,
            ),
            (RECT { left: -1860, top: -1080, right: -1816, bottom: -48 }, false)
        );
        assert_eq!(finalize_bar_rect(RECT::default(), bounds, BarEdge::Left, t), (left, true));

        let right = propose_bar_rect(bounds, BarEdge::Right, t);
        assert_eq!(right, RECT { left: -44, top: -1080, right: 0, bottom: 0 });
        assert_eq!(
            finalize_bar_rect(
                RECT { left: -44, top: -1080, right: -60, bottom: -48 },
                bounds,
                BarEdge::Right,
                t,
            ),
            (RECT { left: -104, top: -1080, right: -60, bottom: -48 }, false)
        );
        assert_eq!(finalize_bar_rect(RECT::default(), bounds, BarEdge::Right, t), (right, true));
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    fn app_win(hwnd: isize, r: RECT, class: &str, process: &str) -> WindowCandidate {
        WindowCandidate {
            hwnd,
            is_own: false,
            visible: true,
            minimized: false,
            cloaked: false,
            rect: r,
            ex_style: 0,
            style: 0,
            class: class.to_string(),
            process: process.to_string(),
        }
    }

    #[test]
    fn fullscreen_popup_survives_appbar_offset_and_one_pixel_rounding() {
        use windows::Win32::UI::WindowsAndMessaging::{WS_MAXIMIZE, WS_POPUP};
        let bounds = rect(0, 0, 1920, 1080);
        let bar = Some((BarEdge::Top, rect(0, 0, 1920, 38)));
        let mut popup = app_win(1, rect(0, 38, 1920, 1117), "GameWindow", "game");
        popup.style = WS_POPUP.0;
        assert!(decide_monitor_fullscreen(bounds, 96, bar, Some(&popup), &[]).fullscreen);
        assert!(decide_monitor_fullscreen(bounds, 96, bar, None, std::slice::from_ref(&popup)).fullscreen);
        assert!(!decide_monitor_fullscreen(bounds, 96, None, Some(&popup), &[]).fullscreen);
        popup.rect = rect(0, 0, 1920, 1079);
        assert!(decide_monitor_fullscreen(bounds, 96, bar, Some(&popup), &[]).fullscreen);
        popup.rect = rect(0, 38, 1920, 1080);
        assert!(!decide_monitor_fullscreen(bounds, 96, bar, Some(&popup), &[]).fullscreen);
        popup.rect = rect(0, 38, 1920, 1117);
        popup.style |= WS_MAXIMIZE.0;
        assert!(!decide_monitor_fullscreen(bounds, 96, bar, Some(&popup), &[]).fullscreen);
    }

    #[test]
    fn secondary_monitor_resize_frame_overhang_is_maximized_with_or_without_flag() {
        let display2 = rect(0, 1080, 1920, 2160);
        let mut claude = app_win(
            0x20702, rect(-8, 1072, 1928, 2168), "Chrome_WidgetWin_1", "claude",
        );

        for dpi in [96, 120] {
            for style in [0x14c7_0000, 0x15c7_0000] {
                claude.style = style;
                let bar = Some((BarEdge::Top, rect(0, 1080, 1920, 1128)));
                assert!(!decide_monitor_fullscreen(display2, dpi, bar, Some(&claude), &[]).fullscreen);
                assert!(!decide_monitor_fullscreen(
                    display2, dpi, None, None, std::slice::from_ref(&claude),
                ).fullscreen);
            }
        }
    }

    #[test]
    fn secondary_monitor_fullscreen_preserves_borderless_and_captioned_cases() {
        let display2 = rect(0, 1080, 1920, 2160);
        let mut window = app_win(0x20703, display2, "Chrome_WidgetWin_1", "chrome");

        for (dpi, caption_height) in [(96, 23), (120, 29)] {
            let cases = [
                (0x1507_0000, display2, false), // ChatGPT: maximized, resizable, no caption.
                (0x9400_0000, display2, true), // Non-resizable borderless popup.
                (0x9400_0000, rect(-8, 1072, 1928, 2168), true), // Borderless overhang.
                (0x14c7_0000, rect(-8, 1072 - caption_height, 1928, 2168), true),
                (0x14c7_0000, display2, true),
                (0x15c7_0000, display2, false),
                (0x14c7_0000, rect(0, 1072, 1928, 2168), true), // Only three edges overhang.
                (0x14c3_0000, rect(-8, 1072, 1928, 2168), true), // No WS_THICKFRAME.
            ];
            for (style, rect, expected) in cases {
                window.style = style;
                window.rect = rect;
                assert_eq!(
                    decide_monitor_fullscreen(display2, dpi, None, Some(&window), &[]).fullscreen,
                    expected,
                    "dpi={dpi}, style={style:#x}, rect={rect:?}",
                );
            }
        }
    }

    #[test]
    fn secondary_monitor_top_overhang_uses_the_resize_frame_at_each_dpi() {
        use super::{GetSystemMetricsForDpi, SM_CXPADDEDBORDER, SM_CYSIZEFRAME};

        let display2 = rect(0, 1080, 1920, 2160);
        let mut claude = app_win(0x20702, display2, "Chrome_WidgetWin_1", "claude");
        claude.style = 0x14c7_0000;

        for dpi in [96, 120] {
            let frame_y = unsafe {
                GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)
                    + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
            };
            claude.rect = rect(-8, display2.top - frame_y, 1928, 2168);
            assert!(!decide_monitor_fullscreen(display2, dpi, None, Some(&claude), &[]).fullscreen);
            claude.rect.top -= 1;
            assert!(decide_monitor_fullscreen(display2, dpi, None, Some(&claude), &[]).fullscreen);
        }
    }

    #[test]
    fn two_monitor_fullscreen_sequence_re_hides_when_covering_terminal_leaves() {
        let primary = rect(0, 0, 1920, 1080);
        let secondary = rect(1920, 0, 3840, 1080);

        // Real overlays present at the top of z-order covering the entire primary monitor.
        let handwriting = WindowCandidate {
            ex_style: 0x0a08_00a8, // topmost | tool | transparent | layered | composited | noactivate
            ..app_win(0x10, primary, "ShellHandwritingCanvas_1234", "TextInputHost")
        };
        let core_uncloaked = app_win(0x11, primary, "Windows.UI.Core.CoreWindow", "SearchHost");
        let core_cloaked = WindowCandidate {
            cloaked: true,
            ..app_win(0x12, primary, "Windows.UI.Core.CoreWindow", "ShellExperienceHost")
        };
        let margin_bar = WindowCandidate {
            is_own: true,
            ex_style: WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0,
            ..app_win(0x13, rect(0, 0, 1920, 38), "WRY_WINDOW", "margin-core")
        };

        let browser_fs = app_win(0x100, primary, "Chrome_WidgetWin_1", "chrome");
        let terminal = app_win(
            0x200,
            rect(200, 120, 1200, 820),
            "CASCADIA_HOSTING_WINDOW_CLASS",
            "WindowsTerminal",
        );
        let secondary_app = app_win(0x300, rect(2020, 80, 3600, 980), "Chrome_WidgetWin_1", "code");

        // 1. Browser in fullscreen video on primary: hidden.
        let z1 = vec![
            handwriting.clone(),
            core_uncloaked.clone(),
            core_cloaked.clone(),
            margin_bar.clone(),
            browser_fs.clone(),
        ];
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, Some(&browser_fs), &z1),
            FullscreenDecision {
                deciding_hwnd: browser_fs.hwnd,
                fullscreen: true,
            }
        );

        // 2. Normal windowed terminal takes focus on primary: shown.
        let z2 = vec![
            handwriting.clone(),
            core_uncloaked.clone(),
            core_cloaked.clone(),
            margin_bar.clone(),
            terminal.clone(),
            browser_fs.clone(),
        ];
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, Some(&terminal), &z2),
            FullscreenDecision {
                deciding_hwnd: terminal.hwnd,
                fullscreen: false,
            }
        );

        // 3a. Focus moves to secondary while terminal is still open on primary: bar stays shown.
        let z3a = vec![
            handwriting.clone(),
            core_uncloaked.clone(),
            core_cloaked.clone(),
            margin_bar.clone(),
            secondary_app.clone(),
            terminal.clone(),
            browser_fs.clone(),
        ];
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, Some(&secondary_app), &z3a),
            FullscreenDecision {
                deciding_hwnd: terminal.hwnd,
                fullscreen: false,
            }
        );
        assert_eq!(
            decide_monitor_fullscreen(secondary, 96, None, Some(&secondary_app), &z3a),
            FullscreenDecision {
                deciding_hwnd: secondary_app.hwnd,
                fullscreen: false,
            }
        );

        // 3b. Terminal closes while focus stays on secondary: fullscreen video is now topmost on primary -> hidden.
        let z3b = vec![
            handwriting.clone(),
            core_uncloaked.clone(),
            core_cloaked.clone(),
            margin_bar.clone(),
            secondary_app.clone(),
            browser_fs.clone(),
        ];
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, Some(&secondary_app), &z3b),
            FullscreenDecision {
                deciding_hwnd: browser_fs.hwnd,
                fullscreen: true,
            }
        );

        // 3c. Terminal is minimized instead of closed while focus stays on secondary -> hidden.
        let terminal_min = WindowCandidate {
            minimized: true,
            ..terminal.clone()
        };
        let z3c = vec![
            handwriting.clone(),
            core_uncloaked.clone(),
            margin_bar.clone(),
            secondary_app.clone(),
            terminal_min,
            browser_fs.clone(),
        ];
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, Some(&secondary_app), &z3c),
            FullscreenDecision {
                deciding_hwnd: browser_fs.hwnd,
                fullscreen: true,
            }
        );

        // 3d. Terminal is moved to secondary while focus stays on secondary -> hidden on primary.
        let terminal_on_sec = WindowCandidate {
            rect: rect(2100, 120, 3100, 820),
            ..terminal
        };
        let z3d = vec![
            handwriting.clone(),
            core_uncloaked.clone(),
            margin_bar.clone(),
            secondary_app.clone(),
            terminal_on_sec,
            browser_fs.clone(),
        ];
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, Some(&secondary_app), &z3d),
            FullscreenDecision {
                deciding_hwnd: browser_fs.hwnd,
                fullscreen: true,
            }
        );

        // 4. Browser exits fullscreen while focus remains on secondary -> bar shown again.
        let browser_windowed = WindowCandidate {
            rect: rect(100, 60, 1600, 960),
            ..browser_fs
        };
        let z4 = vec![
            handwriting,
            core_uncloaked,
            margin_bar,
            secondary_app.clone(),
            browser_windowed.clone(),
        ];
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, Some(&secondary_app), &z4),
            FullscreenDecision {
                deciding_hwnd: browser_windowed.hwnd,
                fullscreen: false,
            }
        );
    }

    #[test]
    fn overlays_shell_and_hidden_windows_never_count_either_way() {
        let primary = rect(0, 0, 1920, 1080);
        let small = rect(20, 20, 260, 100);
        let normal_term = app_win(
            0x200,
            rect(150, 100, 1100, 800),
            "CASCADIA_HOSTING_WINDOW_CLASS",
            "WindowsTerminal",
        );
        let video_fs = app_win(0x300, primary, "Chrome_WidgetWin_1", "chrome");

        let overlays_full: Vec<WindowCandidate> = vec![
            WindowCandidate {
                ex_style: 0x0a08_00a8,
                ..app_win(0x1, primary, "ShellHandwritingCanvas0001", "TextInputHost")
            },
            app_win(0x2, primary, "Windows.UI.Core.CoreWindow", "SearchHost"),
            WindowCandidate {
                cloaked: true,
                ..app_win(0x3, primary, "Windows.UI.Core.CoreWindow", "StartMenuExperienceHost")
            },
            WindowCandidate {
                ex_style: WS_EX_TOPMOST.0 | WS_EX_TRANSPARENT.0 | WS_EX_TOOLWINDOW.0,
                ..app_win(0x4, primary, "HudOverlay", "fpshud")
            },
            WindowCandidate {
                ex_style: WS_EX_TOPMOST.0 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_APPWINDOW.0,
                ..app_win(0x5, primary, "GameHud", "someoverlay")
            },
            WindowCandidate {
                ex_style: WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0,
                ..app_win(0x6, primary, "OsdWindow", "osd")
            },
            app_win(0x7, primary, "CEF-OSC-WIDGET", "NVIDIA Share"),
            app_win(0x8, primary, "ApplicationFrameWindow", "GameBar"),
            app_win(0x9, primary, "CaptureWindow", "ScreenClippingHost"),
            app_win(0xa, primary, "Progman", "explorer"),
            app_win(0xb, primary, "WorkerW", "explorer"),
            app_win(0xc, primary, "Shell_TrayWnd", "explorer"),
            WindowCandidate {
                visible: false,
                ..app_win(0xd, primary, "HiddenApp", "app")
            },
            WindowCandidate {
                cloaked: true,
                ..app_win(0xe, primary, "CloakedApp", "app")
            },
            WindowCandidate {
                is_own: true,
                ..app_win(0xf, primary, "MarginOverlay", "margin-core")
            },
        ];

        for ov in &overlays_full {
            assert!(!is_real_app_window(ov), "overlay/non-real must be skipped: {ov:?}");
        }

        // Fullscreen-sized overlays over empty desktop -> NOT fullscreen.
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, None, &overlays_full),
            FullscreenDecision {
                deciding_hwnd: 0,
                fullscreen: false,
            }
        );

        // Fullscreen-sized overlays over a normal window (even if an overlay is foreground) -> NOT fullscreen.
        let mut with_term = overlays_full.clone();
        with_term.push(normal_term.clone());
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, Some(&overlays_full[0]), &with_term),
            FullscreenDecision {
                deciding_hwnd: normal_term.hwnd,
                fullscreen: false,
            }
        );

        // Small overlays above a fullscreen video (including as foreground) -> STILL fullscreen.
        let mut small_overlays_over_fs: Vec<WindowCandidate> = overlays_full
            .iter()
            .map(|ov| WindowCandidate {
                rect: small,
                ..ov.clone()
            })
            .collect();
        small_overlays_over_fs.push(video_fs.clone());
        assert_eq!(
            decide_monitor_fullscreen(
                primary, 96, None,
                Some(&small_overlays_over_fs[3]),
                &small_overlays_over_fs,
            ),
            FullscreenDecision {
                deciding_hwnd: video_fs.hwnd,
                fullscreen: true,
            }
        );
    }

    #[test]
    fn real_topmost_maximized_uwp_spanning_and_neighbor_bleed_behave_accurately() {
        let primary = rect(0, 0, 1920, 1080);
        let secondary = rect(1920, 0, 3840, 1080);

        // Borderless fullscreen game with WS_EX_TOPMOST (not transparent/tool/noactivate) counts.
        let topmost_fs = WindowCandidate {
            ex_style: WS_EX_TOPMOST.0 | WS_EX_APPWINDOW.0,
            ..app_win(0x401, primary, "UnityWndClass", "game")
        };
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, None, std::slice::from_ref(&topmost_fs)),
            FullscreenDecision {
                deciding_hwnd: topmost_fs.hwnd,
                fullscreen: true,
            }
        );

        // Real always-on-top app above fullscreen video counts as non-fullscreen when focus is elsewhere.
        let ontop_term = WindowCandidate {
            ex_style: WS_EX_TOPMOST.0,
            ..app_win(0x402, rect(100, 100, 900, 700), "CASCADIA_HOSTING_WINDOW_CLASS", "WindowsTerminal")
        };
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, None, &[ontop_term.clone(), topmost_fs.clone()]),
            FullscreenDecision {
                deciding_hwnd: ontop_term.hwnd,
                fullscreen: false,
            }
        );

        // Ordinary maximized window fits inside work area (below top AppBar) -> real app, not fullscreen.
        let maximized = app_win(0x403, rect(-8, 30, 1928, 1040), "Chrome_WidgetWin_1", "chrome");
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, Some(&maximized), &[maximized.clone(), topmost_fs.clone()]),
            FullscreenDecision {
                deciding_hwnd: maximized.hwnd,
                fullscreen: false,
            }
        );

        // Real UWP app (ApplicationFrameWindow) counts.
        let uwp = app_win(0x404, primary, "ApplicationFrameWindow", "ApplicationFrameHost");
        assert_eq!(
            decide_monitor_fullscreen(primary, 96, None, Some(&uwp), std::slice::from_ref(&uwp)),
            FullscreenDecision {
                deciding_hwnd: uwp.hwnd,
                fullscreen: true,
            }
        );

        // Multi-monitor spanning fullscreen covers both monitors.
        let spanning = app_win(0x405, rect(0, 0, 3840, 1080), "SDL_app", "sim");
        assert!(decide_monitor_fullscreen(primary, 96, None, Some(&spanning), std::slice::from_ref(&spanning)).fullscreen);
        assert!(decide_monitor_fullscreen(secondary, 96, None, Some(&spanning), std::slice::from_ref(&spanning)).fullscreen);

        // Maximized window on secondary whose 8px DWM frame bleeds into primary does NOT affect primary.
        let sec_max_bleed = app_win(0x406, rect(1912, -8, 3848, 1040), "Chrome_WidgetWin_1", "chrome");
        assert_eq!(
            decide_monitor_fullscreen(
                primary, 96, None,
                Some(&sec_max_bleed),
                &[sec_max_bleed.clone(), topmost_fs.clone()],
            ),
            FullscreenDecision {
                deciding_hwnd: topmost_fs.hwnd,
                fullscreen: true,
            }
        );
    }

    #[test]
    fn lifecycle_and_top_window_event_filters_match_only_relevant_window_events() {
        assert!(is_window_lifecycle_event(EVENT_SYSTEM_MOVESIZEEND, 0, 0, 0x100));
        assert!(is_window_lifecycle_event(EVENT_SYSTEM_MINIMIZESTART, 0, 0, 0x100));
        assert!(is_window_lifecycle_event(EVENT_SYSTEM_MINIMIZEEND, 0, 0, 0x100));
        assert!(!is_window_lifecycle_event(EVENT_SYSTEM_MOVESIZEEND, -9, 0, 0x100));
        assert!(!is_window_lifecycle_event(EVENT_SYSTEM_MOVESIZEEND, 0, 1, 0x100));
        assert!(!is_window_lifecycle_event(EVENT_SYSTEM_MOVESIZEEND, 0, 0, 0));

        let tracked = |h: isize| h == 0x200;
        assert!(is_tracked_top_window_event(EVENT_OBJECT_DESTROY, 0, 0, 0x200, tracked));
        assert!(is_tracked_top_window_event(EVENT_OBJECT_HIDE, 0, 0, 0x200, tracked));
        assert!(is_tracked_top_window_event(EVENT_OBJECT_LOCATIONCHANGE, 0, 0, 0x200, tracked));
        assert!(is_tracked_top_window_event(EVENT_OBJECT_CLOAKED, 0, 0, 0x200, tracked));
        // Untracked HWND, non-window object, child element, or EVENT_OBJECT_SHOW (0x8002) ignored.
        assert!(!is_tracked_top_window_event(EVENT_OBJECT_DESTROY, 0, 0, 0x300, tracked));
        assert!(!is_tracked_top_window_event(EVENT_OBJECT_DESTROY, -9, 0, 0x200, tracked));
        assert!(!is_tracked_top_window_event(EVENT_OBJECT_DESTROY, 0, 2, 0x200, tracked));
        assert!(!is_tracked_top_window_event(0x8002, 0, 0, 0x200, tracked));

        assert!(is_cloak_window_event(EVENT_OBJECT_CLOAKED, 0, 0, 0x200));
        assert!(is_cloak_window_event(EVENT_OBJECT_UNCLOAKED, 0, 0, 0x200));
        assert!(!is_cloak_window_event(EVENT_OBJECT_CLOAKED, 0, 0, 0));
        assert!(!is_cloak_window_event(EVENT_OBJECT_CLOAKED, -9, 0, 0x200));
        assert!(!is_cloak_window_event(EVENT_OBJECT_CLOAKED, 0, 1, 0x200));
        assert!(!is_cloak_window_event(EVENT_OBJECT_HIDE, 0, 0, 0x200));
    }

    #[test]
    fn abn_entering_targets_only_affected_monitor() {
        // Fullscreen window covers THIS monitor -> hide
        assert!(abn_entering_applies_to_bar(true, true, false));
        // Multi-monitor spanning fullscreen covers both THIS and OTHER -> hide
        assert!(abn_entering_applies_to_bar(true, false, true));
        // Fullscreen window covers OTHER monitor only -> do NOT hide THIS bar
        assert!(!abn_entering_applies_to_bar(false, false, true));
        assert!(!abn_entering_applies_to_bar(false, true, true));
        // Exclusive fullscreen whose rect didn't cover bounds yet, but foreground is on THIS monitor -> hide
        assert!(abn_entering_applies_to_bar(false, true, false));
        // Foreground is on another monitor and doesn't cover this one -> do NOT hide
        assert!(!abn_entering_applies_to_bar(false, false, false));
    }

    #[test]
    fn capture_tool_matches_by_process_name_ignoring_case() {
        assert!(is_capture_tool("ScreenClippingHost"));
        assert!(is_capture_tool("screenclippinghost"));
        assert!(!is_capture_tool("explorer"));
        assert!(!is_capture_tool("ScreenClippingHostX"));
        assert!(!is_capture_tool(""));
    }

    #[test]
    fn captioned_and_resizable_maximized_windows_are_ordinary() {
        assert!(is_ordinary_maximized(0x15CF0000));
        assert!(is_ordinary_maximized(0x15070000));
        assert!(!is_ordinary_maximized(0x95000000));
        assert!(!is_ordinary_maximized(0x14CF0000));
    }

    #[test]
    fn location_filter_only_matches_foreground_window_moves() {
        assert!(is_foreground_window_move(0, 0, 0x100, 0x100));
        assert!(!is_foreground_window_move(-9, 0, 0x100, 0x100));
        assert!(!is_foreground_window_move(0, 3, 0x100, 0x100));
        assert!(!is_foreground_window_move(0, 0, 0x100, 0x200));
    }

    #[test]
    fn abn_should_show_only_when_leaving_and_foreground_not_covering() {
        assert!(abn_should_show(false, false));
        assert!(!abn_should_show(false, true));
        assert!(!abn_should_show(true, false));
        assert!(!abn_should_show(true, true));
    }

    #[test]
    fn sync_tracked_monitors_preserves_fullscreen_updates_bounds_and_drops_unplugged() {
        let mut tracked = std::collections::HashMap::<String, TrackedMonitorFullscreen>::new();
        let m1 = mon("DISPLAY1", 0, 0, 1920, 1080, 96, true);
        let m2 = mon("DISPLAY2", 1920, 0, 3840, 1080, 144, false);

        assert!(!sync_tracked_monitors(&mut tracked, &[m1.clone(), m2.clone()]));
        assert_eq!(lookup_monitor_fullscreen(&tracked, "DISPLAY1"), Some(false));
        assert_eq!(lookup_monitor_fullscreen(&tracked, "DISPLAY2"), Some(false));
        assert_eq!(lookup_monitor_fullscreen(&tracked, ""), Some(false));
        assert_eq!(lookup_monitor_fullscreen(&tracked, "UNKNOWN"), None);

        // Simulate fullscreen on DISPLAY2 (barless secondary) and bounds change on DISPLAY1.
        tracked.get_mut("DISPLAY2").unwrap().fullscreen = true;
        tracked.get_mut("DISPLAY2").unwrap().deciding_hwnd = 0x5555;
        let m1_resized = mon("DISPLAY1", 0, 0, 2560, 1440, 120, true);
        let m3 = mon("DISPLAY3", -1920, 0, 0, 1080, 96, false);

        assert!(!sync_tracked_monitors(
            &mut tracked,
            &[m1_resized.clone(), m2.clone(), m3.clone()]
        ));
        assert_eq!(tracked["DISPLAY1"].bounds, m1_resized.bounds);
        assert_eq!(tracked["DISPLAY1"].dpi, m1_resized.dpi);
        assert_eq!(lookup_monitor_fullscreen(&tracked, "DISPLAY2"), Some(true));
        assert_eq!(tracked["DISPLAY2"].deciding_hwnd, 0x5555);
        assert_eq!(lookup_monitor_fullscreen(&tracked, "DISPLAY3"), Some(false));

        // Unplugging a fullscreen monitor removes it and reports `removed_fullscreen = true`.
        assert!(sync_tracked_monitors(&mut tracked, &[m1_resized, m3]));
        assert_eq!(lookup_monitor_fullscreen(&tracked, "DISPLAY2"), None);
    }

    #[test]
    fn unchanged_reposition_releases_bars_lock_before_callback() {
        let rc = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 38,
        };
        {
            let mut map = bars_lock().lock().unwrap();
            map.insert(
                0x1234,
                BarEntry {
                    label: "bar-DISPLAY1-1".to_string(),
                    monitor_name: "DISPLAY1".to_string(),
                    hwnd: 0x1234,
                    is_primary: true,
                    bounds: RECT { left: 0, top: 0, right: 1920, bottom: 1080 },
                    work: RECT { left: 0, top: 38, right: 1920, bottom: 1032 },
                    dpi: 96,
                    logical_height: 38,
                    registered: true,
                    registered_edge: Some(BarEdge::Top),
                    last_rect: Some(rc),
                    repositioning: true,
                    fullscreen_reveal: false,
                    fullscreen: false,
                    deciding_hwnd: 0,
                    smart_hide: crate::dock::AutoHide::default(),
                    smart_shown: true,
                },
            );
        }

        let mut was_unlocked = false;
        let mut observed = None;
        let skipped = skip_if_rect_unchanged(
            false,
            false,
            Some(rc),
            rc,
            || Some(rc),
            || {
                was_unlocked = bars_lock().try_lock().is_ok();
                if was_unlocked {
                    observed = primary_bar_rect();
                }
            },
        );

        bars_lock().lock().unwrap().remove(&0x1234);

        assert!(skipped);
        assert!(
            was_unlocked,
            "BARS lock must be released before calling into other modules"
        );
        assert_eq!(observed, Some(rc));
    }

    #[test]
    fn filter_bar_monitors_selects_primary_secondary_or_both() {
        let m1 = mon("DISPLAY1", 0, 0, 1920, 1080, 96, true);
        let m2 = mon("DISPLAY2", 1920, 0, 3840, 1080, 144, false);
        let m3 = mon("DISPLAY3", -1920, 0, 0, 1080, 120, false);
        let all = [m1.clone(), m2.clone(), m3.clone()];

        assert_eq!(filter_bar_monitors(&all, BarMonitorsMode::Primary), vec![m1.clone()]);
        assert_eq!(
            filter_bar_monitors(&all, BarMonitorsMode::Secondary),
            vec![m2.clone(), m3.clone()]
        );
        assert_eq!(filter_bar_monitors(&all, BarMonitorsMode::Both), all.to_vec());

        // Single monitor: secondary mode yields none.
        assert_eq!(filter_bar_monitors(std::slice::from_ref(&m1), BarMonitorsMode::Secondary), vec![m1.clone()]);
        // No monitors or no primary flag: primary mode yields none.
        assert!(filter_bar_monitors(&[], BarMonitorsMode::Primary).is_empty());
        assert!(filter_bar_monitors(std::slice::from_ref(&m2), BarMonitorsMode::Primary).is_empty());
    }

    #[test]
    fn reconcile_plan_targets_primary_only_and_handles_swaps_unplugs_and_overrides() {
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "DISPLAY2".to_string(),
            MonitorBarOverride {
                edge: Some(BarEdge::Left),
            },
        );
        overrides.insert(
            "DISPLAY9".to_string(),
            MonitorBarOverride {
                edge: Some(BarEdge::Right),
            },
        );
        let cfg = BarConfig {
            edge: BarEdge::Top,
            height: 38,
            monitor: overrides,
            ..BarConfig::default()
        };

        // 1. Startup with 2 monitors: ONLY primary DISPLAY1 gets a bar; secondary DISPLAY2 gets
        //    none, yet DISPLAY2's override is still matched as a connected monitor (only DISPLAY9
        //    is unmatched).
        let m1 = mon("DISPLAY1", 0, 0, 1920, 1080, 96, true);
        let m2 = mon("DISPLAY2", 1920, 0, 3840, 1080, 144, false);
        let plan = plan_bar_reconcile(&[], &[m1.clone(), m2.clone()], &cfg);
        assert_eq!(
            plan,
            ReconcilePlan {
                to_remove: vec![],
                to_add: vec![BarAdd {
                    monitor: m1.clone(),
                    edge: BarEdge::Top,
                }],
                to_move: vec![],
                unchanged: vec![],
                unmatched_overrides: vec!["DISPLAY9".to_string()],
            }
        );

        let existing_m1 = vec![ExistingBar {
            monitor_name: "DISPLAY1".to_string(),
            edge: BarEdge::Top,
            bounds: m1.bounds,
            dpi: 96,
            logical_height: 38,
            is_primary: true,
        }];

        // 2. Unplug secondary DISPLAY2, plug secondary DISPLAY3, change DISPLAY1 DPI 96 -> 120:
        //    no bar is added for DISPLAY3, DISPLAY1 moves for DPI change, DISPLAY2 override is now unmatched.
        let m1_dpi = mon("DISPLAY1", 0, 0, 1920, 1080, 120, true);
        let m3 = mon("DISPLAY3", -1920, 0, 0, 1080, 96, false);
        let plan = plan_bar_reconcile(&existing_m1, &[m1_dpi.clone(), m3], &cfg);
        assert!(plan.to_remove.is_empty());
        assert!(plan.to_add.is_empty());
        assert_eq!(
            plan.to_move,
            vec![BarMove {
                monitor: m1_dpi,
                edge: BarEdge::Top,
                edge_changed: false,
                primary_changed: false,
                geometry_changed: true,
            }]
        );
        assert!(plan.unchanged.is_empty());
        assert_eq!(plan.unmatched_overrides, vec!["DISPLAY2", "DISPLAY9"]);

        // 3. Hot reload default edge top -> bottom: primary DISPLAY1 moves, secondary DISPLAY2 stays barless.
        let mut cfg_bottom = cfg.clone();
        cfg_bottom.edge = BarEdge::Bottom;
        let plan = plan_bar_reconcile(&existing_m1, &[m1.clone(), m2.clone()], &cfg_bottom);
        assert!(plan.to_remove.is_empty());
        assert!(plan.to_add.is_empty());
        assert!(plan.unchanged.is_empty());
        assert_eq!(
            plan.to_move,
            vec![BarMove {
                monitor: m1.clone(),
                edge: BarEdge::Bottom,
                edge_changed: true,
                primary_changed: false,
                geometry_changed: false,
            }]
        );

        // 4. Primary swap: DISPLAY2 becomes primary (at 0,0), DISPLAY1 becomes secondary (at -1920,0).
        //    DISPLAY1's bar must be removed (ABM_REMOVE), DISPLAY2 gets a new bar with its
        //    existing [bar.monitor."DISPLAY2"] edge = "left" override.
        let m2_prim = mon("DISPLAY2", 0, 0, 1920, 1080, 144, true);
        let m1_sec = mon("DISPLAY1", -1920, 0, 0, 1080, 96, false);
        let plan = plan_bar_reconcile(&existing_m1, &[m2_prim.clone(), m1_sec.clone()], &cfg);
        assert_eq!(plan.to_remove, vec!["DISPLAY1"]);
        assert_eq!(
            plan.to_add,
            vec![BarAdd {
                monitor: m2_prim.clone(),
                edge: BarEdge::Left,
            }]
        );
        assert!(plan.to_move.is_empty());
        assert!(plan.unchanged.is_empty());
        assert_eq!(plan.unmatched_overrides, vec!["DISPLAY9"]);

        // 5. Stale secondary bar (e.g. from before mode change) is cleanly scheduled for removal.
        let stale_both = vec![
            existing_m1[0].clone(),
            ExistingBar {
                monitor_name: "DISPLAY2".to_string(),
                edge: BarEdge::Left,
                bounds: m2.bounds,
                dpi: 144,
                logical_height: 38,
                is_primary: false,
            },
        ];
        let plan = plan_bar_reconcile(&stale_both, &[m1.clone(), m2.clone()], &cfg);
        assert_eq!(plan.to_remove, vec!["DISPLAY2"]);
        assert!(plan.to_add.is_empty());
        assert!(plan.to_move.is_empty());
        assert_eq!(plan.unchanged, vec!["DISPLAY1"]);

        // 6. Future "both" mode remains a one-parameter change in plan_bar_reconcile_for_mode.
        let plan_both =
            plan_bar_reconcile_for_mode(&[], &[m1.clone(), m2.clone()], &cfg, BarMonitorsMode::Both);
        assert_eq!(
            plan_both.to_add,
            vec![
                BarAdd {
                    monitor: m1,
                    edge: BarEdge::Top,
                },
                BarAdd {
                    monitor: m2,
                    edge: BarEdge::Left,
                },
            ]
        );
    }

    #[test]
    fn bar_zorder_decision_covers_raises_demotions_fullscreen_and_no_loop() {
        use super::{
            decide_bar_zorder_action, BarZOrderAction, BarZOrderContext, HWND_BOTTOM,
            HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, SET_WINDOW_POS_FLAGS, SWP_HIDEWINDOW,
            SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW,
        };

        let base = BarZOrderContext {
            island_hwnd: 0x100,
            bar_hwnd: 0x200,
            island_shown_and_topmost: true,
            bar_is_topmost: true,
            bar_visible_or_showing: true,
            flags: SWP_NOACTIVATE | SWP_SHOWWINDOW,
            insert_after: HWND_TOPMOST.0 as isize,
        };

        // Raising bar via HWND_TOPMOST or HWND_TOP clamps below island.
        assert_eq!(
            decide_bar_zorder_action(&base, || false, || false),
            BarZOrderAction::InsertAfterIsland
        );
        let top = BarZOrderContext {
            insert_after: HWND_TOP.0 as isize,
            ..base
        };
        assert_eq!(
            decide_bar_zorder_action(&top, || false, || false),
            BarZOrderAction::InsertAfterIsland
        );

        // Already inserted after island -> no-op (prevents feedback loop).
        let after_island = BarZOrderContext {
            insert_after: 0x100,
            ..base
        };
        assert_eq!(
            decide_bar_zorder_action(&after_island, || true, || true),
            BarZOrderAction::Keep
        );

        // Demotions must never be overridden.
        for demote in [HWND_BOTTOM.0 as isize, HWND_NOTOPMOST.0 as isize] {
            let ctx = BarZOrderContext {
                insert_after: demote,
                ..base
            };
            assert_eq!(
                decide_bar_zorder_action(&ctx, || true, || true),
                BarZOrderAction::Keep
            );
        }

        // Specific HWND above island clamps; specific HWND below island stays untouched.
        let other = BarZOrderContext {
            insert_after: 0x300,
            ..base
        };
        assert_eq!(
            decide_bar_zorder_action(&other, || true, || false),
            BarZOrderAction::InsertAfterIsland
        );
        assert_eq!(
            decide_bar_zorder_action(&other, || false, || false),
            BarZOrderAction::Keep
        );

        // SWP_NOZORDER stays Keep when bar is already below island, self-heals if above.
        let no_z = BarZOrderContext {
            flags: SWP_NOACTIVATE | SWP_NOZORDER,
            ..base
        };
        assert_eq!(
            decide_bar_zorder_action(&no_z, || false, || false),
            BarZOrderAction::Keep
        );
        assert_eq!(
            decide_bar_zorder_action(&no_z, || false, || true),
            BarZOrderAction::InsertAfterIsland
        );

        // Hidden island (fullscreen), hiding bar, or non-topmost bar -> Keep.
        let island_hidden = BarZOrderContext {
            island_shown_and_topmost: false,
            ..base
        };
        assert_eq!(
            decide_bar_zorder_action(&island_hidden, || true, || true),
            BarZOrderAction::Keep
        );
        let bar_hiding = BarZOrderContext {
            bar_visible_or_showing: false,
            flags: SWP_NOACTIVATE | SWP_HIDEWINDOW,
            ..base
        };
        assert_eq!(
            decide_bar_zorder_action(&bar_hiding, || true, || true),
            BarZOrderAction::Keep
        );
        let bar_not_topmost = BarZOrderContext {
            bar_is_topmost: false,
            ..base
        };
        assert_eq!(
            decide_bar_zorder_action(&bar_not_topmost, || true, || true),
            BarZOrderAction::Keep
        );
        let same_hwnd = BarZOrderContext {
            bar_hwnd: 0x100,
            flags: SET_WINDOW_POS_FLAGS(0),
            ..base
        };
        assert_eq!(
            decide_bar_zorder_action(&same_hwnd, || true, || true),
            BarZOrderAction::Keep
        );
    }

    #[test]
    fn win32_island_stays_above_bars_across_raises_and_fullscreen_restore() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows::core::w;
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetForegroundWindow, IsWindowVisible, SetWindowPos,
            ShowWindow, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
            SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
            WM_WINDOWPOSCHANGING, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            WS_EX_TRANSPARENT, WS_POPUP,
        };

        use super::{
            bar_subclass_proc, ensure_bars_below_island, is_window_above, is_window_topmost,
            island_window_pos_params, APPBAR_SUBCLASS_ID, HOST_HWND,
        };

        const COUNT_SUBCLASS_ID: usize = 9001;
        static CHANGING_COUNT: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "system" fn count_changing_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
            uidsubclass: usize,
            _dwrefdata: usize,
        ) -> LRESULT {
            if msg == WM_WINDOWPOSCHANGING {
                CHANGING_COUNT.fetch_add(1, Ordering::SeqCst);
            }
            if msg == super::WM_NCDESTROY {
                let _ = RemoveWindowSubclass(hwnd, Some(count_changing_proc), uidsubclass);
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }

        fn create_dummy_topmost(visible: bool) -> HWND {
            let style = if visible {
                WS_POPUP | windows::Win32::UI::WindowsAndMessaging::WS_VISIBLE
            } else {
                WS_POPUP
            };
            unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                    w!("STATIC"),
                    w!("margin-zorder-test"),
                    style,
                    -32000,
                    -32000,
                    0,
                    0,
                    HWND::default(),
                    None,
                    None,
                    None,
                )
            }
            .expect("CreateWindowExW for dummy topmost window")
        }

        struct Cleanup {
            prev_host: isize,
            hwnds: Vec<HWND>,
            bar_keys: Vec<isize>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                HOST_HWND.store(self.prev_host, Ordering::SeqCst);
                {
                    let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
                    for k in &self.bar_keys {
                        map.remove(k);
                    }
                }
                for &h in &self.hwnds {
                    if !h.0.is_null() {
                        let _ = unsafe { DestroyWindow(h) };
                    }
                }
            }
        }

        let fg_before = unsafe { GetForegroundWindow() };

        // 1. Startup order: island created and shown BEFORE bars.
        let island = create_dummy_topmost(true);
        let bar1 = create_dummy_topmost(false);
        let bar2 = create_dummy_topmost(false);

        let prev_host = HOST_HWND.swap(island.0 as isize, Ordering::SeqCst);
        let _cleanup = Cleanup {
            prev_host,
            hwnds: vec![bar1, bar2, island],
            bar_keys: vec![bar1.0 as isize, bar2.0 as isize],
        };

        {
            let mut map = bars_lock().lock().unwrap();
            for (idx, &b) in [bar1, bar2].iter().enumerate() {
                map.insert(
                    b.0 as isize,
                    BarEntry {
                        label: format!("test-bar-{idx}"),
                        monitor_name: format!("TEST_DISPLAY_{idx}"),
                        hwnd: b.0 as isize,
                        is_primary: false,
                        bounds: RECT::default(),
                        work: RECT::default(),
                        dpi: 96,
                        logical_height: 38,
                        registered: false,
                        registered_edge: None,
                        last_rect: None,
                        repositioning: false,
                        fullscreen_reveal: false,
                        fullscreen: false,
                        deciding_hwnd: 0,
                        smart_hide: crate::dock::AutoHide::default(),
                        smart_shown: true,
                    },
                );
            }
        }

        // Install bar_subclass_proc (plus a WM_WINDOWPOSCHANGING counter on bar1).
        unsafe {
            assert!(
                SetWindowSubclass(bar1, Some(bar_subclass_proc), APPBAR_SUBCLASS_ID, 0).as_bool()
            );
            assert!(
                SetWindowSubclass(bar1, Some(count_changing_proc), COUNT_SUBCLASS_ID, 0).as_bool()
            );
            assert!(
                SetWindowSubclass(bar2, Some(bar_subclass_proc), APPBAR_SUBCLASS_ID, 0).as_bool()
            );
        }

        // 2. Showing both bars with HWND_TOPMOST keeps both strictly below island.
        unsafe {
            SetWindowPos(
                bar1,
                HWND_TOPMOST,
                -32000,
                -32000,
                1,
                1,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .unwrap();
            SetWindowPos(
                bar2,
                HWND_TOPMOST,
                -32000,
                -32000,
                1,
                1,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .unwrap();
        }
        assert!(is_window_above(island, bar1), "island must be above bar1 after show");
        assert!(is_window_above(island, bar2), "island must be above bar2 after show");
        assert!(is_window_topmost(bar1), "bar1 must stay topmost");
        assert!(is_window_topmost(bar2), "bar2 must stay topmost");

        // 3. Raising bar1 via HWND_TOPMOST / HWND_TOP / SWP_NOSENDCHANGING stays below island
        //    with no SetWindowPos feedback loop.
        CHANGING_COUNT.store(0, Ordering::SeqCst);
        unsafe {
            SetWindowPos(
                bar1,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert_eq!(
            CHANGING_COUNT.load(Ordering::SeqCst),
            1,
            "WM_WINDOWPOSCHANGING must not cause a SetWindowPos feedback loop"
        );
        assert!(is_window_above(island, bar1), "island must stay above bar1 after HWND_TOPMOST");

        unsafe {
            SetWindowPos(
                bar1,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert!(is_window_above(island, bar1), "island must stay above bar1 after HWND_TOP");

        unsafe {
            SetWindowPos(
                bar1,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOSENDCHANGING,
            )
            .unwrap();
        }
        assert!(
            is_window_above(island, bar1),
            "WM_WINDOWPOSCHANGED backstop must keep island above bar1 even with SWP_NOSENDCHANGING"
        );

        // 4. Demoting bar1 to non-topmost then re-promoting to HWND_TOPMOST restores topmost
        //    AND keeps bar1 below island.
        unsafe {
            SetWindowPos(
                bar1,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
            assert!(!is_window_topmost(bar1));
            SetWindowPos(
                bar1,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert!(is_window_topmost(bar1), "re-promoted bar1 must regain WS_EX_TOPMOST");
        assert!(
            is_window_above(island, bar1),
            "re-promoted bar1 must still sit below island"
        );

        // 5. Fullscreen hide & restore: hiding island keeps it hidden during fullscreen
        //    reposition; showing bar1 then restoring island puts island above both bars.
        unsafe {
            let _ = ShowWindow(island, SW_HIDE);
            let _ = ShowWindow(bar1, SW_HIDE);
            // Fullscreen reposition on island must NOT show it or touch z-order.
            let (fs_after, fs_flags) = island_window_pos_params(island, true);
            assert_eq!(fs_flags, SWP_NOACTIVATE | SWP_NOZORDER);
            SetWindowPos(island, fs_after, -32000, -32000, 1, 1, fs_flags).unwrap();
            assert!(!IsWindowVisible(island).as_bool(), "island must stay hidden in fullscreen");

            // Secondary bar2 raises while island is hidden.
            SetWindowPos(
                bar2,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
            // Alt+B raises an already-topmost bar over another topmost window while the
            // Island is suspended. Use bar2 as the covering window.
            super::raise_overlay(bar1);
            assert!(is_window_above(bar1, bar2));
            assert!(is_window_topmost(bar1));
            assert!(IsWindowVisible(bar1).as_bool());
            assert!(!IsWindowVisible(island).as_bool());

            // Island restores via island_window_pos_params (HWND_TOP when already topmost)
            // and immediately sits above both bars even before the backstop runs.
            let (restore_after, restore_flags) = island_window_pos_params(island, false);
            assert_eq!(restore_after, HWND_TOP);
            SetWindowPos(island, restore_after, -32000, -32000, 1, 1, restore_flags).unwrap();
            assert!(
                is_window_above(island, bar1) && is_window_above(island, bar2),
                "raising island with HWND_TOP must place it above both bars"
            );
            ensure_bars_below_island();
        }
        assert!(unsafe { IsWindowVisible(island).as_bool() }, "island must be visible after restore");
        assert!(is_window_topmost(island), "island must stay topmost after restore");
        assert!(
            is_window_above(island, bar1),
            "island must be above bar1 after fullscreen restore"
        );
        assert!(
            is_window_above(island, bar2),
            "island must be above bar2 after fullscreen restore"
        );

        // 6. Focus must never be stolen by any of the above z-order operations.
        let fg_after = unsafe { GetForegroundWindow() };
        assert_eq!(
            fg_after.0 as usize,
            fg_before.0 as usize,
            "z-order enforcement must never activate or steal focus"
        );
    }

    #[test]
    fn topbar_smart_hide_decision_covers_desktop_hover_dwell_alt_b_fullscreen_and_multi_monitor() {
        use std::time::{Duration, Instant};
        use windows::Win32::Foundation::POINT;
        use crate::config::DockVisibility;
        use crate::dock::{covers_dock, rects_overlap, AutoHide, Decision, Sample};

        let d1 = mon("DISPLAY1", 0, 0, 1920, 1080, 96, true);
        let d2 = mon("DISPLAY2", 0, -1080, 1920, 0, 96, false); // stacked above DISPLAY1
        let mons = [d1.clone(), d2.clone()];

        let bar1 = propose_bar_rect(d1.bounds, BarEdge::Top, 38);
        let bar2 = propose_bar_rect(d2.bounds, BarEdge::Top, 38);
        let z1 = super::bar_smart_hide_zones(&mons, 0, bar1, BarEdge::Top);
        let z2 = super::bar_smart_hide_zones(&mons, 1, bar2, BarEdge::Top);
        assert!(z1.needs_dwell, "DISPLAY1 shares its top edge with DISPLAY2 above it");
        assert!(!z2.needs_dwell, "DISPLAY2 has a free top edge");

        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);

        // 1. Desktop / Win+D (no covering window): shown, no polling.
        let mut ah1 = AutoHide::default();
        let mut s1 = Sample {
            mode: DockVisibility::SmartHide,
            fullscreen: false,
            overlapped: false,
            cursor: None,
            strip: z1.strip,
            hot: z1.hot,
            needs_dwell: z1.needs_dwell,
            was_shown: true,
        };
        assert_eq!(
            super::decide_bar_visibility(&mut ah1, &s1, ms(0), false, false),
            Decision { shown: true, poll_ms: None }
        );

        // 2. Coverage detection reusing Dock logic: maximized / top-snapped / overlapping foreground.
        let maximized = rect(0, 0, 1920, 1080);
        let top_snapped = rect(0, 0, 960, 540);
        let floating_clear = rect(400, 200, 1200, 800);
        let floating_overlap = rect(200, 10, 1000, 600);
        assert!(covers_dock(maximized, true, d1.work, bar1, BarEdge::Top));
        assert!(covers_dock(top_snapped, false, d1.work, bar1, BarEdge::Top));
        assert!(!covers_dock(floating_clear, false, d1.work, bar1, BarEdge::Top));
        assert!(!covers_dock(floating_overlap, false, d1.work, bar1, BarEdge::Top));
        assert!(rects_overlap(floating_overlap, bar1));

        // Covered on DISPLAY1 hides bar1; DISPLAY2 remains independent and shown.
        s1.overlapped = true;
        s1.was_shown = false;
        assert!(!super::decide_bar_visibility(&mut ah1, &s1, ms(0), false, false).shown);
        let mut ah2 = AutoHide::default();
        let mut s2 = Sample {
            mode: DockVisibility::SmartHide,
            fullscreen: false,
            overlapped: false,
            cursor: None,
            strip: z2.strip,
            hot: z2.hot,
            needs_dwell: z2.needs_dwell,
            was_shown: true,
        };
        assert!(super::decide_bar_visibility(&mut ah2, &s2, ms(0), false, false).shown);

        // 3. Stacked top edge dwell (~150ms) on DISPLAY1 vs instant reveal on free top edge DISPLAY2.
        s1.cursor = Some(POINT { x: 960, y: 2 });
        assert!(!super::decide_bar_visibility(&mut ah1, &s1, ms(0), false, false).shown);
        assert!(!super::decide_bar_visibility(&mut ah1, &s1, ms(100), false, false).shown);
        assert!(super::decide_bar_visibility(&mut ah1, &s1, ms(150), false, false).shown);
        // Hover-hold: moving into the bar hot zone keeps it shown; leaving hides it.
        s1.was_shown = true;
        s1.cursor = Some(POINT { x: 960, y: 30 });
        assert!(super::decide_bar_visibility(&mut ah1, &s1, ms(200), false, false).shown);
        s1.cursor = Some(POINT { x: 960, y: 200 });
        assert!(!super::decide_bar_visibility(&mut ah1, &s1, ms(250), false, false).shown);

        // Free top edge on DISPLAY2 reveals immediately.
        s2.overlapped = true;
        s2.was_shown = false;
        s2.cursor = Some(POINT { x: 960, y: -1080 });
        assert!(super::decide_bar_visibility(&mut ah2, &s2, ms(0), false, false).shown);

        // 4. Fullscreen hides even when cursor is at top edge; Alt+B overrides both smart_hide & fullscreen.
        s2.fullscreen = true;
        assert_eq!(
            super::decide_bar_visibility(&mut ah2, &s2, ms(10), false, false),
            Decision { shown: false, poll_ms: None }
        );
        assert_eq!(
            super::decide_bar_visibility(&mut ah2, &s2, ms(20), true, false),
            Decision { shown: true, poll_ms: None }
        );

        // 5. Open Zen Rail popover (chip or Expand) holds its own covered Topbar shown under
        //    smart_hide without affecting another monitor's covered Topbar, and releases on close;
        //    fullscreen still wins over popup_open.
        s1.fullscreen = false;
        s1.overlapped = true;
        s1.cursor = Some(POINT { x: 960, y: 300 });
        assert!(
            super::decide_bar_visibility(&mut ah1, &s1, ms(300), false, true).shown,
            "chip popover / Expand holds owning Topbar shown"
        );
        s2.fullscreen = false;
        s2.overlapped = true;
        s2.cursor = Some(POINT { x: 960, y: -500 });
        assert!(
            !super::decide_bar_visibility(&mut ah2, &s2, ms(300), false, false).shown,
            "second display without popover stays hidden"
        );
        assert!(
            !super::decide_bar_visibility(&mut ah1, &s1, ms(350), false, false).shown,
            "closing popover releases Topbar back to smart_hide"
        );
        s1.fullscreen = true;
        assert!(
            !super::decide_bar_visibility(&mut ah1, &s1, ms(400), false, true).shown,
            "fullscreen still hides Topbar"
        );

        // 6. always_show vs smart_hide AppBar reservation rule.
        assert!(super::should_reserve_appbar(DockVisibility::AlwaysShow));
        assert!(!super::should_reserve_appbar(DockVisibility::SmartHide));
    }

    #[test]
    fn bar_slide_motion_math_covers_all_edges_and_clamps() {
        use crate::bar::{bar_slide_translation, slide_offset};
        use crate::ui::{Point, Size};

        assert_eq!(slide_offset(0.0, false, 0.0), 0.0);
        assert_eq!(slide_offset(0.0, false, 0.5), 0.5);
        assert_eq!(slide_offset(0.0, false, 1.0), 1.0);
        assert_eq!(slide_offset(1.0, true, 1.0), 0.0);

        let sz = Size::new(1920.0, 38.0);
        assert_eq!(bar_slide_translation(BarEdge::Top, sz, 1.0), Point::new(0.0, -38.0));
        assert_eq!(bar_slide_translation(BarEdge::Bottom, sz, 1.0), Point::new(0.0, 38.0));
        let vert = Size::new(38.0, 1080.0);
        assert_eq!(bar_slide_translation(BarEdge::Left, vert, 1.0), Point::new(-38.0, 0.0));
        assert_eq!(bar_slide_translation(BarEdge::Right, vert, 1.0), Point::new(38.0, 0.0));
    }

    #[test]
    fn native_fixture_smart_hide_bar_shows_and_hides_without_stealing_focus() {
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowLongPtrW, IsWindowVisible, GWL_EXSTYLE};

        let mon_info = mon("DISPLAY_FIXTURE", -32000, -32000, -30080, -30920, 96, false);
        let payload = crate::config::ConfigPayload {
            config: crate::config::MarginConfig::default(),
            user_css: String::new(),
            error: None,
            revision: 1,
            primary_edge: BarEdge::Top,
        };
        let fg_before = unsafe { GetForegroundWindow() };
        let hwnd = crate::bar::create_bar_window(&mon_info, BarEdge::Top, &payload)
            .expect("create native bar fixture");
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        assert_ne!(ex & WS_EX_NOACTIVATE.0, 0, "Topbar must keep WS_EX_NOACTIVATE");

        crate::bar::set_bar_shown(hwnd, true, 0);
        assert!(unsafe { IsWindowVisible(hwnd).as_bool() }, "bar shown after set_bar_shown(true)");
        assert_eq!(
            unsafe { GetForegroundWindow() }.0 as usize,
            fg_before.0 as usize,
            "showing Topbar must not steal focus"
        );

        crate::bar::hide_bar_window(hwnd);
        assert!(!unsafe { IsWindowVisible(hwnd).as_bool() }, "bar hidden after hide_bar_window");
        crate::bar::destroy_bar_window(hwnd);
    }

    #[test]
    #[ignore = "opens a no-activate Island toast fixture on the attached primary display"]
    fn native_notification_toast_stays_on_primary_across_two_attached_displays() {
        use std::time::Instant;
        use super::{bar_smart_hide_zones, decide_monitor_bar_and_island_visibility, notification_holds_island};
        use crate::config::DockVisibility;
        use crate::island::{paint_notification_island, NotificationPaint};
        use crate::monitor;
        use crate::notification_feed::Entry;
        use crate::ui::{draw::Painter, panel::PanelId, surface::Graphics, tokens::Theme, Rect, Size};
        use crate::ui::window::{HitMap, SurfaceWindow, WindowConfig, WindowCtx, WindowHandler, WindowMode};
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
        use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindowVisible};

        struct ToastFixture { theme: Theme, notification: Entry }
        impl WindowHandler for ToastFixture {
            fn paint(&mut self, p: &mut Painter<'_>, hits: &mut HitMap, _: &mut WindowCtx<'_>) -> windows::core::Result<()> {
                paint_notification_island(p, hits, &self.theme, &self.notification, None,
                    NotificationPaint { rect: Rect::new(0.0, 0.0, 270.0, 34.0), radius: 13.0,
                        expanded: false, flat_top: true, comp_blur: false, interactive: false },
                    &[PanelId::Notifications])
            }
        }

        let displays = monitor::enumerate_monitors();
        let primary = displays.iter().position(|display| display.is_primary).expect("primary display");
        let secondary = displays.iter().position(|display| !display.is_primary).expect("secondary display");
        let mut windows = Vec::new();
        for index in [primary, secondary] {
            let display = &displays[index];
            let width = display.scale_logical(270.0);
            let window = SurfaceWindow::create_layered(Graphics::new().expect("graphics"),
                WindowConfig {
                    title: "Margin notification fixture".into(), mode: WindowMode::Topmost,
                    position_px: POINT { x: (display.bounds.left + display.bounds.right - width) / 2,
                        y: display.bounds.top },
                    logical_size: Size::new(270.0, 34.0), dpi: display.dpi, visible: false,
                }, ToastFixture { theme: Theme::from_config(&crate::config::MarginConfig::default()),
                    notification: Entry::new(1, String::new(), "Margin test", "Smart hide", "Two-display fixture", 0) })
                .expect("create toast fixture");
            windows.push(window);
        }
        let foreground = unsafe { GetForegroundWindow() };
        for covered in [primary, secondary] {
            let now = Instant::now();
            let mut hide = [crate::dock::AutoHide::default(), crate::dock::AutoHide::default()];
            for (toast, fullscreen) in [(false, false), (true, false), (false, false), (true, true)] {
                for (slot, index) in [primary, secondary].into_iter().enumerate() {
                    let display = &displays[index];
                    let hosts_island = index == primary;
                    let overlap = covered == index;
                    let edge = propose_bar_rect(display.bounds, BarEdge::Top, display.bar_height_px());
                    let zones = bar_smart_hide_zones(&displays, index, edge, BarEdge::Top);
                    let sample = crate::dock::Sample {
                        mode: DockVisibility::SmartHide, fullscreen, overlapped: overlap,
                        cursor: None, strip: zones.strip, hot: zones.hot, needs_dwell: zones.needs_dwell,
                        was_shown: false,
                    };
                    let base = decide_monitor_bar_and_island_visibility(&mut hide[slot], &sample, now,
                        false, false, hosts_island, false);
                    let shown = notification_holds_island(base.island_shown, hosts_island, fullscreen, toast);
                    windows[slot].set_visible(shown);
                    let expected = hosts_island && !fullscreen && (toast || !overlap);
                    assert_eq!(unsafe { IsWindowVisible(windows[slot].hwnd()).as_bool() }, expected);
                    assert_eq!(base.topbar_shown, !overlap && !fullscreen);
                    if expected {
                        let actual = unsafe { MonitorFromWindow(windows[slot].hwnd(), MONITOR_DEFAULTTONULL) };
                        let expected = unsafe {
                            windows::Win32::Graphics::Gdi::MonitorFromPoint(
                                POINT { x: (display.bounds.left + display.bounds.right) / 2, y: display.bounds.top },
                                MONITOR_DEFAULTTONULL,
                            )
                        };
                        assert_eq!(actual, expected);
                    }
                }
                assert_eq!(unsafe { GetForegroundWindow() }, foreground);
            }
        }
    }

    #[test]
    fn island_follows_topbar_smart_hide_with_one_shared_decision_per_monitor() {
        use std::time::{Duration, Instant};
        use windows::Win32::Foundation::POINT;
        use crate::config::DockVisibility;
        use crate::dock::{AutoHide, Sample};

        let d1 = mon("DISPLAY1", 0, 0, 1920, 1080, 96, true);
        let d2 = mon("DISPLAY2", 0, -1080, 1920, 0, 96, false);
        let all = [d1.clone(), d2.clone()];
        let bar1 = propose_bar_rect(d1.bounds, BarEdge::Top, 38);
        let bar2 = propose_bar_rect(d2.bounds, BarEdge::Top, 38);
        let z1 = super::bar_smart_hide_zones(&all, 0, bar1, BarEdge::Top);
        let z2 = super::bar_smart_hide_zones(&all, 1, bar2, BarEdge::Top);
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);

        let mut ah1 = AutoHide::default();
        let mut ah2 = AutoHide::default();
        let mut s1 = Sample {
            mode: DockVisibility::SmartHide,
            fullscreen: false,
            overlapped: true,
            cursor: Some(POINT { x: 960, y: 400 }),
            strip: z1.strip,
            hot: z1.hot,
            needs_dwell: z1.needs_dwell,
            was_shown: false,
        };
        let mut s2 = Sample {
            mode: DockVisibility::SmartHide,
            fullscreen: false,
            overlapped: false,
            cursor: Some(POINT { x: 960, y: -500 }),
            strip: z2.strip,
            hot: z2.hot,
            needs_dwell: z2.needs_dwell,
            was_shown: true,
        };

        // 1. Covered window on DISPLAY1 hides BOTH Topbar and Island (no special case for media/timer);
        //    DISPLAY2 (no Island) stays independent and shown on bare desktop.
        let r1 = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(0), false, false, true, false,
        );
        assert!(!r1.topbar_shown);
        assert!(!r1.island_shown, "Island hides with Topbar when covered");
        assert_eq!(r1.island_shown, r1.topbar_shown);

        let r2 = super::decide_monitor_bar_and_island_visibility(
            &mut ah2, &s2, ms(0), false, false, false, false,
        );
        assert!(r2.topbar_shown, "DISPLAY2 bare desktop stays shown independently");
        assert!(!r2.island_shown, "DISPLAY2 does not host the Island");

        // 2. Bare desktop / Win+D on DISPLAY1 reveals BOTH Topbar and Island together.
        s1.overlapped = false;
        let r1 = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(10), false, false, true, false,
        );
        assert!(r1.topbar_shown && r1.island_shown);

        // 3. Top-edge hover-hold (with stacked 150ms dwell on DISPLAY1): both hidden during dwell,
        //    both revealed at 150ms, both held while pointer stays in hot zone, both hidden on leave.
        s1.overlapped = true;
        s1.was_shown = false;
        s1.cursor = Some(POINT { x: 960, y: 1 });
        let dwell_start = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(100), false, false, true, false,
        );
        assert!(!dwell_start.topbar_shown && !dwell_start.island_shown);
        let dwell_done = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(250), false, false, true, false,
        );
        assert!(dwell_done.topbar_shown && dwell_done.island_shown);
        s1.was_shown = true;
        s1.cursor = Some(POINT { x: 960, y: 28 });
        let held = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(300), false, false, true, false,
        );
        assert!(held.topbar_shown && held.island_shown);
        s1.cursor = Some(POINT { x: 960, y: 300 });
        let left = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(350), false, false, true, false,
        );
        assert!(!left.topbar_shown && !left.island_shown);

        // 4. Popover holds: opening either a bar/Zen Rail popover OR the Island Panel/popover
        //    holds BOTH Topbar and Island shown until closed; DISPLAY2 stays unaffected.
        s1.was_shown = false;
        s2.overlapped = true;
        s2.was_shown = false;
        let bar_hold = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(400), false, true, true, false,
        );
        assert!(bar_hold.topbar_shown && bar_hold.island_shown);
        let island_hold = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(410), false, false, true, true,
        );
        assert!(island_hold.topbar_shown && island_hold.island_shown);
        let d2_still_hidden = super::decide_monitor_bar_and_island_visibility(
            &mut ah2, &s2, ms(410), false, false, false, true,
        );
        assert!(!d2_still_hidden.topbar_shown && !d2_still_hidden.island_shown);
        let released = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(420), false, false, true, false,
        );
        assert!(!released.topbar_shown && !released.island_shown);
        assert!(super::notification_holds_island(released.island_shown, true, false, true));
        assert!(!super::notification_holds_island(released.island_shown, true, false, false));
        assert!(!super::notification_holds_island(d2_still_hidden.island_shown, false, false, true));

        // 5. Fullscreen hides BOTH (even with hover/popover); Alt+B summons BOTH over fullscreen.
        s1.fullscreen = true;
        s1.cursor = Some(POINT { x: 960, y: 0 });
        let fs = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(500), false, true, true, true,
        );
        assert!(!fs.topbar_shown && !fs.island_shown);
        assert!(!super::notification_holds_island(fs.island_shown, true, true, true));
        let alt_b = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(510), true, false, true, false,
        );
        assert!(alt_b.topbar_shown && alt_b.island_shown);

        // 6. always_show keeps BOTH visible even when covered (non-fullscreen).
        s1.fullscreen = false;
        s1.overlapped = true;
        s1.cursor = Some(POINT { x: 960, y: 500 });
        s1.mode = DockVisibility::AlwaysShow;
        let always = super::decide_monitor_bar_and_island_visibility(
            &mut ah1, &s1, ms(600), false, false, true, false,
        );
        assert!(always.topbar_shown && always.island_shown);
    }
}
