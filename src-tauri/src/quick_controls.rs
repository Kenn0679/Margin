use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::{w, BSTR, GUID, PCWSTR, VARIANT};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_NOT_FOUND, ERROR_SERVICE_NOT_ACTIVE, HANDLE, HWND};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::*;

use crate::batteries::PairedBluetoothDevice;

#[derive(Clone, Copy)]
pub enum Action { Read, Brightness(i32), Wifi, Bluetooth, Microphone }

#[derive(Clone, Default)]
pub struct Snapshot {
    pub brightness: Option<u32>,
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    pub mic_muted: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: String,
    /// Saved Windows WLAN profile name (`strProfileName`); never synthesized from SSID.
    pub profile_name: Option<String>,
    pub signal: u8,
    pub connected: bool,
    pub secured: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WifiListState {
    #[default]
    Idle,
    Loading,
    NoAdapter,
    RadioOff,
    LocationDenied,
    Ready {
        networks: Vec<WifiNetwork>,
        scanning: bool,
        connecting_profile: Option<String>,
        failed_profile: Option<String>,
    },
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BtListState {
    #[default]
    Idle,
    Loading,
    RadioOff,
    Ready(Vec<PairedBluetoothDevice>),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WlanFailure {
    LocationDenied,
    NoAdapter,
    Error(u32),
}

static LIST_GENERATION: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static STATE: RefCell<Snapshot> = RefCell::new(Snapshot::default());
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static WIFI_LIST: RefCell<WifiListState> = const { RefCell::new(WifiListState::Idle) };
    static BT_LIST: RefCell<BtListState> = const { RefCell::new(BtListState::Idle) };
}

pub fn snapshot() -> Snapshot { STATE.with(|s| s.borrow().clone()) }
pub fn wifi_list_state() -> WifiListState { WIFI_LIST.with(|s| s.borrow().clone()) }
pub fn bt_list_state() -> BtListState { BT_LIST.with(|s| s.borrow().clone()) }

pub fn close_subview() {
    LIST_GENERATION.fetch_add(1, Ordering::SeqCst);
    WIFI_LIST.with(|s| *s.borrow_mut() = WifiListState::Idle);
    BT_LIST.with(|s| *s.borrow_mut() = BtListState::Idle);
}

pub fn close() {
    GENERATION.set(GENERATION.get().wrapping_add(1));
    BUSY.set(false);
    close_subview();
}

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
            if matches!(action, Action::Wifi) && !matches!(wifi_list_state(), WifiListState::Idle) {
                request_wifi_list();
            } else if matches!(action, Action::Bluetooth) && !matches!(bt_list_state(), BtListState::Idle) {
                request_bt_list();
            }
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

    #[test]
    fn classifies_wlan_errors_for_location_and_no_adapter() {
        assert_eq!(classify_wlan_error(ERROR_ACCESS_DENIED.0), WlanFailure::LocationDenied);
        assert_eq!(classify_wlan_error(ERROR_SERVICE_NOT_ACTIVE.0), WlanFailure::NoAdapter);
        assert_eq!(classify_wlan_error(ERROR_NOT_FOUND.0), WlanFailure::NoAdapter);
        assert_eq!(classify_wlan_error(87), WlanFailure::Error(87));
    }

    #[test]
    fn merges_wifi_networks_drops_empty_ssid_keeps_profile_and_sorts() {
        let raw = vec![
            WifiNetwork { ssid: "".into(), profile_name: None, signal: 99, connected: false, secured: true },
            WifiNetwork { ssid: "   ".into(), profile_name: Some("Blank".into()), signal: 95, connected: false, secured: true },
            WifiNetwork { ssid: "Office".into(), profile_name: None, signal: 80, connected: false, secured: true },
            WifiNetwork { ssid: "Office".into(), profile_name: Some("Office-5G".into()), signal: 65, connected: false, secured: true },
            WifiNetwork { ssid: "CafeOpen".into(), profile_name: None, signal: 90, connected: false, secured: false },
            WifiNetwork { ssid: "HomeNet".into(), profile_name: Some("HomeProfile".into()), signal: 70, connected: true, secured: true },
            WifiNetwork { ssid: "HomeNet".into(), profile_name: None, signal: 88, connected: false, secured: true },
        ];
        let merged = merge_wifi_networks(raw);
        assert_eq!(merged.len(), 3);
        // 1. Connected first, retaining its profile_name and max signal.
        assert_eq!(merged[0].ssid, "HomeNet");
        assert_eq!(merged[0].profile_name.as_deref(), Some("HomeProfile"));
        assert!(merged[0].connected);
        assert_eq!(merged[0].signal, 88);
        // 2. Saved profile next, keeping the duplicate that had profile_name.
        assert_eq!(merged[1].ssid, "Office");
        assert_eq!(merged[1].profile_name.as_deref(), Some("Office-5G"));
        assert_eq!(merged[1].signal, 80);
        // 3. Unsaved open network last (profile_name stays None).
        assert_eq!(merged[2].ssid, "CafeOpen");
        assert_eq!(merged[2].profile_name, None);
        assert!(!merged[2].secured);
    }
}

fn classify_wlan_error(code: u32) -> WlanFailure {
    if code == ERROR_ACCESS_DENIED.0 {
        WlanFailure::LocationDenied
    } else if code == ERROR_SERVICE_NOT_ACTIVE.0 || code == ERROR_NOT_FOUND.0 {
        WlanFailure::NoAdapter
    } else {
        WlanFailure::Error(code)
    }
}

/// Deduplicates Wi-Fi networks by SSID (dropping empty SSIDs), preserves any saved
/// `strProfileName`, and sorts connected -> saved -> signal descending -> name.
pub fn merge_wifi_networks(raw: Vec<WifiNetwork>) -> Vec<WifiNetwork> {
    let mut by_ssid: HashMap<String, WifiNetwork> = HashMap::new();
    for item in raw {
        if item.ssid.trim().is_empty() {
            continue;
        }
        by_ssid
            .entry(item.ssid.clone())
            .and_modify(|existing| {
                if item.profile_name.is_some()
                    && (existing.profile_name.is_none() || (!existing.connected && item.connected))
                {
                    existing.profile_name = item.profile_name.clone();
                }
                existing.connected |= item.connected;
                existing.signal = existing.signal.max(item.signal);
                existing.secured |= item.secured;
            })
            .or_insert(item);
    }
    let mut out: Vec<WifiNetwork> = by_ssid.into_values().collect();
    out.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.profile_name.is_some().cmp(&a.profile_name.is_some()))
            .then_with(|| b.signal.cmp(&a.signal))
            .then_with(|| a.ssid.to_ascii_lowercase().cmp(&b.ssid.to_ascii_lowercase()))
    });
    out
}

