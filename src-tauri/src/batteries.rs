use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use crate::app::AppHandle;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW,
    CM_Locate_DevNodeW, CM_Register_Notification, CM_Unregister_Notification,
    CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT, CM_LOCATE_DEVNODE_NORMAL,
    CM_LOCATE_DEVNODE_PHANTOM, CM_NOTIFY_ACTION, CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL,
    CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER,
    CM_NOTIFY_FILTER_FLAG_ALL_INTERFACE_CLASSES, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
    CR_BUFFER_SMALL, CR_SUCCESS, HCMNOTIFICATION,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_Class, DEVPKEY_Device_ContainerId, DEVPKEY_Device_DeviceDesc,
    DEVPKEY_Device_FriendlyName, DEVPROPKEY, DEVPROPTYPE, DEVPROP_TYPE_BOOLEAN, DEVPROP_TYPE_BYTE,
    DEVPROP_TYPE_GUID, DEVPROP_TYPE_INT32, DEVPROP_TYPE_STRING, DEVPROP_TYPE_UINT16,
    DEVPROP_TYPE_UINT32,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use crate::logger;

const POLL_INTERVAL: Duration = Duration::from_secs(45);
const DEVICE_CHANGE_DEBOUNCE: Duration = Duration::from_millis(1500);
const DEVICE_CHANGE_MAX_WAIT: Duration = Duration::from_secs(5);
const MAX_DEVICE_NAME_CHARS: usize = 64;

/// Windows PnP property for Bluetooth battery level (0..=100, typically `DEVPROP_TYPE_BYTE`).
const DEVPKEY_BLUETOOTH_BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
    pid: 2,
};

/// Windows PnP property `DEVPKEY_Device_IsConnected` (`DEVPROP_TYPE_BOOLEAN`).
const DEVPKEY_DEVICE_IS_CONNECTED: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x83da6326_97a6_4088_9453_a1923f573b29),
    pid: 15,
};

/// `DEVPKEY_Bluetooth_ServiceGUID` (`DEVPROP_TYPE_GUID`). All-zero on the parent BT device node.
const DEVPKEY_BLUETOOTH_SERVICE_GUID: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x2bd67d8b_8beb_48d5_87e0_6cda3428040a),
    pid: 2,
};

/// `DEVPKEY_Bluetooth_ClassOfDevice` (`DEVPROP_TYPE_UINT32`).
const DEVPKEY_BLUETOOTH_CLASS_OF_DEVICE: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x2bd67d8b_8beb_48d5_87e0_6cda3428040a),
    pid: 10,
};

