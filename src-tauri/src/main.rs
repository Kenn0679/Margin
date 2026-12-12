#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod active_window;
mod appbar;
mod autostart;
mod bar;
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

use tauri::RunEvent;
use windows::Win32::Foundation::HWND;

#[tauri::command]
fn get_config_state() -> config::ConfigPayload {
    config::current_payload()
}

#[tauri::command]
fn ack_config_applied(window: String, revision: u64) {
    config::ack_applied(&window, revision);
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
            get_config_state,
            ack_config_applied,
            set_widget_layout,
            start_widget_drag
        ])
        .setup(move |app| {
            active_window::init(app.handle().clone());
            media::init(app.handle().clone());
            system_stats::init(app.handle().clone());
            batteries::init(app.handle().clone());
            pomodoro::init(app.handle().clone(), &initial_cfg.widgets);
            notes::init(app.handle().clone());
            weather::init(app.handle().clone(), &initial_cfg.widgets, config_loaded);

            let initial_payload = config::current_payload();
            let island_hwnd = island::init(app.handle().clone(), &initial_payload);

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
        RunEvent::ExitRequested { code, api, .. } => {
            // Closing all desktop widget WebView2 windows (e.g. toggling Desktop widgets off)
            // must not exit Margin while the tray, native bar, and native Island are running.
            if code.is_none() {
                api.prevent_exit();
            }
        }
        RunEvent::Exit => {
            logger::info("App exiting; removing AppBars");
            active_window::shutdown();
            widgets::shutdown();
            ui::widgets::destroy_all_native_widgets();
            weather::shutdown();
            pomodoro::shutdown();
            system_stats::shutdown();
            batteries::shutdown();
            media::shutdown();
            appbar::unregister_all();
            island::destroy();
            bar::destroy_all_bars();
        }
        _ => {}
    });
}
