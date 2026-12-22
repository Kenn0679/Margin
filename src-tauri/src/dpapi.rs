//! Current-user encryption for local clipboard and calendar data.
use std::ffi::c_void;
use std::path::Path;
use serde::{de::DeserializeOwned, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

fn transform(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    let size = u32::try_from(bytes.len()).map_err(|_| "Data too large".to_owned())?;
    let input = CRYPT_INTEGER_BLOB { cbData: size, pbData: bytes.as_ptr().cast_mut() };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let result = if encrypt {
            CryptProtectData(&input, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        };
        result.map_err(|_| "Windows data protection failed".to_owned())?;
        if output.pbData.is_null() {
            return Ok(Vec::new());
        }
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(output.pbData.cast::<c_void>()));
        Ok(result)
    }
}

pub fn protect(bytes: &[u8]) -> Result<Vec<u8>, String> { transform(bytes, true) }
pub fn unprotect(bytes: &[u8]) -> Result<Vec<u8>, String> { transform(bytes, false) }

fn try_load<T: Default + DeserializeOwned>(path: &Path, max: u64) -> Result<T, (bool, String)> {
    match std::fs::metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(_) => return Err((false, "Protected data is unavailable".into())),
        Ok(info) if info.len() > max => return Err((true, "Protected data exceeds its size limit".into())),
        Ok(_) => {}
    }
    let bytes = match crate::notes::read_bytes_with_retry(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(_) => return Err((false, "Protected data could not be read".to_owned())),
    };
    let plain = unprotect(&bytes).map_err(|err| (true, err))?;
    serde_json::from_slice(&plain).map_err(|_| (true, "Protected data could not be decoded".into()))
}

pub fn load<T: Default + DeserializeOwned>(path: &Path, max: u64) -> Result<T, String> {
    try_load(path, max).map_err(|(_, error)| error)
}

pub fn load_or_quarantine<T: Default + DeserializeOwned>(path: &Path, max: u64) -> Result<T, String> {
    match try_load(path, max) {
        Ok(value) => Ok(value),
        Err((true, reason)) => {
            crate::logger::warn(format!("Quarantining unreadable protected store ({reason})"));
            crate::kept::quarantine(path)?;
            Ok(T::default())
        }
        Err((false, error)) => Err(error),
    }
}

pub fn save(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let data = serde_json::to_vec(value).map_err(|_| "Data could not be encoded".to_owned())?;
    crate::kept::write_bytes_atomic(path, &protect(&data)?)
}
