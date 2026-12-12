use std::fs::{self, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Wry};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::config::{ClockDigits, ColorMode, MarginConfig, Material};
use crate::{appbar, config, logger};

struct TrayHandles {
    tray: TrayIcon<Wry>,
    material_glass: CheckMenuItem<Wry>,
    material_solid: CheckMenuItem<Wry>,
    mode_dark: CheckMenuItem<Wry>,
    mode_light: CheckMenuItem<Wry>,
    digits_inter: CheckMenuItem<Wry>,
    digits_dot: CheckMenuItem<Wry>,
    widgets_enabled: CheckMenuItem<Wry>,
    widget_show_clock: CheckMenuItem<Wry>,
    widget_show_now_playing: CheckMenuItem<Wry>,
    widget_show_system: CheckMenuItem<Wry>,
    widget_show_batteries: CheckMenuItem<Wry>,
    widget_show_pomodoro: CheckMenuItem<Wry>,
    widget_show_notes: CheckMenuItem<Wry>,
    widget_show_weather: CheckMenuItem<Wry>,
    widgets_edit: CheckMenuItem<Wry>,
    autostart: CheckMenuItem<Wry>,
}

static TRAY_HANDLES: OnceLock<Mutex<TrayHandles>> = OnceLock::new();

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

pub fn init(app: &AppHandle, initial_cfg: &MarginConfig) {
    let material_glass = match CheckMenuItem::with_id(
        app,
        "material_glass",
        "Glass",
        true,
        initial_cfg.appearance.material == Material::Glass,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create material_glass item: {e}"));
            return;
        }
    };
    let material_solid = match CheckMenuItem::with_id(
        app,
        "material_solid",
        "Solid",
        true,
        initial_cfg.appearance.material == Material::Solid,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create material_solid item: {e}"));
            return;
        }
    };

    let mode_dark = match CheckMenuItem::with_id(
        app,
        "mode_dark",
        "Dark",
        true,
        initial_cfg.appearance.mode == ColorMode::Dark,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create mode_dark item: {e}"));
            return;
        }
    };
    let mode_light = match CheckMenuItem::with_id(
        app,
        "mode_light",
        "Light",
        true,
        initial_cfg.appearance.mode == ColorMode::Light,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create mode_light item: {e}"));
            return;
        }
    };

    let digits_inter = match CheckMenuItem::with_id(
        app,
        "digits_inter",
        "Inter",
        true,
        initial_cfg.modules.clock.digits == ClockDigits::Inter,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create digits_inter item: {e}"));
            return;
        }
    };
    let digits_dot = match CheckMenuItem::with_id(
        app,
        "digits_dot",
        "Dot matrix",
        true,
        initial_cfg.modules.clock.digits == ClockDigits::Dot,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create digits_dot item: {e}"));
            return;
        }
    };

    let widgets_enabled = match CheckMenuItem::with_id(
        app,
        "widgets_enabled",
        "Desktop widgets",
        true,
        initial_cfg.widgets.enabled,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create widgets_enabled item: {e}"));
            return;
        }
    };

    let widget_show_clock = match CheckMenuItem::with_id(
        app,
        "widget_show_clock",
        "Clock",
        true,
        initial_cfg.widgets.clock.enabled,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create widget_show_clock item: {e}"));
            return;
        }
    };
    let widget_show_now_playing = match CheckMenuItem::with_id(
        app,
        "widget_show_now_playing",
        "Now playing",
        true,
        initial_cfg.widgets.now_playing.enabled,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!(
                "tray: failed to create widget_show_now_playing item: {e}"
            ));
            return;
        }
    };
    let widget_show_system = match CheckMenuItem::with_id(
        app,
        "widget_show_system",
        "System monitor",
        true,
        initial_cfg.widgets.system.enabled,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create widget_show_system item: {e}"));
            return;
        }
    };
    let widget_show_batteries = match CheckMenuItem::with_id(
        app,
        "widget_show_batteries",
        "Batteries",
        true,
        initial_cfg.widgets.batteries.enabled,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!(
                "tray: failed to create widget_show_batteries item: {e}"
            ));
            return;
        }
    };
    let widget_show_pomodoro = match CheckMenuItem::with_id(
        app,
        "widget_show_pomodoro",
        "Focus timer",
        true,
        initial_cfg.widgets.pomodoro.enabled,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!(
                "tray: failed to create widget_show_pomodoro item: {e}"
            ));
            return;
        }
    };
    let widget_show_notes = match CheckMenuItem::with_id(
        app,
        "widget_show_notes",
        "Notes",
        true,
        initial_cfg.widgets.notes.enabled,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create widget_show_notes item: {e}"));
            return;
        }
    };
    let widget_show_weather = match CheckMenuItem::with_id(
        app,
        "widget_show_weather",
        "Weather",
        true,
        initial_cfg.widgets.weather.enabled,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!(
                "tray: failed to create widget_show_weather item: {e}"
            ));
            return;
        }
    };

    let widgets_edit = match CheckMenuItem::with_id(
        app,
        "widgets_edit",
        "Edit widgets",
        true,
        crate::edit_mode::is_active(),
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create widgets_edit item: {e}"));
            return;
        }
    };

    let autostart = match CheckMenuItem::with_id(
        app,
        "autostart",
        "Start with Windows",
        true,
        initial_cfg.general.autostart,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create autostart item: {e}"));
            return;
        }
    };

    let menu_res = (|| -> tauri::Result<Menu<Wry>> {
        let material_sub =
            Submenu::with_items(app, "Material", true, &[&material_glass, &material_solid])?;
        let mode_sub = Submenu::with_items(app, "Mode", true, &[&mode_dark, &mode_light])?;
        let digits_sub =
            Submenu::with_items(app, "Clock digits", true, &[&digits_inter, &digits_dot])?;
        let widgets_shown_sub = Submenu::with_items(
            app,
            "Widgets shown",
            true,
            &[
                &widget_show_clock,
                &widget_show_now_playing,
                &widget_show_system,
                &widget_show_batteries,
                &widget_show_pomodoro,
                &widget_show_notes,
                &widget_show_weather,
            ],
        )?;
        let settings = MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
        let open_config =
            MenuItem::with_id(app, "open_config", "Open config.toml", true, None::<&str>)?;
        let open_user_css =
            MenuItem::with_id(app, "open_user_css", "Open user.css", true, None::<&str>)?;
        let open_logs =
            MenuItem::with_id(app, "open_logs", "Open logs folder", true, None::<&str>)?;
        let reload =
            MenuItem::with_id(app, "reload_config", "Reload config", true, None::<&str>)?;
        let sep = PredefinedMenuItem::separator(app)?;
        let quit = MenuItem::with_id(app, "quit", "Quit Margin", true, None::<&str>)?;

        Menu::with_items(
            app,
            &[
                &settings,
                &material_sub,
                &mode_sub,
                &digits_sub,
                &widgets_enabled,
                &widgets_shown_sub,
                &widgets_edit,
                &autostart,
                &open_config,
                &open_user_css,
                &open_logs,
                &reload,
                &sep,
                &quit,
            ],
        )
    })();

    let menu = match menu_res {
        Ok(m) => m,
        Err(e) => {
            logger::error(format!("tray: failed to build menu: {e}"));
            return;
        }
    };

    let mut builder = TrayIconBuilder::with_id("margin-tray")
        .menu(&menu)
        .tooltip(tooltip_for(initial_cfg))
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| handle_menu_event(app, event.id.as_ref()));

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    match builder.build(app) {
        Ok(tray) => {
            let _ = TRAY_HANDLES.set(Mutex::new(TrayHandles {
                tray,
                material_glass,
                material_solid,
                mode_dark,
                mode_light,
                digits_inter,
                digits_dot,
                widgets_enabled,
                widget_show_clock,
                widget_show_now_playing,
                widget_show_system,
                widget_show_batteries,
                widget_show_pomodoro,
                widget_show_notes,
                widget_show_weather,
                widgets_edit,
                autostart,
            }));
            logger::info("System tray icon initialized");
        }
        Err(e) => {
            logger::error(format!("tray: TrayIconBuilder::build failed: {e}"));
        }
    }
}

