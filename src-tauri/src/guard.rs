use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

use crate::logger;

static GUARD_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether `margin-guard.exe` was spawned for this run (required before hiding the Windows taskbar).
pub fn is_active() -> bool {
    GUARD_ACTIVE.load(Ordering::SeqCst)
}

/// Last written bar HWNDs and whether Margin hid the Windows taskbar (both go in one file).
type WrittenState = (Vec<isize>, bool, Vec<isize>);
static WRITE_LOCK: OnceLock<Mutex<WrittenState>> = OnceLock::new();

/// State file line telling margin-guard to show the taskbar again. Older guards skip it (it is
/// not hex), and older files without it still parse.
pub const TASKBAR_HIDDEN_LINE: &str = "taskbar=hidden";

fn resolve_guard_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidate = dir.join("margin-guard.exe");
    if candidate.exists() {
        return Some(candidate);
    }
    None
}

pub fn state_file_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("margin")
        .join("run")
        .join(format!("guard-{}.txt", std::process::id()))
}

fn format_state(hwnds: &[isize], taskbar_hidden: bool, docks: &[isize]) -> String {
    let mut out = String::new();
    for &h in hwnds.iter().chain(docks) {
        if h != 0 {
            out.push_str(&format!("{:#x}\n", h as usize));
        }
    }
    if taskbar_hidden {
        out.push_str(TASKBAR_HIDDEN_LINE);
        out.push('\n');
    }
    out
}

/// Atomically persists the complete set of active bar HWNDs so `margin-guard` can
/// clean up ALL reservations if `margin-core` dies, including bars added after startup.
pub fn update_bar_hwnds(hwnds: &[isize]) {
    write_state(|s| s.0 = hwnds.to_vec());
}

/// Records whether Margin has hidden the Windows taskbar (written before hiding it, so a crash
/// right after still lets margin-guard show it).
pub fn set_taskbar_hidden(hidden: bool) {
    write_state(|s| s.1 = hidden);
}

/// Records a Dock AppBar window before it reserves screen space (`reserved`), so margin-guard
/// removes the reservation if Margin dies, and forgets it once released. With one dock per
/// monitor each AppBar is listed.
pub fn set_dock_appbar(hwnd: isize, reserved: bool) {
    write_state(|s| {
        s.2.retain(|&h| h != hwnd);
        if reserved && hwnd != 0 {
            s.2.push(hwnd);
        }
    });
}

fn write_state(change: impl FnOnce(&mut (Vec<isize>, bool, Vec<isize>))) {
    let lock = WRITE_LOCK.get_or_init(|| Mutex::new((Vec::new(), false, Vec::new())));
    let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
    change(&mut state);

    let path = state_file_path();
    if let Some(parent) = path.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            logger::warn(format!(
                "guard: failed to create state dir {}: {e}",
                parent.display()
            ));
            return;
        }
    }

    let content = format_state(&state.0, state.1, &state.2);
    let tmp_path = path.with_extension("txt.tmp");
    match fs::write(&tmp_path, &content) {
        Ok(()) => {
            if let Err(rename_err) = fs::rename(&tmp_path, &path) {
                let _ = fs::remove_file(&tmp_path);
                if let Err(write_err) = fs::write(&path, &content) {
                    logger::warn(format!(
                        "guard: failed to update state file {} (rename={rename_err}, write={write_err})",
                        path.display()
                    ));
                }
            }
        }
        Err(e) => {
            logger::warn(format!(
                "guard: failed to write temp state file {}: {e}",
                tmp_path.display()
            ));
        }
    }
}

/// What a state file left by a core that is gone asks us to undo.
pub fn parse_state(content: &str) -> (Vec<isize>, bool) {
    let hwnds = content
        .lines()
        .filter_map(|l| usize::from_str_radix(l.trim().trim_start_matches("0x"), 16).ok())
        .filter(|h| *h != 0)
        .map(|h| h as isize)
        .collect();
    (hwnds, content.lines().any(|l| l.trim() == TASKBAR_HIDDEN_LINE))
}

/// The core pid in a `guard-<pid>.txt` file name.
pub fn state_file_pid(name: &str) -> Option<u32> {
    name.strip_prefix("guard-")?.strip_suffix(".txt")?.parse().ok()
}

fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(h) => {
                let alive = WaitForSingleObject(h, 0).0 == 0x102; // WAIT_TIMEOUT: still running
                let _ = CloseHandle(h);
                alive
            }
            Err(_) => false,
        }
    }
}

