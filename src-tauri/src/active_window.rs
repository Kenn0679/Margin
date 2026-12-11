use std::path::Path;
use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetWindowTextW, GetWindowThreadProcessId,
};

use crate::logger;

const MAX_TITLE_CHARS: usize = 512;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ActiveWindowPayload {
    pub title: String,
    pub process: String,
}

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static LAST_SENT: OnceLock<Mutex<ActiveWindowPayload>> = OnceLock::new();

fn last_sent_lock() -> &'static Mutex<ActiveWindowPayload> {
    LAST_SENT.get_or_init(|| Mutex::new(ActiveWindowPayload::default()))
}

pub fn init(app: AppHandle) {
    let _ = APP_HANDLE.set(app);
}

pub fn current() -> ActiveWindowPayload {
    last_sent_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn on_foreground(hwnd: HWND) {
    update_from_hwnd(hwnd);
}

pub fn on_name_change(hwnd: HWND) {
    update_from_hwnd(hwnd);
}

fn update_from_hwnd(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }

    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return;
    }

    let class = window_class_name(hwnd);
    if class == "ApplicationManager_DesktopShellWindow" {
        return;
    }

    let next = if matches!(
        class.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    ) {
        ActiveWindowPayload::default()
    } else {
        ActiveWindowPayload {
            title: window_title(hwnd),
            process: process_stem(pid),
        }
    };

    let (changed, process_changed) = {
        let mut guard = last_sent_lock().lock().unwrap_or_else(|p| p.into_inner());
        if *guard == next {
            (false, false)
        } else {
            let proc_changed = guard.process != next.process;
            *guard = next.clone();
            (true, proc_changed)
        }
    };

    if !changed {
        return;
    }

    if process_changed {
        logger::info(format!("active_window: process={}", next.process));
    }

    if let Some(app) = APP_HANDLE.get() {
        for label in crate::appbar::bar_labels() {
            if let Err(e) = app.emit_to(&label, "active-window", &next) {
                logger::warn(format!("active_window: emit_to('{label}') failed: {e}"));
            }
        }
    }
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len > 0 {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        String::new()
    }
}

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; MAX_TITLE_CHARS + 1];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if len > 0 {
        let count = (len as usize).min(MAX_TITLE_CHARS);
        String::from_utf16_lossy(&buf[..count])
    } else {
        String::new()
    }
}

pub(crate) fn process_stem(pid: u32) -> String {
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return String::new();
    };

    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    }
    .is_ok();
    let _ = unsafe { CloseHandle(handle) };

    if !ok || len == 0 {
        return String::new();
    }

    let path = String::from_utf16_lossy(&buf[..len as usize]);
    Path::new(&path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string()
}
