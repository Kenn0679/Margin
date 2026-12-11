use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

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
    EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE,
    GWL_STYLE, HWND_TOPMOST, OBJID_WINDOW, SET_WINDOW_POS_FLAGS, SPI_SETWORKAREA, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_HIDE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_NCDESTROY, WM_SETTINGCHANGE, WM_TIMER, WS_CAPTION, WS_MAXIMIZE,
};

use crate::config::BarEdge;
use crate::logger;
use crate::monitor;

const APPBAR_SUBCLASS_ID: usize = 1001;
const FULLSCREEN_RECHECK_TIMER_ID: usize = 4001;
const FULLSCREEN_RECHECK_MS: u32 = 100;

static BAR_HWND: AtomicIsize = AtomicIsize::new(0);
static REGISTERED: AtomicBool = AtomicBool::new(false);
static REPOSITIONING: AtomicBool = AtomicBool::new(false);
static FULLSCREEN: AtomicBool = AtomicBool::new(false);
static CALLBACK_MSG: AtomicU32 = AtomicU32::new(0);
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
static FOREGROUND_HOOK: AtomicIsize = AtomicIsize::new(0);
static LOCATION_HOOK: AtomicIsize = AtomicIsize::new(0);
static LOCATION_PID: AtomicU32 = AtomicU32::new(0);
static LOCATION_RECHECK_PENDING: AtomicBool = AtomicBool::new(false);
/// Last window seen covering the primary monitor.
static FULLSCREEN_HWND: AtomicIsize = AtomicIsize::new(0);
static LAST_RECT: Mutex<Option<RECT>> = Mutex::new(None);
static REGISTERED_EDGE: Mutex<Option<BarEdge>> = Mutex::new(None);
static NEAR_FULLSCREEN_LOGGED: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();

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

pub fn register_and_install(hwnd: HWND) {
    BAR_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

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

    let installed = unsafe {
        SetWindowSubclass(hwnd, Some(appbar_subclass_proc), APPBAR_SUBCLASS_ID, 0).as_bool()
    };
    if !installed {
        logger::error("SetWindowSubclass for AppBar failed");
    } else {
        logger::info(format!("AppBar subclass installed on HWND {:#x}", hwnd.0 as usize));
    }

    register_abm_new(hwnd);
    reposition(hwnd, true);
    install_foreground_hook();
    install_ctrl_c_handler();
}

pub fn bar_hwnd() -> Option<HWND> {
    let raw = BAR_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        None
    } else {
        Some(HWND(raw as *mut c_void))
    }
}

pub fn update_bar_layout(edge: BarEdge, logical_height: u32) {
    monitor::set_bar_edge(edge);
    monitor::set_bar_logical_height(logical_height);
    if let Some(hwnd) = bar_hwnd() {
        reposition(hwnd, true);
    }
}

fn register_abm_new(hwnd: HWND) {
    let mut abd = make_abd(hwnd, monitor::bar_edge());
    let ok = unsafe { SHAppBarMessage(ABM_NEW, &mut abd) } != 0;
    if ok {
        REGISTERED.store(true, Ordering::SeqCst);
        logger::info(format!(
            "ABM_NEW succeeded for HWND {:#x} (callback_msg={})",
            hwnd.0 as usize, abd.uCallbackMessage
        ));
    } else {
        logger::warn(format!(
            "ABM_NEW returned 0 for HWND {:#x} (may already be registered)",
            hwnd.0 as usize
        ));
        REGISTERED.store(true, Ordering::SeqCst);
    }
}

pub fn reposition(hwnd: HWND, force: bool) {
    if REPOSITIONING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    let result = reposition_inner(hwnd, force);
    REPOSITIONING.store(false, Ordering::SeqCst);
    if let Err(msg) = result {
        logger::error(msg);
    }
}

fn skip_if_rect_unchanged(
    force: bool,
    edge_changed: bool,
    target: RECT,
    current_rect: impl FnOnce() -> Option<RECT>,
    on_unchanged: impl FnOnce(),
) -> bool {
    if !force && !edge_changed {
        if let Some(prev) = last_bar_rect() {
            if prev == target && current_rect() == Some(target) {
                on_unchanged();
                return true;
            }
        }
    }
    false
}

