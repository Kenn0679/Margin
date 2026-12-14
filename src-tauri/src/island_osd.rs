use std::cell::Cell;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL};

thread_local! {
    static AUDIO: Cell<Option<(Option<u8>, bool)>> = const { Cell::new(None) };
    static CAPS: Cell<Option<bool>> = const { Cell::new(None) };
}

pub fn show(message: String) {
    if crate::config::current_payload().config.island.osd
        && (!crate::appbar::primary_is_fullscreen() || crate::overlay::target().is_some())
    {
        crate::island::announce(message);
    }
}

pub fn audio() {
    let snapshot = crate::audio_devices::snapshot();
    let volume = snapshot.volume.map(|v| (v * 100.0).round() as u8);
    let was = AUDIO.replace(Some((volume, snapshot.muted)));
    if was.is_some_and(|old| old != (volume, snapshot.muted)) {
        if snapshot.muted {
            show("Volume muted".into());
        } else if let Some(volume) = volume {
            show(format!("Volume {volume}%"));
        }
    }
}

pub fn caps_key() {
    let enabled = unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0;
    if CAPS.replace(Some(enabled)) != Some(enabled) {
        show(if enabled { "Caps Lock on" } else { "Caps Lock off" }.into());
    }
}

pub fn configure() {
    use windows::Win32::UI::Input::{RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_INPUTSINK, RIDEV_REMOVE};
    use windows::Win32::Foundation::HWND;
    let enabled = crate::config::current_payload().config.island.osd;
    let keyboard = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6,
        dwFlags: if enabled { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if enabled { crate::app::dispatcher_window() } else { HWND::default() } };
    let _ = unsafe { RegisterRawInputDevices(&[keyboard], size_of::<RAWINPUTDEVICE>() as u32) };
}

pub fn raw_keyboard(raw: windows::Win32::Foundation::LPARAM) {
    use windows::Win32::UI::Input::{GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEKEYBOARD};
    let mut event = RAWINPUT::default();
    let mut length = size_of::<RAWINPUT>() as u32;
    let read = unsafe { GetRawInputData(HRAWINPUT(raw.0 as *mut _), RID_INPUT,
        Some((&mut event as *mut RAWINPUT).cast()), &mut length, size_of::<RAWINPUTHEADER>() as u32) };
    if read != u32::MAX && event.header.dwType == RIM_TYPEKEYBOARD.0 {
        let keyboard = unsafe { event.data.keyboard };
        if keyboard.VKey == VK_CAPITAL.0 && keyboard.Flags & 1 != 0 {
            let _ = crate::app::AppHandle.run_on_main_thread(caps_key);
        }
    }
}
