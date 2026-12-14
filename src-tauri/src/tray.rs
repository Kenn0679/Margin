use std::fs::{self, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, DestroyMenu, GetCursorPos,
    GetSystemMetrics, LoadImageW, PostMessageW, RegisterWindowMessageW, SetForegroundWindow,
    TrackPopupMenu, HICON, HMENU, IMAGE_ICON, LR_DEFAULTCOLOR, MENU_ITEM_FLAGS, MF_CHECKED,
    MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSGFLT_ALLOW, SM_CXSMICON, SM_CYSMICON,
    SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, WM_APP,
    WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
};

use crate::config::{ClockDigits, ColorMode, MarginConfig, Material};
use crate::{appbar, config, logger};

const WM_TRAY: u32 = WM_APP + 0x32;
const TRAY_ID: u32 = 1;
/// The app icon resource (`build.rs`); the Settings window uses it too.
pub const APP_ICON_ID: u16 = 32512;

static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static ICON: AtomicIsize = AtomicIsize::new(0);

/// One row of the tray menu. The menu is built from the live config each time it opens, so its
/// check marks always match config and Edit Widgets mode.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuEntry {
    Item {
        id: &'static str,
        label: &'static str,
        checked: Option<bool>,
    },
    Submenu {
        label: &'static str,
        items: Vec<MenuEntry>,
    },
    Separator,
}

fn check(id: &'static str, label: &'static str, on: bool) -> MenuEntry {
    MenuEntry::Item {
        id,
        label,
        checked: Some(on),
    }
}

fn item(id: &'static str, label: &'static str) -> MenuEntry {
    MenuEntry::Item {
        id,
        label,
        checked: None,
    }
}

/// The tray menu for `cfg` (same items, order and labels as the Tauri menu it replaces).
pub fn menu_model(cfg: &MarginConfig, editing: bool) -> Vec<MenuEntry> {
    let w = &cfg.widgets;
    vec![
        item("settings", "Settings…"),
        item("launcher", "App launcher"),
        MenuEntry::Submenu {
            label: "Material",
            items: vec![
                check("material_glass", "Glass", cfg.appearance.material == Material::Glass),
                check("material_solid", "Solid", cfg.appearance.material == Material::Solid),
            ],
        },
        MenuEntry::Submenu {
            label: "Mode",
            items: vec![
                check("mode_dark", "Dark", cfg.appearance.mode == ColorMode::Dark),
                check("mode_light", "Light", cfg.appearance.mode == ColorMode::Light),
            ],
        },
        MenuEntry::Submenu {
            label: "Clock digits",
            items: vec![
                check("digits_inter", "Inter", cfg.modules.clock.digits == ClockDigits::Inter),
                check("digits_dot", "Dot matrix", cfg.modules.clock.digits == ClockDigits::Dot),
            ],
        },
        check("widgets_enabled", "Desktop widgets", w.enabled),
        MenuEntry::Submenu {
            label: "Widgets shown",
            items: vec![
                check("widget_show_clock", "Clock", w.clock.enabled),
                check("widget_show_now_playing", "Now playing", w.now_playing.enabled),
                check("widget_show_system", "System monitor", w.system.enabled),
                check("widget_show_batteries", "Batteries", w.batteries.enabled),
                check("widget_show_pomodoro", "Focus timer", w.pomodoro.enabled),
                check("widget_show_notes", "Notes", w.notes.enabled),
                check("widget_show_weather", "Weather", w.weather.enabled),
            ],
        },
        check("widgets_edit", "Edit widgets", editing),
        check("autostart", "Start with Windows", cfg.general.autostart),
        item("open_config", "Open config.toml"),
        item("open_user_css", "Open user.css"),
        item("open_logs", "Open logs folder"),
        item("reload_config", "Reload config"),
        MenuEntry::Separator,
        item("quit", "Quit Margin"),
    ]
}

fn tooltip_for(cfg: &MarginConfig) -> String {
    format!(
        "Margin – {} / {}",
        cfg.appearance.material.as_str(),
        cfg.appearance.mode.as_str()
    )
}

