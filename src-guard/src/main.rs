#![windows_subsystem = "windows"]

use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::mem::size_of;
use std::path::PathBuf;
use std::time::Instant;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABM_GETSTATE, ABM_GETTASKBARPOS, ABM_REMOVE, ABS_AUTOHIDE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, SystemParametersInfoW, HWND_BROADCAST, SMTO_ABORTIFHUNG, SPI_GETWORKAREA,
    SPI_SETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_SETTINGCHANGE,
};

struct GuardLogger {
    file: Option<std::fs::File>,
}

impl GuardLogger {
    fn open() -> Self {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join("margin").join("logs").join("guard.log");
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = OpenOptions::new().create(true).append(true).open(path).ok();
        Self { file }
    }

    fn log(&mut self, level: &str, msg: &str) {
        let st = unsafe { GetLocalTime() };
        let line = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03} {} {}\n",
            st.wYear,
            st.wMonth,
            st.wDay,
            st.wHour,
            st.wMinute,
            st.wSecond,
            st.wMilliseconds,
            level,
            msg
        );
        if let Some(file) = self.file.as_mut() {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }

    fn info(&mut self, msg: impl AsRef<str>) {
        self.log("INFO", msg.as_ref());
    }

    fn warn(&mut self, msg: impl AsRef<str>) {
        self.log("WARN", msg.as_ref());
    }

    fn error(&mut self, msg: impl AsRef<str>) {
        self.log("ERROR", msg.as_ref());
    }
}

struct Args {
    pid: u32,
    hwnd: usize,
}

fn parse_args() -> Result<Args, String> {
    let mut pid: Option<u32> = None;
    let mut hwnd: Option<usize> = None;
    let mut iter = std::env::args().skip(1);

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--pid" => {
                let val = iter.next().ok_or("missing value for --pid")?;
                pid = Some(val.parse::<u32>().map_err(|e| format!("invalid --pid '{val}': {e}"))?);
            }
            "--hwnd" => {
                let val = iter.next().ok_or("missing value for --hwnd")?;
                let trimmed = val.trim_start_matches("0x").trim_start_matches("0X");
                hwnd = Some(
                    usize::from_str_radix(trimmed, 16)
                        .map_err(|e| format!("invalid hex --hwnd '{val}': {e}"))?,
                );
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }

    Ok(Args {
        pid: pid.ok_or("missing required --pid")?,
        hwnd: hwnd.ok_or("missing required --hwnd")?,
    })
}

fn read_primary_work_area() -> Result<RECT, String> {
    let mut rc = RECT::default();
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rc as *mut RECT as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .map_err(|e| format!("SystemParametersInfoW(SPI_GETWORKAREA) failed: {e}"))?;
    }
    Ok(rc)
}

fn read_primary_monitor_bounds() -> Option<RECT> {
    let hmon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    if hmon.0.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info).as_bool() } {
        Some(info.rcMonitor)
    } else {
        None
    }
}

fn read_docked_taskbar_rect() -> Option<RECT> {
    let mut state_abd = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    let state = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut state_abd) };
    if (state & ABS_AUTOHIDE as usize) != 0 {
        return None;
    }

    let mut pos_abd = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    if unsafe { SHAppBarMessage(ABM_GETTASKBARPOS, &mut pos_abd) } == 0 {
        return None;
    }
    Some(pos_abd.rc)
}

/// Computes the expected clean primary work area after removing Margin, accounting for a
/// non-autohide Windows taskbar docked to any edge of `mon`.
fn expected_clean_work_area(mon: RECT, taskbar: Option<RECT>) -> RECT {
    let mut expected = mon;
    let Some(tb) = taskbar else {
        return expected;
    };
    let tb_w = tb.right - tb.left;
    let tb_h = tb.bottom - tb.top;
    if tb_w <= 0 || tb_h <= 0 {
        return expected;
    }
    if tb.right <= mon.left || tb.left >= mon.right || tb.bottom <= mon.top || tb.top >= mon.bottom {
        return expected;
    }
    if tb_w >= tb_h {
        if tb.top <= mon.top && tb.bottom > mon.top && tb.bottom < mon.bottom {
            expected.top = tb.bottom;
        } else if tb.bottom >= mon.bottom && tb.top < mon.bottom && tb.top > mon.top {
            expected.bottom = tb.top;
        }
    } else if tb.left <= mon.left && tb.right > mon.left && tb.right < mon.right {
        expected.left = tb.right;
    } else if tb.right >= mon.right && tb.left < mon.right && tb.left > mon.left {
        expected.right = tb.left;
    }
    expected
}

fn has_stale_reservation(wa: RECT, expected: RECT) -> bool {
    wa.left > expected.left
        || wa.top > expected.top
        || wa.right < expected.right
        || wa.bottom < expected.bottom
}

