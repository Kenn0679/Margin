//! Process identity and termination for the Dock's confirmed End task action.

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, BOOL, FILETIME, HANDLE};
use windows::Win32::System::Threading::{
    GetProcessInformation, GetProcessTimes, IsProcessCritical, OpenProcess,
    QueryFullProcessImageNameW, TerminateProcess, ProcessProtectionLevelInfo,
    PROCESS_NAME_WIN32, PROCESS_PROTECTION_LEVEL_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE, PROTECTION_LEVEL_NONE,
};

#[derive(Clone, Debug)]
pub struct ProcessIdentity {
    pid: u32,
    created: u64,
    name: String,
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn creation_time(process: HANDLE) -> Option<u64> {
    let mut created = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe { GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user) }.ok()?;
    Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

fn user_process(name: &str, pid: u32) -> bool {
    pid > 4 && pid != std::process::id() && !matches!(name.to_ascii_lowercase().as_str(),
        "system" | "registry" | "secure system" | "smss.exe" | "csrss.exe" | "wininit.exe" |
        "winlogon.exe" | "services.exe" | "lsass.exe" | "lsaiso.exe" | "svchost.exe" | "dwm.exe" |
        "explorer.exe" | "margin-core.exe" | "margin-guard.exe")
}

fn ordinary(process: HANDLE) -> bool {
    let mut critical = BOOL(1);
    let mut protection = PROCESS_PROTECTION_LEVEL_INFORMATION::default();
    unsafe {
        IsProcessCritical(process, &mut critical).is_ok() && !critical.as_bool()
            && GetProcessInformation(process, ProcessProtectionLevelInfo,
                (&mut protection as *mut PROCESS_PROTECTION_LEVEL_INFORMATION).cast(),
                size_of::<PROCESS_PROTECTION_LEVEL_INFORMATION>() as u32).is_ok()
            && protection.ProtectionLevel == PROTECTION_LEVEL_NONE
    }
}

/// Capture the creation time for the final identity check after confirmation.
pub fn identify(pid: u32) -> Option<ProcessIdentity> {
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let created = creation_time(process.0)?;
    let mut buffer = [0u16; 520];
    let mut len = buffer.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut len)
    }.ok()?;
    let path = String::from_utf16_lossy(&buffer[..len as usize]);
    let name = path.rsplit('\\').next()?.to_owned();
    Some(ProcessIdentity { pid, created, name })
}

pub fn endable(process: &ProcessIdentity) -> bool {
    user_process(&process.name, process.pid)
}

pub fn end(identity: &ProcessIdentity) -> bool {
    if !endable(identity) {
        return false;
    }
    let Ok(process) = (unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, false, identity.pid)
    }) else {
        return false;
    };
    let process = Handle(process);
    if creation_time(process.0) != Some(identity.created) || !ordinary(process.0) {
        return false;
    }
    unsafe { TerminateProcess(process.0, 1).is_ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_task_rejects_margin_and_protected_system_names() {
        let own = identify(std::process::id()).expect("current process identity");
        assert!(!endable(&own));
        assert!(!end(&own));
        for name in ["LSASS.EXE", "Explorer.exe", "Margin-Guard.exe"] {
            let protected = ProcessIdentity { pid: 900, created: 0, name: name.into() };
            assert!(!endable(&protected));
            assert!(!end(&protected));
        }
    }
}
