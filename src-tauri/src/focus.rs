use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, MA_NOACTIVATE,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WM_MOUSEACTIVATE,
    WM_NCDESTROY, WS_EX_NOACTIVATE,
};

use crate::logger;

const NO_ACTIVATE_TOP_SUBCLASS_ID: usize = 2001;

/// Applies non-activating behavior to a Tauri WebView2 top-level window:
/// (a) Sets WS_EX_NOACTIVATE on the top-level HWND (paired with Tauri's `focusable(false)`).
/// (b) Subclasses the top-level HWND to return MA_NOACTIVATE on WM_MOUSEACTIVATE.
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
        } else {
            logger::info(format!(
                "apply_no_activate installed on top HWND {:#x}",
                hwnd.0 as usize
            ));
        }
    }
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
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(top_no_activate_subclass_proc), uidsubclass);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}
