#![windows_subsystem = "windows"]

use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::mem::size_of;
use std::path::PathBuf;
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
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
    FindWindowExW, FindWindowW, GetWindowRect, IsWindowVisible, SendMessageTimeoutW, ShowWindowAsync,
    HWND_BROADCAST, MONITORINFOF_PRIMARY, SMTO_ABORTIFHUNG, SPI_SETWORKAREA, SW_SHOW, WM_SETTINGCHANGE,
};

struct GuardLogger {
    file: Option<std::fs::File>,
}

const MAX_GUARD_LOG_BYTES: u64 = 5 * 1024 * 1024;

impl GuardLogger {
    fn open() -> Self {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join("margin").join("logs").join("guard.log");
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_GUARD_LOG_BYTES) {
            let mut bak = path.as_os_str().to_os_string();
            bak.push(".1");
            let bak = PathBuf::from(bak);
            let _ = fs::remove_file(&bak);
            let _ = fs::rename(&path, &bak);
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
    hwnds: Vec<usize>,
    state_file: Option<PathBuf>,
}

fn parse_hex_hwnd(raw: &str) -> Result<usize, String> {
    let trimmed = raw.trim().trim_start_matches("0x").trim_start_matches("0X");
    usize::from_str_radix(trimmed, 16).map_err(|e| format!("invalid hex hwnd '{raw}': {e}"))
}

fn parse_hwnd_lines(content: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Ok(hwnd) = parse_hex_hwnd(trimmed) {
            if hwnd != 0 && !out.contains(&hwnd) {
                out.push(hwnd);
            }
        }
    }
    out
}

/// margin-core writes this line while it has hidden the Windows taskbar.
const TASKBAR_HIDDEN_LINE: &str = "taskbar=hidden";

fn parse_taskbar_hidden(content: &str) -> bool {
    content.lines().any(|l| l.trim() == TASKBAR_HIDDEN_LINE)
}

/// Shows the primary and every secondary taskbar again (async: a hung Explorer cannot block us).
fn show_taskbars(log: &mut GuardLogger) {
    let mut shown = 0;
    unsafe {
        if let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            let _ = ShowWindowAsync(tray, SW_SHOW);
            shown += 1;
        }
        let mut prev = HWND::default();
        while let Ok(h) = FindWindowExW(HWND::default(), prev, w!("Shell_SecondaryTrayWnd"), PCWSTR::null()) {
            if h.0.is_null() {
                break;
            }
            let _ = ShowWindowAsync(h, SW_SHOW);
            shown += 1;
            prev = h;
        }
    }
    log.info(format!("taskbar was hidden by margin-core; showed {shown} taskbar window(s)"));
}

fn parse_args_from<I>(mut iter: I) -> Result<Args, String>
where
    I: Iterator<Item = String>,
{
    let mut pid: Option<u32> = None;
    let mut hwnds: Vec<usize> = Vec::new();
    let mut state_file: Option<PathBuf> = None;

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--pid" => {
                let val = iter.next().ok_or("missing value for --pid")?;
                pid = Some(
                    val.parse::<u32>()
                        .map_err(|e| format!("invalid --pid '{val}': {e}"))?,
                );
            }
            "--hwnd" => {
                let val = iter.next().ok_or("missing value for --hwnd")?;
                let parsed = parse_hex_hwnd(&val)?;
                if parsed != 0 && !hwnds.contains(&parsed) {
                    hwnds.push(parsed);
                }
            }
            "--state-file" => {
                let val = iter.next().ok_or("missing value for --state-file")?;
                if val.is_empty() {
                    return Err("empty value for --state-file".to_string());
                }
                state_file = Some(PathBuf::from(val));
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }

    let pid = pid.ok_or("missing required --pid")?;
    if state_file.is_none() && hwnds.is_empty() {
        return Err("missing required --state-file or --hwnd".to_string());
    }

    Ok(Args {
        pid,
        hwnds,
        state_file,
    })
}

fn parse_args() -> Result<Args, String> {
    parse_args_from(std::env::args().skip(1))
}

#[derive(Debug, Clone, Copy)]
struct MonitorArea {
    bounds: RECT,
    work: RECT,
    is_primary: bool,
}

unsafe extern "system" fn collect_monitors_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let out = lparam.0 as *mut Vec<MonitorArea>;
    if out.is_null() {
        return BOOL(0);
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut info).as_bool() {
        (*out).push(MonitorArea {
            bounds: info.rcMonitor,
            work: info.rcWork,
            is_primary: (info.dwFlags & MONITORINFOF_PRIMARY) != 0,
        });
    }
    BOOL(1)
}

