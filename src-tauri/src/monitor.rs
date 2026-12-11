use std::mem::size_of;
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

use crate::config::BarEdge;
use crate::logger;

pub const DEFAULT_BAR_LOGICAL_HEIGHT: u32 = 38;
static BAR_LOGICAL_HEIGHT: AtomicU32 = AtomicU32::new(DEFAULT_BAR_LOGICAL_HEIGHT);
static BAR_EDGE: AtomicU8 = AtomicU8::new(0);

pub fn set_bar_logical_height(height: u32) {
    BAR_LOGICAL_HEIGHT.store(height, Ordering::SeqCst);
}

pub fn bar_logical_height() -> f64 {
    BAR_LOGICAL_HEIGHT.load(Ordering::SeqCst) as f64
}

pub fn set_bar_edge(edge: BarEdge) {
    let raw = match edge {
        BarEdge::Top => 0,
        BarEdge::Bottom => 1,
        BarEdge::Left => 2,
        BarEdge::Right => 3,
    };
    BAR_EDGE.store(raw, Ordering::SeqCst);
}

pub fn bar_edge() -> BarEdge {
    match BAR_EDGE.load(Ordering::SeqCst) {
        1 => BarEdge::Bottom,
        2 => BarEdge::Left,
        3 => BarEdge::Right,
        _ => BarEdge::Top,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PrimaryMonitorInfo {
    pub bounds: RECT,
    pub work: RECT,
    pub dpi: u32,
}

impl PrimaryMonitorInfo {
    pub fn bar_height_px(&self) -> i32 {
        self.scale_logical(bar_logical_height())
    }

    pub fn scale_logical(&self, logical: f64) -> i32 {
        ((logical * self.dpi as f64) / 96.0).round().max(1.0) as i32
    }
}

unsafe extern "system" fn find_primary_callback(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let out = lparam.0 as *mut Option<HMONITOR>;
    if out.is_null() {
        return BOOL(0);
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut info).as_bool() && (info.dwFlags & MONITORINFOF_PRIMARY) != 0 {
        *out = Some(hmon);
        return BOOL(0);
    }
    BOOL(1)
}

fn find_primary_hmonitor() -> Option<HMONITOR> {
    let mut found: Option<HMONITOR> = None;
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(find_primary_callback),
            LPARAM(&mut found as *mut Option<HMONITOR> as isize),
        );
    }
    if found.is_some() {
        return found;
    }

    let fallback = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    if fallback.0.is_null() {
        None
    } else {
        Some(fallback)
    }
}

pub fn resolve_primary_monitor(hwnd_fallback: HWND) -> Option<PrimaryMonitorInfo> {
    let hmon = match find_primary_hmonitor() {
        Some(h) => h,
        None => {
            logger::error("resolve_primary_monitor: failed to find primary HMONITOR");
            return None;
        }
    };

    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(hmon, &mut info).as_bool() } {
        logger::error("resolve_primary_monitor: GetMonitorInfoW failed");
        return None;
    }

    let mut dpi_x: u32 = 0;
    let mut dpi_y: u32 = 0;
    let dpi = match unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) } {
        Ok(()) if dpi_y > 0 => dpi_y,
        _ => {
            let win_dpi = unsafe { GetDpiForWindow(hwnd_fallback) };
            if win_dpi > 0 {
                win_dpi
            } else {
                logger::warn("resolve_primary_monitor: DPI lookup failed, defaulting to 96");
                96
            }
        }
    };

    Some(PrimaryMonitorInfo {
        bounds: info.rcMonitor,
        work: info.rcWork,
        dpi,
    })
}
