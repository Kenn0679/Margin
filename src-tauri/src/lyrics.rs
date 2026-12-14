use std::cell::RefCell;
use std::collections::HashMap;

type Track = (String, String);
#[derive(Default)]
struct State {
    current: Option<Track>,
    cache: HashMap<Track, Option<String>>,
    pending: bool,
}

thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

pub fn refresh(media: &crate::media::MediaPayload) {
    if crate::island::tab_active() != Some(crate::ui::panel::PanelId::Music)
        || !crate::config::current_payload().config.island.lyrics
        || media.title.is_empty() || media.artist.is_empty()
    {
        return;
    }
    let track = (media.title.clone(), media.artist.clone());
    let request = STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        state.current = Some(track.clone());
        if state.pending || state.cache.contains_key(&track) {
            return false;
        }
        if state.cache.len() >= 64 {
            state.cache.clear();
        }
        state.pending = true;
        true
    });
    if !request {
        return;
    }
    let started = std::thread::Builder::new().name("margin-lyrics".into()).spawn(move || {
        let escape = |text: &str| {
            text.bytes().take(512).map(|byte| format!("%{byte:02X}")).collect::<String>()
        };
        let path = format!("/api/get-cached?track_name={}&artist_name={}", escape(&track.0), escape(&track.1));
        let lyrics = crate::weather::https_get("lrclib.net", &path, 128 * 1024, true).ok()
            .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
            .and_then(|data| data["syncedLyrics"].as_str().map(str::to_owned));
        let _ = crate::app::AppHandle.run_on_main_thread(move || {
            STATE.with(|slot| {
                let mut state = slot.borrow_mut();
                state.pending = false;
                state.cache.insert(track, lyrics);
            });
            crate::island::redraw_tab();
            refresh(&crate::media::current_native_snapshot().payload);
        });
    });
    if started.is_err() {
        STATE.with(|slot| slot.borrow_mut().pending = false);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lyric {
    /// Lyrics are turned off.
    Off,
    /// No answer yet, or the first line has not started.
    Waiting,
    Missing,
    /// The line being sung and the one after it.
    Lines(String, String),
}

fn lines_at(synced: &str, position_ms: u64) -> Lyric {
    let mut lines: Vec<(u64, &str)> = synced.lines().filter_map(|line| {
        let (time, text) = line.strip_prefix('[')?.split_once(']')?;
        let (minutes, seconds) = time.split_once(':')?;
        let timestamp = minutes.parse::<u64>().ok()?.saturating_mul(60_000)
            .saturating_add((seconds.parse::<f64>().ok()? * 1000.0) as u64);
        Some((timestamp, text.trim()))
    }).collect();
    lines.sort_by_key(|(timestamp, _)| *timestamp);
    if lines.is_empty() {
        return Lyric::Missing;
    }
    let next = lines.partition_point(|(timestamp, _)| *timestamp <= position_ms);
    match next.checked_sub(1) {
        Some(i) => Lyric::Lines(lines[i].1.to_owned(), lines.get(next).map_or(String::new(), |l| l.1.to_owned())),
        None => Lyric::Waiting,
    }
}

pub fn current(position_ms: u64) -> Lyric {
    if !crate::config::current_payload().config.island.lyrics {
        return Lyric::Off;
    }
    STATE.with(|slot| {
        let state = slot.borrow();
        match state.current.as_ref().and_then(|track| state.cache.get(track)) {
            Some(Some(synced)) => lines_at(synced, position_ms),
            // shortcut: a failed request also reads as "no lyrics" until the cache clears.
            Some(None) => Lyric::Missing,
            None => Lyric::Waiting,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{lines_at, Lyric};

    #[test]
    fn pairs_the_current_line_with_the_next() {
        let synced = "[00:01.00] one\n[00:03.00] two";
        assert_eq!(lines_at(synced, 500), Lyric::Waiting);
        assert_eq!(lines_at(synced, 2_000), Lyric::Lines("one".into(), "two".into()));
        assert_eq!(lines_at(synced, 4_000), Lyric::Lines("two".into(), String::new()));
        assert_eq!(lines_at("plain text", 0), Lyric::Missing);
    }
}