fn read_all_monitors() -> Vec<MonitorArea> {
    let mut monitors = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(collect_monitors_cb),
            LPARAM(&mut monitors as *mut Vec<MonitorArea> as isize),
        );
    }
    monitors
}

fn is_taskbar_autohide() -> bool {
    let mut state_abd = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    let state = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut state_abd) };
    (state & ABS_AUTOHIDE as usize) != 0
}

fn read_docked_taskbars() -> Vec<RECT> {
    if is_taskbar_autohide() {
        return Vec::new();
    }

    let mut rects = Vec::new();
    let mut pos_abd = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    if unsafe { SHAppBarMessage(ABM_GETTASKBARPOS, &mut pos_abd) } != 0 {
        rects.push(pos_abd.rc);
    }

    let mut prev = HWND::default();
    loop {
        let next = unsafe {
            FindWindowExW(
                HWND::default(),
                prev,
                w!("Shell_SecondaryTrayWnd"),
                PCWSTR::null(),
            )
        };
        let Ok(hwnd) = next else {
            break;
        };
        if hwnd.0.is_null() {
            break;
        }
        if unsafe { IsWindowVisible(hwnd).as_bool() } {
            let mut rc = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut rc) }.is_ok() {
                rects.push(rc);
            }
        }
        prev = hwnd;
    }

    rects
}

