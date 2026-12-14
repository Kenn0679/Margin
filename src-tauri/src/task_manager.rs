use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Foundation::{CloseHandle, BOOL, FILETIME, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::*;

pub const TIMER: usize = 0x4e18;

#[derive(Clone, Debug)]
pub struct Row {
    pub pid: u32,
    pub created: u64,
    pub name: String,
    pub cpu: f32,
    pub ram: usize,
    pub terminable: bool,
}

#[derive(Default)]
struct State {
    rows: Vec<Row>,
    previous: HashMap<(u32, u64), (u64, u64)>,
}
thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) { let _ = unsafe { CloseHandle(self.0) }; }
}

fn ticks(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

fn times(process: HANDLE) -> Option<(u64, u64)> {
    let (mut created, mut exit, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user) }.ok()?;
    Some((ticks(created), ticks(kernel).saturating_add(ticks(user))))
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

fn percent(before: (u64, u64), after: (u64, u64), cpus: usize) -> f32 {
    let elapsed = after.0.saturating_sub(before.0);
    if elapsed == 0 || cpus == 0 { return 0.0; }
    (after.1.saturating_sub(before.1) as f64 / (elapsed as f64 * 10_000.0 * cpus as f64) * 100.0)
        .clamp(0.0, 100.0) as f32
}

pub fn sample() {
    if crate::island::tab_active() != Some(crate::ui::panel::PanelId::TaskManager) { return; }
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return };
    let snapshot = Handle(snapshot);
    let clock = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let mut process = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..PROCESSENTRY32W::default() };
        let mut valid = unsafe { Process32FirstW(snapshot.0, &mut process) }.is_ok();
        let mut rows = Vec::new();
        let mut next = HashMap::new();
        while valid && rows.len() < 2048 {
            let len = process.szExeFile.iter().position(|&ch| ch == 0).unwrap_or(process.szExeFile.len());
            let name = String::from_utf16_lossy(&process.szExeFile[..len]);
            let pid = process.th32ProcessID;
            if let Ok(handle) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
                let handle = Handle(handle);
                if let Some((created, cpu_time)) = times(handle.0) {
                    let pair = (clock, cpu_time);
                    let cpu = s.previous.get(&(pid, created)).map_or(0.0, |&old| percent(old, pair, cpus));
                    let mut memory = PROCESS_MEMORY_COUNTERS::default();
                    unsafe { let _ = K32GetProcessMemoryInfo(handle.0, &mut memory, size_of::<PROCESS_MEMORY_COUNTERS>() as u32); }
                    let terminable = user_process(&name, pid) && ordinary(handle.0);
                    next.insert((pid, created), pair);
                    rows.push(Row { pid, created, name, cpu, ram: memory.WorkingSetSize, terminable });
                }
            }
            valid = unsafe { Process32NextW(snapshot.0, &mut process) }.is_ok();
        }
        rows.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then_with(|| b.ram.cmp(&a.ram)));
        s.previous = next;
        s.rows = rows;
    });
    crate::island::redraw_tab();
}

pub fn open() {
    sample();
    unsafe { windows::Win32::UI::WindowsAndMessaging::SetTimer(crate::app::dispatcher_window(), TIMER, 1500, None); }
}
pub fn close() {
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::KillTimer(crate::app::dispatcher_window(), TIMER) };
    STATE.with(|s| *s.borrow_mut() = State::default());
}
pub fn rows() -> Vec<Row> { STATE.with(|s| s.borrow().rows.clone()) }

/// A process by id, with the creation time that `end` checks again, so a reused id is never ended.
pub fn identify(pid: u32) -> Option<Row> {
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let created = times(process.0)?.0;
    let mut buffer = [0u16; 520];
    let mut len = buffer.len() as u32;
    unsafe { QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, windows::core::PWSTR(buffer.as_mut_ptr()), &mut len) }.ok()?;
    let path = String::from_utf16_lossy(&buffer[..len as usize]);
    let name = path.rsplit('\\').next()?.to_owned();
    Some(Row { pid, created, name, cpu: 0.0, ram: 0, terminable: true })
}

/// Whether Margin would end this process: never itself, Explorer, or a core system process.
pub fn endable(row: &Row) -> bool {
    row.terminable && user_process(&row.name, row.pid)
}

pub fn end(row: &Row) -> bool {
    if !row.terminable || !user_process(&row.name, row.pid) { return false; }
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, false, row.pid) })
        else { return false; };
    let process = Handle(process);
    if times(process.0).map(|identity| identity.0) != Some(row.created) || !ordinary(process.0) { return false; }
    unsafe { TerminateProcess(process.0, 1).is_ok() }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalizes_cpu_and_rejects_known_system_processes() {
        assert_eq!(percent((1,0),(1001,10_000_000),4),25.0);
        assert!(!user_process("LSASS.EXE", 900));
        assert!(!user_process("editor.exe", std::process::id()));
    }
}
