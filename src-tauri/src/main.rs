#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod appbar;
mod focus;
mod guard;
mod logger;
mod monitor;

use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW,
};

#[tauri::command]
async fn toggle_test_window(app: AppHandle) -> Result<bool, String> {
    if let Some(existing) = app.get_webview_window("testpop") {
        logger::info("Destroying 'testpop' window");
        if let Err(e) = existing.destroy() {
            let msg = format!("Failed to destroy 'testpop': {e}");
            logger::error(&msg);
            return Err(msg);
        }
        return Ok(false);
    }

    logger::info("Creating 'testpop' window (sharing default WebView2 environment)");
    let window = WebviewWindowBuilder::new(
        &app,
        "testpop",
        WebviewUrl::App("index.html?view=testpop".into()),
    )
    .title("Margin M0 Test")
    .inner_size(360.0, 240.0)
    .decorations(false)
    .resizable(false)
    .skip_taskbar(true)
    .always_on_top(true)
    .focusable(false)
    .visible(false)
    .build()
    .map_err(|e| {
        let msg = format!("Failed to build 'testpop': {e}");
        logger::error(&msg);
        msg
    })?;

    app.run_on_main_thread(move || match window.hwnd() {
        Ok(raw_hwnd) => {
            let hwnd = HWND(raw_hwnd.0 as *mut std::ffi::c_void);
            focus::apply_no_activate(hwnd);

            if let Some(mon) = monitor::resolve_primary_monitor(hwnd) {
                let width_px = mon.scale_logical(360.0);
                let height_px = mon.scale_logical(240.0);
                let (x, y) = if let Some(bar_rc) = appbar::last_bar_rect() {
                    (
                        bar_rc.left + mon.scale_logical(8.0),
                        bar_rc.bottom + mon.scale_logical(4.0),
                    )
                } else {
                    (
                        mon.bounds.left + mon.scale_logical(8.0),
                        mon.bounds.top + mon.bar_height_px() + mon.scale_logical(4.0),
                    )
                };

                if let Err(e) = unsafe {
                    SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        x,
                        y,
                        width_px,
                        height_px,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    )
                } {
                    logger::error(format!("SetWindowPos for 'testpop' failed: {e}"));
                } else {
                    logger::info(format!(
                        "'testpop' positioned at ({x}, {y}) size={width_px}x{height_px} dpi={}",
                        mon.dpi
                    ));
                }
            } else {
                logger::warn("Could not resolve primary monitor for 'testpop'; showing at default");
                if let Err(e) = window.show() {
                    logger::error(format!("Fallback show for 'testpop' failed: {e}"));
                }
            }
        }
        Err(e) => {
            logger::error(format!("Failed to get HWND for 'testpop': {e}"));
        }
    })
    .map_err(|e| {
        let msg = format!("Failed to dispatch 'testpop' setup to main thread: {e}");
        logger::error(&msg);
        msg
    })?;

    Ok(true)
}

fn main() {
    logger::init("core.log");
    std::panic::set_hook(Box::new(|info| {
        logger::error(format!("PANIC: {info}"));
        appbar::unregister();
    }));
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
                    guard::spawn(hwnd);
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
