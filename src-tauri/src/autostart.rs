use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE,
};

use crate::logger;

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE_NAME: PCWSTR = w!("Margin");

static DEBUG_SKIP_LOGGED: AtomicBool = AtomicBool::new(false);

pub fn apply(enabled: bool) {
    if cfg!(debug_assertions) {
        if !DEBUG_SKIP_LOGGED.swap(true, Ordering::SeqCst) {
            logger::info("autostart skipped in debug build");
        }
        return;
    }

    if enabled {
        enable_autostart();
    } else {
        disable_autostart();
    }
}

fn read_existing_value(hkey: HKEY) -> Option<String> {
    let mut val_type = REG_VALUE_TYPE(0);
    let mut byte_len: u32 = 0;
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            VALUE_NAME,
            None,
            Some(&mut val_type),
            None,
            Some(&mut byte_len),
        )
    };
    if err != ERROR_SUCCESS && err != ERROR_MORE_DATA {
        return None;
    }
    if val_type != REG_SZ || byte_len == 0 {
        return None;
    }

    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    let mut read_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            VALUE_NAME,
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut read_len),
        )
    };
    if err != ERROR_SUCCESS {
        return None;
    }

    let words = (read_len as usize) / std::mem::size_of::<u16>();
    let slice = &buf[..words.min(buf.len())];
    let trimmed = match slice.iter().position(|&c| c == 0) {
        Some(pos) => &slice[..pos],
        None => slice,
    };
    Some(String::from_utf16_lossy(trimmed))
}

fn enable_autostart() {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            logger::warn(format!("autostart: current_exe failed: {e}"));
            return;
        }
    };
    let desired = format!("\"{}\"", exe.display());

    let mut hkey = HKEY::default();
    let mut err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            0,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if err == ERROR_FILE_NOT_FOUND {
        err = unsafe { RegCreateKeyW(HKEY_CURRENT_USER, RUN_SUBKEY, &mut hkey) };
    }
    if err != ERROR_SUCCESS {
        logger::warn(format!(
            "autostart: failed to open/create Run key (code={})",
            err.0
        ));
        return;
    }

    if read_existing_value(hkey).as_deref() == Some(desired.as_str()) {
        let _ = unsafe { RegCloseKey(hkey) };
        logger::info("autostart: enabled (unchanged)");
        return;
    }

    let wide: Vec<u16> = desired.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe {
        std::slice::from_raw_parts(
            wide.as_ptr() as *const u8,
            wide.len() * std::mem::size_of::<u16>(),
        )
    };
    let write_err = unsafe { RegSetValueExW(hkey, VALUE_NAME, 0, REG_SZ, Some(bytes)) };
    let _ = unsafe { RegCloseKey(hkey) };

    if write_err == ERROR_SUCCESS {
        logger::info("autostart: enabled (changed)");
    } else {
        logger::warn(format!(
            "autostart: RegSetValueExW failed (code={})",
            write_err.0
        ));
    }
}

fn disable_autostart() {
    let mut hkey = HKEY::default();
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if err == ERROR_FILE_NOT_FOUND {
        logger::info("autostart: disabled (unchanged)");
        return;
    }
    if err != ERROR_SUCCESS {
        logger::warn(format!("autostart: RegOpenKeyExW failed (code={})", err.0));
        return;
    }

    let del_err = unsafe { RegDeleteValueW(hkey, VALUE_NAME) };
    let _ = unsafe { RegCloseKey(hkey) };

    if del_err == ERROR_SUCCESS {
        logger::info("autostart: disabled (changed)");
    } else if del_err == ERROR_FILE_NOT_FOUND {
        logger::info("autostart: disabled (unchanged)");
    } else {
        logger::warn(format!(
            "autostart: RegDeleteValueW failed (code={})",
            del_err.0
        ));
    }
}
