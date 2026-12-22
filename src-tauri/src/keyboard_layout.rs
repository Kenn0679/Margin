//! Topbar keyboard-layout chip: the layout of the focused window, for any installed Windows layout.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Globalization::{
    GetLocaleInfoW, LOCALE_SISO639LANGNAME, LOCALE_SLOCALIZEDDISPLAYNAME,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutList, HKL};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, PostMessageW, WM_INPUTLANGCHANGEREQUEST,
};

/// `INPUTLANGCHANGE_FORWARD` and `HKL_NEXT`: ask the window for its next installed layout.
const INPUTLANGCHANGE_FORWARD: usize = 2;
const HKL_NEXT: isize = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Short chip text, e.g. `EN`, or `EN2` when two installed layouts share a language.
    pub label: String,
    /// Tooltip text, e.g. the localized language name.
    pub name: String,
}

fn locale_text(langid: u16, kind: u32) -> String {
    let mut buf = [0u16; 96];
    let n = unsafe { GetLocaleInfoW(u32::from(langid), kind, Some(&mut buf)) };
    if n > 1 { String::from_utf16_lossy(&buf[..n as usize - 1]) } else { String::new() }
}

/// Chip labels for installed layouts given their language codes: duplicates get a 1-based suffix.
pub(crate) fn labels(codes: &[String]) -> Vec<String> {
    codes
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if codes.iter().filter(|o| *o == c).count() < 2 {
                return c.clone();
            }
            format!("{c}{}", codes[..=i].iter().filter(|o| *o == c).count())
        })
        .collect()
}

/// The focused window's layout, or `None` when fewer than two layouts are installed (nothing to
/// switch between) or the layout cannot be read.
pub fn snapshot() -> Option<Snapshot> {
    unsafe {
        let count = GetKeyboardLayoutList(None);
        if count < 2 {
            return None;
        }
        let mut list = vec![HKL::default(); count as usize];
        let n = GetKeyboardLayoutList(Some(&mut list)) as usize;
        list.truncate(n);
        let fg = GetForegroundWindow();
        let tid = GetWindowThreadProcessId(fg, None);
        let cur = GetKeyboardLayout(tid);
        let langid = |h: HKL| (h.0 as usize & 0xFFFF) as u16;
        let codes: Vec<String> = list
            .iter()
            .map(|h| {
                let c = locale_text(langid(*h), LOCALE_SISO639LANGNAME).to_uppercase();
                if c.is_empty() { "??".into() } else { c }
            })
            .collect();
        let idx = list.iter().position(|h| *h == cur).or_else(|| {
            list.iter().position(|h| langid(*h) == langid(cur))
        })?;
        Some(Snapshot {
            label: labels(&codes).swap_remove(idx),
            name: locale_text(langid(list[idx]), LOCALE_SLOCALIZEDDISPLAYNAME),
        })
    }
}

/// Switches the focused window to its next installed layout, like Win+Space.
pub fn switch_next() {
    unsafe {
        let fg: HWND = GetForegroundWindow();
        if fg.0.is_null() {
            return;
        }
        let _ = PostMessageW(
            fg,
            WM_INPUTLANGCHANGEREQUEST,
            WPARAM(INPUTLANGCHANGE_FORWARD),
            LPARAM(HKL_NEXT),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::labels;

    #[test]
    fn duplicate_languages_get_numbered_and_unique_ones_stay_plain() {
        let c = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(labels(&c(&["EN", "VI"])), ["EN", "VI"]);
        assert_eq!(labels(&c(&["EN", "VI", "EN"])), ["EN1", "VI", "EN2"]);
    }
}
