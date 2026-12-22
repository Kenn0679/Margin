use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

use crate::ics::Event;

pub const TIMER: usize = 0x4e14;
const MAX_FEED: usize = 2 * 1024 * 1024;
const REFRESH: u64 = 1800;

#[derive(Deserialize, Serialize, Clone, Default)]
struct Feed {
    url: String,
    fetched: u64,
    events: Vec<Event>,
}

#[derive(Default)]
struct State {
    generation: u64,
    feeds: Option<Vec<Feed>>,
    candidate: Option<Feed>,
    busy: bool,
    message: String,
    attempted: std::collections::HashMap<String, u64>,
}
thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

fn path() -> PathBuf { crate::config::config_dir().join("calendars.json") }
pub fn events() -> Vec<Event> {
    STATE.with(|s| s.borrow().feeds.as_deref().unwrap_or_default().iter().flat_map(|feed| feed.events.iter().cloned()).collect())
}
pub fn status() -> (String, bool) {
    STATE.with(|s| {
        let s = s.borrow();
        (s.message.clone(), s.candidate.is_some())
    })
}
pub fn has_error() -> bool {
    STATE.with(|s| s.borrow().feeds.is_none() && !s.borrow().message.is_empty())
}

pub fn open() {
    let loaded = crate::dpapi::load(&path(), 16 * 1024 * 1024);
    STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        state.generation = state.generation.wrapping_add(1);
        state.busy = false;
        state.candidate = None;
        match loaded {
            Ok(feeds) => {
                state.feeds = Some(feeds);
                state.message.clear();
            }
            Err(message) => {
                crate::logger::warn(format!("calendar: {message}"));
                state.feeds = None;
                state.message = message;
            }
        }
    });
    poll();
}

pub fn close() {
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::KillTimer(crate::app::dispatcher_window(), TIMER) };
    STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        state.generation = state.generation.wrapping_add(1);
        state.candidate = None;
        state.busy = false;
        state.feeds = None;
        state.message.clear();
    });
}

fn endpoint(url: &str) -> Option<(&str, &str)> {
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    if host.is_empty() || !host.contains('.') || url.contains(['#', '\\']) || url.len() > 4096
        || !host.bytes().all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c))
        || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    Some((host, path))
}

fn fetch(url: String) -> Result<Feed, String> {
    let (host, path) = endpoint(&url).ok_or("Paste a complete HTTPS calendar URL")?;
    let bytes = crate::weather::https_get(host, &format!("/{path}"), MAX_FEED, true)
        .map_err(|_| "Calendar could not be downloaded")?;
    let raw = std::str::from_utf8(&bytes).map_err(|_| "Calendar is not valid UTF-8")?;
    let now = crate::date_input::local_seconds();
    let events = crate::ics::parse(raw, now.saturating_sub(31 * 86_400), now + 90 * 86_400)?;
    Ok(Feed { url, fetched: now, events })
}

pub fn validate(url: String) { request(url.trim().to_owned(), true); }

fn request(url: String, validation: bool) {
    if endpoint(&url).is_none() {
        STATE.with(|s| s.borrow_mut().message = "Paste a complete HTTPS calendar URL".into());
        crate::island::redraw_tab();
        return;
    }
    let generation = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.busy { return None; }
        s.busy = true;
        s.message = "Checking calendar…".into();
        Some(s.generation)
    });
    let Some(generation) = generation else { return };
    let started = std::thread::Builder::new().name("margin-calendar".into()).spawn(move || {
        let result = fetch(url);
        let _ = crate::app::AppHandle.run_on_main_thread(move || {
            let current = STATE.with(|s| {
                let mut s = s.borrow_mut();
                if s.generation != generation {
                    return false;
                }
                s.busy = false;
                match result {
                    Ok(feed) if validation => {
                        s.message = format!("{} events in range", feed.events.len());
                        s.candidate = Some(feed);
                    }
                    Ok(feed) => {
                        s.message = if replace_feed_at(&path(), &mut s.feeds, feed).is_ok() {
                            "Calendar refreshed".into()
                        } else {
                            "Could not save calendar".into()
                        };
                    }
                    Err(message) => s.message = message,
                }
                true
            });
            if !current {
                return;
            }
            crate::reminders::refresh_feed_alerts();
            crate::island::redraw_tab();
            if !validation { poll(); }
        });
    });
    if started.is_err() {
        STATE.with(|s| { let mut s = s.borrow_mut(); s.busy = false; s.message = "Calendar is unavailable".into(); });
    }
}

fn replace_feed_at(path: &Path, feeds: &mut Option<Vec<Feed>>, entry: Feed) -> Result<(), String> {
    let list = feeds.as_mut().ok_or_else(|| "Existing calendars could not be read".to_owned())?;
    let mut next = list.clone();
    if let Some(old) = next.iter_mut().find(|feed| feed.url == entry.url) {
        *old = entry;
    } else if next.len() < 8 {
        next.push(entry);
    } else {
        return Err("Calendar limit reached".into());
    }
    crate::dpapi::save(path, &next)?;
    *list = next;
    Ok(())
}

pub fn save_candidate() {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(feed) = s.candidate.take() {
            s.message = match replace_feed_at(&path(), &mut s.feeds, feed) {
                Ok(()) => "Calendar saved".into(),
                Err(error) => error,
            };
        }
    });
    crate::reminders::refresh_feed_alerts();
}