pub fn sync_with_config(cfg: &MarginConfig) {
    let Some(lock) = TRAY_HANDLES.get() else {
        return;
    };
    let Ok(handles) = lock.lock() else {
        return;
    };

    let _ = handles
        .material_glass
        .set_checked(cfg.appearance.material == Material::Glass);
    let _ = handles
        .material_solid
        .set_checked(cfg.appearance.material == Material::Solid);
    let _ = handles
        .mode_dark
        .set_checked(cfg.appearance.mode == ColorMode::Dark);
    let _ = handles
        .mode_light
        .set_checked(cfg.appearance.mode == ColorMode::Light);
    let _ = handles
        .digits_inter
        .set_checked(cfg.modules.clock.digits == ClockDigits::Inter);
    let _ = handles
        .digits_dot
        .set_checked(cfg.modules.clock.digits == ClockDigits::Dot);
    let _ = handles
        .widgets_enabled
        .set_checked(cfg.widgets.enabled);
    let _ = handles
        .widget_show_clock
        .set_checked(cfg.widgets.clock.enabled);
    let _ = handles
        .widget_show_now_playing
        .set_checked(cfg.widgets.now_playing.enabled);
    let _ = handles
        .widget_show_system
        .set_checked(cfg.widgets.system.enabled);
    let _ = handles
        .widget_show_batteries
        .set_checked(cfg.widgets.batteries.enabled);
    let _ = handles
        .widget_show_pomodoro
        .set_checked(cfg.widgets.pomodoro.enabled);
    let _ = handles
        .widget_show_notes
        .set_checked(cfg.widgets.notes.enabled);
    let _ = handles
        .widget_show_weather
        .set_checked(cfg.widgets.weather.enabled);
    let _ = handles.autostart.set_checked(cfg.general.autostart);

    let _ = handles.tray.set_tooltip(Some(tooltip_for(cfg)));
}

/// Keeps the tray's "Edit widgets" check mark in step with Edit Widgets mode.
pub fn set_edit_mode_checked(on: bool) {
    let Some(lock) = TRAY_HANDLES.get() else {
        return;
    };
    if let Ok(handles) = lock.lock() {
        let _ = handles.widgets_edit.set_checked(on);
    }
}

fn apply_config_edit(section: &str, key: &str, value: impl Into<toml_edit::Value>) {
    let val: toml_edit::Value = value.into();
    let display = val.to_string();
    if let Err(e) = config::update_config_key(section, key, val) {
        logger::warn(format!(
            "tray: failed to set {section}.{key} = {display}: {e}"
        ));
        // Re-sync checkmarks so the menu reflects the actual last-good config.
        let payload = config::current_payload();
        sync_with_config(&payload.config);
    }
}

fn handle_menu_event(app: &AppHandle, id: &str) {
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
                let _ = OpenOptions::new().create(true).write(true).open(&path);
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
            config::reload_now(app);
        }
        "quit" => {
            logger::info("quit requested from tray");
            appbar::unregister_all();
            app.exit(0);
        }
        _ => {}
    }
}
