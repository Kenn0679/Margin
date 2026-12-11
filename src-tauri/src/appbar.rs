use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use windows::core::w;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass, ABE_BOTTOM,
    ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_FULLSCREENAPP,
    ABN_POSCHANGED, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, KillTimer, RegisterWindowMessageW, SetTimer, SetWindowPos,
    ShowWindow, CHILDID_SELF, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE,
    EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, OBJID_WINDOW,
    SET_WINDOW_POS_FLAGS, SPI_SETWORKAREA, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_NCDESTROY,
    WM_SETTINGCHANGE, WM_TIMER, WS_CAPTION, WS_MAXIMIZE,
};

use crate::config::{BarConfig, BarEdge};
use crate::monitor::MonitorInfo;
use crate::{focus, guard, logger, monitor};

const APPBAR_SUBCLASS_ID: usize = 1001;
const APPBAR_HOST_SUBCLASS_ID: usize = 1002;
const FULLSCREEN_RECHECK_TIMER_ID: usize = 4001;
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
    fullscreen: bool,
    fullscreen_hwnd: isize,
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
static CALLBACK_MSG: AtomicU32 = AtomicU32::new(0);
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
static FOREGROUND_HOOK: AtomicIsize = AtomicIsize::new(0);
static LOCATION_HOOK: AtomicIsize = AtomicIsize::new(0);
static LOCATION_PID: AtomicU32 = AtomicU32::new(0);
static LOCATION_RECHECK_PENDING: AtomicBool = AtomicBool::new(false);
static NEAR_FULLSCREEN_LOGGED: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static RECONCILE_TX: OnceLock<mpsc::Sender<ReconcileReason>> = OnceLock::new();
static BAR_LABEL_SEQ: AtomicU64 = AtomicU64::new(0);
static INITIAL_RECONCILE_TRIGGERED: AtomicBool = AtomicBool::new(false);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn bars_lock() -> &'static Mutex<HashMap<isize, BarEntry>> {
    BARS.get_or_init(|| Mutex::new(HashMap::new()))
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

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Pure reconciliation planner: given the currently managed bars, the connected monitors,
/// and the bar config, computes which bars to remove, add, move/reconfigure, or leave unchanged,
/// plus any per-monitor config overrides that match no connected monitor.
pub fn plan_bar_reconcile(
    existing: &[ExistingBar],
    monitors: &[MonitorInfo],
    bar_cfg: &BarConfig,
) -> ReconcilePlan {
    let existing_by_name: HashMap<&str, &ExistingBar> = existing
        .iter()
        .map(|b| (b.monitor_name.as_str(), b))
        .collect();
    let connected_names: HashSet<&str> = monitors.iter().map(|m| m.name.as_str()).collect();

    let mut to_remove: Vec<String> = existing
        .iter()
        .filter(|b| !connected_names.contains(b.monitor_name.as_str()))
        .map(|b| b.monitor_name.clone())
        .collect();
    to_remove.sort();

    let mut to_add = Vec::new();
    let mut to_move = Vec::new();
    let mut unchanged = Vec::new();

    for mon in monitors {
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
    let _ = APP_HANDLE.set(app.clone());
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

fn build_bar_window(
    app: &AppHandle,
    label: &str,
    monitor: &MonitorInfo,
) -> Result<tauri::WebviewWindow, tauri::Error> {
    let url = format!(
        "index.html?view=bar&monitor={}&label={}",
        percent_encode(&monitor.name),
        percent_encode(label)
    );
    let logical_w = ((monitor.bounds.right - monitor.bounds.left) as f64 * 96.0
        / monitor.dpi.max(1) as f64)
        .max(100.0);
    let logical_h = monitor::bar_logical_height().max(24.0);

    WebviewWindowBuilder::new(app, label, WebviewUrl::App(url.into()))
        .title(format!("Margin Bar ({})", monitor.name))
        .inner_size(logical_w, logical_h)
        .position(0.0, 0.0)
        .decorations(false)
        .resizable(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .focused(false)
        .focusable(false)
        .transparent(true)
        .visible(false)
        .shadow(false)
        .build()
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

fn active_bar_hwnds_with_extra(extra: Option<isize>) -> Vec<isize> {
    let guard = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut hwnds: Vec<isize> = guard.keys().copied().filter(|&h| h != 0).collect();
    if let Some(h) = extra {
        if h != 0 && !hwnds.contains(&h) {
            hwnds.push(h);
        }
    }
    hwnds.sort_unstable();
    hwnds
}

fn sync_guard_state(extra_hwnd: Option<isize>) {
    let hwnds = active_bar_hwnds_with_extra(extra_hwnd);
    guard::update_bar_hwnds(&hwnds);
}

fn reconcile_bars(app: &AppHandle, reason: ReconcileReason) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }

    let monitors = monitor::enumerate_monitors();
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
    let primary_name = monitors
        .iter()
        .find(|m| m.is_primary)
        .map(|m| m.name.as_str());
    let primary_payload_update = crate::config::set_primary_monitor(primary_name);

    // 1. Remove bars for disconnected monitors (ABM_REMOVE on main thread before destroying window).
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
            "removing bar for disconnected monitor {mon_name} (label={label}, hwnd={:#x})",
            raw_hwnd as usize
        ));

        let _ = run_on_main_thread_sync(app, move || {
            unregister_bar(HWND(raw_hwnd as *mut c_void));
        });
        sync_guard_state(None);

        if let Some(win) = app.get_webview_window(&label) {
            if let Err(e) = win.destroy() {
                logger::warn(format!("failed to destroy bar window '{label}': {e}"));
            }
        }
    }

    // 2. Add bars for newly connected monitors. Window creation happens here on the reconciler
    // thread (never inside a Win32 message or event handler) to avoid WebView2 deadlocks.
    for add in &plan.to_add {
        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            return;
        }
        let label = make_bar_label(&add.monitor.name);
        let win = match build_bar_window(app, &label, &add.monitor) {
            Ok(w) => w,
            Err(e) => {
                logger::error(format!(
                    "failed to create bar window '{label}' for monitor {}: {e}",
                    add.monitor.name
                ));
                continue;
            }
        };

        let raw_hwnd = match win.hwnd() {
            Ok(h) => h.0 as isize,
            Err(e) => {
                logger::error(format!("failed to get HWND for bar window '{label}': {e}"));
                let _ = win.destroy();
                continue;
            }
        };

        // Persist the new HWND to margin-guard's state file BEFORE ABM_NEW so even an immediate
        // crash after registration will be cleaned up.
        sync_guard_state(Some(raw_hwnd));

        let mon = add.monitor.clone();
        let edge = add.edge;
        let logical_height = bar_cfg.height;
        let label_for_main = label.clone();

        let ok = run_on_main_thread_sync(app, move || {
            let hwnd = HWND(raw_hwnd as *mut c_void);
            focus::apply_no_activate(hwnd);

            let installed = unsafe {
                SetWindowSubclass(hwnd, Some(bar_subclass_proc), APPBAR_SUBCLASS_ID, 0).as_bool()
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
                        fullscreen: false,
                        fullscreen_hwnd: 0,
                    },
                );
            }

            register_abm_new(hwnd, edge);
            reposition_bar(hwnd, true);
        });

        if !ok {
            let _ = win.destroy();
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

    // 5. Notify island if primary monitor's effective edge changed (e.g. primary swap).
    if let Some(payload) = primary_payload_update {
        if let Err(e) = app.emit_to("island", "config-updated", &payload) {
            logger::warn(format!(
                "reconcile: emit_to('island', 'config-updated') failed: {e}"
            ));
        }
    }

    // 6. Sync island position/fullscreen suspension and re-check foreground across all monitors.
    let _ = run_on_main_thread_sync(app, move || {
        crate::island::set_suspended(primary_is_fullscreen());
        crate::island::reposition();
        check_foreground();
    });

    sync_guard_state(None);
}