fn open_with_shell(path: &Path) {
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
    nid.uFlags = NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    let icon = ICON.load(Ordering::SeqCst);
    if icon != 0 {
        nid.uFlags |= NIF_ICON;
        nid.hIcon = HICON(icon as *mut _);
    }
    set_tip(&mut nid, &tooltip_for(cfg));
    unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() }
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
    nid.uFlags = NIF_TIP;
    set_tip(&mut nid, &tooltip_for(cfg));
    let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
}

/// Appends `entries` to `menu`; command ids are indexes into `ids` plus one.
unsafe fn fill_menu(menu: HMENU, entries: &[MenuEntry], ids: &mut Vec<&'static str>) {
    for entry in entries {
        match entry {
            MenuEntry::Item { id, label, checked } => {
                ids.push(*id);
                let flags: MENU_ITEM_FLAGS = match checked {
                    Some(true) => MF_STRING | MF_CHECKED,
                    Some(false) => MF_STRING | MF_UNCHECKED,
                    None => MF_STRING,
                };
                let text = windows::core::HSTRING::from(*label);
                let _ = AppendMenuW(menu, flags, ids.len(), &text);
            }
            MenuEntry::Submenu { label, items } => {
                let Ok(sub) = CreatePopupMenu() else {
                    continue;
                };
                fill_menu(sub, items, ids);
                let text = windows::core::HSTRING::from(*label);
                // The parent menu owns `sub` and destroys it with itself.
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &text);
            }
            MenuEntry::Separator => {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
        }
    }
}

/// Shows the tray menu at the cursor and runs the chosen item (main thread).
fn show_menu(hwnd: HWND) {
    let cfg = config::current_payload().config;
    let model = menu_model(&cfg, crate::edit_mode::is_active());
    let mut ids = Vec::new();
    let cmd = unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        fill_menu(menu, &model, &mut ids);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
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
    if let Some(id) = cmd.checked_sub(1).and_then(|i| ids.get(i)) {
        handle_menu_event(id);
    }
}

