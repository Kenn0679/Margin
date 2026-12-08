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

use crate::config::{BackdropPreset, MarginConfig, ThemeKind};
use crate::{appbar, config, logger};

struct TrayHandles {
    tray: TrayIcon<Wry>,
    theme_cozy: CheckMenuItem<Wry>,
    theme_glass: CheckMenuItem<Wry>,
    preset_paper: CheckMenuItem<Wry>,
    preset_frosted: CheckMenuItem<Wry>,
    preset_mist: CheckMenuItem<Wry>,
    preset_smoke: CheckMenuItem<Wry>,
    preset_clear: CheckMenuItem<Wry>,
    autostart: CheckMenuItem<Wry>,
}

static TRAY_HANDLES: OnceLock<Mutex<TrayHandles>> = OnceLock::new();

fn theme_label(theme: ThemeKind) -> &'static str {
    match theme {
        ThemeKind::Cozy => "cozy",
        ThemeKind::Glass => "glass",
    }
}

fn preset_label(preset: BackdropPreset) -> &'static str {
    match preset {
        BackdropPreset::Paper => "paper",
        BackdropPreset::Frosted => "frosted",
        BackdropPreset::Mist => "mist",
        BackdropPreset::Smoke => "smoke",
        BackdropPreset::Clear => "clear",
    }
}

fn tooltip_for(cfg: &MarginConfig) -> String {
    format!(
        "Margin – {} / {}",
        theme_label(cfg.general.theme),
        preset_label(cfg.backdrop.preset)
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
    let theme_cozy = match CheckMenuItem::with_id(
        app,
        "theme_cozy",
        "Cozy",
        true,
        initial_cfg.general.theme == ThemeKind::Cozy,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create theme_cozy item: {e}"));
            return;
        }
    };
    let theme_glass = match CheckMenuItem::with_id(
        app,
        "theme_glass",
        "Glass",
        true,
        initial_cfg.general.theme == ThemeKind::Glass,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create theme_glass item: {e}"));
            return;
        }
    };

    let preset_paper = match CheckMenuItem::with_id(
        app,
        "preset_paper",
        "Paper",
        true,
        initial_cfg.backdrop.preset == BackdropPreset::Paper,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create preset_paper item: {e}"));
            return;
        }
    };
    let preset_frosted = match CheckMenuItem::with_id(
        app,
        "preset_frosted",
        "Frosted",
        true,
        initial_cfg.backdrop.preset == BackdropPreset::Frosted,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create preset_frosted item: {e}"));
            return;
        }
    };
    let preset_mist = match CheckMenuItem::with_id(
        app,
        "preset_mist",
        "Mist",
        true,
        initial_cfg.backdrop.preset == BackdropPreset::Mist,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create preset_mist item: {e}"));
            return;
        }
    };
    let preset_smoke = match CheckMenuItem::with_id(
        app,
        "preset_smoke",
        "Smoke",
        true,
        initial_cfg.backdrop.preset == BackdropPreset::Smoke,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create preset_smoke item: {e}"));
            return;
        }
    };
    let preset_clear = match CheckMenuItem::with_id(
        app,
        "preset_clear",
        "Clear",
        true,
        initial_cfg.backdrop.preset == BackdropPreset::Clear,
        None::<&str>,
    ) {
        Ok(i) => i,
        Err(e) => {
            logger::error(format!("tray: failed to create preset_clear item: {e}"));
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
        let theme_sub = Submenu::with_items(app, "Theme", true, &[&theme_cozy, &theme_glass])?;
        let bg_sub = Submenu::with_items(
            app,
            "Background",
            true,
            &[
                &preset_paper,
                &preset_frosted,
                &preset_mist,
                &preset_smoke,
                &preset_clear,
            ],
        )?;
        let open_config = MenuItem::with_id(app, "open_config", "Open config.toml", true, None::<&str>)?;
        let open_user_css = MenuItem::with_id(app, "open_user_css", "Open user.css", true, None::<&str>)?;
        let open_logs = MenuItem::with_id(app, "open_logs", "Open logs folder", true, None::<&str>)?;
        let reload = MenuItem::with_id(app, "reload_config", "Reload config", true, None::<&str>)?;
        let sep = PredefinedMenuItem::separator(app)?;
        let quit = MenuItem::with_id(app, "quit", "Quit Margin", true, None::<&str>)?;

        Menu::with_items(
            app,
            &[
                &theme_sub,
                &bg_sub,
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
                theme_cozy,
                theme_glass,
                preset_paper,
                preset_frosted,
                preset_mist,
                preset_smoke,
                preset_clear,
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
        .theme_cozy
        .set_checked(cfg.general.theme == ThemeKind::Cozy);
    let _ = handles
        .theme_glass
        .set_checked(cfg.general.theme == ThemeKind::Glass);

    let _ = handles
        .preset_paper
        .set_checked(cfg.backdrop.preset == BackdropPreset::Paper);
    let _ = handles
        .preset_frosted
        .set_checked(cfg.backdrop.preset == BackdropPreset::Frosted);
    let _ = handles
        .preset_mist
        .set_checked(cfg.backdrop.preset == BackdropPreset::Mist);
    let _ = handles
        .preset_smoke
        .set_checked(cfg.backdrop.preset == BackdropPreset::Smoke);
    let _ = handles
        .preset_clear
        .set_checked(cfg.backdrop.preset == BackdropPreset::Clear);
    let _ = handles.autostart.set_checked(cfg.general.autostart);

    let _ = handles.tray.set_tooltip(Some(tooltip_for(cfg)));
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
        "theme_cozy" => apply_config_edit("general", "theme", "cozy"),
        "theme_glass" => apply_config_edit("general", "theme", "glass"),
        "preset_paper" => apply_config_edit("backdrop", "preset", "paper"),
        "preset_frosted" => apply_config_edit("backdrop", "preset", "frosted"),
        "preset_mist" => apply_config_edit("backdrop", "preset", "mist"),
        "preset_smoke" => apply_config_edit("backdrop", "preset", "smoke"),
        "preset_clear" => apply_config_edit("backdrop", "preset", "clear"),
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
            appbar::unregister();
            app.exit(0);
        }
        _ => {}
    }
}
