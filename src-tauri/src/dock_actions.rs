//! Dock actions that need no window state: the power menu with its two-click confirmation, the
//! opt-in `Alt+1..9` slots, and the End task check on a Dock app's processes.
//!
//! Behaviour modelled on PixelPerch's dock (MIT, (c) Rover1218), written natively for Margin.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    Lock,
    Sleep,
    Restart,
    Shutdown,
}

impl PowerAction {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Lock => "Lock",
            Self::Sleep => "Sleep",
            Self::Restart => "Restart",
            Self::Shutdown => "Shut down",
        }
    }

    /// Restart and Shut down lose unsaved work, so they need a second, confirming pick.
    pub const fn needs_confirm(self) -> bool {
        matches!(self, Self::Restart | Self::Shutdown)
    }
}

/// How long a first Restart / Shut down pick stays armed.
pub const CONFIRM_WINDOW: Duration = Duration::from_secs(4);

/// The two-click confirmation: the second pick of the same action within [`CONFIRM_WINDOW`] runs it.
#[derive(Debug, Default)]
pub struct PowerGate {
    armed: Option<(PowerAction, Instant)>,
}

impl PowerGate {
    /// A pick of `action`. `true`: run it now. `false`: it is armed and waits for a second pick.
    pub fn press(&mut self, action: PowerAction, now: Instant) -> bool {
        if !action.needs_confirm() {
            self.armed = None;
            return true;
        }
        if self.armed(now) == Some(action) {
            self.armed = None;
            return true;
        }
        self.armed = Some((action, now));
        false
    }

    /// The action still waiting for its confirming pick.
    pub fn armed(&self, now: Instant) -> Option<PowerAction> {
        self.armed.filter(|(_, at)| now.saturating_duration_since(*at) < CONFIRM_WINDOW).map(|(a, _)| a)
    }
}

/// Menu text for a power row: an armed action asks for the second pick.
pub fn power_label(action: PowerAction, armed: Option<PowerAction>) -> String {
    if armed == Some(action) {
        format!("Click again to {}", action.label().to_lowercase())
    } else {
        action.label().to_owned()
    }
}

/// `Alt+<digit>` (1..=9) to the Dock slot it opens, when that slot exists.
pub fn number_slot(digit: u8, apps: usize) -> Option<usize> {
    let slot = usize::from(digit.checked_sub(1)?);
    (digit <= 9 && slot < apps).then_some(slot)
}

const NUMBER_BASE: i32 = 0x4d40;
thread_local! {
    static NUMBERS_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Registers (or releases) `Alt+1..9` and `Alt+Shift+1..9`. Only a Dock that is on and has the
/// option set owns them; a taken combination is skipped with one log line.
pub fn configure_numbers(on: bool) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_NOREPEAT, MOD_SHIFT};
    if NUMBERS_ON.get() == on {
        return;
    }
    NUMBERS_ON.set(on);
    let hwnd = crate::app::dispatcher_window();
    let mut taken = 0;
    for digit in 1..=9i32 {
        for (n, shift) in [false, true].into_iter().enumerate() {
            let id = NUMBER_BASE + digit - 1 + 9 * n as i32;
            unsafe {
                if !on {
                    let _ = UnregisterHotKey(hwnd, id);
                } else {
                    let mods = MOD_ALT | MOD_NOREPEAT | if shift { MOD_SHIFT } else { Default::default() };
                    if RegisterHotKey(hwnd, id, mods, 0x30 + digit as u32).is_err() {
                        taken += 1;
                    }
                }
            }
        }
    }
    if taken > 0 {
        crate::logger::warn("dock: some Alt+1..9 shortcuts are taken by another app");
    }
}

/// A registered number hotkey: its slot and whether Shift asked for a new window.
pub fn number_hotkey(id: i32) -> Option<(u8, bool)> {
    let i = id.checked_sub(NUMBER_BASE).filter(|i| (0..18).contains(i))?;
    Some(((i % 9) as u8 + 1, i >= 9))
}

