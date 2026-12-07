#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appbar;
mod focus;
mod guard;
mod island;
mod logger;
mod monitor;

use tauri::{Manager, RunEvent};
use windows::Win32::Foundation::HWND;

#[tauri::command]
fn set_island_pill_rect(x: f64, y: f64, width: f64, height: f64) {
    island::update_pill_rect(island::PillRect {
        x,
        y,
        width,
        height,
    });
}

fn main() {
    logger::init("core.log");
    std::panic::set_hook(Box::new(|info| {
        logger::error(format!("PANIC: {info}"));
        appbar::unregister();
    }));
    logger::info(format!("margin-core starting (pid={})", std::process::id()));

    let app = match tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![set_island_pill_rect])
        .setup(|app| {
            let Some(bar_window) = app.get_webview_window("bar") else {
                logger::error("Failed to get 'bar' webview window");
                return Ok(());
            };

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
                        island::init(app.handle().clone(), hwnd);
                    }
                    Err(e) => {
                        logger::error(format!("Failed to get HWND for 'island': {e}"));
                    }
                }
            } else {
                logger::error("Failed to get 'island' webview window");
            }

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
