use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::SystemInformation::GetLocalTime;

static LOG_FILE: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();

pub fn init(file_name: &str) {
    let _ = LOG_FILE.get_or_init(|| {
        let path = log_path(file_name);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = OpenOptions::new().create(true).append(true).open(&path).ok();
        Mutex::new(file)
    });
}

pub fn logs_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("margin").join("logs")
}

fn log_path(file_name: &str) -> PathBuf {
    logs_dir().join(file_name)
}

pub fn timestamp_iso() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

pub fn log(level: &str, msg: &str) {
    let line = format!("{} {} {}\n", timestamp_iso(), level, msg);
    if let Some(lock) = LOG_FILE.get() {
        if let Ok(mut guard) = lock.lock() {
            if let Some(file) = guard.as_mut() {
                let _ = file.write_all(line.as_bytes());
                let _ = file.flush();
            }
        }
    }
    #[cfg(debug_assertions)]
    eprint!("{}", line);
}

pub fn info(msg: impl AsRef<str>) {
    log("INFO", msg.as_ref());
}

pub fn warn(msg: impl AsRef<str>) {
    log("WARN", msg.as_ref());
}

pub fn error(msg: impl AsRef<str>) {
    log("ERROR", msg.as_ref());
}
