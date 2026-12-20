use windows::core::PWSTR;
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Available,
    Unavailable,
}

/// Sparse package registration requires build 19041 or later. Checking the identity
/// of the running process also handles the portable executable and failed registrations.
pub fn status() -> Status {
    let mut length = 0;
    let first = unsafe { GetCurrentPackageFullName(&mut length, PWSTR::null()) };
    if first != ERROR_INSUFFICIENT_BUFFER || length == 0 {
        return Status::Unavailable;
    }
    let mut buffer = vec![0; length as usize];
    let result = unsafe { GetCurrentPackageFullName(&mut length, PWSTR(buffer.as_mut_ptr())) };
    if result == ERROR_SUCCESS && matches_package_name(&buffer) {
        Status::Available
    } else {
        Status::Unavailable
    }
}

fn matches_package_name(full_name: &[u16]) -> bool {
    let Some(separator) = full_name.iter().position(|&unit| unit == u16::from(b'_')) else {
        return false;
    };
    full_name[..separator]
        .iter()
        .copied()
        .eq(env!("MARGIN_IDENTITY_NAME").encode_utf16())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_name_requires_the_full_identity_name() {
        let name = env!("MARGIN_IDENTITY_NAME");
        for (full, expected) in [
            (format!("{name}_1.0.0.0_neutral__publisher\0"), true),
            (format!("{name}.Spike_1.0.0.0_neutral__publisher\0"), false),
            (name.to_owned(), false),
            ("\0".to_owned(), false),
        ] {
            assert_eq!(matches_package_name(&full.encode_utf16().collect::<Vec<_>>()), expected);
        }
    }

    #[test]
    fn unpackaged_test_process_has_no_margin_identity() {
        assert_eq!(status(), Status::Unavailable);
    }
}
