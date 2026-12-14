use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, DestroyMenu, GetCursorPos,
    GetSystemMetrics, LoadImageW, PostMessageW, RegisterWindowMessageW, SetForegroundWindow, SetMenuDefaultItem,
    TrackPopupMenu, HICON, IMAGE_ICON, LR_DEFAULTCOLOR,
    MF_SEPARATOR, MF_STRING, MSGFLT_ALLOW, SM_CXSMICON, SM_CYSMICON,
    SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, WM_APP,
    WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
};

use crate::config::MarginConfig;
use crate::{appbar, config, logger};

const WM_TRAY: u32 = WM_APP + 0x32;
const TRAY_ID: u32 = 1;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
/// The app icon resource (`build.rs`); the Settings window uses it too.
pub const APP_ICON_ID: u16 = 32512;

static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static ICON: AtomicIsize = AtomicIsize::new(0);

const SETTINGS_COMMAND: usize = 1;
const QUIT_COMMAND: usize = 2;

fn tooltip_for(_cfg: &MarginConfig) -> String {
    let shortcut = crate::settings::menu_label().replace('\t', " ? ");
    format!("Margin ? {shortcut}")
}

pub(crate) fn open_with_shell(path: &Path) {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let res = unsafe {
        ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) <= 32 {
        logger::warn(format!(
            "tray: ShellExecuteW failed for {} (code={})",
            path.display(),
            res.0 as isize
        ));
    }
}

fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        ..Default::default()
    }
}

fn set_tip(nid: &mut NOTIFYICONDATAW, tip: &str) {
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
        *dst = src;
    }
}

/// Adds the icon to the notification area (startup, and again after Explorer restarts).
fn add_icon(hwnd: HWND, cfg: &MarginConfig) -> bool {
    let mut nid = notify_data(hwnd);
    nid.uFlags = NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    nid.uCallbackMessage = WM_TRAY;
    let icon = ICON.load(Ordering::SeqCst);
    if icon != 0 {
        nid.uFlags |= NIF_ICON;
        nid.hIcon = HICON(icon as *mut _);
    }
    set_tip(&mut nid, &tooltip_for(cfg));
    unsafe {
        if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() { return false; }
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
    true
}

/// Creates the tray icon on the dispatcher window `hwnd` (main thread, once at startup).
pub fn init(hwnd: HWND, initial_cfg: &MarginConfig) {
    TRAY_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    unsafe {
        let tb = RegisterWindowMessageW(w!("TaskbarCreated"));
        TASKBAR_CREATED.store(tb, Ordering::SeqCst);
        if tb != 0 {
            let _ = ChangeWindowMessageFilterEx(hwnd, tb, MSGFLT_ALLOW, None);
        }
        let icon = GetModuleHandleW(None).ok().and_then(|hinst| {
            LoadImageW(
                hinst,
                PCWSTR(APP_ICON_ID as usize as *const u16),
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_DEFAULTCOLOR,
            )
            .ok()
        });
        match icon {
            Some(h) => ICON.store(h.0 as isize, Ordering::SeqCst),
            None => logger::warn("tray: app icon resource not found; the tray icon has no image"),
        }
    }
    if add_icon(hwnd, initial_cfg) {
        logger::info("System tray icon initialized");
    } else {
        // Explorer may not be up yet; TaskbarCreated adds the icon once it is.
        logger::warn("tray: Shell_NotifyIconW(NIM_ADD) failed; waiting for TaskbarCreated");
    }
}

/// Removes the icon from the notification area (exit).
pub fn remove() {
    let hwnd = TRAY_HWND.swap(0, Ordering::SeqCst);
    if hwnd != 0 {
        let nid = notify_data(HWND(hwnd as *mut _));
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
    }
}

/// Keeps the tooltip in step with config (main thread). The menu reads config when it opens.
pub fn sync_with_config(cfg: &MarginConfig) {
    let hwnd = TRAY_HWND.load(Ordering::SeqCst);
    if hwnd == 0 {
        return;
    }
    let mut nid = notify_data(HWND(hwnd as *mut _));
    nid.uFlags = NIF_TIP | NIF_SHOWTIP;
    set_tip(&mut nid, &tooltip_for(cfg));
    let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
}

/// Shows the tray menu at the cursor and runs the chosen item (main thread).
fn show_menu(hwnd: HWND, anchor: Option<POINT>) {
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let settings = windows::core::HSTRING::from(crate::settings::menu_label());
        let _ = AppendMenuW(menu, MF_STRING, SETTINGS_COMMAND, &settings);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, QUIT_COMMAND, w!("Quit Margin"));
        let _ = SetMenuDefaultItem(menu, SETTINGS_COMMAND as u32, 0);
        let pt = anchor.unwrap_or_else(|| {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            pt
        });
        // Without the foreground the menu would not close on an outside click.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        // The shell docs ask for a benign message after a notification-area menu.
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        cmd.0 as usize
    };
    match cmd {
        SETTINGS_COMMAND => crate::settings::request_open(),
        QUIT_COMMAND => quit("tray"),
        _ => {}
    }
}

/// Tray messages for the dispatcher window; `None` when `msg` is not the tray's.
pub fn on_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if msg == WM_TRAY {
        match lparam.0 as u32 & 0xffff {
            WM_LBUTTONUP | NIN_SELECT | NIN_KEYSELECT => crate::settings::request_open(),
            WM_CONTEXTMENU => {
                let point = POINT { x: wparam.0 as i16 as i32, y: (wparam.0 >> 16) as i16 as i32 };
                show_menu(hwnd, (point.x != -1 || point.y != -1).then_some(point));
            }
            WM_RBUTTONUP => show_menu(hwnd, None),
            _ => {}
        }
        return Some(LRESULT(0));
    }
    let tb = TASKBAR_CREATED.load(Ordering::SeqCst);
    if tb != 0 && msg == tb && TRAY_HWND.load(Ordering::SeqCst) == hwnd.0 as isize {
        logger::info("tray: TaskbarCreated; re-adding the tray icon");
        let _ = crate::app::AppHandle.run_on_main_thread(crate::wallpaper::shell_changed);
        add_icon(hwnd, &config::current_payload().config);
        // Not consumed: other handlers may want the broadcast too.
        return None;
    }
    None
}
/// Quit Margin (tray menu, bar menu): taskbar back and AppBars removed first, then the loop ends.
pub fn quit(from: &str) {
    logger::info(format!("quit requested from {from}"));
    crate::dock::restore_windows_taskbar();
    appbar::unregister_all();
    crate::app::AppHandle.exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_is_truncated_to_the_shell_limit() {
        let mut nid = notify_data(HWND::default());
        set_tip(&mut nid, &"x".repeat(300));
        assert_eq!(nid.szTip[126], u16::from(b'x'));
        assert_eq!(nid.szTip[127], 0);
    }
}