/// Computes the expected clean work area for `mon` after removing Margin, accounting for a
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
    if tb.right <= mon.left || tb.left >= mon.right || tb.bottom <= mon.top || tb.top >= mon.bottom
    {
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

fn expected_clean_work_area_for_monitor(mon: RECT, taskbars: &[RECT]) -> RECT {
    let mut expected = mon;
    for &tb in taskbars {
        expected = expected_clean_work_area(expected, Some(tb));
    }
    expected
}

fn has_stale_reservation(wa: RECT, expected: RECT) -> bool {
    wa.left > expected.left
        || wa.top > expected.top
        || wa.right < expected.right
        || wa.bottom < expected.bottom
}

/// Bar HWNDs to release, and whether the taskbar must be shown again.
fn collect_all_target_hwnds(args: &Args, log: &mut GuardLogger) -> (Vec<usize>, bool) {
    let mut all = args.hwnds.clone();
    let mut taskbar_hidden = false;
    if let Some(ref path) = args.state_file {
        match fs::read_to_string(path) {
            Ok(content) => {
                taskbar_hidden = parse_taskbar_hidden(&content);
                for hwnd in parse_hwnd_lines(&content) {
                    if !all.contains(&hwnd) {
                        all.push(hwnd);
                    }
                }
            }
            Err(e) => {
                log.warn(format!(
                    "failed to read state file {}: {e}",
                    path.display()
                ));
            }
        }
    }
    (all, taskbar_hidden)
}

fn cleanup_state_file(args: &Args) {
    if let Some(ref path) = args.state_file {
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(path.with_extension("txt.tmp"));
    }
}

fn verify_monitors(taskbars: &[RECT], log: &mut GuardLogger, phase: &str) -> bool {
    let monitors = read_all_monitors();
    if monitors.is_empty() {
        log.warn("no monitors returned by EnumDisplayMonitors; skipping work-area verification");
        return false;
    }

    let mut any_stale = false;
    for (idx, mon) in monitors.iter().enumerate() {
        let expected = expected_clean_work_area_for_monitor(mon.bounds, taskbars);
        let stale = has_stale_reservation(mon.work, expected);
        let role = if mon.is_primary { "primary" } else { "secondary" };
        log.info(format!(
            "monitor#{idx} [{role}] work area ({phase}): ({}, {}, {}, {}) expected=({}, {}, {}, {}) clean={}",
            mon.work.left,
            mon.work.top,
            mon.work.right,
            mon.work.bottom,
            expected.left,
            expected.top,
            expected.right,
            expected.bottom,
            !stale
        ));
        if stale {
            any_stale = true;
        }
    }
    any_stale
}

fn main() {
    let mut log = GuardLogger::open();

    if let Err(e) =
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
    {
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
        "margin-guard started (guard_pid={}, watching core_pid={}, initial_hwnds={}, state_file={})",
        std::process::id(),
        args.pid,
        args.hwnds.len(),
        args.state_file
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<none>".to_string())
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

    // 1. Collect all bar HWNDs (including any added after guard started) and call ABM_REMOVE on each.
    let (target_hwnds, taskbar_hidden) = collect_all_target_hwnds(&args, &mut log);
    if taskbar_hidden {
        show_taskbars(&mut log);
    }
    log.info(format!(
        "cleaning up {} bar HWND(s) after core exit",
        target_hwnds.len()
    ));
    for hwnd_val in &target_hwnds {
        let mut abd = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: HWND(*hwnd_val as *mut c_void),
            ..Default::default()
        };
        let abm_res = unsafe { SHAppBarMessage(ABM_REMOVE, &mut abd) };
        log.info(format!(
            "ABM_REMOVE done for stale HWND {:#x} (return={}, elapsed_ms={})",
            hwnd_val,
            abm_res,
            t_exit.elapsed().as_millis()
        ));
    }

    // 2. Verify work areas across all connected monitors.
    let taskbars = read_docked_taskbars();
    if verify_monitors(&taskbars, &mut log, "after ABM_REMOVE") {
        log.warn("stale edge reservation detected; broadcasting WM_SETTINGCHANGE(SPI_SETWORKAREA)");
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

        let _ = verify_monitors(&taskbars, &mut log, "after fallback");
    }

    cleanup_state_file(&args);
    log.info(format!(
        "work areas verified (total_elapsed_ms={}); margin-guard exiting",
        t_exit.elapsed().as_millis()
    ));
}

#[cfg(test)]
mod tests {
    use super::{
        expected_clean_work_area, expected_clean_work_area_for_monitor, has_stale_reservation,
        parse_args_from, parse_hwnd_lines, parse_taskbar_hidden,
    };
    use windows::Win32::Foundation::RECT;

    #[test]
    fn detects_stale_reservation_on_any_edge_with_bottom_taskbar() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let tb = RECT { left: 0, top: 1032, right: 1920, bottom: 1080 };
        let expected = expected_clean_work_area(mon, Some(tb));
        assert_eq!(expected, RECT { left: 0, top: 0, right: 1920, bottom: 1032 });

        assert!(!has_stale_reservation(expected, expected));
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

    #[test]
    fn multi_monitor_taskbar_matching_applies_only_to_matching_monitor() {
        let mon1 = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let mon2 = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };
        let taskbars = [
            RECT { left: 0, top: 1032, right: 1920, bottom: 1080 },
            RECT { left: 1920, top: 1040, right: 3840, bottom: 1080 },
        ];
        assert_eq!(
            expected_clean_work_area_for_monitor(mon1, &taskbars),
            RECT { left: 0, top: 0, right: 1920, bottom: 1032 }
        );
        assert_eq!(
            expected_clean_work_area_for_monitor(mon2, &taskbars),
            RECT { left: 1920, top: 0, right: 3840, bottom: 1040 }
        );
    }

    #[test]
    fn parses_state_file_hwnd_lines_and_deduplicates() {
        let content = "\n# comment\n0x1234\n0X5678\n0x1234\n0x0\ngarbage\nABCD\n";
        assert_eq!(parse_hwnd_lines(content), vec![0x1234, 0x5678, 0xABCD]);
        assert!(parse_hwnd_lines("").is_empty());
    }

    #[test]
    fn taskbar_marker_round_trips_and_old_files_still_parse() {
        // The exact text margin-core writes (src-tauri guard::format_state).
        let new = "0x1234\ntaskbar=hidden\n";
        assert!(parse_taskbar_hidden(new));
        assert_eq!(parse_hwnd_lines(new), vec![0x1234], "the marker is not a HWND");
        let old = "0x1234\n0x5678\n";
        assert!(!parse_taskbar_hidden(old));
        assert_eq!(parse_hwnd_lines(old), vec![0x1234, 0x5678]);
        assert!(!parse_taskbar_hidden("") && parse_taskbar_hidden("  taskbar=hidden  \r\n"));
    }

    #[test]
    fn parses_cli_args_with_state_file_and_legacy_hwnd() {
        let args = parse_args_from(
            ["--pid", "1234", "--state-file", "C:\\tmp\\guard.txt"]
                .into_iter()
                .map(String::from),
        )
        .expect("state-file args should parse");
        assert_eq!(args.pid, 1234);
        assert!(args.hwnds.is_empty());
        assert_eq!(args.state_file.unwrap().to_str(), Some("C:\\tmp\\guard.txt"));

        let legacy = parse_args_from(
            ["--pid", "99", "--hwnd", "0x100", "--hwnd", "0x200"]
                .into_iter()
                .map(String::from),
        )
        .expect("legacy hwnd args should parse");
        assert_eq!(legacy.pid, 99);
        assert_eq!(legacy.hwnds, vec![0x100, 0x200]);
        assert!(legacy.state_file.is_none());

        assert!(parse_args_from(["--pid", "99"].into_iter().map(String::from)).is_err());
    }
}
