use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use tauri::{AppHandle, Manager};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible, ShowWindow, SW_HIDE};

use crate::logger;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VisibilityEntry {
    hwnd: isize,
    desired: bool,
    applied: Option<bool>,
    generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SyncTicket {
    hwnd: isize,
    generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApplyDecision {
    Skip,
    Set(bool),
}

/// Resolves the effective WebView2 `IsVisible` value to apply on the UI thread.
///
/// A Win32 window that is currently visible must never be left with WebView2 `IsVisible = false`
/// (which would leave it blank after resume or an external show).
fn resolve_effective_visible(desired: bool, win32_visible: bool) -> bool {
    desired || win32_visible
}

#[derive(Default)]
struct VisibilityTracker {
    entries: HashMap<String, VisibilityEntry>,
    next_gen: u64,
}

impl VisibilityTracker {
    fn request(
        &mut self,
        label: &str,
        hwnd: isize,
        visible: bool,
        force: bool,
    ) -> Option<SyncTicket> {
        if hwnd == 0 {
            return None;
        }

        if let Some(entry) = self.entries.get_mut(label) {
            if entry.hwnd == hwnd {
                if !force && entry.desired == visible && entry.applied == Some(visible) {
                    return None;
                }
                self.next_gen = self.next_gen.wrapping_add(1).max(1);
                entry.desired = visible;
                entry.generation = self.next_gen;
                return Some(SyncTicket {
                    hwnd,
                    generation: entry.generation,
                });
            }
        }

        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        let generation = self.next_gen;
        self.entries.insert(
            label.to_string(),
            VisibilityEntry {
                hwnd,
                desired: visible,
                applied: None,
                generation,
            },
        );
        Some(SyncTicket { hwnd, generation })
    }

    fn decide_apply(
        &mut self,
        label: &str,
        ticket: SyncTicket,
        window_alive: bool,
        win32_visible: bool,
    ) -> ApplyDecision {
        let Some(entry) = self.entries.get(label) else {
            return ApplyDecision::Skip;
        };
        if entry.hwnd != ticket.hwnd || entry.generation != ticket.generation {
            return ApplyDecision::Skip;
        }
        if !window_alive {
            self.entries.remove(label);
            return ApplyDecision::Skip;
        }
        ApplyDecision::Set(resolve_effective_visible(entry.desired, win32_visible))
    }

    fn record_applied(&mut self, label: &str, ticket: SyncTicket, effective: bool) {
        if let Some(entry) = self.entries.get_mut(label) {
            if entry.hwnd == ticket.hwnd && entry.generation == ticket.generation {
                entry.applied = Some(effective);
            }
        }
    }

    fn forget(&mut self, label: &str) {
        self.entries.remove(label);
    }
}

static TRACKER: OnceLock<Mutex<VisibilityTracker>> = OnceLock::new();

fn tracker_lock() -> &'static Mutex<VisibilityTracker> {
    TRACKER.get_or_init(|| Mutex::new(VisibilityTracker::default()))
}

/// Hides a Win32 window with `ShowWindow(hwnd, SW_HIDE)` (if currently visible) and sets the
/// underlying WebView2 controller's `IsVisible` to `false` so Chromium stops compositing it.
///
/// Must never touch Tauri's `set_focusable` / `hide` / `show`, which overwrite our raw Win32
/// extended styles.
pub fn hide_window(app: &AppHandle, label: &str, hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    let was_visible = unsafe { IsWindow(hwnd).as_bool() && IsWindowVisible(hwnd).as_bool() };
    if was_visible {
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
    sync_visible(app, label, hwnd, false, was_visible);
}

/// Syncs a window's WebView2 controller `IsVisible` flag via Tauri `with_webview`.
///
/// Call after any Win32 hide (`ShowWindow(..., SW_HIDE)`) or show (`SetWindowPos(..., SWP_SHOWWINDOW)`).
/// Pass `force = true` on resume, initial show, Explorer restart, window recreation, or monitor
/// changes so the WebView2 surface is guaranteed to repaint and never stays blank.
pub fn sync_visible(app: &AppHandle, label: &str, hwnd: HWND, visible: bool, force: bool) {
    let raw_hwnd = hwnd.0 as isize;
    if raw_hwnd == 0 {
        return;
    }

    let Some(ticket) = ({
        let mut tracker = tracker_lock().lock().unwrap_or_else(|p| p.into_inner());
        tracker.request(label, raw_hwnd, visible, force)
    }) else {
        return;
    };

    let Some(window) = app.get_webview_window(label) else {
        forget(label);
        return;
    };

    let label_owned = label.to_string();
    let label_for_err = label_owned.clone();
    if let Err(e) = window.with_webview(move |platform_webview| {
        let target_hwnd = HWND(raw_hwnd as *mut std::ffi::c_void);
        let window_alive = unsafe { IsWindow(target_hwnd).as_bool() };
        let win32_visible = window_alive && unsafe { IsWindowVisible(target_hwnd).as_bool() };

        let decision = {
            let mut tracker = tracker_lock().lock().unwrap_or_else(|p| p.into_inner());
            tracker.decide_apply(&label_owned, ticket, window_alive, win32_visible)
        };

        let ApplyDecision::Set(effective) = decision else {
            return;
        };

        let res = unsafe { platform_webview.controller().SetIsVisible(effective) };
        match res {
            Ok(()) => {
                let mut tracker = tracker_lock().lock().unwrap_or_else(|p| p.into_inner());
                tracker.record_applied(&label_owned, ticket, effective);
            }
            Err(err) => {
                logger::warn(format!(
                    "webview_visibility: SetIsVisible({effective}) failed for '{label_owned}' HWND {:#x}: {err}",
                    raw_hwnd as usize
                ));
            }
        }
    }) {
        logger::warn(format!(
            "webview_visibility: with_webview failed for '{label_for_err}' HWND {:#x}: {e}",
            raw_hwnd as usize
        ));
    }
}

/// Drops tracked visibility state when a window is destroyed or unregistered.
pub fn forget(label: &str) {
    let mut tracker = tracker_lock().lock().unwrap_or_else(|p| p.into_inner());
    tracker.forget(label);
}

#[cfg(test)]
mod tests {
    use super::{resolve_effective_visible, ApplyDecision, VisibilityTracker};

    #[test]
    fn tracker_deduplicates_applied_state_but_always_applies_first_forced_or_recreated() {
        let mut tracker = VisibilityTracker::default();

        // Null HWND is ignored.
        assert_eq!(tracker.request("bar-1", 0, true, true), None);

        // First sync for a window is always dispatched, even with force=false.
        let t1 = tracker
            .request("island", 0x100, false, false)
            .expect("initial hide must dispatch");
        assert_eq!(
            tracker.decide_apply("island", t1, true, false),
            ApplyDecision::Set(false)
        );
        tracker.record_applied("island", t1, false);

        // Redundant non-forced sync matching already-applied state is skipped.
        assert_eq!(tracker.request("island", 0x100, false, false), None);

        // Forced sync (e.g. Explorer restart / resume / monitor change) always dispatches.
        let t2 = tracker
            .request("island", 0x100, false, true)
            .expect("forced sync must dispatch");
        assert_eq!(
            tracker.decide_apply("island", t2, true, false),
            ApplyDecision::Set(false)
        );
        tracker.record_applied("island", t2, false);

        // Window recreation with a new HWND under the same label resets applied state.
        let t3 = tracker
            .request("island", 0x200, false, false)
            .expect("recreated HWND must dispatch");
        assert_eq!(
            tracker.decide_apply("island", t3, true, false),
            ApplyDecision::Set(false)
        );
        // Stale ticket from old HWND is skipped.
        assert_eq!(
            tracker.decide_apply("island", t2, true, false),
            ApplyDecision::Skip
        );
    }

    #[test]
    fn rapid_hide_then_show_skips_stale_hide_and_never_leaves_visible_window_blank() {
        let mut tracker = VisibilityTracker::default();

        // Hide queued, then show queued before the hide closure executes.
        let hide_ticket = tracker
            .request("bar-1", 0x100, false, true)
            .expect("hide ticket");
        let show_ticket = tracker
            .request("bar-1", 0x100, true, true)
            .expect("show ticket");

        // Stale hide closure must skip so it cannot blank the resumed window.
        assert_eq!(
            tracker.decide_apply("bar-1", hide_ticket, true, true),
            ApplyDecision::Skip
        );
        // Latest show closure applies true.
        assert_eq!(
            tracker.decide_apply("bar-1", show_ticket, true, true),
            ApplyDecision::Set(true)
        );
        tracker.record_applied("bar-1", show_ticket, true);

        // Even if a hide ticket is latest, if Win32 says the window is visible, never blank it.
        let stale_win32_hide = tracker
            .request("bar-1", 0x100, false, true)
            .expect("hide ticket");
        assert_eq!(
            tracker.decide_apply("bar-1", stale_win32_hide, true, true),
            ApplyDecision::Set(true)
        );

        assert!(resolve_effective_visible(true, true));
        assert!(resolve_effective_visible(true, false));
        assert!(resolve_effective_visible(false, true));
        assert!(!resolve_effective_visible(false, false));
    }

    #[test]
    fn failed_apply_is_retried_and_destroyed_or_forgotten_windows_are_skipped() {
        let mut tracker = VisibilityTracker::default();

        // If apply failed (record_applied not called), a non-forced retry still dispatches.
        let t1 = tracker
            .request("widgets-clock-1", 0x300, true, false)
            .expect("first show");
        assert_eq!(
            tracker.decide_apply("widgets-clock-1", t1, true, true),
            ApplyDecision::Set(true)
        );
        let t2 = tracker
            .request("widgets-clock-1", 0x300, true, false)
            .expect("retry after unapplied");
        assert_ne!(t1, t2);

        // Destroyed HWND drops tracking and skips.
        assert_eq!(
            tracker.decide_apply("widgets-clock-1", t2, false, false),
            ApplyDecision::Skip
        );
        assert!(tracker.entries.is_empty());

        // Forget cancels pending ticket.
        let t3 = tracker
            .request("widgets-notes-2", 0x400, true, false)
            .expect("show notes");
        tracker.forget("widgets-notes-2");
        assert_eq!(
            tracker.decide_apply("widgets-notes-2", t3, true, true),
            ApplyDecision::Skip
        );
    }
}
