#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod active_window;
mod appbar;
mod autostart;
mod config;
mod focus;
mod guard;
mod island;
mod logger;
mod monitor;
mod theme;
mod tray;
mod wallpaper;

use tauri::{Manager, RunEvent};
use windows::Win32::Foundation::HWND;

#[tauri::command]
fn set_island_pill_rect(x: f64, y: f64, width: f64, height: f64, radius: f64) {
    island::update_pill_rect(island::PillRect {
        x,
        y,
        width,
        height,
        radius,
    });
}

#[tauri::command]
fn get_config_state() -> config::ConfigPayload {
    config::current_payload()
}

#[tauri::command]
fn ack_config_applied(window: String, revision: u64) {
    config::ack_applied(&window, revision);
}

#[tauri::command]
fn get_active_window() -> active_window::ActiveWindowPayload {
    active_window::current()
}

fn main() {
    logger::init("core.log");
    std::panic::set_hook(Box::new(|info| {
        logger::error(format!("PANIC: {info}"));
        appbar::unregister();
    }));
    logger::info(format!("margin-core starting (pid={})", std::process::id()));

    let (initial_cfg, config_loaded) = config::init_and_load();
    monitor::set_bar_logical_height(initial_cfg.bar.height);
    monitor::set_bar_edge(initial_cfg.bar.edge);

    let app = match tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|_app, argv, _cwd| {
            logger::info(format!("second instance blocked (argc={})", argv.len()));
        }))
        .invoke_handler(tauri::generate_handler![
            set_island_pill_rect,
            get_config_state,
            ack_config_applied,
            get_active_window
        ])
        .setup(move |app| {
            let Some(bar_window) = app.get_webview_window("bar") else {
                logger::error("Failed to get 'bar' webview window");
                return Ok(());
            };

            active_window::init(app.handle().clone());

            match bar_window.hwnd() {
                Ok(raw_hwnd) => {
                    let hwnd = HWND(raw_hwnd.0 as *mut std::ffi::c_void);
                    focus::apply_no_activate(hwnd);
                    appbar::register_and_install(hwnd);
                    guard::spawn(hwnd);
                }
                Err(e) => {
                    logger::error(format!("Failed to get HWND for 'bar': {e}"));
                }
            }

            if let Some(island_window) = app.get_webview_window("island") {
                match island_window.hwnd() {
                    Ok(raw_hwnd) => {
                        let hwnd = HWND(raw_hwnd.0 as *mut std::ffi::c_void);
                        island::set_glass_mode(initial_cfg.general.theme == config::ThemeKind::Glass);
                        island::init(app.handle().clone(), hwnd);
                    }
                    Err(e) => {
                        logger::error(format!("Failed to get HWND for 'island': {e}"));
                    }
                }
            } else {
                logger::error("Failed to get 'island' webview window");
            }

            theme::apply_window_effects(app.handle(), &initial_cfg);
            tray::init(app.handle(), &initial_cfg);
            // A broken config must not remove the user's autostart entry.
            if config_loaded {
                autostart::apply(initial_cfg.general.autostart);
            }
            config::start_watcher(app.handle().clone());
            wallpaper::start_worker(app.handle().clone());
            appbar::check_foreground();

            Ok(())
        })
        .build(tauri::generate_context!())
    {
        Ok(app) => app,
        Err(e) => {
            logger::error(format!("Failed to build Tauri app: {e}"));
            return;
        }
    };

    app.run(|_app_handle, event| match event {
        RunEvent::ExitRequested { .. } | RunEvent::Exit => {
            logger::info("App exiting; removing AppBar");
            appbar::unregister();
        }
        _ => {}
    });
}