const ZERO_CONTAINER_GUID: &str = "00000000-0000-0000-0000-000000000000";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BatteryDeviceKind {
    Pc,
    Headphones,
    Speaker,
    Mouse,
    Keyboard,
    Gamepad,
    Phone,
    Bluetooth,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BatteryEntry {
    pub id: String,
    pub name: String,
    pub kind: BatteryDeviceKind,
    /// `None` when This PC has no battery ("Plugged in" track-only form).
    pub percent: Option<u8>,
    pub charging: bool,
    pub pc_power: Option<PcPowerDetail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PcPowerDetail {
    pub ac_connected: Option<bool>,
    pub remaining_secs: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedBluetoothDevice {
    pub id: String,
    pub name: String,
    pub kind: BatteryDeviceKind,
    pub connected: bool,
    pub battery_percent: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BatteriesPayload {
    pub devices: Vec<BatteryEntry>,
}

impl Default for BatteriesPayload {
    fn default() -> Self {
        Self {
            devices: vec![pc_battery_entry(None)],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcPowerInput {
    pub ac_line_status: u8,
    pub battery_flag: u8,
    pub battery_life_percent: u8,
    pub battery_life_secs: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBluetoothNode {
    pub instance_id: String,
    pub container_id: Option<String>,
    pub device_class: Option<String>,
    pub friendly_name: Option<String>,
    pub device_desc: Option<String>,
    pub is_connected: Option<bool>,
    pub battery_percent: Option<u8>,
    pub class_of_device: Option<u32>,
    pub is_zero_service_guid: bool,
}

enum BatteryCmd {
    SetState { active: bool, paused: bool },
    DeviceChanged,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct BatteryWorkerState {
    active: bool,
    paused: bool,
    ever_sampled_while_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatteryTransition {
    NoOp,
    StartInitial,
    Resume,
    Pause,
    Deactivate,
}

impl BatteryWorkerState {
    const fn is_running(self) -> bool {
        self.active && !self.paused
    }

    fn apply_batch(
        &mut self,
        next_active: bool,
        next_paused: bool,
        saw_pause_or_deactivate: bool,
    ) -> BatteryTransition {
        let was_active = self.active;
        let was_running = self.is_running();
        self.active = next_active;
        self.paused = next_paused;
        let is_running = self.is_running();

        if !next_active {
            self.ever_sampled_while_active = false;
            if was_active {
                BatteryTransition::Deactivate
            } else {
                BatteryTransition::NoOp
            }
        } else if is_running && (!was_running || saw_pause_or_deactivate) {
            if !self.ever_sampled_while_active {
                self.ever_sampled_while_active = true;
                BatteryTransition::StartInitial
            } else {
                BatteryTransition::Resume
            }
        } else if was_running && !is_running {
            BatteryTransition::Pause
        } else {
            BatteryTransition::NoOp
        }
    }
}

static LATEST: OnceLock<Mutex<BatteriesPayload>> = OnceLock::new();
static CMD_TX: OnceLock<mpsc::Sender<BatteryCmd>> = OnceLock::new();
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn latest_lock() -> &'static Mutex<BatteriesPayload> {
    LATEST.get_or_init(|| Mutex::new(BatteriesPayload::default()))
}

/// Maps `GetSystemPowerStatus` fields to the "This PC" entry.
/// Machines without a battery (BatteryFlag bit 128 or unknown percentage) yield `percent: None`.
pub fn pc_battery_entry(status: Option<PcPowerInput>) -> BatteryEntry {
    let has_battery = |st: PcPowerInput| st.battery_flag == 255 || st.battery_flag & 128 == 0;
    let percent = status
        .filter(|&st| has_battery(st) && st.battery_life_percent <= 100)
        .map(|st| st.battery_life_percent);
    BatteryEntry {
        id: "this-pc".to_string(),
        name: "This PC".to_string(),
        kind: BatteryDeviceKind::Pc,
        percent,
        charging: status.is_some_and(|st| {
            has_battery(st) && st.battery_flag != 255 && st.battery_flag & 8 != 0
        }),
        pc_power: status.map(|st| PcPowerDetail {
            ac_connected: match st.ac_line_status {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            },
            remaining_secs: (has_battery(st)
                && st.ac_line_status == 0
                && st.battery_life_secs != u32::MAX)
                .then_some(st.battery_life_secs),
        }),
    }
}

fn is_unsafe_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Strips control characters, Unicode bidi/zero-width overrides, collapses whitespace,
/// and bounds length for untrusted Bluetooth device names.
pub fn sanitize_device_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_DEVICE_NAME_CHARS));
    let mut prev_space = true;
    let mut count = 0usize;

    for ch in raw.chars() {
        if is_unsafe_format_char(ch) {
            continue;
        }
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped.is_whitespace() {
            if !prev_space && count < MAX_DEVICE_NAME_CHARS {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
        } else {
            if count >= MAX_DEVICE_NAME_CHARS {
                break;
            }
            out.push(mapped);
            count += 1;
            prev_space = false;
        }
    }

    out.trim_end().to_string()
}

fn strip_bt_profile_suffix(name: &str) -> &str {
    const SUFFIXES: [&str; 6] = [
        " Hands-Free AG Audio",
        " Hands-Free AG",
        " Hands-Free Audio",
        " Hands-Free",
        " Avrcp Transport",
        " Stereo",
    ];
    let lower = name.to_ascii_lowercase();
    for suffix in SUFFIXES {
        let suffix_lower = suffix.to_ascii_lowercase();
        if lower.ends_with(&suffix_lower) && name.len() > suffix.len() {
            return name[..name.len() - suffix.len()].trim_end();
        }
    }
    name
}

fn is_generic_bt_desc(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "bluetooth device"
            | "bluetooth peripheral device"
            | "bluetooth le device"
            | "bluetooth generic attribute service"
    )
}

/// Infers a monochrome icon kind from the Bluetooth SIG Class of Device bitfield.
pub fn classify_bt_device_kind(class_of_device: Option<u32>) -> BatteryDeviceKind {
    let Some(cod) = class_of_device else {
        return BatteryDeviceKind::Bluetooth;
    };
    let major = (cod >> 8) & 0x1F;
    let minor = (cod >> 2) & 0x3F;

    match major {
        // Audio/Video
        0x04 => match minor {
            0x05 | 0x07 | 0x08 | 0x0A => BatteryDeviceKind::Speaker,
            _ => BatteryDeviceKind::Headphones,
        },
        // Peripheral (keyboard, mouse, gamepad)
        0x05 => {
            let pointing_bits = (minor >> 4) & 0x03;
            let low_minor = minor & 0x0F;
            match pointing_bits {
                0x02 => BatteryDeviceKind::Mouse,
                0x01 | 0x03 => BatteryDeviceKind::Keyboard,
                _ => match low_minor {
                    0x01 | 0x02 => BatteryDeviceKind::Gamepad,
                    _ => BatteryDeviceKind::Bluetooth,
                },
            }
        }
        // Phone
        0x02 => BatteryDeviceKind::Phone,
        _ => BatteryDeviceKind::Bluetooth,
    }
}

fn normalize_container_id(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim().trim_matches(|c| c == '{' || c == '}');
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == ZERO_CONTAINER_GUID {
        return None;
    }
    Some(lower)
}

fn is_parent_bt_node(node: &RawBluetoothNode) -> bool {
    let upper = node.instance_id.to_ascii_uppercase();
    if upper.starts_with("BTHENUM\\DEV_") || upper.starts_with("BTHLE\\DEV_") {
        return true;
    }
    node.device_class
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case("bluetooth"))
        && node.is_zero_service_guid
}

fn is_bluetooth_instance(instance_id: &str) -> bool {
    let upper = instance_id.to_ascii_uppercase();
    upper.starts_with("BTHENUM\\")
        || upper.starts_with("BTHLE\\")
        || upper.starts_with("BTHLEDEVICE\\")
}

/// Filters enumerated Bluetooth PnP nodes down to one entry per currently connected physical
/// device that reports a battery level, named from its parent Bluetooth device in the same
/// container (not e.g. `"... Hands-Free AG"`).
pub fn merge_bluetooth_batteries(nodes: &[RawBluetoothNode]) -> Vec<BatteryEntry> {
    let mut by_container: BTreeMap<String, Vec<&RawBluetoothNode>> = BTreeMap::new();
    for node in nodes {
        if !is_bluetooth_instance(&node.instance_id) {
            continue;
        }
        let Some(cid) = normalize_container_id(node.container_id.as_deref()) else {
            continue;
        };
        by_container.entry(cid).or_default().push(node);
    }

    let mut result: Vec<BatteryEntry> = Vec::new();

    for (container_id, group) in by_container {
        let parents: Vec<&&RawBluetoothNode> =
            group.iter().filter(|n| is_parent_bt_node(n)).collect();

        let parent_has_conn_info = parents.iter().any(|p| p.is_connected.is_some());
        let parent_connected = parents.iter().any(|p| p.is_connected == Some(true));

        // If the parent Bluetooth device(s) explicitly report disconnected, ignore cached child levels.
        if parent_has_conn_info && !parent_connected {
            continue;
        }

        // Collect valid battery readings from nodes that are not disconnected.
        // Prefer readings explicitly flagged connected (`is_connected == Some(true)`).
        let mut connected_levels: Vec<u8> = Vec::new();
        let mut inherited_levels: Vec<u8> = Vec::new();
        let mut battery_nodes: Vec<&RawBluetoothNode> = Vec::new();

        for node in &group {
            let Some(level) = node.battery_percent.filter(|&p| p <= 100) else {
                continue;
            };
            match node.is_connected {
                Some(true) => {
                    connected_levels.push(level);
                    battery_nodes.push(node);
                }
                None if parent_connected => {
                    inherited_levels.push(level);
                    battery_nodes.push(node);
                }
                _ => {}
            }
        }

        let best_percent = if !connected_levels.is_empty() {
            connected_levels.into_iter().min()
        } else if !inherited_levels.is_empty() {
            inherited_levels.into_iter().min()
        } else {
            None
        };

        let Some(percent) = best_percent else {
            continue;
        };

        // Resolve display name from the parent Bluetooth device first.
        let name = resolve_container_name(&parents, &battery_nodes);

        // Resolve device icon from Bluetooth Class of Device (parent preferred).
        let cod = parents
            .iter()
            .find_map(|p| p.class_of_device)
            .or_else(|| group.iter().find_map(|n| n.class_of_device));

        result.push(BatteryEntry {
            id: format!("bt:{container_id}"),
            name,
            kind: classify_bt_device_kind(cod),
            percent: Some(percent),
            charging: false,
            pc_power: None,
        });
    }

    result.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    result
}

/// Merges enumerated Bluetooth PnP nodes into one entry per paired physical device
/// (connected or disconnected), attaching battery % only when currently connected.
pub fn merge_paired_bluetooth_devices(nodes: &[RawBluetoothNode]) -> Vec<PairedBluetoothDevice> {
    let mut by_container: BTreeMap<String, Vec<&RawBluetoothNode>> = BTreeMap::new();
    for node in nodes {
        if !is_bluetooth_instance(&node.instance_id) {
            continue;
        }
        let Some(cid) = normalize_container_id(node.container_id.as_deref()) else {
            continue;
        };
        by_container.entry(cid).or_default().push(node);
    }

    let mut result = Vec::new();
    for (container_id, group) in by_container {
        let parents: Vec<&&RawBluetoothNode> =
            group.iter().filter(|n| is_parent_bt_node(n)).collect();
        if parents.is_empty() {
            continue;
        }
        let parent_has_conn = parents.iter().any(|p| p.is_connected.is_some());
        let connected = if parent_has_conn {
            parents.iter().any(|p| p.is_connected == Some(true))
        } else {
            group.iter().any(|n| n.is_connected == Some(true))
        };

        let battery_percent = if connected {
            let mut connected_levels = Vec::new();
            let mut inherited_levels = Vec::new();
            for node in &group {
                let Some(level) = node.battery_percent.filter(|&p| p <= 100) else {
                    continue;
                };
                match node.is_connected {
                    Some(true) => connected_levels.push(level),
                    None => inherited_levels.push(level),
                    Some(false) => {}
                }
            }
            if !connected_levels.is_empty() {
                connected_levels.into_iter().min()
            } else {
                inherited_levels.into_iter().min()
            }
        } else {
            None
        };

        let name = resolve_container_name(&parents, &group);
        let cod = parents
            .iter()
            .find_map(|p| p.class_of_device)
            .or_else(|| group.iter().find_map(|n| n.class_of_device));

        result.push(PairedBluetoothDevice {
            id: format!("bt:{container_id}"),
            name,
            kind: classify_bt_device_kind(cod),
            connected,
            battery_percent,
        });
    }

    result.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    result
}

/// Enumerates paired Bluetooth devices (connected and disconnected) on the calling thread.
pub fn list_paired_bluetooth_devices() -> Vec<PairedBluetoothDevice> {
    merge_paired_bluetooth_devices(&enumerate_bluetooth_nodes_with(false))
}

fn resolve_container_name(
    parents: &[&&RawBluetoothNode],
    battery_nodes: &[&RawBluetoothNode],
) -> String {
    // 1. Parent Bluetooth device friendly name (e.g. "WF-1000XM5").
    for p in parents {
        if let Some(raw) = p.friendly_name.as_deref() {
            let clean = sanitize_device_name(raw);
            if !clean.is_empty() && !is_generic_bt_desc(&clean) {
                return clean;
            }
        }
    }

    // 2. Parent Bluetooth device description if non-generic.
    for p in parents {
        if let Some(raw) = p.device_desc.as_deref() {
            let clean = sanitize_device_name(raw);
            if !clean.is_empty() && !is_generic_bt_desc(&clean) {
                return clean;
            }
        }
    }

    // 3. Fallback: battery node friendly name with profile suffix removed.
    for n in battery_nodes {
        if let Some(raw) = n.friendly_name.as_deref() {
            let clean = sanitize_device_name(raw);
            let stripped = strip_bt_profile_suffix(&clean).trim();
            if !stripped.is_empty() && !is_generic_bt_desc(stripped) {
                return stripped.to_string();
            }
        }
    }

    "Bluetooth device".to_string()
}

pub fn build_batteries_payload(
    pc: Option<PcPowerInput>,
    bt_nodes: &[RawBluetoothNode],
) -> BatteriesPayload {
    let mut devices = Vec::with_capacity(1 + bt_nodes.len());
    devices.push(pc_battery_entry(pc));
    devices.extend(merge_bluetooth_batteries(bt_nodes));
    BatteriesPayload { devices }
}

fn parse_utf16_multi_sz(buf: &[u16]) -> Vec<String> {
    let mut items = Vec::new();
    let mut start = 0usize;
    while start < buf.len() {
        if buf[start] == 0 {
            break;
        }
        let mut end = start;
        while end < buf.len() && buf[end] != 0 {
            end += 1;
        }
        if end > start {
            items.push(String::from_utf16_lossy(&buf[start..end]));
        }
        start = end + 1;
    }
    items
}

fn parse_battery_prop(prop_type: DEVPROPTYPE, bytes: &[u8]) -> Option<u8> {
    let val: Option<u32> = if prop_type == DEVPROP_TYPE_BYTE && !bytes.is_empty() {
        Some(u32::from(bytes[0]))
    } else if prop_type == DEVPROP_TYPE_UINT16 && bytes.len() >= 2 {
        Some(u32::from(u16::from_le_bytes([bytes[0], bytes[1]])))
    } else if prop_type == DEVPROP_TYPE_UINT32 && bytes.len() >= 4 {
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    } else if prop_type == DEVPROP_TYPE_INT32 && bytes.len() >= 4 {
        let signed = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        u32::try_from(signed).ok()
    } else {
        None
    };

    val.filter(|&v| v <= 100).map(|v| v as u8)
}

fn format_guid(g: GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7],
    )
}

fn read_devnode_property(devinst: u32, key: &DEVPROPKEY) -> Option<(DEVPROPTYPE, Vec<u8>)> {
    let mut prop_type = DEVPROPTYPE::default();
    let mut size: u32 = 0;

    let cr = unsafe {
        CM_Get_DevNode_PropertyW(devinst, key, &mut prop_type, None, &mut size, 0)
    };
    if cr != CR_BUFFER_SMALL || size == 0 || size > 65_536 {
        return None;
    }

    let mut buf = vec![0u8; size as usize];
    let cr2 = unsafe {
        CM_Get_DevNode_PropertyW(
            devinst,
            key,
            &mut prop_type,
            Some(buf.as_mut_ptr()),
            &mut size,
            0,
        )
    };
    if cr2 != CR_SUCCESS {
        return None;
    }
    buf.truncate(size as usize);
    Some((prop_type, buf))
}

fn read_devnode_string(devinst: u32, key: &DEVPROPKEY) -> Option<String> {
    let (prop_type, bytes) = read_devnode_property(devinst, key)?;
    if prop_type != DEVPROP_TYPE_STRING || bytes.len() < 2 {
        return None;
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    if units.is_empty() {
        return None;
    }
    Some(String::from_utf16_lossy(&units))
}

fn read_devnode_bool(devinst: u32, key: &DEVPROPKEY) -> Option<bool> {
    let (prop_type, bytes) = read_devnode_property(devinst, key)?;
    if prop_type != DEVPROP_TYPE_BOOLEAN || bytes.is_empty() {
        return None;
    }
    Some(bytes[0] != 0)
}

fn read_devnode_u32(devinst: u32, key: &DEVPROPKEY) -> Option<u32> {
    let (prop_type, bytes) = read_devnode_property(devinst, key)?;
    if prop_type != DEVPROP_TYPE_UINT32 || bytes.len() < 4 {
        return None;
    }
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_devnode_guid(devinst: u32, key: &DEVPROPKEY) -> Option<GUID> {
    let (prop_type, bytes) = read_devnode_property(devinst, key)?;
    if prop_type != DEVPROP_TYPE_GUID || bytes.len() < size_of::<GUID>() {
        return None;
    }
    let data1 = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let data2 = u16::from_le_bytes([bytes[4], bytes[5]]);
    let data3 = u16::from_le_bytes([bytes[6], bytes[7]]);
    let data4 = [
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ];
    Some(GUID {
        data1,
        data2,
        data3,
        data4,
    })
}

fn list_enumerator_device_ids(enumerator: &str, present_only: bool) -> Vec<String> {
    let filter_wide: Vec<u16> = enumerator.encode_utf16().chain(std::iter::once(0)).collect();
    let flags = if present_only {
        CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT
    } else {
        CM_GETIDLIST_FILTER_ENUMERATOR
    };
    let mut len: u32 = 0;

    let cr = unsafe {
        CM_Get_Device_ID_List_SizeW(&mut len, PCWSTR(filter_wide.as_ptr()), flags)
    };
    if cr != CR_SUCCESS || len <= 1 || len > 4_194_304 {
        return Vec::new();
    }

    let mut buf = vec![0u16; len as usize];
    let cr2 = unsafe {
        CM_Get_Device_ID_ListW(PCWSTR(filter_wide.as_ptr()), &mut buf, flags)
    };
    if cr2 != CR_SUCCESS {
        return Vec::new();
    }

    parse_utf16_multi_sz(&buf)
}

fn read_pc_power_status() -> Option<PcPowerInput> {
    let mut status = SYSTEM_POWER_STATUS::default();
    match unsafe { GetSystemPowerStatus(&mut status) } {
        Ok(()) => Some(PcPowerInput {
            ac_line_status: status.ACLineStatus,
            battery_flag: status.BatteryFlag,
            battery_life_percent: status.BatteryLifePercent,
            battery_life_secs: status.BatteryLifeTime,
        }),
        Err(e) => {
            logger::warn(format!("batteries: GetSystemPowerStatus failed: {e}"));
            None
        }
    }
}

fn enumerate_bluetooth_nodes() -> Vec<RawBluetoothNode> {
    enumerate_bluetooth_nodes_with(true)
}

fn enumerate_bluetooth_nodes_with(present_only: bool) -> Vec<RawBluetoothNode> {
    let mut nodes = Vec::new();
    let locate_flags = if present_only {
        CM_LOCATE_DEVNODE_NORMAL
    } else {
        CM_LOCATE_DEVNODE_PHANTOM
    };

    for enumerator in ["BTHENUM", "BTHLE", "BTHLEDEVICE"] {
        for instance_id in list_enumerator_device_ids(enumerator, present_only) {
            let id_wide: Vec<u16> = instance_id
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut devinst: u32 = 0;
            let cr = unsafe {
                CM_Locate_DevNodeW(
                    &mut devinst,
                    PCWSTR(id_wide.as_ptr()),
                    locate_flags,
                )
            };
            if cr != CR_SUCCESS {
                continue;
            }

            let container_id = read_devnode_guid(devinst, &DEVPKEY_Device_ContainerId)
                .map(format_guid);
            let device_class = read_devnode_string(devinst, &DEVPKEY_Device_Class);
            let friendly_name = read_devnode_string(devinst, &DEVPKEY_Device_FriendlyName);
            let device_desc = read_devnode_string(devinst, &DEVPKEY_Device_DeviceDesc);
            let is_connected = read_devnode_bool(devinst, &DEVPKEY_DEVICE_IS_CONNECTED);
            let battery_percent = read_devnode_property(devinst, &DEVPKEY_BLUETOOTH_BATTERY)
                .and_then(|(ty, bytes)| parse_battery_prop(ty, &bytes));
            let class_of_device = read_devnode_u32(devinst, &DEVPKEY_BLUETOOTH_CLASS_OF_DEVICE);
            let is_zero_service_guid =
                read_devnode_guid(devinst, &DEVPKEY_BLUETOOTH_SERVICE_GUID)
                    .is_some_and(|g| g == GUID::zeroed());

            nodes.push(RawBluetoothNode {
                instance_id,
                container_id,
                device_class,
                friendly_name,
                device_desc,
                is_connected,
                battery_percent,
                class_of_device,
                is_zero_service_guid,
            });
        }
    }

    nodes
}

unsafe extern "system" fn cm_notify_callback(
    _hnotify: HCMNOTIFICATION,
    context: *const c_void,
    action: CM_NOTIFY_ACTION,
    _eventdata: *const CM_NOTIFY_EVENT_DATA,
    _eventdatasize: u32,
) -> u32 {
    if !context.is_null()
        && (action == CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL
            || action == CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL)
    {
        let tx = &*(context as *const mpsc::Sender<BatteryCmd>);
        let _ = tx.send(BatteryCmd::DeviceChanged);
    }
    0 // ERROR_SUCCESS
}

struct DeviceChangeRegistration {
    handle: HCMNOTIFICATION,
    ctx: *mut mpsc::Sender<BatteryCmd>,
}

impl DeviceChangeRegistration {
    fn register(tx: mpsc::Sender<BatteryCmd>) -> Option<Self> {
        let filter = CM_NOTIFY_FILTER {
            cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
            Flags: CM_NOTIFY_FILTER_FLAG_ALL_INTERFACE_CLASSES,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            ..Default::default()
        };
        let ctx = Box::into_raw(Box::new(tx));
        let mut handle = HCMNOTIFICATION::default();

        let cr = unsafe {
            CM_Register_Notification(
                &filter,
                Some(ctx as *const c_void),
                Some(cm_notify_callback),
                &mut handle,
            )
        };
        if cr != CR_SUCCESS {
            unsafe {
                drop(Box::from_raw(ctx));
            }
            logger::warn(format!(
                "batteries: CM_Register_Notification failed (cr={}); falling back to interval polling",
                cr.0
            ));
            return None;
        }

        Some(Self { handle, ctx })
    }
}

impl Drop for DeviceChangeRegistration {
    fn drop(&mut self) {
        // CM_Unregister_Notification waits for any in-flight callback to finish before returning.
        let _ = unsafe { CM_Unregister_Notification(self.handle) };
        unsafe {
            drop(Box::from_raw(self.ctx));
        }
    }
}

pub fn init(app: AppHandle) {
    let (tx, rx) = mpsc::channel::<BatteryCmd>();
    if CMD_TX.set(tx.clone()).is_err() {
        return;
    }

    if let Err(e) = thread::Builder::new()
        .name("margin-batteries".to_string())
        .spawn(move || run_worker(app, tx, rx))
    {
        logger::error(format!("batteries: failed to spawn worker thread: {e}"));
    }
}

pub fn set_state(active: bool, paused: bool) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(BatteryCmd::SetState { active, paused });
    }
}

pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(BatteryCmd::Shutdown);
    }
}

pub fn current_payload() -> BatteriesPayload {
    latest_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

fn publish_and_emit(app: &AppHandle, payload: BatteriesPayload) {
    let changed = {
        let mut guard = latest_lock().lock().unwrap_or_else(|p| p.into_inner());
        let changed = *guard != payload;
        *guard = payload.clone();
        changed
    };

    if !changed {
        return;
    }

    crate::ui::widgets::notify_batteries_updated(app, payload);
}

fn sample_and_publish(app: &AppHandle) {
    let pc = read_pc_power_status();
    let bt_nodes = enumerate_bluetooth_nodes();
    let payload = build_batteries_payload(pc, &bt_nodes);
    publish_and_emit(app, payload);
}

fn run_worker(app: AppHandle, tx: mpsc::Sender<BatteryCmd>, rx: mpsc::Receiver<BatteryCmd>) {
    let mut state = BatteryWorkerState::default();
    let mut notify_reg: Option<DeviceChangeRegistration> = None;
    let mut next_poll_at: Option<Instant> = None;
    let mut pending_change_at: Option<Instant> = None;
    let mut first_change_at: Option<Instant> = None;
    let mut batch: Vec<BatteryCmd> = Vec::with_capacity(4);

    loop {
        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            break;
        }

        let (first_cmd, timed_out) = if !state.is_running() {
            match rx.recv() {
                Ok(cmd) => (Some(cmd), false),
                Err(_) => break,
            }
        } else {
            let now = Instant::now();
            let next_deadline = match (next_poll_at, pending_change_at) {
                (Some(p), Some(c)) => p.min(c),
                (Some(p), None) => p,
                (None, Some(c)) => c,
                (None, None) => now + POLL_INTERVAL,
            };
            let wait = next_deadline.saturating_duration_since(now);
            match rx.recv_timeout(wait) {
                Ok(cmd) => (Some(cmd), false),
                Err(mpsc::RecvTimeoutError::Timeout) => (None, true),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };

        batch.clear();
        if let Some(cmd) = first_cmd {
            batch.push(cmd);
        }
        while let Ok(cmd) = rx.try_recv() {
            batch.push(cmd);
        }

        let mut stop = false;
        let mut desired_active = state.active;
        let mut desired_paused = state.paused;
        let mut saw_pause_or_deactivate = false;
        let mut saw_device_changed = false;
        for cmd in batch.drain(..) {
            match cmd {
                BatteryCmd::SetState { active, paused } => {
                    if !active || paused {
                        saw_pause_or_deactivate = true;
                    }
                    desired_active = active;
                    desired_paused = paused;
                }
                BatteryCmd::DeviceChanged => {
                    saw_device_changed = true;
                }
                BatteryCmd::Shutdown => {
                    stop = true;
                    break;
                }
            }
        }
        if stop || SHUTTING_DOWN.load(Ordering::SeqCst) {
            break;
        }

        match state.apply_batch(desired_active, desired_paused, saw_pause_or_deactivate) {
            BatteryTransition::StartInitial => {
                notify_reg = DeviceChangeRegistration::register(tx.clone());
                pending_change_at = None;
                first_change_at = None;
                // Publish fast PC power status immediately, then enumerate Bluetooth off-thread.
                let pc_only = BatteriesPayload {
                    devices: vec![pc_battery_entry(read_pc_power_status())],
                };
                publish_and_emit(&app, pc_only);
                sample_and_publish(&app);
                next_poll_at = Some(Instant::now() + POLL_INTERVAL);
            }
            BatteryTransition::Resume => {
                notify_reg = DeviceChangeRegistration::register(tx.clone());
                pending_change_at = None;
                first_change_at = None;
                // Sample once immediately on resume without clearing previously known BT devices.
                sample_and_publish(&app);
                next_poll_at = Some(Instant::now() + POLL_INTERVAL);
            }
            BatteryTransition::Pause => {
                notify_reg = None;
                next_poll_at = None;
                pending_change_at = None;
                first_change_at = None;
            }
            BatteryTransition::Deactivate => {
                notify_reg = None;
                next_poll_at = None;
                pending_change_at = None;
                first_change_at = None;
                *latest_lock().lock().unwrap_or_else(|p| p.into_inner()) =
                    BatteriesPayload::default();
            }
            BatteryTransition::NoOp => {
                if state.is_running() {
                    if timed_out {
                        pending_change_at = None;
                        first_change_at = None;
                        sample_and_publish(&app);
                        next_poll_at = Some(Instant::now() + POLL_INTERVAL);
                    } else if saw_device_changed {
                        let ts = Instant::now();
                        let first = *first_change_at.get_or_insert(ts);
                        let max_deadline = first + DEVICE_CHANGE_MAX_WAIT;
                        pending_change_at = Some((ts + DEVICE_CHANGE_DEBOUNCE).min(max_deadline));
                    }
                }
            }
        }
    }

    drop(notify_reg);
    logger::info("batteries: worker stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bt_node(
        instance_id: &str,
        container_id: Option<&str>,
        device_class: Option<&str>,
        friendly_name: Option<&str>,
        is_connected: Option<bool>,
        battery_percent: Option<u8>,
    ) -> RawBluetoothNode {
        RawBluetoothNode {
            instance_id: instance_id.to_string(),
            container_id: container_id.map(ToOwned::to_owned),
            device_class: device_class.map(ToOwned::to_owned),
            friendly_name: friendly_name.map(ToOwned::to_owned),
            device_desc: None,
            is_connected,
            battery_percent,
            class_of_device: None,
            is_zero_service_guid: false,
        }
    }

    #[test]
    fn pc_power_status_handles_desktop_no_battery_laptop_and_charging() {
        // Desktop with no battery (BatteryFlag = 128, BatteryLifePercent = 255) -> Plugged in form.
        let desktop = pc_battery_entry(Some(PcPowerInput {
            ac_line_status: 1,
            battery_flag: 128,
            battery_life_percent: 255,
            battery_life_secs: u32::MAX,
        }));
        assert_eq!(desktop.id, "this-pc");
        assert_eq!(desktop.name, "This PC");
        assert_eq!(desktop.kind, BatteryDeviceKind::Pc);
        assert_eq!(desktop.percent, None);
        assert!(!desktop.charging);

        // Laptop discharging at 64%.
        let laptop = pc_battery_entry(Some(PcPowerInput {
            ac_line_status: 0,
            battery_flag: 1,
            battery_life_percent: 64,
            battery_life_secs: u32::MAX,
        }));
        assert_eq!(laptop.percent, Some(64));
        assert!(!laptop.charging);

        // Laptop charging at 18% (flag 8 = charging | 2 = low).
        let charging = pc_battery_entry(Some(PcPowerInput {
            ac_line_status: 1,
            battery_flag: 10,
            battery_life_percent: 18,
            battery_life_secs: u32::MAX,
        }));
        assert_eq!(charging.percent, Some(18));
        assert!(charging.charging);

        // API failure -> graceful Plugged in form.
        assert_eq!(pc_battery_entry(None).percent, None);
    }

    #[test]
    fn disconnected_cached_bluetooth_battery_is_excluded_and_connected_uses_parent_name() {
        let cid = "{013CCA1C-B441-5134-A0FB-A74A31F8A6D0}";

        // Exact scenario on this machine when WF-1000XM5 is disconnected:
        // Hands-Free AG still caches battery = 100, but IsConnected is false on both nodes.
        let disconnected_nodes = vec![
            RawBluetoothNode {
                class_of_device: Some(0x240404),
                is_zero_service_guid: true,
                ..bt_node(
                    "BTHENUM\\DEV_8099E7874CC9\\8&215932AE&0&BLUETOOTHDEVICE_8099E7874CC9",
                    Some(cid),
                    Some("Bluetooth"),
                    Some("WF-1000XM5"),
                    Some(false),
                    None,
                )
            },
            bt_node(
                "BTHENUM\\{0000111E-0000-1000-8000-00805F9B34FB}_VID&0002054C_PID&0E63\\8&215932AE&0&8099E7874CC9_C00000000",
                Some(cid),
                Some("System"),
                Some("WF-1000XM5 Hands-Free AG"),
                Some(false),
                Some(100),
            ),
        ];
        assert!(merge_bluetooth_batteries(&disconnected_nodes).is_empty());

        // Now connected: shows one entry named "WF-1000XM5" (NOT "WF-1000XM5 Hands-Free AG")
        // with headphones icon from CoD 0x240404.
        let mut connected_nodes = disconnected_nodes.clone();
        connected_nodes[0].is_connected = Some(true);
        connected_nodes[1].is_connected = Some(true);
        connected_nodes[1].battery_percent = Some(85);

        let merged = merge_bluetooth_batteries(&connected_nodes);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].name, "WF-1000XM5");
        assert_eq!(merged[0].percent, Some(85));
        assert_eq!(merged[0].kind, BatteryDeviceKind::Headphones);
        assert!(!merged[0].charging);
    }

    #[test]
    fn merges_multiple_battery_nodes_per_physical_device_and_handles_ble() {
        let cid_dual = "{11111111-2222-3333-4444-555555555555}";
        let cid_mouse = "{AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE}";

        let nodes = vec![
            // Dual-mode headset: stale HFP node (disconnected, 100%) + live BLE battery (connected, 42%).
            RawBluetoothNode {
                class_of_device: Some(0x240404),
                is_zero_service_guid: true,
                ..bt_node(
                    "BTHENUM\\DEV_112233445566\\0",
                    Some(cid_dual),
                    Some("Bluetooth"),
                    Some("Studio Buds"),
                    Some(true),
                    None,
                )
            },
            bt_node(
                "BTHENUM\\{0000111E-0000-1000-8000-00805F9B34FB}\\0",
                Some(cid_dual),
                Some("System"),
                Some("Studio Buds Hands-Free AG"),
                Some(false),
                Some(100),
            ),
            bt_node(
                "BTHLEDEVICE\\{0000180F-0000-1000-8000-00805F9B34FB}\\0",
                Some(cid_dual),
                Some("System"),
                Some("Battery Service"),
                Some(true),
                Some(42),
            ),
            // Second connected node in same container reports 45% -> one entry per physical device (picks 42).
            bt_node(
                "BTHLEDEVICE\\{0000180F-0000-1000-8000-00805F9B34FB}\\1",
                Some(cid_dual),
                Some("System"),
                Some("Battery Service"),
                Some(true),
                Some(45),
            ),
            // BLE mouse: parent connected, BTHLEDEVICE child has is_connected = None -> inherits parent connected.
            RawBluetoothNode {
                class_of_device: Some(0x002580), // Peripheral / Mouse (major=0x05, minor=0x20 -> pointing=0x02)
                ..bt_node(
                    "BTHLE\\DEV_AABBCCDDEEFF\\0",
                    Some(cid_mouse),
                    Some("Bluetooth"),
                    Some("MX Master 3S"),
                    Some(true),
                    None,
                )
            },
            bt_node(
                "BTHLEDEVICE\\{0000180F-0000-1000-8000-00805F9B34FB}\\mouse",
                Some(cid_mouse),
                Some("System"),
                Some("Battery Service"),
                None,
                Some(15),
            ),
            // Non-Bluetooth node or zero container GUID must be ignored.
            bt_node(
                "USB\\VID_1234&PID_5678\\0",
                Some("{99999999-9999-9999-9999-999999999999}"),
                Some("HIDClass"),
                Some("USB Mouse"),
                Some(true),
                Some(90),
            ),
            bt_node(
                "BTHENUM\\{0000111E-0000-1000-8000-00805F9B34FB}\\zero",
                Some("{00000000-0000-0000-0000-000000000000}"),
                Some("System"),
                Some("Bogus"),
                Some(true),
                Some(50),
            ),
        ];

        let payload = build_batteries_payload(
            Some(PcPowerInput {
                ac_line_status: 1,
                battery_flag: 128,
                battery_life_percent: 255,
                battery_life_secs: u32::MAX,
            }),
            &nodes,
        );

        // This PC first, then Bluetooth devices sorted alphabetically.
        assert_eq!(payload.devices.len(), 3);
        assert_eq!(payload.devices[0].id, "this-pc");
        assert_eq!(payload.devices[0].percent, None);

        assert_eq!(payload.devices[1].name, "MX Master 3S");
        assert_eq!(payload.devices[1].percent, Some(15));
        assert_eq!(payload.devices[1].kind, BatteryDeviceKind::Mouse);

        assert_eq!(payload.devices[2].name, "Studio Buds");
        assert_eq!(payload.devices[2].percent, Some(42));
        assert_eq!(payload.devices[2].kind, BatteryDeviceKind::Headphones);
    }

    #[test]
    fn sanitizes_untrusted_device_names_and_strips_profile_suffix_fallback() {
        assert_eq!(
            sanitize_device_name("  \u{202E}Evil\t\nName\x07\u{200B}  "),
            "Evil Name"
        );

        let long_name = "A".repeat(120);
        assert_eq!(sanitize_device_name(&long_name).chars().count(), MAX_DEVICE_NAME_CHARS);

        // Fallback when parent node is missing: strips "Hands-Free AG" and sanitizes control chars.
        let cid = "{22222222-2222-2222-2222-222222222222}";
        let nodes = vec![bt_node(
            "BTHENUM\\{0000111E-0000-1000-8000-00805F9B34FB}\\0",
            Some(cid),
            Some("System"),
            Some("My\nHeadset\u{202E} Hands-Free AG"),
            Some(true),
            Some(70),
        )];
        let merged = merge_bluetooth_batteries(&nodes);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].name, "My Headset");
    }

    #[test]
    fn parses_multi_sz_and_battery_property_types() {
        let raw: Vec<u16> = "BTHENUM\\A\0BTHENUM\\B\0\0".encode_utf16().collect();
        assert_eq!(parse_utf16_multi_sz(&raw), vec!["BTHENUM\\A", "BTHENUM\\B"]);
        assert!(parse_utf16_multi_sz(&[0]).is_empty());

        assert_eq!(parse_battery_prop(DEVPROP_TYPE_BYTE, &[75]), Some(75));
        assert_eq!(parse_battery_prop(DEVPROP_TYPE_BYTE, &[101]), None);
        assert_eq!(parse_battery_prop(DEVPROP_TYPE_UINT16, &50u16.to_le_bytes()), Some(50));
        assert_eq!(parse_battery_prop(DEVPROP_TYPE_UINT32, &100u32.to_le_bytes()), Some(100));
        assert_eq!(parse_battery_prop(DEVPROP_TYPE_INT32, &(-1i32).to_le_bytes()), None);
    }

    #[test]
    fn classifies_bluetooth_class_of_device_icons() {
        assert_eq!(classify_bt_device_kind(Some(0x240404)), BatteryDeviceKind::Headphones);
        assert_eq!(classify_bt_device_kind(Some(0x240414)), BatteryDeviceKind::Speaker);
        assert_eq!(classify_bt_device_kind(Some(0x002580)), BatteryDeviceKind::Mouse);
        assert_eq!(classify_bt_device_kind(Some(0x002540)), BatteryDeviceKind::Keyboard);
        assert_eq!(classify_bt_device_kind(Some(0x002508)), BatteryDeviceKind::Gamepad);
        assert_eq!(classify_bt_device_kind(Some(0x5A020C)), BatteryDeviceKind::Phone);
        assert_eq!(classify_bt_device_kind(None), BatteryDeviceKind::Bluetooth);
    }

    #[test]
    fn battery_worker_state_handles_pause_resume_initial_and_deactivate() {
        let mut s = BatteryWorkerState::default();
        assert!(!s.is_running());

        // Starting while already fullscreen stays paused without sampling.
        assert_eq!(s.apply_batch(true, true, true), BatteryTransition::NoOp);
        assert!(!s.is_running());

        // First unpause runs initial start (PC-only + full BT sample).
        assert_eq!(
            s.apply_batch(true, false, false),
            BatteryTransition::StartInitial
        );
        assert!(s.is_running());

        // Redundant unpaused update does not re-poll or reset 45s cadence.
        assert_eq!(s.apply_batch(true, false, false), BatteryTransition::NoOp);

        // Fullscreen pauses polling without clearing cached devices.
        assert_eq!(s.apply_batch(true, true, true), BatteryTransition::Pause);
        assert!(!s.is_running());

        // Subsequent unpause runs Resume (single immediate sample, no PC-only flicker).
        assert_eq!(s.apply_batch(true, false, false), BatteryTransition::Resume);
        assert!(s.is_running());

        // Coalesced pause+resume in one batch still triggers immediate Resume sample.
        assert_eq!(s.apply_batch(true, false, true), BatteryTransition::Resume);

        // Disabling resets initial-sample state so re-enabling later runs StartInitial again.
        assert_eq!(s.apply_batch(false, false, true), BatteryTransition::Deactivate);
        assert!(!s.is_running());
        assert_eq!(
            s.apply_batch(true, false, false),
            BatteryTransition::StartInitial
        );
    }

    #[test]
    fn merges_paired_bluetooth_devices_with_connected_first_and_no_stale_battery() {
        let nodes = vec![
            // Disconnected headphones with a stale cached battery reading (must be hidden).
            RawBluetoothNode {
                instance_id: "BTHENUM\\DEV_1111\\8&1".into(),
                container_id: Some("11111111-1111-1111-1111-111111111111".into()),
                device_class: Some("Bluetooth".into()),
                friendly_name: Some("AirPods Pro".into()),
                device_desc: None,
                is_connected: Some(false),
                battery_percent: None,
                class_of_device: Some(0x240404),
                is_zero_service_guid: true,
            },
            RawBluetoothNode {
                instance_id: "BTHENUM\\{0000111E}\\8&1".into(),
                container_id: Some("11111111-1111-1111-1111-111111111111".into()),
                device_class: Some("System".into()),
                friendly_name: Some("AirPods Pro Hands-Free AG".into()),
                device_desc: None,
                is_connected: Some(false),
                battery_percent: Some(62),
                class_of_device: None,
                is_zero_service_guid: false,
            },
            // Connected mouse with live battery reading.
            RawBluetoothNode {
                instance_id: "BTHLE\\DEV_2222\\8&2".into(),
                container_id: Some("22222222-2222-2222-2222-222222222222".into()),
                device_class: Some("Bluetooth".into()),
                friendly_name: Some("MX Master 3S".into()),
                device_desc: None,
                is_connected: Some(true),
                battery_percent: Some(85),
                class_of_device: Some(0x002580),
                is_zero_service_guid: true,
            },
            // Connected keyboard without battery reading.
            RawBluetoothNode {
                instance_id: "BTHLE\\DEV_3333\\8&3".into(),
                container_id: Some("33333333-3333-3333-3333-333333333333".into()),
                device_class: Some("Bluetooth".into()),
                friendly_name: Some("HHKB Hybrid".into()),
                device_desc: None,
                is_connected: Some(true),
                battery_percent: None,
                class_of_device: Some(0x002540),
                is_zero_service_guid: true,
            },
        ];

        let devices = merge_paired_bluetooth_devices(&nodes);
        assert_eq!(devices.len(), 3);
        // Connected first (alphabetical), then disconnected.
        assert_eq!(devices[0].name, "HHKB Hybrid");
        assert!(devices[0].connected);
        assert_eq!(devices[0].battery_percent, None);
        assert_eq!(devices[0].kind, BatteryDeviceKind::Keyboard);

        assert_eq!(devices[1].name, "MX Master 3S");
        assert!(devices[1].connected);
        assert_eq!(devices[1].battery_percent, Some(85));
        assert_eq!(devices[1].kind, BatteryDeviceKind::Mouse);

        assert_eq!(devices[2].name, "AirPods Pro");
        assert!(!devices[2].connected);
        assert_eq!(devices[2].battery_percent, None, "disconnected device must never show cached battery");
        assert_eq!(devices[2].kind, BatteryDeviceKind::Headphones);
    }
}
