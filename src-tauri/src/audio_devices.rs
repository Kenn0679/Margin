use std::sync::{mpsc, Mutex, OnceLock};

use windows::core::{implement, IUnknown, Interface, Result, GUID, HRESULT, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{BOOL, E_FAIL};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{PropVariantToBSTR, PropVariantToUInt32};
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Speaker,
    Headphones,
    Microphone,
    Muted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub label: String,
    pub glyph: Glyph,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub output: Vec<Device>,
    pub input: Vec<Device>,
    pub volume: Option<f32>,
    pub muted: bool,
    /// The followed media player's own level, when it has an audio session.
    pub app: Option<crate::app_volume::AppLevel>,
}

impl Snapshot {
    pub fn output_glyph(&self) -> Glyph {
        if self.muted {
            Glyph::Muted
        } else {
            self.output
                .iter()
                .find(|d| d.selected)
                .map_or(Glyph::Speaker, |d| d.glyph)
        }
    }
}

enum Command {
    Endpoints,
    VolumeChanged,
    SetVolume(f32),
    Step(i32),
    Mute,
    Select(String),
    Follow(String),
    SetAppVolume(f32),
    ToggleAppMute,
    Quit,
}

static COMMANDS: OnceLock<mpsc::Sender<Command>> = OnceLock::new();
static WORKER: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
static LATEST: Mutex<Snapshot> = Mutex::new(Snapshot {
    output: Vec::new(),
    input: Vec::new(),
    volume: None,
    muted: false,
    app: None,
});

pub fn snapshot() -> Snapshot {
    LATEST.lock().unwrap().clone()
}

pub fn default_output() -> Option<String> {
    LATEST
        .lock()
        .unwrap()
        .output
        .iter()
        .find(|d| d.selected)
        .map(|d| d.id.clone())
}

pub fn step(delta: i32) {
    send(Command::Step(delta));
}

pub fn set_volume(value: f32) {
    send(Command::SetVolume(value.clamp(0.0, 1.0)));
}

/// Follows the media player with this AppUserModelID; empty stops following.
pub fn follow(app_id: String) {
    send(Command::Follow(app_id));
}

pub fn set_app_volume(value: f32) {
    send(Command::SetAppVolume(value.clamp(0.0, 1.0)));
}

pub fn toggle_app_mute() {
    send(Command::ToggleAppMute);
}

pub fn toggle_mute() {
    send(Command::Mute);
}

pub fn select(id: String) {
    #[cfg(test)]
    TEST_SELECTIONS.with(|list| list.borrow_mut().push(id.clone()));
    send(Command::Select(id));
}

