use std::cell::RefCell;
use std::path::PathBuf;
use serde::{Deserialize, Serialize};

pub const TIMER: usize = 0x4e15;
const WEEK: u64 = 604_800;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Reminder {
    pub title: String,
    pub due: u64,
    pub delivered: bool,
    #[serde(default)]
    event: Option<u64>,
}

thread_local! { static REMINDERS: RefCell<Option<Vec<Reminder>>> = const { RefCell::new(None) }; }

fn path() -> PathBuf { crate::config::config_dir().join("reminders.json") }
pub fn active() -> bool {
    crate::config::current_payload().config.island.tabs.contains(&crate::ui::panel::PanelId::Calendar)
}

pub fn summarize(raw: &str, now: u64) -> Option<(String, u64)> {
    let raw = raw.trim();
    if let Some((title, interval)) = raw.rsplit_once(" in ") {
        let (count, units) = interval.split_once(' ')?;
        let count = count.parse::<u64>().ok()?;
        let unit = match units.trim_end_matches('s') { "min" | "minute" => 60, "hour" => 3600, "day" => 86_400, _ => return None };
        return Some((title.trim().to_owned(), now.checked_add(count.checked_mul(unit)?)?));
    }
    let (task, clock) = raw.rsplit_once(char::is_whitespace)?;
    let clock = clock.to_ascii_lowercase();
    let days = now / 86_400;
    let (title, day) = crate::date_input::todo_due(task, days);
    let (clock, period) = clock.strip_suffix("am").map(|n| (n, Some(false)))
        .or_else(|| clock.strip_suffix("pm").map(|n| (n, Some(true)))).unwrap_or((&clock, None));
    if period.is_none() && !clock.contains(':') { return None; }
    let (hour, minute) = clock.split_once(':').unwrap_or((clock, "0"));
    let mut hour = hour.parse::<u64>().ok()?;
    let minute = minute.parse::<u64>().ok()?;
    if minute >= 60 || hour >= 24 || (period.is_some() && !(1..=12).contains(&hour)) { return None; }
    if let Some(pm) = period { hour = hour % 12 + if pm { 12 } else { 0 }; }
    let mut due = day.unwrap_or(days) * 86_400 + hour * 3600 + minute * 60;
    if due < now && day.is_none() { due += 86_400; }
    Some((title.to_owned(), due))
}

/// The moment a line is read from: a picked later day, unless the line names its own.
fn read_from(raw: &str, now: u64, picked: Option<u64>) -> u64 {
    let own_day = raw.contains(" in ") || raw.split_whitespace().any(|word| {
        ["today", "tomorrow", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"]
            .contains(&word.to_ascii_lowercase().as_str())
    });
    match picked {
        Some(day) if !own_day && day > now / 86_400 => day * 86_400,
        _ => now,
    }
}

pub fn remove(due: u64, title: &str) -> Result<(), String> {
    REMINDERS.with(|list| {
        let mut list = list.borrow_mut();
        let list = list.as_mut().ok_or("Reminders are disabled")?;
        let Some(index) = list.iter().position(|r| r.event.is_none() && r.due == due && r.title == title) else {
            return Ok(());
        };
        let removed = list.remove(index);
        if let Err(error) = crate::kept::save(&path(), &list) {
            list.insert(index, removed);
            return Err(error);
        }
        Ok(())
    })?;
    poll();
    Ok(())
}

pub fn add(raw: &str, picked: Option<u64>) -> Result<(), String> {
    let now = crate::date_input::local_seconds();
    let (title, due) = summarize(raw, read_from(raw, now, picked)).ok_or("Use a time like tomorrow 9:30 or in 5 min")?;
    let title = crate::notes::sanitize_note_text(&title);
    if title.is_empty() || due < now { return Err("Choose a future time and a title".into()); }
    REMINDERS.with(|list| {
        let mut list = list.borrow_mut();
        let list = list.as_mut().ok_or("Reminders are disabled")?;
        if list.len() >= 512 { return Err("Reminder limit reached".into()); }
        list.push(Reminder { title, due, delivered: false, event: None });
        if let Err(error) = crate::kept::save(&path(), &list) {
            list.pop();
            return Err(error);
        }
        Ok(())
    })?;
    poll();
    Ok(())
}

pub fn items() -> Vec<Reminder> {
    REMINDERS.with(|s| s.borrow().clone().unwrap_or_default().into_iter().filter(|r| r.event.is_none()).collect())
}

pub fn configure() {
    if active() {
        REMINDERS.with(|s| {
            let mut s = s.borrow_mut();
            if s.is_none() { *s = Some(crate::kept::load(&path()).unwrap_or_default()); }
        });
        refresh_feed_alerts();
    } else {
        REMINDERS.with(|s| *s.borrow_mut() = None);
        disarm();
    }
}

pub fn refresh_feed_alerts() {
    if !active() { return; }
    let alerts = crate::config::current_payload().config.island.calendar_alerts;
    let now = crate::date_input::local_seconds();
    let events = if alerts { crate::calendar::cached_events() } else { Vec::new() };
    REMINDERS.with(|s| {
        let mut s = s.borrow_mut();
        let Some(list) = s.as_mut() else { return };
        list.retain(|r| r.event.is_none() || r.delivered);
        for event in events.into_iter().filter(|event| !event.all_day && event.start > now).take(200) {
            let duplicate = list.iter().any(|old| old.event == Some(event.start) && old.title == event.title);
            if !duplicate {
                list.push(Reminder { title: event.title, due: event.start.saturating_sub(600),
                    delivered: false, event: Some(event.start) });
            }
        }
    });
    poll();
}

fn disarm() {
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::KillTimer(crate::app::dispatcher_window(), TIMER) };
}

pub fn poll() {
    disarm();
    let now = crate::date_input::local_seconds();
    let fullscreen = crate::appbar::primary_is_fullscreen() && crate::overlay::target().is_none();
    let (next, notices) = REMINDERS.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(list) = slot.as_mut() else { return (None, Vec::new()) };
        let mut changed = false;
        list.retain(|time| {
            let keep = time.due.saturating_add(WEEK) >= now;
            changed |= !keep;
            keep
        });
        let mut notices = Vec::new();
        for item in list.iter_mut().filter(|r| !r.delivered && r.due <= now && !fullscreen) {
            item.delivered = true;
            changed = true;
            notices.push(item.title.clone());
        }
        if changed {
            let _ = crate::kept::save(&path(), &list);
        }
        let next = list.iter().filter(|item| !item.delivered && item.due > now).map(|item| item.due).min();
        (next, notices)
    });
    if !notices.is_empty() {
        let title = if notices.len() == 1 { notices[0].clone() } else { format!("{} reminders due", notices.len()) };
        crate::island::announce(title);
    }
    if let Some(next) = next {
        let ms = (next.saturating_sub(now).saturating_mul(1000)).clamp(1, 2_147_483_647) as u32;
        unsafe { windows::Win32::UI::WindowsAndMessaging::SetTimer(crate::app::dispatcher_window(), TIMER, ms, None); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_due_times_and_rejects_invalid_clock_values() {
        assert_eq!(summarize("tea in 5 min", 12_000), Some(("tea".into(), 12_300)));
        assert_eq!(summarize("dentist tomorrow 9:30", 0), Some(("dentist".into(), 120_600)));
        assert!(summarize("call mum 28:30", 0).is_none());
        assert_eq!(read_from("tea 9:30", 100, Some(3)), 3 * 86_400);
        assert_eq!(read_from("tea tomorrow 9:30", 100, Some(3)), 100);
    }
}
