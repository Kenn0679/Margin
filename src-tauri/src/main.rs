#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod active_window;
mod app;
mod app_volume;
mod audio_devices;
mod audio_popup;
mod appbar;
mod autostart;
mod bar;
mod batteries;
mod config;
mod calculator;
mod calendar;
mod clipboard;
mod date_input;
mod dpapi;
mod file_shelf;
mod ics;
mod reminders;
mod explorer_preview;
mod image_conversion;
mod island_osd;
mod quick_controls;
mod screen_capture;
mod screen_time;
mod process_end;
mod todo;
mod dock;
mod dock_actions;
mod dock_drop;
mod dock_menu;
mod dock_preview;
mod edit_mode;
mod guard;
mod island;
mod kept;
mod keyboard_layout;
mod launcher;
mod logger;
mod lyrics;
mod media;
mod monitor;
mod notes;
pub mod banners;
pub mod notification_feed;
pub mod notification_listener;
mod overlay;
mod pomodoro;
mod rail;
mod settings;
mod system_stats;
mod tray;
mod systray;
mod ui;
mod wallpaper;
mod weather;
mod widgets;

use app::AppHandle;
use windows::Win32::Foundation::HWND;

fn main() {
    logger::init("core.log");
    std::panic::set_hook(Box::new(|info| {
        // A worker thread panic leaves the app running: restoring now would strip its bars.
        if !app::is_main_thread() {
            logger::error(format!("PANIC (worker thread): {info}"));
            return;
        }
        // First, before anything that could block: the taskbar must come back.
        dock::restore_windows_taskbar();
        logger::error(format!("PANIC: {info}"));
        appbar::unregister_all_on_panic();
    }));
    logger::info(format!("margin-core starting (pid={})", std::process::id()));

    if !app::acquire_single_instance() {
        logger::info("second instance blocked; exiting");
        return;
    }

    let (initial_cfg, config_loaded) = config::init_and_load();
    monitor::set_bar_logical_height(initial_cfg.bar.height);
    if let Some(primary) = monitor::resolve_primary_monitor(HWND::default()) {
        let _ = config::set_primary_monitor(Some(&primary.name));
    }

    let Some(dispatcher) = app::init(on_exit) else {
        logger::error("Failed to create the main thread dispatcher; exiting");
        return;
    };
    let app = AppHandle;
    file_shelf::init();

    active_window::init(app);
    audio_devices::init();
    media::init(app);
    system_stats::init(app);
    batteries::init(app);
    pomodoro::init(app, &initial_cfg.widgets);
    notes::init(app);
    weather::init(app, &initial_cfg, config_loaded);

    ui::tokens::refresh_transparency();
    let initial_payload = config::current_payload();
    let island_hwnd = island::init(app, &initial_payload);

    guard::heal_stale_state();
    guard::spawn();
    appbar::init(app, island_hwnd);
    widgets::init(app);

    tray::init(dispatcher, &initial_cfg);
    edit_mode::init(app, &initial_cfg.widgets);
    rail::init(app);
    settings::init(app);
    launcher::init(app, &initial_cfg.launcher);
    dock::init(&initial_cfg.dock);
    systray::init();
    clipboard::configure();
    ui::panels::notifications::configure(&initial_cfg);
    reminders::configure();
    screen_time::configure();
    screen_capture::configure();
    explorer_preview::configure();
    island_osd::configure();
    overlay::apply_config(&initial_cfg);
    settings::configure_shortcut(&initial_cfg);
    ui::visualizer::apply_config(&initial_cfg);
    wallpaper::init(dispatcher, &initial_cfg);
    // A broken config must not remove the user's autostart entry.
    if config_loaded {
        autostart::apply(initial_cfg.general.autostart);
    }
    config::start_watcher();

    // The loop is about to run: the reconcilers may now wait on the main thread.
    appbar::trigger_initial_reconcile();
    let _ = app.run_on_main_thread(ui::dashboard::refresh_canvas);

    let code = app::run_message_loop();
    on_exit();
    std::process::exit(code);
}

/// Exit cleanup: after the message loop ends, and when Windows ends the session.
fn on_exit() {
    ui::panels::notifications::shutdown();
    dock::restore_windows_taskbar();
    logger::info("App exiting; removing AppBars");
    overlay::dismiss();
    explorer_preview::stop();
    screen_time::shutdown();
    screen_capture::cancel();
    overlay::suspend_hotkey(true);
    // Cards go back to the bottom band before anything else is torn down.
    edit_mode::set(false);
    audio_popup::close();
    ui::dashboard::close_canvas();
    wallpaper::shutdown();
    ui::visualizer::shutdown();
    audio_devices::shutdown();
    active_window::shutdown();
    widgets::shutdown();
    weather::shutdown();
    pomodoro::shutdown();
    system_stats::shutdown();
    batteries::shutdown();
    media::shutdown();
    appbar::unregister_all();
    island::destroy();
    file_shelf::shutdown();
    rail::close();
    settings::close();
    ui::panels::search::destroy();
    dock::destroy();
    bar::destroy_all_bars();
    tray::remove();
    // Release the UI thread's graphics caches while Direct2D and DXGI are still active.
    ui::comp_window::release_shared_graphics();
    ui::surface::release_shared_graphics();
}