fn push_wifi_state(gen: u64, next: WifiListState) {
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if LIST_GENERATION.load(Ordering::SeqCst) != gen {
            return;
        }
        WIFI_LIST.with(|s| *s.borrow_mut() = next);
        crate::island::redraw_tab();
    });
}

fn push_bt_state(gen: u64, next: BtListState) {
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if LIST_GENERATION.load(Ordering::SeqCst) != gen {
            return;
        }
        BT_LIST.with(|s| *s.borrow_mut() = next);
        crate::island::redraw_tab();
    });
}

pub fn request_wifi_list() {
    let gen = LIST_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    WIFI_LIST.with(|s| *s.borrow_mut() = WifiListState::Loading);
    crate::island::redraw_tab();
    let spawned = std::thread::Builder::new()
        .name("margin-wifi-scan".into())
        .spawn(move || wifi_scan_worker(gen));
    if spawned.is_err() {
        push_wifi_state(gen, WifiListState::Error("Could not start Wi-Fi scan".into()));
    }
}

pub fn request_wifi_connect(profile_name: String) {
    let gen = LIST_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    WIFI_LIST.with(|s| {
        let mut st = s.borrow_mut();
        if let WifiListState::Ready { connecting_profile, failed_profile, .. } = &mut *st {
            *connecting_profile = Some(profile_name.clone());
            *failed_profile = None;
        }
    });
    crate::island::redraw_tab();
    let spawned = std::thread::Builder::new()
        .name("margin-wifi-connect".into())
        .spawn(move || wifi_connect_worker(gen, profile_name));
    if spawned.is_err() {
        push_wifi_state(gen, WifiListState::Error("Could not start Wi-Fi connection".into()));
    }
}

