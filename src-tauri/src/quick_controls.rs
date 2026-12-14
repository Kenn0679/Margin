use std::cell::{Cell, RefCell};
use windows::core::{w, BSTR, VARIANT};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::*;

#[derive(Clone, Copy)]
pub enum Action { Read, Brightness(i32), Wifi, Bluetooth, Microphone }

#[derive(Clone, Default)]
pub struct Snapshot {
    pub brightness: Option<u32>,
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    pub mic_muted: Option<bool>,
}
thread_local! {
    static STATE: RefCell<Snapshot> = RefCell::new(Snapshot::default());
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

pub fn snapshot() -> Snapshot { STATE.with(|s| s.borrow().clone()) }
pub fn close() { GENERATION.set(GENERATION.get().wrapping_add(1)); BUSY.set(false); }

pub fn request(action: Action) {
    if BUSY.replace(true) { return; }
    let generation = GENERATION.get();
    let hwnd = crate::island::hwnd();
    let output = std::thread::Builder::new().name("margin-quick-controls".into()).spawn(move || {
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let monitor = unsafe { MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONEAREST) };
        let result = Snapshot {
            brightness: display_brightness(monitor, action).or_else(|| wmi_brightness(action)),
            wifi: wifi(action),
            bluetooth: radio(action),
            mic_muted: microphone(action),
        };
        if com { unsafe { CoUninitialize(); } }
        let _ = crate::app::AppHandle.run_on_main_thread(move || {
            if GENERATION.get() != generation { return; }
            match action {
                Action::Brightness(_) => if let Some(value) = result.brightness { crate::island_osd::show(format!("Brightness {value}%")); },
                Action::Bluetooth => if let Some(on) = result.bluetooth { crate::island_osd::show(if on { "Bluetooth on" } else { "Bluetooth off" }.into()); },
                Action::Microphone => if let Some(muted) = result.mic_muted { crate::island_osd::show(if muted { "Microphone muted" } else { "Microphone on" }.into()); },
                _ => {}
            }
            STATE.with(|s| *s.borrow_mut() = result);
            BUSY.set(false);
            crate::island::redraw_tab();
        });
    });
    if output.is_err() { BUSY.set(false); }
}

fn adjust(value: u32, min: u32, max: u32, step: i32) -> u32 {
    value.saturating_add_signed(step).clamp(min, max.max(min))
}

fn display_brightness(monitor: windows::Win32::Graphics::Gdi::HMONITOR, action: Action) -> Option<u32> {
    use windows::Win32::Devices::Display::*;
    let mut count = 0;
    unsafe { GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count) }.ok()?;
    if !(1..=16).contains(&count) { return None; }
    let mut physical = vec![PHYSICAL_MONITOR::default(); count as usize];
    unsafe { GetPhysicalMonitorsFromHMONITOR(monitor, &mut physical) }.ok()?;
    let result = physical.iter().find_map(|monitor| {
        let handle = monitor.hPhysicalMonitor;
        let (mut low, mut current, mut high) = (0, 0, 0);
        if unsafe { GetMonitorBrightness(handle, &mut low, &mut current, &mut high) } == 0 || high <= low { return None; }
        if let Action::Brightness(delta) = action {
            let target = adjust(current, low, high, delta * ((high - low) as i32 / 100).max(1));
            if unsafe { SetMonitorBrightness(handle, target) } != 0 { current = target; }
        }
        Some(current.saturating_sub(low) * 100 / (high - low))
    });
    let _ = unsafe { DestroyPhysicalMonitors(&physical) };
    result
}

fn wmi_brightness(action: Action) -> Option<u32> {
    use windows::Win32::System::Wmi::*;
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let empty = BSTR::new();
        let service = locator.ConnectServer(&BSTR::from(r"ROOT\WMI"), &empty, &empty, &empty, 0, &empty, None).ok()?;
        let first = |query: &str| {
            let result = service.ExecQuery(&BSTR::from("WQL"), &BSTR::from(query),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None).ok()?;
            let mut objects = [None];
            let mut count = 0;
            result.Next(1000, &mut objects, &mut count).ok().ok()?;
            objects[0].take()
        };
        let reading = first("SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active = TRUE")?;
        let mut raw = VARIANT::default();
        reading.Get(w!("CurrentBrightness"), 0, &mut raw, None, None).ok()?;
        let mut current = u32::try_from(&raw).ok()?;
        if let Action::Brightness(step) = action {
            let method_object = first("SELECT * FROM WmiMonitorBrightnessMethods WHERE Active = TRUE")?;
            let mut path = VARIANT::default();
            method_object.Get(w!("__PATH"), 0, &mut path, None, None).ok()?;
            let path = BSTR::try_from(&path).ok()?;
            let mut class = None;
            service.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None,
                Some(&mut class), None).ok()?;
            let mut inputs = None;
            class?.GetMethod(w!("WmiSetBrightness"), 0, &mut inputs, &mut None).ok()?;
            let inputs = inputs?.SpawnInstance(0).ok()?;
            let target = adjust(current, 0, 100, step);
            inputs.Put(w!("Timeout"), 0, &VARIANT::from(0u32), 0).ok()?;
            inputs.Put(w!("Brightness"), 0, &VARIANT::from(target as u8), 0).ok()?;
            let mut output = None;
            service.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None,
                &inputs, Some(&mut output), None).ok()?;
            let mut code = VARIANT::default();
            output?.Get(w!("ReturnValue"), 0, &mut code, None, None).ok()?;
            if u32::try_from(&code).ok() == Some(0) { current = target; }
        }
        Some(current)
    }
}