pub fn poll() {
    if crate::island::tab_active() != Some(crate::ui::panel::PanelId::Calendar) { return; }
    let now = crate::date_input::local_seconds();
    let refresh = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.busy { return None; }
        let url = next_stale(s.feeds.as_deref().unwrap_or_default().iter().map(|f| (f.url.as_str(), f.fetched)), &s.attempted, now)?.to_owned();
        s.attempted.insert(url.clone(), now);
        Some(url)
    });
    if let Some(url) = refresh {
        request(url, false);
    }
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetTimer(crate::app::dispatcher_window(), TIMER, (REFRESH * 1000) as u32, None);
    }
}

/// The feed tried longest ago that is due. Attempts count, so a failing feed waits its turn.
fn next_stale<'a>(
    feeds: impl Iterator<Item = (&'a str, u64)>,
    attempted: &std::collections::HashMap<String, u64>,
    now: u64,
) -> Option<&'a str> {
    feeds
        .map(|(url, fetched)| (url, fetched.max(attempted.get(url).copied().unwrap_or(0))))
        .min_by_key(|&(_, last)| last)
        .filter(|&(_, last)| now.saturating_sub(last) >= REFRESH)
        .map(|(url, _)| url)
}

fn cached_events_at(path: &Path) -> Result<Vec<Event>, String> {
    let feeds = crate::dpapi::load::<Vec<Feed>>(path, 16 * 1024 * 1024)?;
    Ok(feeds.into_iter().flat_map(|feed| feed.events).collect())
}

pub fn cached_events() -> Result<Vec<Event>, String> {
    cached_events_at(&path())
}

pub fn convert_timezone(seconds: u64, zone: &str) -> Option<u64> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation,
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx, TzSpecificLocalTimeToSystemTimeEx};
    let windows_zone = match zone {
        "UTC" | "Etc/UTC" => "UTC",
        "America/New_York" => "Eastern Standard Time",
        "America/Chicago" => "Central Standard Time",
        "America/Denver" => "Mountain Standard Time",
        "America/Los_Angeles" => "Pacific Standard Time",
        "Europe/London" => "GMT Standard Time",
        "Europe/Berlin" => "W. Europe Standard Time",
        "Europe/Paris" => "Romance Standard Time",
        "Asia/Bangkok" | "Asia/Ho_Chi_Minh" => "SE Asia Standard Time",
        "Asia/Tokyo" => "Tokyo Standard Time",
        "Asia/Shanghai" => "China Standard Time",
        other => other,
    };
    thread_local! {
        static ZONES: RefCell<std::collections::HashMap<String, Option<DYNAMIC_TIME_ZONE_INFORMATION>>> =
            RefCell::new(std::collections::HashMap::new());
    }
    let find = || (0..1024).map_while(|index| {
        let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
        let result = unsafe { EnumDynamicTimeZoneInformation(index, &mut info) };
        (result != ERROR_NO_MORE_ITEMS.0 && result == ERROR_SUCCESS.0).then_some(info)
    }).find(|info| {
        let length = info.TimeZoneKeyName.iter().position(|c| *c == 0).unwrap_or(info.TimeZoneKeyName.len());
        String::from_utf16_lossy(&info.TimeZoneKeyName[..length]) == windows_zone
    });
    let info = ZONES.with(|zones| *zones.borrow_mut().entry(windows_zone.to_owned()).or_insert_with(find))?;
    let ticks = seconds.checked_mul(10_000_000)?;
    let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut source = SYSTEMTIME::default();
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    let mut output = FILETIME::default();
    unsafe {
        FileTimeToSystemTime(&file, &mut source).ok()?;
        TzSpecificLocalTimeToSystemTimeEx(Some(&info), &source, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTimeEx(None, &utc, &mut local).ok()?;
        SystemTimeToFileTime(&local, &mut output).ok()?;
    }
    Some(((u64::from(output.dwHighDateTime) << 32) | u64::from(output.dwLowDateTime)) / 10_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_secret_feed_destinations_without_logging_them() {
        assert_eq!(endpoint("https://calendar.example/feed?token=private"), Some(("calendar.example", "feed?token=private")));
        assert!(endpoint("http://calendar.example/feed").is_none());
        assert!(endpoint("https://calendar.example@other.example/feed").is_none());
        assert!(endpoint("https://calendar.example/feed#part").is_none());
    }

    #[test]
    fn locked_calendars_block_save_candidate_and_preserve_existing_feeds() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("margin-calendar-a1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("calendars.json");
        let existing = vec![Feed { url: "https://old.example/a.ics".into(), fetched: 100, events: Vec::new() }];
        crate::dpapi::save(&file, &existing).unwrap();

        let lock = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&file).unwrap();
        assert!(crate::dpapi::load::<Vec<Feed>>(&file, 16 * 1024 * 1024).is_err());
        assert!(cached_events_at(&file).is_err());
        drop(lock);

        let mut unloaded = None;
        let new_feed = Feed { url: "https://new.example/b.ics".into(), fetched: 200, events: Vec::new() };
        assert!(replace_feed_at(&file, &mut unloaded, new_feed).is_err());

        let reloaded: Vec<Feed> = crate::dpapi::load(&file, 16 * 1024 * 1024).unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].url, "https://old.example/a.ics");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod refresh_order_tests {
    use super::*;

    #[test]
    fn a_failed_attempt_lets_the_next_feed_refresh() {
        let feeds = [("dead", 0), ("good", 10)];
        let mut attempted = std::collections::HashMap::new();
        let now = REFRESH * 2;
        assert_eq!(next_stale(feeds.into_iter(), &attempted, now), Some("dead"));
        attempted.insert("dead".to_owned(), now);
        assert_eq!(next_stale(feeds.into_iter(), &attempted, now), Some("good"));
    }
}
