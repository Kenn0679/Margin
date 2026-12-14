use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use windows::core::Result;
use windows::Win32::Foundation::HWND;
use crate::{island, quick_controls as quick, task_manager};
use crate::ui::{draw::Painter, edit_host::{FieldHost, KeyAction}, panel::PanelId, tokens::Theme,
    window::{HitMap, PointerEvent}, Rect};
use super::{button, line};

thread_local! {
    static VISIBLE: RefCell<Vec<task_manager::Row>> = const { RefCell::new(Vec::new()) };
    static CONFIRM: RefCell<Option<task_manager::Row>> = const { RefCell::new(None) };
    static FIELD: RefCell<Option<FieldHost>> = const { RefCell::new(None) };
    static STATUS: RefCell<String> = const { RefCell::new(String::new()) };
    static WEEK: Cell<bool> = const { Cell::new(false) };
    static TASK_OFFSET: Cell<usize> = const { Cell::new(0) };
}

pub fn open(tab: PanelId) {
    STATUS.with(|status| status.borrow_mut().clear());
    match tab {
        PanelId::QuickControls => quick::request(quick::Action::Read),
        PanelId::TaskManager => { TASK_OFFSET.set(0); task_manager::open(); }
        PanelId::ScreenTime => WEEK.set(false),
        _ => {}
    }
}
pub fn close(tab: PanelId) {
    match tab {
        PanelId::QuickControls => quick::close(),
        PanelId::TaskManager => {
            CONFIRM.with(|s| s.borrow_mut().take());
            VISIBLE.with(|s| s.borrow_mut().clear());
            task_manager::close();
        }
        PanelId::Tools => { FIELD.with(|s| s.borrow_mut().take()); }
        _ => {}
    }
}

pub fn paint(tab: PanelId, p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    match tab {
        PanelId::QuickControls => {
            let snapshot = quick::snapshot();
            let audio = crate::audio_devices::snapshot();
            let items = [
                (805, Some(format!("Volume · {}%", (audio.volume.unwrap_or_default()*100.0).round())), "Volume unavailable"),
                (806, snapshot.brightness.map(|v| format!("Brightness · {v}%")), "Brightness unavailable"),
                (808, snapshot.wifi.map(|on| format!("Wi-Fi · {}", if on { "On" } else { "Off" })), "Wi-Fi unavailable"),
                (809, snapshot.bluetooth.map(|on| format!("Bluetooth · {}", if on { "On" } else { "Off" })), "Bluetooth unavailable"),
                (810, snapshot.mic_muted.map(|muted| format!("Microphone · {}", if muted { "Muted" } else { "On" })), "Microphone unavailable"),
                (811, Some("Airplane mode · Windows Settings".into()), ""),
                (812, None, "Night Light unavailable"),
            ];
            let mut row = 0;
            for supported in [true, false] {
                for (id, label, unavailable) in &items {
                    if label.is_some() != supported { continue; }
                    let y = 48.0 + row as f32 * 40.0;
                    if let Some(label) = label {
                        button(p, hits, theme, *id, Rect::new(14.0, y, 334.0, 32.0), label)?;
                        if *id == 806 {
                            button(p, hits, theme, 807, Rect::new(362.0, y, 160.0, 32.0), "Increase brightness")?;
                        } else if *id == 805 {
                            button(p, hits, theme, 804, Rect::new(362.0, y, 160.0, 32.0), "Increase volume")?;
                        }
                    } else {
                        p.draw_text(unavailable, Rect::new(14.0, y, 512.0, 32.0), theme.text.launcher_row_title,
                            theme.palette.muted, crate::ui::fonts::TextOptions::single_line())?;
                    }
                    row += 1;
                }
            }
        }
        PanelId::TaskManager => {
            if let Some(row) = CONFIRM.with(|slot| slot.borrow().clone()) {
                let question = format!("End {} ({})?", row.name, row.pid);
                line(p, theme, Rect::new(14.0, 44.0, 310.0, 28.0), &question, true)?;
                button(p, hits, theme, 850, Rect::new(326.0, 44.0, 96.0, 28.0), "End task")?;
                button(p, hits, theme, 851, Rect::new(432.0, 44.0, 94.0, 28.0), "Cancel")?;
            } else {
                draw_status(p, theme, 44.0)?;
            }
            let rows: Vec<_> = task_manager::rows().into_iter().skip(TASK_OFFSET.get()).take(10).collect();
            for (i, row) in rows.iter().enumerate() {
                let y = 80.0 + i as f32 * 36.0;
                let label = format!("{} · {:.1}% CPU · {:.0} MB", row.name, row.cpu, row.ram as f64 / 1_048_576.0);
                line(p, theme, Rect::new(14.0, y, 396.0, 30.0), &label, false)?;
                if row.terminable {
                    button(p, hits, theme, 860 + i as u32, Rect::new(424.0, y, 100.0, 28.0), "End task")?;
                }
            }
            VISIBLE.with(|visible| *visible.borrow_mut() = rows);
        }
        PanelId::ScreenTime => {
            button(p, hits, theme, 880, Rect::new(14.0, 44.0, 152.0, 28.0),
                if WEEK.get() { "Last 7 days" } else { "Today" })?;
            let rows = crate::screen_time::rows(WEEK.get());
            if rows.is_empty() { line(p, theme, Rect::new(14.0, 82.0, 500.0, 30.0), "No time recorded yet", false)?; }
            for (i, (name, minutes)) in rows.into_iter().take(12).enumerate() {
                line(p, theme, Rect::new(14.0, 82.0 + i as f32 * 30.0, 512.0, 28.0),
                    &format!("{name} · {minutes} min"), false)?;
            }
        }
        PanelId::Tools => {
            let config = crate::config::current_payload().config;
            for (id, x, label) in [(890, 14.0, "Capture region"), (891, 188.0, "Capture window"), (892, 362.0, "Capture screen")] {
                button(p, hits, theme, id, Rect::new(x, 44.0, 164.0, 30.0), label)?;
            }
            if !FIELD.with(|field| field.borrow().is_some()) {
                button(p, hits, theme, 893, Rect::new(14.0, 86.0, 512.0, 30.0),
                    &format!("Screenshot shortcut · {}", config.tools.screenshot_hotkey))?;
            }
            for (id, x, label) in [(894, 14.0, "Convert image to PNG"), (895, 278.0, "Convert image to JPEG")] {
                button(p, hits, theme, id, Rect::new(x, 130.0, 248.0, 30.0), label)?;
            }
            button(p, hits, theme, 896, Rect::new(14.0, 174.0, 512.0, 30.0),
                if config.tools.explorer_preview { "Explorer Space-to-Preview · On" } else { "Explorer Space-to-Preview · Off" })?;
            draw_status(p, theme, 218.0)?;
        }
        _ => {}
    }
    Ok(())
}