fn main() {
    let mut log = GuardLogger::open();

    if let Err(e) = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        log.warn(format!(
            "SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2) failed: {e}"
        ));
    }

    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            log.error(format!("margin-guard arg parse failed: {e}"));
            return;
        }
    };

    log.info(format!(
        "margin-guard started (guard_pid={}, watching core_pid={}, bar_hwnd={:#x})",
        std::process::id(),
        args.pid,
        args.hwnd
    ));

    match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, args.pid) } {
        Ok(handle) => {
            let wait_res = unsafe { WaitForSingleObject(handle, INFINITE) };
            let _ = unsafe { CloseHandle(handle) };
            log.info(format!(
                "core exit detected (core_pid={}, wait_result={:#x})",
                args.pid, wait_res.0
            ));
        }
        Err(e) => {
            log.warn(format!(
                "core exit detected immediately (OpenProcess failed for pid={}: {e})",
                args.pid
            ));
        }
    }

    let t_exit = Instant::now();

    // 1. Call SHAppBarMessage(ABM_REMOVE) with stored HWND value (idempotent if already removed).
    let mut abd = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: HWND(args.hwnd as *mut c_void),
        ..Default::default()
    };
    let abm_res = unsafe { SHAppBarMessage(ABM_REMOVE, &mut abd) };
    log.info(format!(
        "ABM_REMOVE done for stale HWND {:#x} (return={}, elapsed_ms={})",
        args.hwnd,
        abm_res,
        t_exit.elapsed().as_millis()
    ));

    // 2. Verify primary work area vs expected clean bounds (primary monitor minus docked taskbar).
    let Some(mon_bounds) = read_primary_monitor_bounds() else {
        log.warn("primary monitor bounds unavailable; skipping work-area verification");
        return;
    };
    let expected = expected_clean_work_area(mon_bounds, read_docked_taskbar_rect());
    match read_primary_work_area() {
        Ok(wa) => {
            log.info(format!(
                "primary work area after ABM_REMOVE: ({}, {}, {}, {}) expected=({}, {}, {}, {})",
                wa.left,
                wa.top,
                wa.right,
                wa.bottom,
                expected.left,
                expected.top,
                expected.right,
                expected.bottom
            ));

            if has_stale_reservation(wa, expected) {
                log.warn(format!(
                    "edge still reserved (work_area=({}, {}, {}, {}) vs expected=({}, {}, {}, {})); broadcasting WM_SETTINGCHANGE(SPI_SETWORKAREA)",
                    wa.left,
                    wa.top,
                    wa.right,
                    wa.bottom,
                    expected.left,
                    expected.top,
                    expected.right,
                    expected.bottom
                ));

                let mut lpdw_result: usize = 0;
                let broadcast_res = unsafe {
                    SendMessageTimeoutW(
                        HWND_BROADCAST,
                        WM_SETTINGCHANGE,
                        WPARAM(SPI_SETWORKAREA.0 as usize),
                        LPARAM(0),
                        SMTO_ABORTIFHUNG,
                        1000,
                        Some(&mut lpdw_result),
                    )
                };
                log.info(format!(
                    "WM_SETTINGCHANGE(SPI_SETWORKAREA) broadcast returned {} (result={})",
                    broadcast_res.0, lpdw_result
                ));

                match read_primary_work_area() {
                    Ok(wa_after) => {
                        log.info(format!(
                            "primary work area after fallback: ({}, {}, {}, {}) clean={}",
                            wa_after.left,
                            wa_after.top,
                            wa_after.right,
                            wa_after.bottom,
                            !has_stale_reservation(wa_after, expected)
                        ));
                    }
                    Err(e) => log.error(format!("re-reading work area after fallback failed: {e}")),
                }
            }
        }
        Err(e) => {
            log.error(e);
        }
    }

    log.info(format!(
        "work area verified (total_elapsed_ms={}); margin-guard exiting",
        t_exit.elapsed().as_millis()
    ));
}

#[cfg(test)]
mod tests {
    use super::{expected_clean_work_area, has_stale_reservation};
    use windows::Win32::Foundation::RECT;

    #[test]
    fn detects_stale_reservation_on_any_edge_with_bottom_taskbar() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let tb = RECT { left: 0, top: 1032, right: 1920, bottom: 1080 };
        let expected = expected_clean_work_area(mon, Some(tb));
        assert_eq!(expected, RECT { left: 0, top: 0, right: 1920, bottom: 1032 });

        assert!(!has_stale_reservation(expected, expected));
        // Stale top, bottom, left, right reservations
        assert!(has_stale_reservation(RECT { left: 0, top: 38, right: 1920, bottom: 1032 }, expected));
        assert!(has_stale_reservation(RECT { left: 0, top: 0, right: 1920, bottom: 994 }, expected));
        assert!(has_stale_reservation(RECT { left: 38, top: 0, right: 1920, bottom: 1032 }, expected));
        assert!(has_stale_reservation(RECT { left: 0, top: 0, right: 1882, bottom: 1032 }, expected));
    }

    #[test]
    fn accounts_for_taskbar_on_all_edges_and_autohide() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert_eq!(
            expected_clean_work_area(mon, Some(RECT { left: 0, top: 0, right: 1920, bottom: 48 })),
            RECT { left: 0, top: 48, right: 1920, bottom: 1080 }
        );
        assert_eq!(
            expected_clean_work_area(mon, Some(RECT { left: 0, top: 0, right: 60, bottom: 1080 })),
            RECT { left: 60, top: 0, right: 1920, bottom: 1080 }
        );
        assert_eq!(
            expected_clean_work_area(mon, Some(RECT { left: 1860, top: 0, right: 1920, bottom: 1080 })),
            RECT { left: 0, top: 0, right: 1860, bottom: 1080 }
        );
        assert_eq!(expected_clean_work_area(mon, None), mon);
        // Taskbar on another monitor is ignored
        assert_eq!(
            expected_clean_work_area(mon, Some(RECT { left: 1920, top: 1032, right: 3840, bottom: 1080 })),
            mon
        );
    }

    #[test]
    fn works_with_negative_monitor_origin() {
        let mon = RECT { left: -1920, top: -1080, right: 0, bottom: 0 };
        let tb = RECT { left: -1920, top: -48, right: 0, bottom: 0 };
        let expected = expected_clean_work_area(mon, Some(tb));
        assert_eq!(expected, RECT { left: -1920, top: -1080, right: 0, bottom: -48 });
        assert!(!has_stale_reservation(expected, expected));
        assert!(has_stale_reservation(RECT { left: -1882, top: -1080, right: 0, bottom: -48 }, expected));
    }
}