pub fn bar_labels() -> Vec<String> {
    let guard = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut labels: Vec<String> = guard.values().map(|e| e.label.clone()).collect();
    labels.sort();
    labels
}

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
        .find(|e| e.is_primary)
        .map(|e| e.fullscreen)
        .unwrap_or(false)
}

/// SetWindowPos flags for a bar or island given its fullscreen hidden state.
pub fn show_flags_for(fullscreen: bool) -> SET_WINDOW_POS_FLAGS {
    if fullscreen {
        SWP_NOACTIVATE
    } else {
        SWP_NOACTIVATE | SWP_SHOWWINDOW
    }
}

/// SetWindowPos flags for the island (follows the primary monitor's fullscreen state).
pub fn primary_show_flags() -> SET_WINDOW_POS_FLAGS {
    show_flags_for(primary_is_fullscreen())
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
    let edge_changed = prev_edge.is_some() && prev_edge != Some(edge);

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
        register_abm_new(hwnd, edge);
    }

    let thickness_px = mon.bar_height_px();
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
            {
                let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
                if let Some(entry) = map.get_mut(&key) {
                    entry.bounds = mon.bounds;
                    entry.work = mon.work;
                    entry.dpi = mon.dpi;
                    entry.is_primary = is_primary;
                    entry.logical_height = monitor::bar_logical_height() as u32;
                }
            }
            if is_primary {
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

    let fullscreen = {
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = map.get_mut(&key) {
            entry.registered_edge = Some(edge);
            entry.fullscreen
        } else {
            false
        }
    };

    let width = (abd.rc.right - abd.rc.left).max(1);
    let height = (abd.rc.bottom - abd.rc.top).max(1);

    if let Err(e) = unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            abd.rc.left,
            abd.rc.top,
            width,
            height,
            show_flags_for(fullscreen),
        )
    } {
        return Err(format!("SetWindowPos failed for {}: {e}", mon.name));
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

    if is_primary {
        crate::island::reposition();
    }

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
    let Some((monitor_name, is_primary, mon_rc, work_rc)) = ({
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.get_mut(&key).map(|entry| {
            entry.fullscreen = entering;
            if !entering {
                entry.fullscreen_hwnd = 0;
            }
            (
                entry.monitor_name.clone(),
                entry.is_primary,
                entry.bounds,
                entry.work,
            )
        })
    }) else {
        return;
    };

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

    if is_primary {
        crate::island::set_suspended(entering);
    }
    if entering {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    } else {
        reposition_bar(hwnd, true);
    }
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

    guard::update_bar_hwnds(&[]);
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
}

