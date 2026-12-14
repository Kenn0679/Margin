use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::SystemInformation::GetLocalTime;

/// Maximum log file size before rotating `file.log` -> `file.log.1`.
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

struct LogState {
    path: PathBuf,
    file: Option<File>,
    bytes: u64,
    max_bytes: u64,
}

impl LogState {
    fn open(path: PathBuf, max_bytes: u64) -> Self {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        rotate_if_needed(&path, max_bytes);
        let bytes = fs::metadata(&path).map_or(0, |m| m.len());
        let file = OpenOptions::new().create(true).append(true).open(&path).ok();
        Self { path, file, bytes, max_bytes }
    }

    fn write_line(&mut self, line: &str, flush_now: bool) {
        let len = line.len() as u64;
        if self.bytes.saturating_add(len) > self.max_bytes && self.bytes > 0 {
            self.file = None;
            rotate_now(&self.path);
            self.bytes = 0;
            self.file = OpenOptions::new().create(true).append(true).open(&self.path).ok();
        }
        if let Some(file) = self.file.as_mut() {
            if file.write_all(line.as_bytes()).is_ok() {
                self.bytes = self.bytes.saturating_add(len);
                if flush_now {
                    let _ = file.flush();
                }
            }
        }
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

fn rotate_now(path: &Path) {
    let bak = backup_path(path);
    let _ = fs::remove_file(&bak);
    let _ = fs::rename(path, &bak);
}

fn rotate_if_needed(path: &Path, max_bytes: u64) {
    if fs::metadata(path).is_ok_and(|m| m.len() >= max_bytes) {
        rotate_now(path);
    }
}

static LOG_FILE: OnceLock<Mutex<LogState>> = OnceLock::new();

pub fn init(file_name: &str) {
    let _ = LOG_FILE.get_or_init(|| Mutex::new(LogState::open(log_path(file_name), MAX_LOG_BYTES)));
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
    let flush_now = matches!(level, "WARN" | "ERROR");
    if let Some(lock) = LOG_FILE.get() {
        let mut state = lock.lock().unwrap_or_else(|p| p.into_inner());
        state.write_line(&line, flush_now);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_rotates_to_backup_when_exceeding_max_bytes() {
        let dir = std::env::temp_dir().join(format!("margin_log_rot_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("test.log");
        let mut state = LogState::open(path.clone(), 64);
        state.write_line("first line of forty bytes ..............", true);
        assert!(path.exists());
        assert!(!backup_path(&path).exists());

        state.write_line("second line triggers rotation ..........", true);
        let bak = backup_path(&path);
        assert!(bak.exists());
        assert_eq!(fs::read_to_string(&bak).unwrap(), "first line of forty bytes ..............");
        assert_eq!(fs::read_to_string(&path).unwrap(), "second line triggers rotation ..........");

        drop(state);
        let _ = fs::remove_dir_all(&dir);
    }
}
