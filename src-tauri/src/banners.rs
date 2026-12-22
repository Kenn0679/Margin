//! Hides Windows notification banners for apps whose toasts Margin shows, and puts them back.
//! `ShowBanner` is the value Windows Settings writes for "Show notification banners"; the
//! toast stays in Notification Center and the listener still receives it.

use windows::core::{HSTRING, PCWSTR, PWSTR, w};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteKeyValueW, RegEnumValueW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_DWORD, RRF_RT_REG_DWORD,
};

use crate::logger;

/// Marks an app whose key had no `ShowBanner` value before Margin wrote one.
const ABSENT: u32 = u32::MAX;
const SHOW_BANNER: PCWSTR = w!("ShowBanner");

pub(crate) struct Store {
    settings: &'static str,
    /// One value per app Margin manages: name is the AUMID, data is what to put back.
    managed: &'static str,
}

pub(crate) const STORE: Store = Store {
    settings: r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings",
    managed: r"Software\Margin\HiddenBanners",
};

impl Store {
    /// Hides banners for every app already managed and every app in `seen`. An app `allowed`
    /// rejects (Margin does not show it) gets its banner back.
    pub(crate) fn hide(&self, seen: &[String], allowed: impl Fn(&str) -> bool) {
        for app in self.managed_apps().iter().chain(seen) {
            if app.is_empty() {
                continue;
            }
            if !allowed(app) {
                self.restore_app(app, true);
                continue;
            }
            let key = self.app_key(app);
            let current = read(&key, SHOW_BANNER);
            // Already off: ours, or the user's own choice, which Margin never records.
            if current == Some(0) {
                continue;
            }
            // Record first: never change a value that could not be put back.
            if write(&HSTRING::from(self.managed), &HSTRING::from(app.as_str()), current.unwrap_or(ABSENT))
                && !write(&key, SHOW_BANNER, 0)
            {
                logger::warn("banners: could not hide a Windows banner");
            }
        }
    }

    /// Puts back what Margin changed. `forget` also drops the list (the switch was turned off);
    /// without it the same apps are hidden again next time.
    pub(crate) fn restore(&self, forget: bool) {
        for app in self.managed_apps() {
            self.restore_app(&app, forget);
        }
    }

    fn restore_app(&self, app: &str, forget: bool) {
        let managed = HSTRING::from(self.managed);
        let name = HSTRING::from(app);
        let Some(previous) = read(&managed, &name) else { return };
        let key = self.app_key(app);
        // Anything but our 0 means the user changed it since: leave it.
        if read(&key, SHOW_BANNER) == Some(0) {
            let restored = if previous == ABSENT {
                delete(&key, SHOW_BANNER)
            } else {
                write(&key, SHOW_BANNER, previous)
            };
            if !restored {
                logger::warn("banners: could not restore a Windows banner");
                return;
            }
        }
        if forget {
            delete(&managed, &name);
        }
    }

    fn app_key(&self, app: &str) -> HSTRING {
        HSTRING::from(format!(r"{}\{app}", self.settings))
    }

    fn managed_apps(&self) -> Vec<String> {
        let mut key = HKEY::default();
        let mut apps = Vec::new();
        let opened = unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(self.managed), 0, KEY_QUERY_VALUE, &mut key)
        };
        if opened != ERROR_SUCCESS {
            return apps;
        }
        // Registry value names are at most 16,383 characters; AUMIDs and exe paths are far shorter.
        let mut name = [0u16; 1024];
        for index in 0.. {
            let mut length = name.len() as u32;
            let status = unsafe {
                RegEnumValueW(key, index, PWSTR(name.as_mut_ptr()), &mut length, None, None, None, None)
            };
            if status != ERROR_SUCCESS {
                break;
            }
            apps.push(String::from_utf16_lossy(&name[..length as usize]));
        }
        let _ = unsafe { RegCloseKey(key) };
        apps
    }
}

fn read(key: &HSTRING, name: impl windows::core::Param<PCWSTR>) -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4u32;
    let status = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_DWORD, None,
            Some((&raw mut value).cast()), Some(&mut size))
    };
    (status == ERROR_SUCCESS).then_some(value)
}

/// Creates the key if it is missing.
fn write(key: &HSTRING, name: impl windows::core::Param<PCWSTR>, value: u32) -> bool {
    let status = unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, key, name, REG_DWORD.0, Some((&raw const value).cast()), 4)
    };
    status == ERROR_SUCCESS
}

fn delete(key: &HSTRING, name: impl windows::core::Param<PCWSTR>) -> bool {
    unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, name) == ERROR_SUCCESS }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::RegDeleteTreeW;

    #[test]
    fn hides_and_restores_only_what_margin_changed() {
        let root: &'static str = format!(r"Software\Margin-test-{}", std::process::id()).leak();
        let store = Store {
            settings: format!(r"{root}\Settings").leak(),
            managed: format!(r"{root}\HiddenBanners").leak(),
        };
        let banner = |app: &str| read(&store.app_key(app), SHOW_BANNER);
        let set = |app: &str, value| assert!(write(&store.app_key(app), SHOW_BANNER, value));
        // A desktop app id is a path: its settings key nests.
        let path = r"{GUID}\Tool\tool.exe";
        let apps: Vec<String> = ["New!App", "On!App", "UserOff!App", path].map(String::from).into();
        set("On!App", 1);
        set("UserOff!App", 0);

        store.hide(&apps, |_| true);
        for app in &apps {
            assert_eq!(banner(app), Some(0), "{app}");
        }
        assert_eq!(store.managed_apps().len(), 3);

        store.restore(false);
        assert_eq!((banner("New!App"), banner("On!App"), banner(path)), (None, Some(1), None));
        assert_eq!(banner("UserOff!App"), Some(0));

        store.hide(&[], |app| app != "On!App");
        assert_eq!((banner("New!App"), banner("On!App")), (Some(0), Some(1)));
        assert_eq!(store.managed_apps().len(), 2);

        set("New!App", 1);
        store.restore(true);
        assert_eq!((banner("New!App"), banner(path)), (Some(1), None));
        assert!(store.managed_apps().is_empty());

        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(root)) };
    }
}