pub fn request_wifi_disconnect() {
    let gen = LIST_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    WIFI_LIST.with(|s| {
        let mut st = s.borrow_mut();
        if let WifiListState::Ready { scanning, failed_profile, .. } = &mut *st {
            *scanning = true;
            *failed_profile = None;
        }
    });
    crate::island::redraw_tab();
    let spawned = std::thread::Builder::new()
        .name("margin-wifi-disconnect".into())
        .spawn(move || wifi_disconnect_worker(gen));
    if spawned.is_err() {
        push_wifi_state(gen, WifiListState::Error("Could not disconnect Wi-Fi".into()));
    }
}

pub fn request_bt_list() {
    let gen = LIST_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    BT_LIST.with(|s| *s.borrow_mut() = BtListState::Loading);
    crate::island::redraw_tab();
    let spawned = std::thread::Builder::new()
        .name("margin-bt-list".into())
        .spawn(move || {
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let state = match radio(Action::Read) {
                Some(false) => BtListState::RadioOff,
                Some(true) => BtListState::Ready(crate::batteries::list_paired_bluetooth_devices()),
                None => BtListState::Error("Bluetooth radio is unavailable".into()),
            };
            if com {
                unsafe { CoUninitialize(); }
            }
            push_bt_state(gen, state);
        });
    if spawned.is_err() {
        push_bt_state(gen, BtListState::Error("Could not load Bluetooth devices".into()));
    }
}

#[derive(Debug, Clone, Copy)]
enum WlanEvent {
    ScanComplete,
    ScanFail,
    ConnectComplete(u32),
    ConnectFail,
    Disconnected,
}

struct WlanNotifyCtx {
    iface: GUID,
    tx: mpsc::Sender<WlanEvent>,
}

unsafe extern "system" fn wlan_notify_cb(
    data: *mut windows::Win32::NetworkManagement::WiFi::L2_NOTIFICATION_DATA,
    context: *mut c_void,
) {
    use windows::Win32::NetworkManagement::WiFi::*;
    if data.is_null() || context.is_null() {
        return;
    }
    let ctx = &*(context as *const WlanNotifyCtx);
    let d = &*data;
    if d.NotificationSource != WLAN_NOTIFICATION_SOURCE_ACM || d.InterfaceGuid != ctx.iface {
        return;
    }
    let code = d.NotificationCode;
    if code == wlan_notification_acm_scan_complete.0 as u32 {
        let _ = ctx.tx.send(WlanEvent::ScanComplete);
    } else if code == wlan_notification_acm_scan_fail.0 as u32 {
        let _ = ctx.tx.send(WlanEvent::ScanFail);
    } else if code == wlan_notification_acm_connection_complete.0 as u32 {
        let reason = if !d.pData.is_null()
            && d.dwDataSize >= size_of::<WLAN_CONNECTION_NOTIFICATION_DATA>() as u32
        {
            (*(d.pData as *const WLAN_CONNECTION_NOTIFICATION_DATA)).wlanReasonCode
        } else {
            1
        };
        let _ = ctx.tx.send(WlanEvent::ConnectComplete(reason));
    } else if code == wlan_notification_acm_connection_attempt_fail.0 as u32 {
        let _ = ctx.tx.send(WlanEvent::ConnectFail);
    } else if code == wlan_notification_acm_disconnected.0 as u32 {
        let _ = ctx.tx.send(WlanEvent::Disconnected);
    }
}

