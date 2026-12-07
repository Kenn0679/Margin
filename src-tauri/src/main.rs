#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appbar;
mod focus;
mod logger;
mod monitor;

use tauri::{Manager, RunEvent};
use windows::Win32::Foundation::HWND;

#[tauri::command]
fn toggle_test_window() -> Result<(), String> {
    logger::info("toggle_test_window called (not yet implemented in Task 1)");
    Ok(())
}

fn main() {
    logger::init("core.log");
    logger::info(format!("margin-core starting (pid={})", std::process::id()));

    let app = match tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![toggle_test_window])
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
                }
                Err(e) => {
                    logger::error(format!("Failed to get HWND for 'bar': {e}"));
                }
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