fn wifi(action: Action) -> Option<bool> {
    use windows::Win32::NetworkManagement::WiFi::*;
    let mut handle = HANDLE::default();
    let mut version = 0;
    unsafe {
        if WlanOpenHandle(2, None, &mut version, &mut handle) != 0 { return None; }
        let mut interfaces = std::ptr::null_mut();
        let state = if WlanEnumInterfaces(handle, None, &mut interfaces) == 0 && !interfaces.is_null() {
            let result = if (*interfaces).dwNumberOfItems > 0 {
                let id = (*interfaces).InterfaceInfo[0].InterfaceGuid;
                let mut length = 0;
                let mut raw = std::ptr::null_mut();
                if WlanQueryInterface(handle, &id, wlan_intf_opcode_radio_state, None, &mut length, &mut raw, None) == 0
                    && !raw.is_null() && length >= size_of::<WLAN_RADIO_STATE>() as u32 {
                    let states = &*raw.cast::<WLAN_RADIO_STATE>();
                    let states = &states.PhyRadioState[..states.dwNumberOfPhys.min(64) as usize];
                    let mut on = states.iter().any(|state| state.dot11SoftwareRadioState == dot11_radio_state_on);
                    if matches!(action, Action::Wifi) {
                        let desired = if on { dot11_radio_state_off } else { dot11_radio_state_on };
                        let mut ok = !states.is_empty();
                        for state in states {
                            let state = WLAN_PHY_RADIO_STATE { dot11SoftwareRadioState: desired, ..*state };
                            ok &= WlanSetInterface(handle, &id, wlan_intf_opcode_radio_state, size_of::<WLAN_PHY_RADIO_STATE>() as u32,
                                (&state as *const WLAN_PHY_RADIO_STATE).cast(), None) == 0;
                        }
                        if ok { on = !on; }
                    }
                    WlanFreeMemory(raw);
                    Some(on)
                } else {
                    if !raw.is_null() { WlanFreeMemory(raw); }
                    None
                }
            } else { None };
            WlanFreeMemory(interfaces.cast());
            result
        } else { None };
        WlanCloseHandle(handle, None);
        state
    }
}

fn radio(action: Action) -> Option<bool> {
    use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState};
    let radios = Radio::GetRadiosAsync().ok()?.get().ok()?;
    let radio = radios.into_iter().find(|radio| radio.Kind().ok() == Some(RadioKind::Bluetooth))?;
    let mut state = radio.State().ok()?;
    if matches!(action, Action::Bluetooth) && Radio::RequestAccessAsync().ok()?.get().ok()? == RadioAccessStatus::Allowed {
        let target = if state == RadioState::On { RadioState::Off } else { RadioState::On };
        if radio.SetStateAsync(target).ok()?.get().ok()? == RadioAccessStatus::Allowed {
            state = radio.State().ok()?;
        }
    }
    Some(state == RadioState::On)
}

fn microphone(action: Action) -> Option<bool> {
    use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER).ok()?;
        let device = enumerator.GetDefaultAudioEndpoint(eCapture, eConsole).ok()?;
        let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_INPROC_SERVER, None).ok()?;
        let mut muted = endpoint.GetMute().ok()?.as_bool();
        if matches!(action, Action::Microphone) {
            endpoint.SetMute(windows::Win32::Foundation::BOOL::from(!muted), std::ptr::null()).ok()?;
            muted = !muted;
        }
        Some(muted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clamps_brightness_to_device_limits() {
        assert_eq!(adjust(52, 10, 80, 50), 80);
        assert_eq!(adjust(12, 10, 80, -50), 10);
    }
}