pub fn run_power(action: PowerAction) {
    use windows::Win32::System::Power::SetSuspendState;
    use windows::Win32::System::Shutdown::{ExitWindowsEx, LockWorkStation, EWX_REBOOT, EWX_SHUTDOWN, SHUTDOWN_REASON};
    unsafe {
        match action {
            PowerAction::Lock => {
                let _ = LockWorkStation();
            }
            PowerAction::Sleep => {
                let _ = SetSuspendState(false, false, false);
            }
            PowerAction::Restart | PowerAction::Shutdown => {
                if enable_shutdown_privilege() {
                    let flag = if action == PowerAction::Restart { EWX_REBOOT } else { EWX_SHUTDOWN };
                    let _ = ExitWindowsEx(flag, SHUTDOWN_REASON(0));
                }
            }
        }
    }
}

fn enable_shutdown_privilege() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::{CloseHandle, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = Default::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token).is_err() {
            return false;
        }
        let mut luid = LUID::default();
        let mut ok = LookupPrivilegeValueW(None, w!("SeShutdownPrivilege"), &mut luid).is_ok();
        if ok {
            let privileges = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
            };
            ok = AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None).is_ok();
        }
        let _ = CloseHandle(token);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_and_sleep_run_at_once_restart_and_shutdown_need_a_second_pick() {
        let t = Instant::now();
        let mut gate = PowerGate::default();
        assert!(gate.press(PowerAction::Lock, t) && gate.press(PowerAction::Sleep, t));
        assert!(!gate.press(PowerAction::Restart, t), "first pick arms");
        assert_eq!(gate.armed(t), Some(PowerAction::Restart));
        assert!(gate.press(PowerAction::Restart, t + Duration::from_secs(2)), "second pick runs");
        assert_eq!(gate.armed(t + Duration::from_secs(2)), None, "and disarms");
    }

    #[test]
    fn a_confirmation_expires_and_does_not_carry_over_to_another_action() {
        let t = Instant::now();
        let mut gate = PowerGate::default();
        assert!(!gate.press(PowerAction::Shutdown, t));
        assert_eq!(gate.armed(t + CONFIRM_WINDOW), None, "expired");
        assert!(!gate.press(PowerAction::Shutdown, t + CONFIRM_WINDOW), "late second pick only re-arms");
        assert!(!gate.press(PowerAction::Restart, t + CONFIRM_WINDOW), "a different action re-arms");
        assert_eq!(gate.armed(t + CONFIRM_WINDOW), Some(PowerAction::Restart));
        assert_eq!(power_label(PowerAction::Restart, Some(PowerAction::Restart)), "Click again to restart");
        assert_eq!(power_label(PowerAction::Shutdown, Some(PowerAction::Restart)), "Shut down");
    }

    #[test]
    fn hotkey_ids_decode_to_a_digit_and_the_shift_variant() {
        assert_eq!(number_hotkey(NUMBER_BASE), Some((1, false)));
        assert_eq!(number_hotkey(NUMBER_BASE + 8), Some((9, false)));
        assert_eq!(number_hotkey(NUMBER_BASE + 9), Some((1, true)));
        assert_eq!(number_hotkey(NUMBER_BASE + 17), Some((9, true)));
        assert_eq!(number_hotkey(NUMBER_BASE + 18), None);
        assert_eq!(number_hotkey(NUMBER_BASE - 1), None);
    }

    #[test]
    fn digits_map_to_existing_slots_only() {
        assert_eq!(number_slot(1, 3), Some(0));
        assert_eq!(number_slot(3, 3), Some(2));
        assert_eq!(number_slot(4, 3), None, "no fourth app");
        assert_eq!(number_slot(0, 3), None);
        assert_eq!(number_slot(10, 20), None);
    }
}
