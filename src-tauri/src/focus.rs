use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE,
    MA_NOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    WM_CREATE, WM_MOUSEACTIVATE, WM_NCDESTROY, WM_PARENTNOTIFY, WS_EX_NOACTIVATE,
};

use crate::logger;

const NO_ACTIVATE_TOP_SUBCLASS_ID: usize = 2001;
const NO_ACTIVATE_CHILD_SUBCLASS_ID: usize = 2002;

/// Applies non-activating behavior to a Tauri WebView2 window:
/// (a) Sets WS_EX_NOACTIVATE on the top-level HWND (paired with Tauri's `focusable(false)`).
/// (b) Subclasses the top-level HWND and all WebView2 child HWNDs (including late-created ones
///     via WM_PARENTNOTIFY) to return MA_NOACTIVATE on WM_MOUSEACTIVATE.
pub fn apply_no_activate(hwnd: HWND) {
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_style = ex_style | (WS_EX_NOACTIVATE.0 as isize);
        if new_style != ex_style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_style);
            if let Err(e) = SetWindowPos(
                hwnd,
                HWND::default(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            ) {
                logger::warn(format!(
                    "apply_no_activate: SetWindowPos(SWP_FRAMECHANGED) failed for HWND {:#x}: {e}",
                    hwnd.0 as usize
                ));
            }
        }

        let top_ok = SetWindowSubclass(
            hwnd,
            Some(top_no_activate_subclass_proc),
            NO_ACTIVATE_TOP_SUBCLASS_ID,
            0,
        )
        .as_bool();
        if !top_ok {
            logger::warn(format!(
                "apply_no_activate: SetWindowSubclass failed on top HWND {:#x}",
                hwnd.0 as usize
            ));
        }
    }

    let child_count = subclass_children(hwnd);
    logger::info(format!(
        "apply_no_activate installed on HWND {:#x} (subclassed {} child HWNDs)",
        hwnd.0 as usize, child_count
    ));
}

pub fn subclass_children(parent: HWND) -> usize {
    let mut count: usize = 0;
    unsafe {
        let _ = EnumChildWindows(
            parent,
            Some(enum_child_callback),
            LPARAM(&mut count as *mut usize as isize),
        );
    }
    count
}

unsafe extern "system" fn enum_child_callback(child: HWND, lparam: LPARAM) -> BOOL {
    let ok = SetWindowSubclass(
        child,
        Some(child_no_activate_subclass_proc),
        NO_ACTIVATE_CHILD_SUBCLASS_ID,
        0,
    )
    .as_bool();
    if ok {
        let count_ptr = lparam.0 as *mut usize;
        if !count_ptr.is_null() {
            *count_ptr += 1;
        }
    }
    BOOL(1)
}

unsafe extern "system" fn top_no_activate_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    _dwrefdata: usize,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_PARENTNOTIFY => {
            let event = (wparam.0 & 0xFFFF) as u32;
            if event == WM_CREATE {
                let _ = subclass_children(hwnd);
            }
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(top_no_activate_subclass_proc), uidsubclass);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn child_no_activate_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    _dwrefdata: usize,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_PARENTNOTIFY => {
            let event = (wparam.0 & 0xFFFF) as u32;
            if event == WM_CREATE {
                let _ = subclass_children(hwnd);
            }
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(child_no_activate_subclass_proc), uidsubclass);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}
