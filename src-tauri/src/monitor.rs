use std::mem::size_of;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HDC, HMONITOR, MONITORINFO,
    MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

use crate::logger;

pub const DEFAULT_BAR_LOGICAL_HEIGHT: u32 = 38;
static BAR_LOGICAL_HEIGHT: AtomicU32 = AtomicU32::new(DEFAULT_BAR_LOGICAL_HEIGHT);

pub fn set_bar_logical_height(height: u32) {
    BAR_LOGICAL_HEIGHT.store(height, Ordering::SeqCst);
}

pub fn bar_logical_height() -> f64 {
    BAR_LOGICAL_HEIGHT.load(Ordering::SeqCst) as f64
}

/// Strips the Windows GDI device namespace prefix (`\\.\`) from a monitor name
/// (e.g. `\\.\DISPLAY2` -> `DISPLAY2`).
pub fn strip_device_prefix(raw: &str) -> String {
    raw.strip_prefix(r"\\.\").unwrap_or(raw).to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    pub name: String,
    pub bounds: RECT,
    pub work: RECT,
    pub dpi: u32,
    pub is_primary: bool,
}

impl MonitorInfo {
    pub fn bar_height_px(&self) -> i32 {
        self.scale_logical(bar_logical_height())
    }

    pub fn scale_logical(&self, logical: f64) -> i32 {
        ((logical * self.dpi as f64) / 96.0).round().max(1.0) as i32
    }
}

fn device_name_from_wide(buf: &[u16], hmon: HMONITOR) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let raw = String::from_utf16_lossy(&buf[..len]);
    let stripped = strip_device_prefix(&raw);
    if stripped.is_empty() {
        format!("MONITOR_{:#x}", hmon.0 as usize)
    } else {
        stripped
    }
}

fn read_monitor_info(hmon: HMONITOR, hwnd_fallback: Option<HWND>) -> Option<MonitorInfo> {
    let mut info_ex = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };

    let info_ptr = (&mut info_ex as *mut MONITORINFOEXW).cast::<MONITORINFO>();
    if !unsafe { GetMonitorInfoW(hmon, info_ptr).as_bool() } {
        logger::warn(format!(
            "read_monitor_info: GetMonitorInfoW failed for HMONITOR {:#x}",
            hmon.0 as usize
        ));
        return None;
    }

    let name = device_name_from_wide(&info_ex.szDevice, hmon);
    let is_primary = (info_ex.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;

    let mut dpi_x: u32 = 0;
    let mut dpi_y: u32 = 0;
    let dpi = match unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) } {
        Ok(()) if dpi_y > 0 => dpi_y,
        _ => {
            let win_dpi = hwnd_fallback
                .filter(|h| !h.0.is_null())
                .map(|h| unsafe { GetDpiForWindow(h) })
                .unwrap_or(0);
            if win_dpi > 0 {
                win_dpi
            } else {
                logger::warn(format!(
                    "read_monitor_info: DPI lookup failed for {name}, defaulting to 96"
                ));
                96
            }
        }
    };

    Some(MonitorInfo {
        name,
        bounds: info_ex.monitorInfo.rcMonitor,
        work: info_ex.monitorInfo.rcWork,
        dpi,
        is_primary,
    })
}

unsafe extern "system" fn collect_hmonitors_callback(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let out = lparam.0 as *mut Vec<HMONITOR>;
    if out.is_null() {
        return BOOL(0);
    }
    (*out).push(hmon);
    BOOL(1)
}

fn enumerate_monitors_inner(hwnd_fallback: Option<HWND>) -> Vec<MonitorInfo> {
    let mut hmonitors: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(collect_hmonitors_callback),
            LPARAM(&mut hmonitors as *mut Vec<HMONITOR> as isize),
        );
    }

    let mut monitors: Vec<MonitorInfo> = hmonitors
        .into_iter()
        .filter_map(|h| read_monitor_info(h, hwnd_fallback))
        .collect();

    // Deterministic order: primary first, then by GDI device name.
    monitors.sort_by(|a, b| b.is_primary.cmp(&a.is_primary).then_with(|| a.name.cmp(&b.name)));
    monitors
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    enumerate_monitors_inner(None)
}

pub fn resolve_monitor_by_name(name: &str, hwnd_fallback: HWND) -> Option<MonitorInfo> {
    enumerate_monitors_inner(Some(hwnd_fallback))
        .into_iter()
        .find(|m| m.name == name)
}

pub fn resolve_primary_monitor(hwnd_fallback: HWND) -> Option<MonitorInfo> {
    let monitors = enumerate_monitors_inner(Some(hwnd_fallback));
    if let Some(primary) = monitors.into_iter().find(|m| m.is_primary) {
        return Some(primary);
    }

    let fallback = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    if fallback.0.is_null() {
        logger::error("resolve_primary_monitor: failed to find primary HMONITOR");
        None
    } else {
        read_monitor_info(fallback, Some(hwnd_fallback))
    }
}

/// Monitor details for a handle from `MonitorFrom*` (None for a null handle).
pub fn info_for(hmon: HMONITOR) -> Option<MonitorInfo> {
    if hmon.0.is_null() {
        None
    } else {
        read_monitor_info(hmon, None)
    }
}

/// The monitor showing most of `hwnd` (the primary one for no window or the bare desktop).
pub fn monitor_for_window(hwnd: HWND) -> Option<MonitorInfo> {
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY) };
    if hmon.0.is_null() {
        return resolve_primary_monitor(hwnd);
    }
    read_monitor_info(hmon, Some(hwnd))
}

#[cfg(test)]
mod tests {
    use super::strip_device_prefix;

    #[test]
    fn strip_device_prefix_removes_gdi_prefix_only() {
        assert_eq!(strip_device_prefix(r"\\.\DISPLAY1"), "DISPLAY1");
        assert_eq!(strip_device_prefix(r"\\.\DISPLAY2"), "DISPLAY2");
        assert_eq!(strip_device_prefix("DISPLAY1"), "DISPLAY1");
        assert_eq!(strip_device_prefix(""), "");
    }
}