fn wlan_open_and_first_iface() -> Result<(HANDLE, GUID, bool), WlanFailure> {
    use windows::Win32::NetworkManagement::WiFi::*;
    let mut handle = HANDLE::default();
    let mut version = 0;
    let rc = unsafe { WlanOpenHandle(2, None, &mut version, &mut handle) };
    if rc != 0 {
        return Err(classify_wlan_error(rc));
    }
    let mut interfaces = std::ptr::null_mut();
    let rc_enum = unsafe { WlanEnumInterfaces(handle, None, &mut interfaces) };
    if rc_enum != 0 || interfaces.is_null() {
        unsafe { WlanCloseHandle(handle, None); }
        return Err(classify_wlan_error(if rc_enum != 0 { rc_enum } else { ERROR_NOT_FOUND.0 }));
    }
    let count = unsafe { (*interfaces).dwNumberOfItems };
    if count == 0 {
        unsafe {
            WlanFreeMemory(interfaces.cast());
            WlanCloseHandle(handle, None);
        }
        return Err(WlanFailure::NoAdapter);
    }
    let guid = unsafe { (*interfaces).InterfaceInfo[0].InterfaceGuid };
    unsafe { WlanFreeMemory(interfaces.cast()); }

    let mut length = 0;
    let mut raw = std::ptr::null_mut();
    let radio_on = unsafe {
        let ok = WlanQueryInterface(handle, &guid, wlan_intf_opcode_radio_state, None, &mut length, &mut raw, None) == 0
            && !raw.is_null()
            && length >= size_of::<WLAN_RADIO_STATE>() as u32;
        let on = if ok {
            let states = &*raw.cast::<WLAN_RADIO_STATE>();
            let slice = &states.PhyRadioState[..states.dwNumberOfPhys.min(64) as usize];
            slice.iter().any(|s| {
                s.dot11SoftwareRadioState == dot11_radio_state_on
                    && s.dot11HardwareRadioState == dot11_radio_state_on
            })
        } else {
            true
        };
        if !raw.is_null() {
            WlanFreeMemory(raw);
        }
        on
    };
    Ok((handle, guid, radio_on))
}

fn wlan_read_networks(handle: HANDLE, guid: &GUID) -> Result<Vec<WifiNetwork>, WlanFailure> {
    use windows::Win32::NetworkManagement::WiFi::*;
    let mut list_ptr = std::ptr::null_mut();
    let rc = unsafe {
        WlanGetAvailableNetworkList(
            handle,
            guid,
            WLAN_AVAILABLE_NETWORK_INCLUDE_ALL_MANUAL_HIDDEN_PROFILES,
            None,
            &mut list_ptr,
        )
    };
    if rc != 0 || list_ptr.is_null() {
        return Err(classify_wlan_error(rc));
    }
    let mut raw = Vec::new();
    unsafe {
        let count = (*list_ptr).dwNumberOfItems as usize;
        let items = std::slice::from_raw_parts((*list_ptr).Network.as_ptr(), count);
        for net in items {
            let ssid_len = (net.dot11Ssid.uSSIDLength as usize).min(net.dot11Ssid.ucSSID.len());
            if ssid_len == 0 {
                continue;
            }
            let ssid = String::from_utf8_lossy(&net.dot11Ssid.ucSSID[..ssid_len]).into_owned();
            let prof_end = net.strProfileName.iter().position(|&c| c == 0).unwrap_or(net.strProfileName.len());
            let prof_str = String::from_utf16_lossy(&net.strProfileName[..prof_end]);
            let has_profile = (net.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE) != 0 && !prof_str.is_empty();
            let connected = (net.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED) != 0;
            raw.push(WifiNetwork {
                ssid,
                profile_name: has_profile.then_some(prof_str),
                signal: net.wlanSignalQuality.min(100) as u8,
                connected,
                secured: net.bSecurityEnabled.as_bool(),
            });
        }
        WlanFreeMemory(list_ptr.cast());
    }
    Ok(merge_wifi_networks(raw))
}

fn failure_to_state(err: WlanFailure) -> WifiListState {
    match err {
        WlanFailure::LocationDenied => WifiListState::LocationDenied,
        WlanFailure::NoAdapter => WifiListState::NoAdapter,
        WlanFailure::Error(code) => {
            crate::logger::warn(format!("quick_controls: Wi-Fi operation failed (code {code})"));
            WifiListState::Error(format!("Wi-Fi error (code {code})"))
        }
    }
}

