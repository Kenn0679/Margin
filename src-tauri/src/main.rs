#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod active_window;
mod appbar;
mod autostart;
mod batteries;
mod config;
mod focus;
mod guard;
mod island;
mod logger;
mod media;
mod monitor;
mod notes;
mod pomodoro;
mod system_stats;
mod tray;
#[allow(dead_code)]
mod ui;
mod weather;
mod webview_config;
mod webview_visibility;
mod widgets;

use tauri::{Manager, RunEvent};
use windows::Win32::Foundation::HWND;

#[tauri::command]
fn set_island_pill_rect(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    radius: f64,
    expands_to_open: bool,
    is_open: bool,
) {
    island::update_pill_rect(
        island::PillRect {
            x,
            y,
            width,
            height,
            radius,
        },
        expands_to_open,
        is_open,
    );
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

#[tauri::command]
fn get_media_state() -> media::MediaPayload {
    media::current_payload()
}

#[tauri::command]
fn media_control(action: media::MediaAction, expected_source_app_id: Option<String>) {
    media::send_control(action, expected_source_app_id);
}

#[tauri::command]
fn set_widget_layout(
    widget: widgets::WidgetId,
    width: f64,
    height: f64,
    radius: f64,
    visible: bool,
) {
    widgets::update_widget_layout(widget, width, height, radius, visible);
}

#[tauri::command]
fn start_widget_drag(widget: widgets::WidgetId, offset_x: f64, offset_y: f64) {
    widgets::start_drag(widget, offset_x, offset_y);
}

#[tauri::command]
fn get_system_stats() -> system_stats::SystemStatsPayload {
    system_stats::current_payload()
}

#[tauri::command]
fn get_batteries_state() -> batteries::BatteriesPayload {
    batteries::current_payload()
}

#[tauri::command]
fn get_pomodoro_state() -> pomodoro::PomodoroPayload {
    pomodoro::current_payload()
}

#[tauri::command]
fn pomodoro_action(action: pomodoro::PomodoroAction) {
    pomodoro::handle_action(action);
}

#[tauri::command]
fn get_notes_state() -> notes::NotesPayload {
    notes::current_payload()
}

#[tauri::command]
fn notes_add(text: String) -> Result<notes::NotesPayload, String> {
    notes::add_item(text)
}

#[tauri::command]
fn notes_toggle(id: String) -> Result<notes::NotesPayload, String> {
    notes::toggle_item(id)
}

#[tauri::command]
fn notes_remove(id: String) -> Result<notes::NotesPayload, String> {
    notes::remove_item(id)
}

#[tauri::command]
async fn notes_begin_input() -> bool {
    tauri::async_runtime::spawn_blocking(widgets::begin_notes_input)
        .await
        .unwrap_or(false)
}

#[tauri::command]
fn notes_end_input(restore_previous: bool) {
    widgets::end_notes_input(restore_previous);
}

#[tauri::command]
fn get_weather_state() -> weather::WeatherPayload {
    weather::current_payload()
}

fn main() {
    logger::init("core.log");
    std::panic::set_hook(Box::new(|info| {
        logger::error(format!("PANIC: {info}"));
        appbar::unregister_all();
    }));
    logger::info(format!("margin-core starting (pid={})", std::process::id()));

    let (initial_cfg, config_loaded) = config::init_and_load();
    monitor::set_bar_logical_height(initial_cfg.bar.height);
    if let Some(primary) = monitor::resolve_primary_monitor(HWND::default()) {
        let _ = config::set_primary_monitor(Some(&primary.name));
    }

    let mut context = tauri::generate_context!();
    webview_config::apply_to_config(context.config_mut());

    let app = match tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|_app, argv, _cwd| {
            logger::info(format!("second instance blocked (argc={})", argv.len()));
        }))
        .invoke_handler(tauri::generate_handler![
            set_island_pill_rect,
            get_config_state,
            ack_config_applied,
            get_active_window,
            get_media_state,
            media_control,
            set_widget_layout,
            start_widget_drag,
            get_system_stats,
            get_batteries_state,
            get_pomodoro_state,
            pomodoro_action,
            get_notes_state,
            notes_add,
            notes_toggle,
            notes_remove,
            notes_begin_input,
            notes_end_input,
            get_weather_state
        ])
        .setup(move |app| {
            active_window::init(app.handle().clone());
            media::init(app.handle().clone());
            system_stats::init(app.handle().clone());
            batteries::init(app.handle().clone());
            pomodoro::init(app.handle().clone(), &initial_cfg.widgets);
            notes::init(app.handle().clone());
            weather::init(app.handle().clone(), &initial_cfg.widgets, config_loaded);

            let island_hwnd = if let Some(island_window) = app.get_webview_window("island") {
                match island_window.hwnd() {
                    Ok(raw_hwnd) => {
                        let hwnd = HWND(raw_hwnd.0);
                        island::init(app.handle().clone(), hwnd);
                        hwnd
                    }
                    Err(e) => {
                        logger::error(format!("Failed to get HWND for 'island': {e}"));
                        HWND::default()
                    }
                }
            } else {
                logger::error("Failed to get 'island' webview window");
                HWND::default()
            };

            guard::spawn();
            appbar::init(app.handle().clone(), island_hwnd);
            widgets::init(app.handle().clone(), initial_cfg.widgets.clone());

            tray::init(app.handle(), &initial_cfg);
            // A broken config must not remove the user's autostart entry.
            if config_loaded {
                autostart::apply(initial_cfg.general.autostart);
            }
            config::start_watcher(app.handle().clone());

            Ok(())
        })
        .build(context)
    {
        Ok(app) => app,
        Err(e) => {
            logger::error(format!("Failed to build Tauri app: {e}"));
            return;
        }
    };

    app.run(|_app_handle, event| match event {
        RunEvent::Ready => {
            appbar::trigger_initial_reconcile();
            widgets::trigger_initial_create();
        }
        RunEvent::ExitRequested { .. } | RunEvent::Exit => {
            logger::info("App exiting; removing AppBars");
            widgets::shutdown();
            weather::shutdown();
            pomodoro::shutdown();
            system_stats::shutdown();
            batteries::shutdown();
            media::shutdown();
            appbar::unregister_all();
        }
        _ => {}
    });
}
