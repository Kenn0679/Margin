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
use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_REMOVE, APPBARDATA};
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

    // 2. Verify primary work area vs primary monitor bounds.
    let mon_top = read_primary_monitor_bounds().map(|r| r.top).unwrap_or(0);
    match read_primary_work_area() {
        Ok(wa) => {
            log.info(format!(
                "primary work area after ABM_REMOVE: ({}, {}, {}, {}) monitor_top={}",
                wa.left, wa.top, wa.right, wa.bottom, mon_top
            ));

            if wa.top > mon_top {
                log.warn(format!(
                    "top still reserved (work_area.top={} > monitor_top={}); broadcasting WM_SETTINGCHANGE(SPI_SETWORKAREA)",
                    wa.top, mon_top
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
                            wa_after.top <= mon_top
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