fn reposition_inner(hwnd: HWND, force: bool) -> Result<(), String> {
    let Some(mon) = monitor::resolve_primary_monitor(hwnd) else {
        return Err("reposition: primary monitor unavailable".to_string());
    };

    let edge = monitor::bar_edge();
    let prev_edge = REGISTERED_EDGE.lock().ok().and_then(|g| *g);
    let edge_changed = prev_edge.is_some() && prev_edge != Some(edge);

    if edge_changed && REGISTERED.load(Ordering::SeqCst) {
        let old_edge = prev_edge.unwrap_or(edge);
        let mut remove_abd = make_abd(hwnd, old_edge);
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut remove_abd);
        }
        REGISTERED.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = LAST_RECT.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = REGISTERED_EDGE.lock() {
            *guard = None;
        }
        logger::info(format!(
            "AppBar edge changed {} -> {}; released old reservation and re-registering",
            old_edge.as_str(),
            edge.as_str()
        ));
        register_abm_new(hwnd);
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
            "ABM_QUERYPOS returned degenerate rect ({}, {}, {}, {}) for edge={}; falling back to primary bounds",
            queried.left,
            queried.top,
            queried.right,
            queried.bottom,
            edge.as_str()
        ));
    }
    abd.rc = final_rc;

    if skip_if_rect_unchanged(
        force,
        edge_changed,
        abd.rc,
        || {
            let mut cur = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut cur) }.ok().map(|()| cur)
        },
        || {
            // The work area may still have changed (e.g. async SPI_SETWORKAREA after an
            // edge switch or a taskbar move); let the island re-check its position.
            crate::island::reposition_if_moved();
        },
    ) {
        return Ok(());
    }

    unsafe {
        SHAppBarMessage(ABM_SETPOS, &mut abd);
    }
    if let Ok(mut guard) = REGISTERED_EDGE.lock() {
        *guard = Some(edge);
    }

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
            show_flags(),
        )
    } {
        return Err(format!("SetWindowPos failed: {e}"));
    }

    if let Ok(mut guard) = LAST_RECT.lock() {
        *guard = Some(abd.rc);
    }

    crate::island::reposition();

    logger::info(format!(
        "AppBar positioned: edge={} rect=({}, {}, {}, {}) size={}x{} dpi={} primary_bounds=({}, {}, {}, {})",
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

/// SetWindowPos flags for bar and island: never re-show them while a fullscreen app is up.
pub fn show_flags() -> SET_WINDOW_POS_FLAGS {
    if FULLSCREEN.load(Ordering::SeqCst) {
        SWP_NOACTIVATE
    } else {
        SWP_NOACTIVATE | SWP_SHOWWINDOW
    }
}

fn set_fullscreen(hwnd: HWND, entering: bool, via: &'static str, subject: HWND) {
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
    let (mon_rc, work_rc) = monitor::resolve_primary_monitor(hwnd)
        .map(|m| (m.bounds, m.work))
        .unwrap_or_default();
    logger::info(format!(
        "fullscreen={entering} via={via} hwnd={:#x} class={class} style={style:#x} exstyle={exstyle:#x} rect=({},{},{},{}) mon=({},{},{},{}) work=({},{},{},{})",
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

    FULLSCREEN.store(entering, Ordering::SeqCst);
    crate::island::set_suspended(entering);
    if entering {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    } else {
        reposition(hwnd, true);
    }
}

pub fn last_bar_rect() -> Option<RECT> {
    LAST_RECT.lock().ok().and_then(|g| *g)
}

pub fn unregister() {
    uninstall_foreground_hook();
    if !REGISTERED.swap(false, Ordering::SeqCst) {
        return;
    }
    let raw = BAR_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    let edge = REGISTERED_EDGE
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .unwrap_or_else(monitor::bar_edge);
    if let Ok(mut guard) = LAST_RECT.lock() {
        *guard = None;
    }
    let mut abd = make_abd(hwnd, edge);
    unsafe {
        SHAppBarMessage(ABM_REMOVE, &mut abd);
    }
    logger::info(format!("ABM_REMOVE called for HWND {:#x}", raw as usize));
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
            let Some(bar_hwnd) = bar_hwnd() else {
                LOCATION_RECHECK_PENDING.store(false, Ordering::SeqCst);
                return;
            };
            if SetTimer(bar_hwnd, FULLSCREEN_RECHECK_TIMER_ID, FULLSCREEN_RECHECK_MS, None) == 0 {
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

fn is_window_fullscreen_on_primary(target: HWND, bar_hwnd: HWND) -> bool {
    if target.0.is_null() || target == bar_hwnd {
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
    let Some(mon) = monitor::resolve_primary_monitor(bar_hwnd) else {
        return false;
    };
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(target, &mut rc) }.is_err() {
        return false;
    }
    rc.left <= mon.bounds.left
        && rc.top <= mon.bounds.top
        && rc.right >= mon.bounds.right
        && rc.bottom >= mon.bounds.bottom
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

fn abn_should_show(entering: bool, fg_covers: bool) -> bool {
    !entering && !fg_covers
}

/// The shell sends ABN_FULLSCREENAPP only when the fullscreen app appears, not when it
/// regains focus, so focus changes have to hide as well as show.
fn next_fullscreen(
    current: bool,
    fg_covers: bool,
    fg_on_primary: bool,
    remembered_covers: bool,
) -> bool {
    fg_covers || (!fg_on_primary && current && remembered_covers)
}

fn is_window_on_primary(target: HWND, bar_hwnd: HWND) -> bool {
    let mut rc = RECT::default();
    let Some(mon) = monitor::resolve_primary_monitor(bar_hwnd) else {
        return false;
    };
    if unsafe { GetWindowRect(target, &mut rc) }.is_err() {
        return false;
    }
    let (x, y) = ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2);
    x >= mon.bounds.left && x < mon.bounds.right && y >= mon.bounds.top && y < mon.bounds.bottom
}

/// Maximized with a title bar. A maximized borderless window is still worth logging.
fn is_ordinary_maximized(style: u32) -> bool {
    style & WS_MAXIMIZE.0 != 0 && style & WS_CAPTION.0 == WS_CAPTION.0
}

fn log_near_fullscreen_once(target: HWND, bar_hwnd: HWND) {
    if target.0.is_null() || target == bar_hwnd {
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
    let Some(mon) = monitor::resolve_primary_monitor(bar_hwnd) else {
        return;
    };
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(target, &mut rc) }.is_err() {
        return;
    }
    let covers_work = rc.left <= mon.work.left
        && rc.top <= mon.work.top
        && rc.right >= mon.work.right
        && rc.bottom >= mon.work.bottom;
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

fn evaluate_foreground(hint: HWND, via: &'static str) {
    let Some(bar_hwnd) = bar_hwnd() else {
        return;
    };

    let fg = unsafe { GetForegroundWindow() };
    let target = if !fg.0.is_null() { fg } else { hint };
    // Explorer's helper window takes focus for a few ms during window switches; it says
    // nothing about what is on screen.
    if target.0.is_null() || window_class_name(target) == "ApplicationManager_DesktopShellWindow" {
        return;
    }
    // Leave the bar as it was, so snipping a fullscreen video does not bring it back.
    if is_capture_tool_window(target) {
        return;
    }

    if via == "foreground" {
        crate::active_window::on_foreground(target);
    }

    retarget_location_hook(target);

    let covers = is_window_fullscreen_on_primary(target, bar_hwnd);
    if covers {
        FULLSCREEN_HWND.store(target.0 as isize, Ordering::SeqCst);
    } else {
        log_near_fullscreen_once(target, bar_hwnd);
    }
    let remembered = HWND(FULLSCREEN_HWND.load(Ordering::SeqCst) as *mut c_void);
    let current = FULLSCREEN.load(Ordering::SeqCst);
    let next = next_fullscreen(
        current,
        covers,
        is_window_on_primary(target, bar_hwnd),
        is_window_fullscreen_on_primary(remembered, bar_hwnd),
    );
    if next != current {
        set_fullscreen(bar_hwnd, next, via, target);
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
        logger::info("Console control event received; removing AppBar");
        unregister();
        BOOL(0)
    }

    if let Err(e) = unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), true) } {
        logger::warn(format!("SetConsoleCtrlHandler failed: {e}"));
    }
}

unsafe extern "system" fn appbar_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    _dwrefdata: usize,
) -> LRESULT {
    let cb_msg = CALLBACK_MSG.load(Ordering::Relaxed);
    let tb_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);

    if cb_msg != 0 && msg == cb_msg {
        match wparam.0 as u32 {
            ABN_POSCHANGED => {
                logger::info("ABN_POSCHANGED received; repositioning AppBar");
                reposition(hwnd, false);
            }
            ABN_FULLSCREENAPP => {
                let entering = lparam.0 != 0;
                logger::info(format!("ABN_FULLSCREENAPP received: entering={entering}"));
                let fg = GetForegroundWindow();
                let fg_covers = is_window_fullscreen_on_primary(fg, hwnd);
                if is_capture_tool_window(fg) {
                    logger::info("ABN_FULLSCREENAPP ignored: screen capture tool in front");
                } else if entering {
                    if fg_covers {
                        FULLSCREEN_HWND.store(fg.0 as isize, Ordering::SeqCst);
                    }
                    set_fullscreen(hwnd, true, "abn", fg);
                } else if abn_should_show(entering, fg_covers) {
                    set_fullscreen(hwnd, false, "abn", fg);
                } else {
                    logger::info(format!(
                        "ABN_FULLSCREENAPP(false) ignored: foreground HWND {:#x} still covers primary",
                        fg.0 as usize
                    ));
                }
            }
            other => {
                logger::info(format!("AppBar callback notification: {other}"));
            }
        }
        return LRESULT(0);
    }

    if tb_msg != 0 && msg == tb_msg {
        logger::info("TaskbarCreated received; re-registering AppBar");
        if let Ok(mut guard) = LAST_RECT.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = REGISTERED_EDGE.lock() {
            *guard = None;
        }
        register_abm_new(hwnd);
        // A restarted shell will not send the matching "leaving fullscreen" notification.
        set_fullscreen(hwnd, false, "shell-restart", GetForegroundWindow());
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
            logger::info("WM_DISPLAYCHANGE received; repositioning AppBar on current primary");
            reposition(hwnd, true);
            return res;
        }
        WM_DPICHANGED => {
            // Let tao/WebView2 update its internal scale factor first, then enforce our AppBar rect.
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            logger::info("WM_DPICHANGED received; repositioning AppBar for updated DPI");
            reposition(hwnd, true);
            return res;
        }
        WM_SETTINGCHANGE => {
            if wparam.0 == SPI_SETWORKAREA.0 as usize {
                let res = DefSubclassProc(hwnd, msg, wparam, lparam);
                logger::info("WM_SETTINGCHANGE(SPI_SETWORKAREA) received; verifying AppBar pos");
                reposition(hwnd, false);
                return res;
            }
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, FULLSCREEN_RECHECK_TIMER_ID);
            LOCATION_RECHECK_PENDING.store(false, Ordering::SeqCst);
            unregister();
            let _ = RemoveWindowSubclass(hwnd, Some(appbar_subclass_proc), uidsubclass);
        }
        _ => {}
    }

    DefSubclassProc(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::{
        abn_should_show, finalize_bar_rect, is_capture_tool, is_foreground_window_move,
        is_ordinary_maximized, last_bar_rect, next_fullscreen, propose_bar_rect,
        skip_if_rect_unchanged, LAST_RECT,
    };
    use crate::config::BarEdge;
    use windows::Win32::Foundation::RECT;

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
        // Shifted down by a 40px top taskbar
        let queried = RECT { left: 0, top: 40, right: 1920, bottom: 38 };
        assert_eq!(
            finalize_bar_rect(queried, bounds, BarEdge::Top, t),
            (RECT { left: 0, top: 40, right: 1920, bottom: 78 }, false)
        );
        // Degenerate zero-width fallback
        assert_eq!(
            finalize_bar_rect(RECT::default(), bounds, BarEdge::Top, t),
            (proposed, true)
        );

        // Bottom
        let proposed = propose_bar_rect(bounds, BarEdge::Bottom, t);
        assert_eq!(proposed, RECT { left: 0, top: 1042, right: 1920, bottom: 1080 });
        // Shifted up by a 48px bottom taskbar
        let queried = RECT { left: 0, top: 1042, right: 1920, bottom: 1032 };
        assert_eq!(
            finalize_bar_rect(queried, bounds, BarEdge::Bottom, t),
            (RECT { left: 0, top: 994, right: 1920, bottom: 1032 }, false)
        );
        // Degenerate fallback
        assert_eq!(
            finalize_bar_rect(RECT::default(), bounds, BarEdge::Bottom, t),
            (proposed, true)
        );

        // Left
        let proposed = propose_bar_rect(bounds, BarEdge::Left, t);
        assert_eq!(proposed, RECT { left: 0, top: 0, right: 38, bottom: 1080 });
        // Trimmed at bottom by a 48px bottom taskbar and shifted right by a 60px left bar
        let queried = RECT { left: 60, top: 0, right: 38, bottom: 1032 };
        assert_eq!(
            finalize_bar_rect(queried, bounds, BarEdge::Left, t),
            (RECT { left: 60, top: 0, right: 98, bottom: 1032 }, false)
        );
        // Degenerate zero-height fallback
        assert_eq!(
            finalize_bar_rect(RECT::default(), bounds, BarEdge::Left, t),
            (proposed, true)
        );

        // Right
        let proposed = propose_bar_rect(bounds, BarEdge::Right, t);
        assert_eq!(proposed, RECT { left: 1882, top: 0, right: 1920, bottom: 1080 });
        // Trimmed at bottom by a 48px bottom taskbar and shifted left by a 60px right bar
        let queried = RECT { left: 1882, top: 0, right: 1860, bottom: 1032 };
        assert_eq!(
            finalize_bar_rect(queried, bounds, BarEdge::Right, t),
            (RECT { left: 1822, top: 0, right: 1860, bottom: 1032 }, false)
        );
        // Degenerate fallback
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
        // (current, fg covers primary, fg on primary, remembered app still covers) -> hidden
        // game regains focus after we showed ourselves: hide again
        assert!(next_fullscreen(false, true, true, true));
        // normal window on primary: show
        assert!(!next_fullscreen(true, false, true, true));
        // click on the other monitor while the game is still up: stay hidden
        assert!(next_fullscreen(true, false, false, true));
        // game closed, focus lands on the other monitor: show
        assert!(!next_fullscreen(true, false, false, false));
        // already shown, click on the other monitor: stay shown
        assert!(!next_fullscreen(false, false, false, true));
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
        assert!(is_ordinary_maximized(0x15CF0000)); // maximized, with title bar
        assert!(!is_ordinary_maximized(0x95000000)); // maximized borderless popup
        assert!(!is_ordinary_maximized(0x14CF0000)); // restored, with title bar
    }

    #[test]
    fn location_filter_only_matches_foreground_window_moves() {
        assert!(is_foreground_window_move(0, 0, 0x100, 0x100));
        assert!(!is_foreground_window_move(-9 /* OBJID_CURSOR */, 0, 0x100, 0x100));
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
    fn unchanged_reposition_releases_last_rect_before_callback() {
        let rc = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 38,
        };
        *LAST_RECT.lock().unwrap() = Some(rc);

        let mut was_unlocked = false;
        let mut observed = None;
        let skipped = skip_if_rect_unchanged(
            false,
            false,
            rc,
            || Some(rc),
            || {
                // island::reposition_if_moved calls last_bar_rect() on the same thread;
                // check with try_lock() first so a regression fails instead of hanging.
                was_unlocked = LAST_RECT.try_lock().is_ok();
                if was_unlocked {
                    observed = last_bar_rect();
                }
            },
        );

        *LAST_RECT.lock().unwrap() = None;

        assert!(skipped);
        assert!(
            was_unlocked,
            "LAST_RECT must be released before calling into other modules"
        );
        assert_eq!(observed, Some(rc));
    }
}