#[cfg(test)]
thread_local! {
    static TEST_SELECTIONS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn take_test_selections() -> Vec<String> {
    TEST_SELECTIONS.with(|list| list.take())
}

fn send(command: Command) {
    if let Some(tx) = COMMANDS.get() {
        let _ = tx.send(command);
    }
}

pub fn init() {
    let (tx, rx) = mpsc::channel();
    if COMMANDS.set(tx).is_err() {
        return;
    }
    match std::thread::Builder::new()
        .name("margin-core-audio".into())
        .spawn(move || {
            if let Err(error) = run(rx) {
                crate::logger::warn(format!("audio: {error}"));
            }
        }) {
        Ok(worker) => *WORKER.lock().unwrap() = Some(worker),
        Err(error) => crate::logger::warn(format!("audio worker: {error}")),
    }
}

pub fn shutdown() {
    send(Command::Quit);
    if let Some(worker) = WORKER.lock().unwrap().take() {
        let _ = worker.join();
    }
}

#[implement(IMMNotificationClient)]
struct EndpointEvents;

impl IMMNotificationClient_Impl for EndpointEvents_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        send(Command::Endpoints);
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        send(Command::Endpoints);
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        send(Command::Endpoints);
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, _: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if role == eConsole {
            send(Command::Endpoints);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, key: &PROPERTYKEY) -> Result<()> {
        if *key == PKEY_Device_FriendlyName || *key == PKEY_AudioEndpoint_FormFactor {
            send(Command::Endpoints);
        }
        Ok(())
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeEvents;

impl IAudioEndpointVolumeCallback_Impl for VolumeEvents_Impl {
    fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        send(Command::VolumeChanged);
        Ok(())
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn run(rx: mpsc::Receiver<Command>) -> Result<()> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let _apartment = Apartment;
    let enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let mut audio = Audio {
        enumerator,
        device_events: EndpointEvents.into(),
        volume_events: VolumeEvents.into(),
        volume: None,
        output_id: None,
        state: Snapshot::default(),
        wheel_remainder: 0,
        followed: String::new(),
    };
    unsafe {
        audio
            .enumerator
            .RegisterEndpointNotificationCallback(&audio.device_events)?
    };
    audio.refresh_endpoints();
    while let Ok(command) = rx.recv() {
        let result = match command {
            Command::Quit => break,
            Command::Endpoints => {
                audio.refresh_endpoints();
                continue;
            }
            Command::Select(id) => {
                let result = set_default(&id);
                audio.refresh_endpoints();
                result
            }
            Command::VolumeChanged => {
                audio.publish();
                continue;
            }
            Command::Follow(app_id) => {
                audio.followed = app_id;
                audio.publish();
                continue;
            }
            Command::SetAppVolume(value) => {
                let result = crate::app_volume::set_level(&audio.enumerator, &audio.followed, value);
                audio.publish();
                result
            }
            Command::ToggleAppMute => {
                let muted = audio.state.app.as_ref().is_some_and(|app| app.muted);
                let result = crate::app_volume::set_mute(&audio.enumerator, &audio.followed, !muted);
                audio.publish();
                result
            }
            Command::SetVolume(value) => audio.set_volume(value),
            Command::Step(delta) => {
                audio.wheel_remainder = audio.wheel_remainder.saturating_add(delta);
                let steps = audio.wheel_remainder / 120;
                audio.wheel_remainder %= 120;
                match &audio.volume {
                    Some(volume) if steps != 0 => unsafe {
                        volume
                            .GetMasterVolumeLevelScalar()
                            .and_then(|value| audio.set_volume(stepped_volume(value, steps)))
                    },
                    _ => Ok(()),
                }
            }
            Command::Mute => match &audio.volume {
                Some(volume) => unsafe {
                    volume.GetMute().and_then(|muted| {
                        volume.SetMute(BOOL::from(!muted.as_bool()), std::ptr::null())
                    })
                },
                None => Ok(()),
            },
        };
        if let Err(error) = result {
            crate::logger::warn(format!("audio control: {error}"));
        }
    }
    Ok(())
}

fn stepped_volume(current: f32, steps: i32) -> f32 {
    (current + steps as f32 * 0.02).clamp(0.0, 1.0)
}

struct Audio {
    enumerator: IMMDeviceEnumerator,
    device_events: IMMNotificationClient,
    volume_events: IAudioEndpointVolumeCallback,
    volume: Option<IAudioEndpointVolume>,
    output_id: Option<String>,
    state: Snapshot,
    wheel_remainder: i32,
    followed: String,
}

impl Audio {
    fn set_volume(&self, value: f32) -> Result<()> {
        if let Some(volume) = &self.volume {
            unsafe { volume.SetMasterVolumeLevelScalar(value, std::ptr::null())? };
        }
        Ok(())
    }

    fn refresh_endpoints(&mut self) {
        let default =
            |flow| unsafe { self.enumerator.GetDefaultAudioEndpoint(flow, eConsole).ok() };
        let output = default(eRender);
        let output_id = output.as_ref().and_then(|d| device_id(d).ok());
        let input_id = default(eCapture).and_then(|d| device_id(&d).ok());
        self.state.output =
            enumerate(&self.enumerator, eRender, output_id.as_deref()).unwrap_or_default();
        self.state.input =
            enumerate(&self.enumerator, eCapture, input_id.as_deref()).unwrap_or_default();
        if self.output_id != output_id || self.volume.is_none() {
            self.unbind_volume();
            self.output_id = output_id;
            self.wheel_remainder = 0;
            if let Some(device) = output {
                self.volume = unsafe {
                    device
                        .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
                        .ok()
                };
                if let Some(volume) = &self.volume {
                    if let Err(error) =
                        unsafe { volume.RegisterControlChangeNotify(&self.volume_events) }
                    {
                        crate::logger::warn(format!("audio volume notification: {error}"));
                    }
                }
            }
        }
        self.publish();
    }

    fn unbind_volume(&mut self) {
        if let Some(volume) = self.volume.take() {
            let _ = unsafe { volume.UnregisterControlChangeNotify(&self.volume_events) };
        }
    }

    fn publish(&mut self) {
        self.state.app = crate::app_volume::level(&self.enumerator, &self.followed);
        self.state.volume = self
            .volume
            .as_ref()
            .and_then(|v| unsafe { v.GetMasterVolumeLevelScalar().ok() });
        self.state.muted = self
            .volume
            .as_ref()
            .is_some_and(|v| unsafe { v.GetMute().is_ok_and(|b| b.as_bool()) });
        let mut latest = LATEST.lock().unwrap();
        if *latest != self.state {
            *latest = self.state.clone();
            drop(latest);
            let _ = crate::app::AppHandle.run_on_main_thread(|| {
                crate::audio_popup::refresh();
                crate::island_osd::audio();
            });
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.unbind_volume();
        let _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.device_events)
        };
    }
}

fn device_id(device: &IMMDevice) -> Result<String> {
    let id = unsafe { device.GetId()? };
    let text = unsafe { id.to_string() };
    unsafe { CoTaskMemFree(Some(id.0.cast())) };
    text.map_err(|_| E_FAIL.into())
}

fn enumerate(
    enumerator: &IMMDeviceEnumerator,
    flow: EDataFlow,
    selected: Option<&str>,
) -> Result<Vec<Device>> {
    let list = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)? };
    let mut devices = Vec::new();
    for index in 0..unsafe { list.GetCount()? } {
        let Ok(device) = (unsafe { list.Item(index) }) else {
            continue;
        };
        let Ok(id) = device_id(&device) else { continue };
        let store = unsafe { device.OpenPropertyStore(STGM_READ).ok() };
        let label = store.as_ref().and_then(|store| unsafe {
            let value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
            PropVariantToBSTR(&value).ok().map(|name| name.to_string())
        });
        let form = store.as_ref().and_then(|store| unsafe {
            let value = store.GetValue(&PKEY_AudioEndpoint_FormFactor).ok()?;
            PropVariantToUInt32(&value).ok()
        });
        let glyph = match form {
            Some(3 | 5) => Glyph::Headphones,
            _ if flow == eCapture => Glyph::Microphone,
            _ => Glyph::Speaker,
        };
        devices.push(Device {
            selected: selected == Some(&id),
            id,
            label: label.filter(|name| !name.is_empty()).unwrap_or_else(|| {
                if flow == eCapture {
                    "Recording device"
                } else {
                    "Playback device"
                }
                .into()
            }),
            glyph,
        });
    }
    sort_devices(&mut devices);
    Ok(devices)
}