/// Startup self-heal: a previous Margin that died together with its margin-guard (or whose guard
/// never started) can leave the Windows taskbar hidden and an AppBar reserved. Its state file is
/// still on disk; undo what it lists, then delete it. Files of running cores are left alone.
pub fn heal_stale_state() {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_REMOVE, APPBARDATA};
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, FindWindowW, ShowWindowAsync, SW_SHOW};
    let Some(dir) = state_file_path().parent().map(PathBuf::from) else { return };
    let Ok(read) = fs::read_dir(&dir) else { return };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(pid) = state_file_pid(&name) else { continue };
        if pid == std::process::id() || process_alive(pid) {
            continue;
        }
        let (hwnds, hidden) = fs::read_to_string(entry.path()).map(|c| parse_state(&c)).unwrap_or_default();
        unsafe {
            if hidden {
                if let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
                    let _ = ShowWindowAsync(tray, SW_SHOW);
                }
                let mut prev = HWND::default();
                while let Ok(h) = FindWindowExW(HWND::default(), prev, w!("Shell_SecondaryTrayWnd"), PCWSTR::null()) {
                    if h.0.is_null() {
                        break;
                    }
                    let _ = ShowWindowAsync(h, SW_SHOW);
                    prev = h;
                }
            }
            for h in &hwnds {
                let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: HWND(*h as *mut _), ..Default::default() };
                SHAppBarMessage(ABM_REMOVE, &mut abd);
            }
        }
        logger::warn(format!("guard: healed leftovers of a previous run (pid {pid}, taskbar hidden: {hidden}, appbars: {})", hwnds.len()));
        let _ = fs::remove_file(entry.path());
        let _ = fs::remove_file(entry.path().with_extension("txt.tmp"));
    }
}

pub fn spawn() {
    let state_path = state_file_path();
    write_state(|_| {});

    let Some(guard_exe) = resolve_guard_exe() else {
        logger::warn("margin-guard.exe not found next to margin-core.exe; continuing without guard");
        return;
    };

    let pid = std::process::id().to_string();
    let state_arg = state_path.to_string_lossy().into_owned();
    let flags = DETACHED_PROCESS.0 | CREATE_NEW_PROCESS_GROUP.0;

    match Command::new(&guard_exe)
        .args(["--pid", &pid, "--state-file", &state_arg])
        .creation_flags(flags)
        .spawn()
    {
        Ok(child) => {
            GUARD_ACTIVE.store(true, Ordering::SeqCst);
            logger::info(format!(
                "Spawned margin-guard (guard_pid={}, path={}, core_pid={}, state_file={})",
                child.id(),
                guard_exe.display(),
                pid,
                state_path.display()
            ));
        }
        Err(e) => {
            logger::warn(format!(
                "Failed to spawn margin-guard ({}): {e}; continuing without guard",
                guard_exe.display()
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_file_lists_bars_then_the_taskbar_marker() {
        assert_eq!(format_state(&[0x1234, 0, 0xab], false, &[]), "0x1234\n0xab\n");
        assert_eq!(format_state(&[0x10], false, &[0x77]), "0x10\n0x77\n", "the Dock's AppBar window is listed too");
        assert_eq!(format_state(&[0x10], false, &[0x77, 0x78]), "0x10\n0x77\n0x78\n", "every dock's AppBar");
        assert_eq!(format_state(&[0x10], true, &[]), "0x10\ntaskbar=hidden\n");
        assert_eq!(format_state(&[], true, &[]), "taskbar=hidden\n");
        // margin-guard reads hex lines and skips the rest, so the marker never parses as a HWND.
        assert!(usize::from_str_radix(TASKBAR_HIDDEN_LINE, 16).is_err());
    }

    #[test]
    fn a_leftover_state_file_is_read_back_for_healing() {
        let (hwnds, hidden) = parse_state("0x1234\n0xab\ntaskbar=hidden\n0x0\n");
        assert_eq!((hwnds, hidden), (vec![0x1234, 0xab], true));
        assert_eq!(parse_state(""), (vec![], false));
        assert_eq!(state_file_pid("guard-4242.txt"), Some(4242));
        assert_eq!(state_file_pid("guard-4242.txt.tmp"), None);
        assert_eq!(state_file_pid("other.txt"), None);
        assert!(process_alive(std::process::id()), "this process is alive");
        assert!(!process_alive(0x7fff_fff0), "a pid that does not exist");
    }
}
