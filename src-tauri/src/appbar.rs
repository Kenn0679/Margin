use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Mutex;

use windows::core::w;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::UI::Shell::{
    DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SetWindowSubclass, ABE_TOP, ABM_NEW,
    ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_FULLSCREENAPP, ABN_POSCHANGED, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, RegisterWindowMessageW, SetWindowPos, ShowWindow, HWND_TOPMOST,
    SET_WINDOW_POS_FLAGS, SPI_SETWORKAREA, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_NCDESTROY, WM_SETTINGCHANGE,
};

use crate::logger;
use crate::monitor;

const APPBAR_SUBCLASS_ID: usize = 1001;

static BAR_HWND: AtomicIsize = AtomicIsize::new(0);
static REGISTERED: AtomicBool = AtomicBool::new(false);
static REPOSITIONING: AtomicBool = AtomicBool::new(false);
static FULLSCREEN: AtomicBool = AtomicBool::new(false);
static CALLBACK_MSG: AtomicU32 = AtomicU32::new(0);
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
static LAST_RECT: Mutex<Option<RECT>> = Mutex::new(None);

fn make_abd(hwnd: HWND) -> APPBARDATA {
    APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        uCallbackMessage: CALLBACK_MSG.load(Ordering::Relaxed),
        uEdge: ABE_TOP,
        rc: RECT::default(),
        lParam: LPARAM(0),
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
    install_ctrl_c_handler();
}

fn register_abm_new(hwnd: HWND) {
    let mut abd = make_abd(hwnd);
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

fn reposition_inner(hwnd: HWND, force: bool) -> Result<(), String> {
    let Some(mon) = monitor::resolve_primary_monitor(hwnd) else {
        return Err("reposition: primary monitor unavailable".to_string());
    };

    let height_px = mon.bar_height_px();
    let mut abd = make_abd(hwnd);
    abd.uEdge = ABE_TOP;
    abd.rc = RECT {
        left: mon.bounds.left,
        top: mon.bounds.top,
        right: mon.bounds.right,
        bottom: mon.bounds.top + height_px,
    };

    unsafe {
        SHAppBarMessage(ABM_QUERYPOS, &mut abd);
    }
    abd.rc.bottom = abd.rc.top + height_px;

    if abd.rc.right <= abd.rc.left || abd.rc.bottom <= abd.rc.top {
        logger::warn(format!(
            "ABM_QUERYPOS returned degenerate rect ({}, {}, {}, {}); falling back to primary bounds",
            abd.rc.left, abd.rc.top, abd.rc.right, abd.rc.bottom
        ));
        abd.rc = RECT {
            left: mon.bounds.left,
            top: mon.bounds.top,
            right: mon.bounds.right,
            bottom: mon.bounds.top + height_px,
        };
    }

    if !force {
        if let Ok(guard) = LAST_RECT.lock() {
            if let Some(prev) = *guard {
                let mut cur = RECT::default();
                let got_cur = unsafe { GetWindowRect(hwnd, &mut cur) }.is_ok();
                if prev == abd.rc && got_cur && cur == abd.rc {
                    return Ok(());
                }
            }
        }
    }

    unsafe {
        SHAppBarMessage(ABM_SETPOS, &mut abd);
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
        "AppBar positioned: rect=({}, {}, {}, {}) size={}x{} dpi={} primary_bounds=({}, {}, {}, {})",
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

fn set_fullscreen(hwnd: HWND, entering: bool) {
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
    if !REGISTERED.swap(false, Ordering::SeqCst) {
        return;
    }
    let raw = BAR_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    let mut abd = make_abd(hwnd);
    unsafe {
        SHAppBarMessage(ABM_REMOVE, &mut abd);
    }
    logger::info(format!("ABM_REMOVE called for HWND {:#x}", raw as usize));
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
                set_fullscreen(hwnd, entering);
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
        register_abm_new(hwnd);
        // A restarted shell will not send the matching "leaving fullscreen" notification.
        set_fullscreen(hwnd, false);
        return LRESULT(0);
    }

    match msg {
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
            unregister();
            let _ = RemoveWindowSubclass(hwnd, Some(appbar_subclass_proc), uidsubclass);
        }
        _ => {}
    }

    DefSubclassProc(hwnd, msg, wparam, lparam)
}
