use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, KillTimer, SetTimer};

pub const TIMER: usize = 0x4e19;
type Totals = BTreeMap<u64, BTreeMap<String, u32>>;

#[derive(Default)]
struct State {
    totals: Totals,
    remainder: BTreeMap<(u64, String), u32>,
    active: Option<(String, u64)>,
    locked: bool,
}
thread_local! { static STATE: RefCell<Option<State>> = const { RefCell::new(None) }; }

fn path() -> PathBuf { crate::config::config_dir().join("screentime.json") }

fn app_name(hwnd: HWND) -> Option<String> {
    if hwnd.is_invalid() || crate::active_window::is_desktop_or_shell_surface(&crate::active_window::window_class_name(hwnd)) { return None; }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)); }
    if pid == 0 || pid == std::process::id() { return None; }
    let stem = crate::active_window::process_stem(pid);
    (!stem.is_empty()).then_some(stem)
}

/// True when a whole minute was added, i.e. the saved totals changed.
fn add(state: &mut State, name: &str, mut start: u64, end: u64) -> bool {
    let mut changed = false;
    while start < end {
        let day = start / 86_400;
        let next = end.min((day + 1) * 86_400);
        let seconds = state.remainder.entry((day, name.to_owned())).or_default();
        *seconds += (next - start) as u32;
        if *seconds >= 60 {
            let minutes = state.totals.entry(day).or_default().entry(name.to_owned()).or_default();
            *minutes = minutes.saturating_add(*seconds / 60);
            *seconds %= 60;
            changed = true;
        }
        start = next;
    }
    changed
}

fn retain(totals: &mut Totals, day: u64) {
    totals.retain(|&date, _| (day.saturating_sub(13)..=day).contains(&date));
}

pub fn foreground(hwnd: HWND) {
    if !STATE.with(|s| s.borrow().is_some()) { return; }
    let now = crate::date_input::local_seconds();
    let app = app_name(hwnd);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(s) = s.as_mut() else { return };
        let mut changed = match s.active.take() {
            Some((current, started)) => add(s, &current, started, now.min(started + 65)),
            None => false,
        };
        if !s.locked { s.active = app.map(|name| (name, now)); }
        let day = now / 86_400;
        let days = s.totals.len();
        retain(&mut s.totals, day);
        changed |= s.totals.len() != days;
        s.remainder.retain(|(date, _), _| *date >= day.saturating_sub(13));
        if changed { let _ = crate::kept::save(&path(), &s.totals); }
    });
    if crate::island::tab_active() == Some(crate::ui::panel::PanelId::ScreenTime) {
        crate::island::redraw_tab();
    }
}

pub fn configure() {
    let wanted = crate::config::current_payload().config.island.tabs.contains(&crate::ui::panel::PanelId::ScreenTime);
    let active = STATE.with(|s| s.borrow().is_some());
    if active == wanted { return; }
    let hwnd = crate::app::dispatcher_window();
    if wanted {
        STATE.with(|s| *s.borrow_mut() = Some(State { totals: crate::kept::load(&path()).unwrap_or_default(), ..State::default() }));
        unsafe { SetTimer(hwnd, TIMER, 60_000, None); }
        tick();
    } else {
        shutdown();
    }
}

pub fn shutdown() {
    foreground(HWND::default());
    let _ = unsafe { KillTimer(crate::app::dispatcher_window(), TIMER) };
    STATE.with(|s| *s.borrow_mut() = None);
}

pub fn session(locked: bool) {
    foreground(HWND::default());
    STATE.with(|s| { if let Some(s) = s.borrow_mut().as_mut() { s.locked = locked; } });
    if !locked { tick(); }
}
pub fn tick() { foreground(unsafe { GetForegroundWindow() }); }

pub fn rows(week: bool) -> Vec<(String, u32)> {
    let today = crate::date_input::today();
    let start = today.saturating_sub(if week { 6 } else { 0 });
    let mut counts = BTreeMap::<String, u32>::new();
    STATE.with(|s| if let Some(s) = s.borrow().as_ref() {
        for (_, totals) in s.totals.range(start..=today) {
            for (app, minutes) in totals { *counts.entry(app.clone()).or_default() += minutes; }
        }
    });
    let mut rows: Vec<_> = counts.into_iter().collect();
    rows.sort_by_key(|(_, minutes)| std::cmp::Reverse(*minutes));
    rows
}

/// Minutes counted on each of the last seven days, today last.
pub fn days() -> [u32; 7] {
    let today = crate::date_input::today();
    STATE.with(|s| std::array::from_fn(|i| {
        let day = today.saturating_sub(6 - i as u64);
        s.borrow().as_ref().and_then(|s| s.totals.get(&day)).map_or(0, |apps| apps.values().sum())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn splits_at_midnight_and_caps_retention() {
        let mut state = State::default();
        add(&mut state, "App", 86_340, 86_460);
        assert_eq!(state.totals[&0]["App"], 1);
        assert_eq!(state.totals[&1]["App"], 1);
        retain(&mut state.totals, 14);
        assert!(!state.totals.contains_key(&0));
        assert!(state.totals.contains_key(&1));
    }
}