fn uninstall_foreground_hook() {
    let raw = FOREGROUND_HOOK.swap(0, Ordering::SeqCst);
    if raw != 0 {
        let hook = HWINEVENTHOOK(raw as *mut c_void);
        let _ = unsafe { UnhookWinEvent(hook) };
    }
    let loc_raw = LOCATION_HOOK.swap(0, Ordering::SeqCst);
    LOCATION_PID.store(0, Ordering::SeqCst);
    if loc_raw != 0 {
        let hook = HWINEVENTHOOK(loc_raw as *mut c_void);
        let _ = unsafe { UnhookWinEvent(hook) };
    }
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
    if prev != 0 {
        let _ = unsafe { UnhookWinEvent(HWINEVENTHOOK(prev as *mut c_void)) };
    }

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

fn timer_host_hwnd() -> Option<HWND> {
    let host = HOST_HWND.load(Ordering::SeqCst);
    if host != 0 {
        return Some(HWND(host as *mut c_void));
    }
    let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
    map.keys().next().map(|&h| HWND(h as *mut c_void))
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
            if SetTimer(
                host_hwnd,
                FULLSCREEN_RECHECK_TIMER_ID,
                FULLSCREEN_RECHECK_MS,
                None,
            ) == 0
            {
                LOCATION_RECHECK_PENDING.store(false, Ordering::SeqCst);
                logger::warn("appbar: SetTimer(FULLSCREEN_RECHECK_TIMER_ID) failed");
            }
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

fn is_window_fullscreen_on_bounds(
    target: HWND,
    bounds: RECT,
    own_hwnds: &HashSet<isize>,
) -> bool {
    if target.0.is_null() || own_hwnds.contains(&(target.0 as isize)) {
        return false;
    }
    if !unsafe { IsWindowVisible(target).as_bool() } || unsafe { IsIconic(target).as_bool() } {
        return false;
    }
    let class = window_class_name(target);
    if matches!(
        class.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    ) {
        return false;
    }
    if is_window_cloaked(target) {
        return false;
    }
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(target, &mut rc) }.is_err() {
        return false;
    }
    rc.left <= bounds.left
        && rc.top <= bounds.top
        && rc.right >= bounds.right
        && rc.bottom >= bounds.bottom
}

/// The screen snipping overlay covers every monitor but is not a fullscreen app.
fn is_capture_tool(process: &str) -> bool {
    process.eq_ignore_ascii_case("ScreenClippingHost")
}

fn is_capture_tool_window(hwnd: HWND) -> bool {
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid != 0 && is_capture_tool(&crate::active_window::process_stem(pid))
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

/// The shell sends ABN_FULLSCREENAPP only when the fullscreen app appears, not when it
/// regains focus, so focus changes have to hide as well as show.
fn next_fullscreen(
    current: bool,
    fg_covers: bool,
    fg_on_monitor: bool,
    remembered_covers: bool,
) -> bool {
    fg_covers || (!fg_on_monitor && current && remembered_covers)
}

fn is_window_on_bounds(target: HWND, bounds: RECT) -> bool {
    if target.0.is_null() {
        return false;
    }
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(target, &mut rc) }.is_err() {
        return false;
    }
    let (x, y) = ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2);
    x >= bounds.left && x < bounds.right && y >= bounds.top && y < bounds.bottom
}