fn sort_devices(devices: &mut [Device]) {
    devices.sort_by_cached_key(|d| (d.label.to_lowercase(), d.id.clone()));
}

#[repr(transparent)]
#[derive(Clone, PartialEq, Eq)]
struct PolicyConfig(IUnknown);

#[repr(C)]
struct PolicyConfigVtable {
    base: windows::core::IUnknown_Vtbl,
    preceding_methods: [usize; 10],
    set_default_endpoint:
        unsafe extern "system" fn(*mut std::ffi::c_void, PCWSTR, ERole) -> HRESULT,
}

unsafe impl Interface for PolicyConfig {
    type Vtable = PolicyConfigVtable;
    const IID: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
}

fn set_default(id: &str) -> Result<()> {
    const CLSID: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    let policy: PolicyConfig = unsafe { CoCreateInstance(&CLSID, None, CLSCTX_ALL)? };
    let wide: Vec<u16> = id.encode_utf16().chain([0]).collect();
    let set = |role| unsafe {
        (policy.vtable().set_default_endpoint)(policy.as_raw(), PCWSTR(wide.as_ptr()), role).ok()
    };
    let console = set(eConsole);
    let communications = set(eCommunications);
    console.and(communications)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_moves_in_two_percent_steps_and_clamps() {
        assert!((stepped_volume(0.65, -2) - 0.61).abs() < 0.00001);
        assert_eq!(stepped_volume(0.99, 1), 1.0);
        assert_eq!(stepped_volume(0.01, -1), 0.0);
    }

    #[test]
    fn sorting_is_case_insensitive_and_selection_does_not_move_rows() {
        let device = |id: &str, label: &str, selected| Device {
            id: id.into(),
            label: label.into(),
            selected,
            glyph: Glyph::Speaker,
        };
        let mut devices = [
            device("z", "Zinc", true),
            device("a2", "alpha", false),
            device("a1", "ALPHA", false),
        ];
        sort_devices(&mut devices);
        assert_eq!(devices.map(|d| d.id), ["a1", "a2", "z"]);
    }
}
