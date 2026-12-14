//! Read-only iCalendar projection. Retains local civil timestamps for the Island.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Event {
    pub title: String,
    pub start: u64,
    pub all_day: bool,
}

fn epoch(raw: &str) -> Option<u64> {
    if raw.len() < 8 || !raw.is_ascii() { return None; }
    let number = |from, to| raw.get(from..to)?.parse::<u16>().ok();
    crate::date_input::from_parts(number(0,4)?, number(4,6)?, number(6,8)?,
        number(9,11).unwrap_or(0), number(11,13).unwrap_or(0))
}

fn local_timestamp(raw: &str, time_zone: Option<&str>) -> Option<u64> {
    let utc = raw.ends_with('Z');
    let mut result = epoch(raw)?;
    if utc {
        use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx};
        let ticks = result.checked_mul(10_000_000)?;
        let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let mut date = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        let mut output = FILETIME::default();
        unsafe {
            FileTimeToSystemTime(&file, &mut date).ok()?;
            SystemTimeToTzSpecificLocalTimeEx(None, &date, &mut local).ok()?;
            SystemTimeToFileTime(&local, &mut output).ok()?;
        }
        result = ((u64::from(output.dwHighDateTime) << 32) | u64::from(output.dwLowDateTime)) / 10_000_000;
    } else if time_zone.is_some_and(|zone| !matches!(zone, "local" | "floating")) {
        result = crate::calendar::convert_timezone(result, time_zone?)?;
    }
    Some(result)
}

pub fn parse(raw: &str, from: u64, through: u64) -> Result<Vec<Event>, String> {
    if !raw.trim_start_matches('﻿').starts_with("BEGIN:VCALENDAR") {
        return Err("The link did not return an iCalendar feed".into());
    }
    let mut lines: Vec<String> = Vec::new();
    for line in raw.lines() {
        if line.starts_with([' ', '\t']) {
            if let Some(previous) = lines.last_mut() {
                previous.push_str(&line[1..]);
            }
        } else {
            lines.push(line.to_owned());
        }
    }
    let mut events = Vec::new();
    let mut current = None;
    for line in &lines {
        if line == "BEGIN:VEVENT" {
            current = Some((None, String::new(), false, ""));
            continue;
        }
        let Some((start, title, all_day, rule)) = current.as_mut() else { continue };
        if line == "END:VEVENT" {
            if let Some(start) = *start {
                project(&mut events, Event { start, title: if title.is_empty() { "Event".into() } else { title.clone() },
                    all_day: *all_day }, rule, from, through);
            }
            current = None;
            if events.len() >= 512 { break; }
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key == "SUMMARY" {
                *title = value.replace("\\,", ",").replace("\\n", " ").chars().take(200).collect();
            } else if key == "RRULE" {
                *rule = value;
            } else if key.split(';').next() == Some("DTSTART") {
                *all_day = value.len() == 8;
                let zone = key.split(';').find_map(|parameter| parameter.strip_prefix("TZID="));
                *start = local_timestamp(value, zone);
            }
        }
    }
    events.sort_by_key(|event| event.start);
    Ok(events)
}

fn project(out: &mut Vec<Event>, event: Event, rule: &str, from: u64, through: u64) {
    let param = |name| rule.split(';').filter_map(|part| part.split_once('='))
        .find(|(key, _)| *key == name).map(|(_, value)| value);
    let step: u64 = match param("FREQ") {
        Some("DAILY") => 86_400,
        Some("WEEKLY") => 604_800,
        _ => 0,
    };
    let step = step.saturating_mul(param("INTERVAL").and_then(|n| n.parse().ok()).unwrap_or(1).max(1));
    let until = param("UNTIL").and_then(epoch).unwrap_or(through).min(through);
    let count = param("COUNT").and_then(|n| n.parse::<u64>().ok()).unwrap_or(u64::MAX);
    if step == 0 {
        if (from..=until).contains(&event.start) {
            out.push(event);
        }
        return;
    }
    let mut index = from.saturating_sub(event.start).div_ceil(step);
    while index < count && out.len() < 512 {
        let start = event.start.saturating_add(index.saturating_mul(step));
        if start > until { break; }
        out.push(Event { start, ..event.clone() });
        index += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projects_a_finite_series_and_unfolds_its_title() {
        let raw = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20261214\r\nSUMMARY:Team\r\n  lunch\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let events = parse(raw, 0, u64::MAX).unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].title, "Team lunch");
        assert_eq!(events[2].start - events[0].start, 172_800);
        assert!(events[0].all_day);
    }
}
