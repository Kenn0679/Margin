use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

use crate::logger;

/// Last written bar HWNDs and whether Margin hid the Windows taskbar (both go in one file).
static WRITE_LOCK: OnceLock<Mutex<(Vec<isize>, bool)>> = OnceLock::new();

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

fn format_state(hwnds: &[isize], taskbar_hidden: bool) -> String {
    let mut out = String::new();
    for &h in hwnds {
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

fn write_state(change: impl FnOnce(&mut (Vec<isize>, bool))) {
    let lock = WRITE_LOCK.get_or_init(|| Mutex::new((Vec::new(), false)));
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

    let content = format_state(&state.0, state.1);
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
        assert_eq!(format_state(&[0x1234, 0, 0xab], false), "0x1234\n0xab\n");
        assert_eq!(format_state(&[0x10], true), "0x10\ntaskbar=hidden\n");
        assert_eq!(format_state(&[], true), "taskbar=hidden\n");
        // margin-guard reads hex lines and skips the rest, so the marker never parses as a HWND.
        assert!(usize::from_str_radix(TASKBAR_HIDDEN_LINE, 16).is_err());
    }
}
