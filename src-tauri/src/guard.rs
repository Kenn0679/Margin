use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

use crate::logger;

fn resolve_guard_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidate = dir.join("margin-guard.exe");
    if candidate.exists() {
        return Some(candidate);
    }
    None
}

pub fn spawn(bar_hwnd: HWND) {
    let Some(guard_exe) = resolve_guard_exe() else {
        logger::warn("margin-guard.exe not found next to margin-core.exe; continuing without guard");
        return;
    };

    let pid = std::process::id().to_string();
    let hwnd_hex = format!("{:#x}", bar_hwnd.0 as usize);
    let flags = DETACHED_PROCESS.0 | CREATE_NEW_PROCESS_GROUP.0;

    match Command::new(&guard_exe)
        .args(["--pid", &pid, "--hwnd", &hwnd_hex])
        .creation_flags(flags)
        .spawn()
    {
        Ok(child) => {
            logger::info(format!(
                "Spawned margin-guard (guard_pid={}, path={}, core_pid={}, bar_hwnd={})",
                child.id(),
                guard_exe.display(),
                pid,
                hwnd_hex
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
