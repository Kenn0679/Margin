//! One non-activating summon hold for the Dock, Topbar and Island.

use std::cell::RefCell;
use std::ffi::c_void;

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, KillTimer, SetTimer,
    WindowFromPoint,
};

use crate::{app, appbar, config, dock, island};

const HOTKEY_IDS: [i32; 2] = [0x44, 0x45];
pub const TIMER: usize = 0x4e12;

#[derive(Default)]
struct State {
    binding: Option<(i32, (u32, u32))>,
    suspended: bool,
    hold: Option<Hold>,
}

struct Hold {
    monitor: String,
    foreground: isize,
    entered: bool,
    bar: isize,
    _escape: crate::rail::DismissHooks,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

pub fn apply_config(cfg: &config::MarginConfig) {
    let spec = cfg.summon_hotkey();
    let Ok(keys) = config::parse_hotkey(spec) else {
        return;
    };
    STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        if state.suspended || state.binding.is_some_and(|(_, active)| active == keys) {
            return;
        }
        let id = if state.binding.is_some_and(|(id, _)| id == HOTKEY_IDS[0]) {
            HOTKEY_IDS[1]
        } else {
            HOTKEY_IDS[0]
        };
        let hwnd = app::dispatcher_window();
        match unsafe { RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(keys.0) | MOD_NOREPEAT, keys.1) }
        {
            Ok(()) => {
                if let Some((previous, _)) = state.binding.replace((id, keys)) {
                    let _ = unsafe { UnregisterHotKey(hwnd, previous) };
                }
                crate::logger::info(format!("overlay: hotkey {spec} registered"));
            }
            Err(err) => crate::logger::warn(format!("overlay: hotkey {spec} unavailable: {err}")),
        }
    });
}

pub fn suspend_hotkey(suspended: bool) {
    STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        state.suspended = suspended;
        if suspended {
            if let Some((id, _)) = state.binding.take() {
                let _ = unsafe { UnregisterHotKey(app::dispatcher_window(), id) };
            }
        }
    });
    if !suspended {
        apply_config(&config::current_payload().config);
    }
}

pub fn on_hotkey(id: i32, data: isize) -> bool {
    if !HOTKEY_IDS.contains(&id) {
        return false;
    }
    let keys = ((data as u32) & 0xf, (data as u32) >> 16);
    let _ = app::AppHandle.run_on_main_thread(move || {
        if STATE.with(|slot| slot.borrow().binding == Some((id, keys))) {
            toggle();
        }
    });
    true
}

pub fn target() -> Option<String> {
    STATE.with(|slot| slot.borrow().hold.as_ref().map(|hold| hold.monitor.clone()))
}

fn toggle() {
    if target().is_some() {
        dismiss();
        return;
    }
    let Some(mon) = crate::edit_mode::target_monitor() else {
        return;
    };
    let foreground = unsafe { GetForegroundWindow() }.0 as isize;
    STATE.with(|slot| {
        slot.borrow_mut().hold = Some(Hold {
            monitor: mon.name.clone(),
            foreground,
            entered: false,
            bar: 0,
            _escape: crate::rail::DismissHooks::escape_only(dismiss),
        })
    });
    let hwnd = appbar::summon_topbar(&mon);
    STATE.with(|slot| {
        if let Some(hold) = slot.borrow_mut().hold.as_mut() {
            hold.bar = hwnd.0 as isize;
        }
    });
    dock::summon_changed();
    island::summon_changed();
    crate::rail::dismiss_open_popovers();
    let _ = unsafe { SetTimer(app::dispatcher_window(), TIMER, 50, None) };
}

pub fn dismiss() {
    let Some(hold) = STATE.with(|slot| slot.borrow_mut().hold.take()) else {
        return;
    };
    let foreground = window(hold.foreground);
    let bar = window(hold.bar);
    drop(hold);
    let _ = unsafe { KillTimer(app::dispatcher_window(), TIMER) };
    crate::rail::dismiss_open_popovers();
    island::dismiss_panel();
    appbar::dismiss_summoned_topbar();
    dock::summon_changed();
    island::summon_changed();
    for hwnd in [window(island::hwnd()), bar, window(dock::summon_hwnd())] {
        appbar::restore_overlay_order(hwnd, foreground);
    }
}

pub fn poll() {
    let foreground = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(foreground, Some(&mut pid)) };
    let mut point = POINT::default();
    let cursor = unsafe { GetCursorPos(&mut point) }
        .ok()
        .map(|()| unsafe { WindowFromPoint(point) }.0 as isize);
    let popup = dock::menu_open()
        || island::panel_latched()
        || crate::rail::open_chip().is_some()
        || crate::audio_popup::any_open()
        || crate::systray::any_open()
        || crate::ui::panels::search::is_open();
    // Resolved before STATE is borrowed: `dock::summon_hwnd` reads `target()`, which borrows STATE.
    let (island_hwnd, dock_hwnd) = (island::hwnd(), dock::summon_hwnd());
    let should_dismiss = STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        let Some(hold) = state.hold.as_mut() else {
            return false;
        };
        let over = cursor.is_some_and(|window| {
            [hold.bar, island_hwnd, dock_hwnd].contains(&window) && window != 0
        });
        let switched = foreground.0 as isize != hold.foreground && pid != std::process::id();
        switched || (cursor.is_some() && pointer_left(&mut hold.entered, over, popup))
    });
    if should_dismiss {
        dismiss();
    }
}

fn pointer_left(entered: &mut bool, over: bool, popup_active: bool) -> bool {
    *entered |= over;
    *entered && !over && !popup_active
}

pub fn refresh_z_order(hwnd: HWND) {
    if target().is_some() && !hwnd.is_invalid() {
        appbar::raise_overlay(hwnd);
    }
}

pub fn window(raw: isize) -> HWND {
    HWND(raw as *mut c_void)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_during_a_hold_does_not_reborrow_state() {
        STATE.with(|slot| {
            slot.borrow_mut().hold = Some(Hold {
                monitor: "DISPLAY1".into(),
                foreground: 0,
                entered: false,
                bar: 0,
                _escape: crate::rail::DismissHooks::escape_only(|| {}),
            });
        });
        poll();
        STATE.with(|slot| slot.borrow_mut().hold = None);
    }

    #[test]
    fn hold_dismisses_only_after_entry_and_when_no_popup_is_active() {
        let mut entered = false;
        assert!(!pointer_left(&mut entered, false, false));
        assert!(!pointer_left(&mut entered, true, false));
        assert!(!pointer_left(&mut entered, false, true));
        assert!(pointer_left(&mut entered, false, false));
    }
}