/// Tray messages for the dispatcher window; `None` when `msg` is not the tray's.
pub fn on_message(hwnd: HWND, msg: u32, _wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if msg == WM_TRAY {
        // Left and right click both open the menu, as before.
        if matches!(lparam.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP) {
            show_menu(hwnd);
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

fn apply_config_edit(section: &str, key: &str, value: impl Into<toml_edit::Value>) {
    let val: toml_edit::Value = value.into();
    let display = val.to_string();
    if let Err(e) = config::update_config_key(section, key, val) {
        logger::warn(format!(
            "tray: failed to set {section}.{key} = {display}: {e}"
        ));
    }
}

fn handle_menu_event(id: &str) {
    match id {
        "material_glass" => apply_config_edit("appearance", "material", "glass"),
        "material_solid" => apply_config_edit("appearance", "material", "solid"),
        "mode_dark" => apply_config_edit("appearance", "mode", "dark"),
        "mode_light" => apply_config_edit("appearance", "mode", "light"),
        "digits_inter" => apply_config_edit("modules.clock", "digits", "inter"),
        "digits_dot" => apply_config_edit("modules.clock", "digits", "dot"),
        "widgets_enabled" => {
            let next = !config::current_payload().config.widgets.enabled;
            apply_config_edit("widgets", "enabled", next);
        }
        "widget_show_clock" => {
            let next = !config::current_payload().config.widgets.clock.enabled;
            apply_config_edit("widgets.clock", "enabled", next);
        }
        "widget_show_now_playing" => {
            let next = !config::current_payload().config.widgets.now_playing.enabled;
            apply_config_edit("widgets.now_playing", "enabled", next);
        }
        "widget_show_system" => {
            let next = !config::current_payload().config.widgets.system.enabled;
            apply_config_edit("widgets.system", "enabled", next);
        }
        "widget_show_batteries" => {
            let next = !config::current_payload().config.widgets.batteries.enabled;
            apply_config_edit("widgets.batteries", "enabled", next);
        }
        "widget_show_pomodoro" => {
            let next = !config::current_payload().config.widgets.pomodoro.enabled;
            apply_config_edit("widgets.pomodoro", "enabled", next);
        }
        "widget_show_notes" => {
            let next = !config::current_payload().config.widgets.notes.enabled;
            apply_config_edit("widgets.notes", "enabled", next);
        }
        "widget_show_weather" => {
            let next = !config::current_payload().config.widgets.weather.enabled;
            apply_config_edit("widgets.weather", "enabled", next);
        }
        "widgets_edit" => crate::edit_mode::request_toggle(),
        "settings" => crate::settings::request_open(),
        "launcher" => crate::launcher::request_open(),
        "autostart" => {
            let next = !config::current_payload().config.general.autostart;
            apply_config_edit("general", "autostart", next);
        }
        "open_config" => {
            let path = config::config_dir().join("config.toml");
            open_with_shell(&path);
        }
        "open_user_css" => {
            let dir = config::config_dir();
            let _ = fs::create_dir_all(&dir);
            let path = dir.join("user.css");
            if !path.exists() {
                let _ = OpenOptions::new().create(true).truncate(false).write(true).open(&path);
            }
            open_with_shell(&path);
        }
        "open_logs" => {
            let dir = logger::logs_dir();
            let _ = fs::create_dir_all(&dir);
            open_with_shell(&dir);
        }
        "reload_config" => {
            logger::info("tray: reload config requested");
            config::reload_now();
        }
        "quit" => quit("tray"),
        _ => {}
    }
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

    fn ids(entries: &[MenuEntry], out: &mut Vec<(&'static str, Option<bool>)>) {
        for e in entries {
            match e {
                MenuEntry::Item { id, checked, .. } => out.push((id, *checked)),
                MenuEntry::Submenu { items, .. } => ids(items, out),
                MenuEntry::Separator => {}
            }
        }
    }

    #[test]
    fn menu_lists_every_handled_item_with_checks_from_config() {
        let mut cfg = MarginConfig::default();
        cfg.appearance.material = Material::Solid;
        cfg.widgets.notes.enabled = false;
        let model = menu_model(&cfg, true);
        let mut all = Vec::new();
        ids(&model, &mut all);
        assert_eq!(all.len(), 23);
        assert_eq!(all[0], ("settings", None));
        assert_eq!(all[1], ("launcher", None));
        assert_eq!(all.last(), Some(&("quit", None)));
        let get = |id: &str| all.iter().find(|(i, _)| *i == id).map(|(_, c)| *c);
        assert_eq!(get("material_glass"), Some(Some(false)));
        assert_eq!(get("material_solid"), Some(Some(true)));
        assert_eq!(get("widget_show_notes"), Some(Some(false)));
        assert_eq!(get("widgets_edit"), Some(Some(true)));
        assert_eq!(get("autostart"), Some(Some(cfg.general.autostart)));
        // A separator sits right before Quit.
        assert_eq!(model[model.len() - 2], MenuEntry::Separator);
        // Every id has a handler (unknown ids fall through to `_ => {}` silently).
        let handled = [
            "material_glass", "material_solid", "mode_dark", "mode_light", "digits_inter",
            "digits_dot", "widgets_enabled", "widget_show_clock", "widget_show_now_playing",
            "widget_show_system", "widget_show_batteries", "widget_show_pomodoro",
            "widget_show_notes", "widget_show_weather", "widgets_edit", "settings", "launcher", "autostart",
            "open_config", "open_user_css", "open_logs", "reload_config", "quit",
        ];
        for (id, _) in &all {
            assert!(handled.contains(id), "{id} has no handler");
        }
    }

    #[test]
    fn tooltip_is_truncated_to_the_shell_limit() {
        let mut nid = notify_data(HWND::default());
        set_tip(&mut nid, &"x".repeat(300));
        assert_eq!(nid.szTip[126], u16::from(b'x'));
        assert_eq!(nid.szTip[127], 0);
    }
}