fn draw_status(p: &Painter<'_>, theme: &Theme, y: f32) -> Result<()> {
    STATUS.with(|status| line(p, theme, Rect::new(14.0, y, 512.0, 28.0), &status.borrow(), false))
}

pub fn pointer(tab: PanelId, event: PointerEvent) {
    let PointerEvent::Click { id, .. } = event else { return };
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if island::tab_active() != Some(tab) { return; }
        match id {
            804 => crate::audio_devices::step(1),
            805 => crate::audio_devices::step(-1),
            806 => quick::request(quick::Action::Brightness(-5)),
            807 => quick::request(quick::Action::Brightness(5)),
            808 => quick::request(quick::Action::Wifi),
            809 => quick::request(quick::Action::Bluetooth),
            810 => quick::request(quick::Action::Microphone),
            811 => { crate::launcher::open_settings_uri("ms-settings:network-airplanemode"); }
            850 => {
                let selected = CONFIRM.with(|slot| slot.borrow_mut().take());
                if let Some(selected) = selected {
                    STATUS.with(|s| *s.borrow_mut() = if task_manager::end(&selected) { "Task ended" } else { "Unable to end this task" }.into());
                    task_manager::sample();
                }
            }
            851 => { CONFIRM.with(|s| s.borrow_mut().take()); }
            860..=869 => {
                let selected = VISIBLE.with(|s| s.borrow().get((id - 860) as usize).cloned());
                CONFIRM.with(|s| *s.borrow_mut() = selected);
            }
            880 => WEEK.set(!WEEK.get()),
            890 => crate::screen_capture::start_region(),
            891 => crate::screen_capture::window(),
            892 => crate::screen_capture::screen(),
            893 => edit_hotkey(),
            894 => crate::image_conversion::pick(false),
            895 => crate::image_conversion::pick(true),
            896 => {
                let config = crate::config::current_payload().config;
                let _ = crate::config::update_config_key("tools", "explorer_preview", !config.tools.explorer_preview);
            }
            _ => {}
        }
        island::redraw_tab();
    });
}

pub fn wheel(tab: PanelId, delta: i32) {
    if tab == PanelId::TaskManager {
        TASK_OFFSET.set(TASK_OFFSET.get().saturating_add_signed(if delta < 0 { 3 } else { -3 })
            .min(task_manager::rows().len().saturating_sub(10)));
        island::redraw_tab();
    }
}

fn edit_hotkey() {
    let Some((origin, dpi)) = island::tab_origin() else { return };
    let theme = Theme::from_config(&crate::config::current_payload().config);
    let owner = HWND(island::hwnd() as *mut c_void);
    let field = FieldHost::create(owner, &theme, dpi, "Type a shortcut, e.g. Ctrl+Alt+F9", 32, |key| {
        if key == KeyAction::Close { FIELD.with(|f| f.borrow_mut().take()); }
        if key == KeyAction::Launch {
            if let Some(value) = FIELD.with(|field| field.borrow().as_ref().map(|f| f.shared.text())) {
                let saved = crate::config::parse_hotkey(&value).is_ok()
                    && crate::config::update_config_key("tools", "screenshot_hotkey", value.as_str()).is_ok();
                STATUS.with(|s| *s.borrow_mut() = if saved { "Shortcut saved" } else { "Shortcut was not saved" }.into());
                if saved { FIELD.with(|field| field.borrow_mut().take()); }
            }
        }
        island::redraw_tab();
    }, || {}, || {});
    if let Some(field) = field {
        field.place(origin, dpi, Rect::new(14.0, 86.0, 512.0, 30.0));
        if field.shared.focus() { FIELD.with(|f| *f.borrow_mut() = Some(field)); }
    }
}
