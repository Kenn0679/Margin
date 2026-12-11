use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

use crate::logger;

static WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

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

fn format_hwnds(hwnds: &[isize]) -> String {
    let mut out = String::new();
    for &h in hwnds {
        if h != 0 {
            out.push_str(&format!("{:#x}\n", h as usize));
        }
    }
    out
}

/// Atomically persists the complete set of active bar HWNDs so `margin-guard` can
/// clean up ALL reservations if `margin-core` dies, including bars added after startup.
pub fn update_bar_hwnds(hwnds: &[isize]) {
    let lock = WRITE_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());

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

    let content = format_hwnds(hwnds);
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
    update_bar_hwnds(&[]);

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