fn wifi_scan_worker(gen: u64) {
    use windows::Win32::NetworkManagement::WiFi::*;
    let (handle, guid, radio_on) = match wlan_open_and_first_iface() {
        Ok(v) => v,
        Err(err) => {
            push_wifi_state(gen, failure_to_state(err));
            return;
        }
    };
    if !radio_on {
        unsafe { WlanCloseHandle(handle, None); }
        push_wifi_state(gen, WifiListState::RadioOff);
        return;
    }

    // 1. Show cached networks immediately while async WlanScan runs.
    match wlan_read_networks(handle, &guid) {
        Ok(cached) if !cached.is_empty() => {
            push_wifi_state(gen, WifiListState::Ready {
                networks: cached,
                scanning: true,
                connecting_profile: None,
                failed_profile: None,
            });
        }
        Ok(_) => {}
        Err(err) => {
            unsafe { WlanCloseHandle(handle, None); }
            push_wifi_state(gen, failure_to_state(err));
            return;
        }
    }

    // 2. Register ACM notification before WlanScan and wait with timeout.
    let (tx, rx) = mpsc::channel();
    let ctx = Box::new(WlanNotifyCtx { iface: guid, tx });
    let registered = unsafe {
        WlanRegisterNotification(
            handle,
            WLAN_NOTIFICATION_SOURCE_ACM,
            true,
            Some(wlan_notify_cb),
            Some((&*ctx as *const WlanNotifyCtx).cast()),
            None,
            None,
        ) == 0
    };
    let scan_rc = unsafe { WlanScan(handle, &guid, None, None, None) };
    if scan_rc == ERROR_ACCESS_DENIED.0 {
        if registered {
            unsafe { let _ = WlanRegisterNotification(handle, WLAN_NOTIFICATION_SOURCE_NONE, true, None, None, None, None); }
        }
        drop(ctx);
        unsafe { WlanCloseHandle(handle, None); }
        push_wifi_state(gen, WifiListState::LocationDenied);
        return;
    }

    if scan_rc == 0 && registered {
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline && LIST_GENERATION.load(Ordering::SeqCst) == gen {
            let rem = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(200));
            match rx.recv_timeout(rem) {
                Ok(WlanEvent::ScanComplete | WlanEvent::ScanFail) => break,
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    if registered {
        unsafe { let _ = WlanRegisterNotification(handle, WLAN_NOTIFICATION_SOURCE_NONE, true, None, None, None, None); }
    }
    drop(ctx);

    // 3. Re-read fresh list after scan completes (or times out).
    let final_state = if LIST_GENERATION.load(Ordering::SeqCst) != gen {
        None
    } else {
        match wlan_read_networks(handle, &guid) {
            Ok(networks) => Some(WifiListState::Ready {
                networks,
                scanning: false,
                connecting_profile: None,
                failed_profile: None,
            }),
            Err(err) => Some(failure_to_state(err)),
        }
    };
    unsafe { WlanCloseHandle(handle, None); }
    if let Some(state) = final_state {
        push_wifi_state(gen, state);
    }
}

fn wifi_connect_worker(gen: u64, profile_name: String) {
    use windows::Win32::NetworkManagement::WiFi::*;
    let (handle, guid, radio_on) = match wlan_open_and_first_iface() {
        Ok(v) => v,
        Err(err) => {
            push_wifi_state(gen, failure_to_state(err));
            return;
        }
    };
    if !radio_on {
        unsafe { WlanCloseHandle(handle, None); }
        push_wifi_state(gen, WifiListState::RadioOff);
        return;
    }

    let (tx, rx) = mpsc::channel();
    let ctx = Box::new(WlanNotifyCtx { iface: guid, tx });
    let registered = unsafe {
        WlanRegisterNotification(
            handle,
            WLAN_NOTIFICATION_SOURCE_ACM,
            true,
            Some(wlan_notify_cb),
            Some((&*ctx as *const WlanNotifyCtx).cast()),
            None,
            None,
        ) == 0
    };

    let wide_profile: Vec<u16> = profile_name.encode_utf16().chain(std::iter::once(0)).collect();
    let params = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_profile,
        strProfile: PCWSTR(wide_profile.as_ptr()),
        pDot11Ssid: std::ptr::null_mut(),
        pDesiredBssidList: std::ptr::null_mut(),
        dot11BssType: dot11_BSS_type_any,
        dwFlags: 0,
    };

    let rc = unsafe { WlanConnect(handle, &guid, &params, None) };
    let mut connected_ok = false;
    if rc == 0 && registered {
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline && LIST_GENERATION.load(Ordering::SeqCst) == gen {
            let rem = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(200));
            match rx.recv_timeout(rem) {
                Ok(WlanEvent::ConnectComplete(reason)) => {
                    connected_ok = reason == 0;
                    if !connected_ok {
                        crate::logger::warn(format!("quick_controls: Wi-Fi connect failed (reason {reason})"));
                    }
                    break;
                }
                Ok(WlanEvent::ConnectFail) => {
                    crate::logger::warn("quick_controls: Wi-Fi connect attempt failed");
                    break;
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    } else if rc != 0 {
        crate::logger::warn(format!("quick_controls: WlanConnect returned error code {rc}"));
    }

    if registered {
        unsafe { let _ = WlanRegisterNotification(handle, WLAN_NOTIFICATION_SOURCE_NONE, true, None, None, None, None); }
    }
    drop(ctx);

    let final_state = if LIST_GENERATION.load(Ordering::SeqCst) != gen {
        None
    } else {
        match wlan_read_networks(handle, &guid) {
            Ok(networks) => Some(WifiListState::Ready {
                networks,
                scanning: false,
                connecting_profile: None,
                failed_profile: (!connected_ok).then_some(profile_name),
            }),
            Err(err) => Some(failure_to_state(err)),
        }
    };
    unsafe { WlanCloseHandle(handle, None); }
    if let Some(state) = final_state {
        push_wifi_state(gen, state);
    }
}

fn wifi_disconnect_worker(gen: u64) {
    use windows::Win32::NetworkManagement::WiFi::*;
    let (handle, guid, radio_on) = match wlan_open_and_first_iface() {
        Ok(v) => v,
        Err(err) => {
            push_wifi_state(gen, failure_to_state(err));
            return;
        }
    };
    if !radio_on {
        unsafe { WlanCloseHandle(handle, None); }
        push_wifi_state(gen, WifiListState::RadioOff);
        return;
    }

    let (tx, rx) = mpsc::channel();
    let ctx = Box::new(WlanNotifyCtx { iface: guid, tx });
    let registered = unsafe {
        WlanRegisterNotification(
            handle,
            WLAN_NOTIFICATION_SOURCE_ACM,
            true,
            Some(wlan_notify_cb),
            Some((&*ctx as *const WlanNotifyCtx).cast()),
            None,
            None,
        ) == 0
    };
    let rc = unsafe { WlanDisconnect(handle, &guid, None) };
    if rc == 0 && registered {
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline && LIST_GENERATION.load(Ordering::SeqCst) == gen {
            let rem = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(200));
            match rx.recv_timeout(rem) {
                Ok(WlanEvent::Disconnected) => break,
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    if registered {
        unsafe { let _ = WlanRegisterNotification(handle, WLAN_NOTIFICATION_SOURCE_NONE, true, None, None, None, None); }
    }
    drop(ctx);

    let final_state = if LIST_GENERATION.load(Ordering::SeqCst) != gen {
        None
    } else {
        match wlan_read_networks(handle, &guid) {
            Ok(networks) => Some(WifiListState::Ready {
                networks,
                scanning: false,
                connecting_profile: None,
                failed_profile: None,
            }),
            Err(err) => Some(failure_to_state(err)),
        }
    };
    unsafe { WlanCloseHandle(handle, None); }
    if let Some(state) = final_state {
        push_wifi_state(gen, state);
    }
}
