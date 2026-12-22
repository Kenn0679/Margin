//! Atomic JSON persistence for Island tabs and shared byte replacement for existing stores.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use crate::notes::{format_io_error_safe, read_bytes_with_retry};
use serde::{de::DeserializeOwned, Serialize};
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);
// Keep a save from replacing the file between a corrupt read and quarantine.
#[cfg_attr(not(test), allow(dead_code))]
static JSON_IO: Mutex<()> = Mutex::new(());

fn next_temp_path(target: &Path) -> PathBuf {
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let pid = std::process::id();
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("notes.json");
    let tmp_name = format!("{file_name}.tmp.{pid}.{seq}");
    match target.parent() {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    }
}

/// Writes `bytes` to a fresh temp file beside `path`, syncs it and renames it over `path`.
/// Errors never contain file contents. Also used by the launcher history.
pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create_dir_all failed ({})", format_io_error_safe(&e)))?;
        }
    }

    let tmp_path = next_temp_path(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("temp write failed ({})", format_io_error_safe(&e)));
    }

    let mut last_rename_err = None;
    for attempt in 0..4 {
        match fs::rename(&tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let retryable = e.kind() == ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(5 | 32 | 33));
                last_rename_err = Some(e);
                if retryable && attempt < 3 {
                    thread::sleep(Duration::from_millis(12));
                } else {
                    break;
                }
            }
        }
    }

    let _ = fs::remove_file(&tmp_path);
    let err = last_rename_err.unwrap_or_else(|| std::io::Error::other("rename failed"));
    Err(format!(
        "atomic replace failed ({})",
        format_io_error_safe(&err)
    ))
}

/// Loads a tab's data. Missing or malformed data starts with the tab's empty model.
/// Other I/O failures leave the original file available for retry.
#[cfg_attr(not(test), allow(dead_code))]
pub fn load<T: Default + DeserializeOwned>(path: &Path) -> Result<T, String> {
    let _guard = JSON_IO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let bytes = match read_bytes_with_retry(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(T::default()),
        Err(err) => return Err(format!("read failed ({})", format_io_error_safe(&err))),
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(value),
        Err(_) => {
            quarantine(path)?;
            Ok(T::default())
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn save<T: Serialize>(path: &Path, data: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec(data)
        .map_err(|err| format!("serialize failed ({:?})", err.classify()))?;
    let _guard = JSON_IO
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    write_bytes_atomic(path, &bytes)
}

pub(crate) fn quarantine(path: &Path) -> Result<(), String> {
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<u16>>()
    };
    let source = wide(path);
    for index in 0.. {
        let mut target = path.as_os_str().to_owned();
        target.push(if index == 0 {
            ".bad".into()
        } else {
            format!(".{index}.bad")
        });
        let target = wide(Path::new(&target));
        // Move without replacement so previous quarantines are preserved.
        if let Err(err) = unsafe {
            MoveFileExW(
                PCWSTR(source.as_ptr()),
                PCWSTR(target.as_ptr()),
                MOVE_FILE_FLAGS(0),
            )
        } {
            let io_err = std::io::Error::from_raw_os_error(err.code().0 & 0xffff);
            if io_err.kind() == ErrorKind::AlreadyExists {
                continue;
            }
            if io_err.kind() == ErrorKind::NotFound {
                return Ok(());
            }
            return Err(format!(
                "quarantine failed ({})",
                format_io_error_safe(&io_err)
            ));
        }
        return Ok(());
    }
    unreachable!("quarantine suffixes exhausted")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn torn_temp_write_leaves_last_complete_value_and_corrupt_data_is_quarantined() {
        let path =
            next_temp_path(&std::env::temp_dir().join("margin-kept-test.json")).join("tab.json");
        save(&path, &vec![3, 5]).unwrap();
        let torn = next_temp_path(&path);
        fs::write(&torn, b"[9,").unwrap();
        assert_eq!(load::<Vec<i32>>(&path).unwrap(), [3, 5]);
        fs::write(&path, b"[9,").unwrap();
        assert!(load::<Vec<i32>>(&path).unwrap().is_empty());
        assert_eq!(fs::read(path.with_extension("json.bad")).unwrap(), b"[9,");
        save(&path, &vec![7]).unwrap();
        assert_eq!(load::<Vec<i32>>(&path).unwrap(), [7]);
        fs::write(&path, b"[7,").unwrap();
        assert!(load::<Vec<i32>>(&path).unwrap().is_empty());
        assert_eq!(fs::read(path.with_extension("json.bad")).unwrap(), b"[9,");
        assert_eq!(fs::read(path.with_extension("json.1.bad")).unwrap(), b"[7,");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