/// Maximized with a title bar. A maximized borderless window is still worth logging.
fn is_ordinary_maximized(style: u32) -> bool {
    style & WS_MAXIMIZE.0 != 0 && style & WS_CAPTION.0 == WS_CAPTION.0
}

fn log_near_fullscreen_once(target: HWND, work: RECT, own_hwnds: &HashSet<isize>) {
    if target.0.is_null() || own_hwnds.contains(&(target.0 as isize)) {
        return;
    }
    if !unsafe { IsWindowVisible(target).as_bool() } || unsafe { IsIconic(target).as_bool() } {
        return;
    }
    let class = window_class_name(target);
    if matches!(
        class.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    ) {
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

struct BarFullscreenSnapshot {
    hwnd: isize,
    bounds: RECT,
    work: RECT,
    fullscreen: bool,
    fullscreen_hwnd: isize,
}

fn snapshot_bars_for_fullscreen() -> (Vec<BarFullscreenSnapshot>, HashSet<isize>) {
    let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut own: HashSet<isize> = map.keys().copied().collect();
    let host = HOST_HWND.load(Ordering::SeqCst);
    if host != 0 {
        own.insert(host);
    }
    let snaps = map
        .values()
        .map(|e| BarFullscreenSnapshot {
            hwnd: e.hwnd,
            bounds: e.bounds,
            work: e.work,
            fullscreen: e.fullscreen,
            fullscreen_hwnd: e.fullscreen_hwnd,
        })
        .collect();
    (snaps, own)
}

fn evaluate_foreground(hint: HWND, via: &'static str) {
    let (bars, own_hwnds) = snapshot_bars_for_fullscreen();
    if bars.is_empty() {
        return;
    }

    let fg = unsafe { GetForegroundWindow() };
    let target = if !fg.0.is_null() { fg } else { hint };
    // Explorer's helper window takes focus for a few ms during window switches; it says
    // nothing about what is on screen.
    if target.0.is_null() || window_class_name(target) == "ApplicationManager_DesktopShellWindow" {
        return;
    }
    // Leave bars as they were, so snipping a fullscreen video does not bring them back.
    if is_capture_tool_window(target) {
        return;
    }

    if via == "foreground" {
        crate::active_window::on_foreground(target);
    }

    retarget_location_hook(target);

    for bar in bars {
        let covers = is_window_fullscreen_on_bounds(target, bar.bounds, &own_hwnds);
        let fg_on_mon = is_window_on_bounds(target, bar.bounds);

        if covers {
            let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
            if let Some(entry) = map.get_mut(&bar.hwnd) {
                entry.fullscreen_hwnd = target.0 as isize;
            }
        } else if fg_on_mon {
            log_near_fullscreen_once(target, bar.work, &own_hwnds);
        }

        let remembered = if covers {
            target
        } else {
            HWND(bar.fullscreen_hwnd as *mut c_void)
        };
        let remembered_covers = is_window_fullscreen_on_bounds(remembered, bar.bounds, &own_hwnds);
        let next = next_fullscreen(bar.fullscreen, covers, fg_on_mon, remembered_covers);
        if next != bar.fullscreen {
            set_bar_fullscreen(HWND(bar.hwnd as *mut c_void), next, via, target);
        }
    }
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
    let bars_to_restore: Vec<(isize, String)> = {
        let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.values_mut()
            .map(|entry| {
                entry.last_rect = None;
                entry.registered_edge = None;
                entry.registered = false;
                entry.fullscreen = false;
                entry.fullscreen_hwnd = 0;
                (entry.hwnd, entry.monitor_name.clone())
            })
            .collect()
    };

    let fg = unsafe { GetForegroundWindow() };
    for (raw_hwnd, mon_name) in &bars_to_restore {
        let hwnd = HWND(*raw_hwnd as *mut c_void);
        let edge = crate::config::effective_edge(mon_name);
        register_abm_new(hwnd, edge);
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
}

fn handle_workarea_change() {
    let hwnds: Vec<isize> = {
        let map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
        map.keys().copied().collect()
    };

    if hwnds.is_empty() {
        crate::island::reposition_if_moved();
        return;
    }

    for raw_hwnd in hwnds {
        reposition_bar(HWND(raw_hwnd as *mut c_void), false);
    }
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
            LOCATION_RECHECK_PENDING.store(false, Ordering::SeqCst);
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
                let (bars, own_hwnds) = snapshot_bars_for_fullscreen();
                let Some(this_bar) = bars.iter().find(|b| b.hwnd == key) else {
                    return LRESULT(0);
                };

                let fg = GetForegroundWindow();
                if is_capture_tool_window(fg) {
                    logger::info("ABN_FULLSCREENAPP ignored: screen capture tool in front");
                    return LRESULT(0);
                }

                let fg_covers_this =
                    is_window_fullscreen_on_bounds(fg, this_bar.bounds, &own_hwnds);
                let fg_on_this = is_window_on_bounds(fg, this_bar.bounds);
                let fg_covers_any_other = bars.iter().any(|other| {
                    other.hwnd != key
                        && is_window_fullscreen_on_bounds(fg, other.bounds, &own_hwnds)
                });
                let remembered = HWND(this_bar.fullscreen_hwnd as *mut c_void);
                let remembered_covers =
                    is_window_fullscreen_on_bounds(remembered, this_bar.bounds, &own_hwnds);

                if entering {
                    if abn_entering_applies_to_bar(
                        fg_covers_this,
                        fg_on_this,
                        fg_covers_any_other,
                    ) {
                        if fg_covers_this {
                            let mut map = bars_lock().lock().unwrap_or_else(|p| p.into_inner());
                            if let Some(entry) = map.get_mut(&key) {
                                entry.fullscreen_hwnd = fg.0 as isize;
                            }
                        }
                        if !this_bar.fullscreen {
                            set_bar_fullscreen(hwnd, true, "abn", fg);
                        }
                    }
                } else if this_bar.fullscreen {
                    let still_covered = fg_covers_this || remembered_covers;
                    if abn_should_show(entering, still_covered) {
                        set_bar_fullscreen(hwnd, false, "abn", fg);
                    } else {
                        logger::info(format!(
                            "ABN_FULLSCREENAPP(false) ignored for HWND {:#x}: monitor still covered",
                            hwnd.0 as usize
                        ));
                    }
                }
            }
            other => {
                logger::info(format!("AppBar callback notification: {other}"));
            }
        }
        return LRESULT(0);
    }

    match msg {
        WM_DPICHANGED => {
            // Let tao/WebView2 update its internal scale factor first, then enforce our AppBar rect.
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
        abn_entering_applies_to_bar, abn_should_show, bars_lock, finalize_bar_rect,
        is_capture_tool, is_foreground_window_move, is_ordinary_maximized, next_fullscreen,
        plan_bar_reconcile, primary_bar_rect, propose_bar_rect, skip_if_rect_unchanged, BarAdd,
        BarEntry, BarMove, ExistingBar, ReconcilePlan,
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

    #[test]
    fn fullscreen_follows_foreground_like_the_taskbar() {
        assert!(next_fullscreen(false, true, true, true));
        assert!(!next_fullscreen(true, false, true, true));
        assert!(next_fullscreen(true, false, false, true));
        assert!(!next_fullscreen(true, false, false, false));
        assert!(!next_fullscreen(false, false, false, true));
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
    fn only_captioned_maximized_windows_are_ordinary() {
        assert!(is_ordinary_maximized(0x15CF0000));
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
                    fullscreen: false,
                    fullscreen_hwnd: 0,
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
    fn reconcile_plan_handles_add_move_remove_primary_swap_and_unmatched() {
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

        // 1. Startup with 2 monitors: both added, DISPLAY9 unmatched.
        let m1 = mon("DISPLAY1", 0, 0, 1920, 1080, 96, true);
        let m2 = mon("DISPLAY2", 1920, 0, 3840, 1080, 144, false);
        let plan = plan_bar_reconcile(&[], &[m1.clone(), m2.clone()], &cfg);
        assert_eq!(
            plan,
            ReconcilePlan {
                to_remove: vec![],
                to_add: vec![
                    BarAdd { monitor: m1.clone(), edge: BarEdge::Top },
                    BarAdd { monitor: m2.clone(), edge: BarEdge::Left },
                ],
                to_move: vec![],
                unchanged: vec![],
                unmatched_overrides: vec!["DISPLAY9".to_string()],
            }
        );

        // Existing state matching m1 and m2
        let existing = vec![
            ExistingBar {
                monitor_name: "DISPLAY1".to_string(),
                edge: BarEdge::Top,
                bounds: m1.bounds,
                dpi: 96,
                logical_height: 38,
                is_primary: true,
            },
            ExistingBar {
                monitor_name: "DISPLAY2".to_string(),
                edge: BarEdge::Left,
                bounds: m2.bounds,
                dpi: 144,
                logical_height: 38,
                is_primary: false,
            },
        ];

        // 2. Unplug DISPLAY2, plug DISPLAY3, change DISPLAY1 DPI 96 -> 120.
        let m1_dpi = mon("DISPLAY1", 0, 0, 1920, 1080, 120, true);
        let m3 = mon("DISPLAY3", -1920, 0, 0, 1080, 96, false);
        let plan = plan_bar_reconcile(&existing, &[m1_dpi.clone(), m3.clone()], &cfg);
        assert_eq!(plan.to_remove, vec!["DISPLAY2"]);
        assert_eq!(
            plan.to_add,
            vec![BarAdd { monitor: m3, edge: BarEdge::Top }]
        );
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

        // 3. Hot reload default edge top -> bottom: only DISPLAY1 moves, DISPLAY2 (overridden) stays unchanged!
        let mut cfg_bottom = cfg.clone();
        cfg_bottom.edge = BarEdge::Bottom;
        let plan = plan_bar_reconcile(&existing, &[m1.clone(), m2.clone()], &cfg_bottom);
        assert!(plan.to_remove.is_empty());
        assert!(plan.to_add.is_empty());
        assert_eq!(plan.unchanged, vec!["DISPLAY2"]);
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
        let m2_prim = mon("DISPLAY2", 0, 0, 1920, 1080, 144, true);
        let m1_sec = mon("DISPLAY1", -1920, 0, 0, 1080, 96, false);
        let plan = plan_bar_reconcile(&existing, &[m2_prim.clone(), m1_sec.clone()], &cfg);
        assert!(plan.to_remove.is_empty());
        assert!(plan.to_add.is_empty());
        assert_eq!(plan.to_move.len(), 2);
        assert!(plan.to_move.iter().all(|m| m.primary_changed && m.geometry_changed));
        assert_eq!(plan.to_move[0].monitor.name, "DISPLAY2");
        assert_eq!(plan.to_move[0].edge, BarEdge::Left);
        assert_eq!(plan.to_move[1].monitor.name, "DISPLAY1");
        assert_eq!(plan.to_move[1].edge, BarEdge::Top);
    }
}
