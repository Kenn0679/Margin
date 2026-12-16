use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

type Track = (String, String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedLine {
    pub timestamp_ms: u64,
    pub text: String,
}

#[derive(Default)]
struct State {
    current: Option<Track>,
    cache: HashMap<Track, Option<Arc<Vec<SyncedLine>>>>,
    pending: bool,
}

thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

pub fn refresh(media: &crate::media::MediaPayload) {
    if crate::island::tab_active() != Some(crate::ui::panel::PanelId::Music)
        || !crate::config::current_payload().config.island.lyrics
        || media.title.is_empty()
    {
        return;
    }
    let track = (media.title.clone(), media.artist.clone());
    let duration_ms = media.duration_ms;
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
        let lyrics = fetch(&track.0, &track.1, duration_ms)
            .map(|raw| parse_synced(&raw))
            .filter(|lines| !lines.is_empty())
            .map(Arc::new);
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

/// The song and artist behind a video title such as "Artist - Song (Official Video)".
// Adapted from PixelPerch (MIT, (c) Rover1218)
fn clean_terms(title: &str, artist: &str) -> Track {
    const NOISE: [&str; 6] = ["official", "lyric", "video", "audio", "visualizer", "mv"];
    let mut song = title.split(" | ").next().unwrap_or(title).to_owned();
    for (open, close) in [('(', ')'), ('[', ']')] {
        let mut from = 0;
        while let Some(start) = song[from..].find(open).map(|i| from + i) {
            let Some(end) = song[start..].find(close).map(|i| start + i) else { break };
            let inside = song[start + 1..end].to_lowercase();
            if inside.split_whitespace().any(|word| NOISE.iter().any(|noise| word.starts_with(noise))) {
                song.replace_range(start..=end, "");
                from = start;
            } else {
                from = end + 1;
            }
        }
    }
    let mut artist = artist.trim().trim_end_matches(" - Topic").to_owned();
    if artist.to_ascii_lowercase().ends_with("vevo") {
        artist.truncate(artist.len() - 4);
    }
    for separator in [" - ", " \u{2013} ", " \u{2014} "] {
        if let Some((left, right)) = song.split_once(separator) {
            artist = left.to_owned();
            song = right.to_owned();
            break;
        }
    }
    (song.trim().to_owned(), artist.trim().to_owned())
}

/// The synced text of the search hit whose length is nearest the track's.
fn pick(hits: &[serde_json::Value], duration_ms: u64) -> Option<String> {
    let wanted = duration_ms as f64 / 1000.0;
    let gap = |hit: &serde_json::Value| {
        if duration_ms == 0 { 0.0 } else { (hit["duration"].as_f64().unwrap_or(0.0) - wanted).abs() }
    };
    hits.iter()
        .filter(|hit| hit["syncedLyrics"].as_str().is_some_and(|text| !text.is_empty()))
        .min_by(|a, b| gap(a).total_cmp(&gap(b)))
        .and_then(|hit| hit["syncedLyrics"].as_str().map(str::to_owned))
}

/// Asks LRCLIB's search: its exact lookups answer 404 without an album and a length.
fn fetch(title: &str, artist: &str, duration_ms: u64) -> Option<String> {
    let escape = |text: &str| text.bytes().take(512).map(|byte| format!("%{byte:02X}")).collect::<String>();
    let search = |title: &str, artist: &str| {
        let mut path = format!("/api/search?track_name={}", escape(title));
        if !artist.is_empty() {
            path.push_str(&format!("&artist_name={}", escape(artist)));
        }
        let data = crate::weather::https_get("lrclib.net", &path, 2 * 1024 * 1024, false).ok()?;
        pick(&serde_json::from_slice::<Vec<serde_json::Value>>(&data).ok()?, duration_ms)
    };
    search(title, artist).or_else(|| {
        let (song, singer) = clean_terms(title, artist);
        ((song.as_str(), singer.as_str()) != (title, artist) && !song.is_empty())
            .then(|| search(&song, &singer))?
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricWindow {
    /// Stable hash of `(title, artist)` so track changes snap immediately.
    pub track_id: u64,
    /// 0-based index of the active line (`None` before the first timestamp).
    pub index: Option<usize>,
    /// Two lines before `current` (exits the top edge during a 1-line upward scroll).
    pub prev2: String,
    /// Line immediately before `current` (shown dimmed above `current`).
    pub prev: String,
    /// Active line being sung.
    pub current: String,
    /// Next upcoming line (shown dimmed below `current`).
    pub next: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lyric {
    /// Lyrics are turned off.
    Off,
    /// No answer yet.
    Waiting,
    Missing,
    /// Synced lyric window around the current playback timestamp.
    Lines(LyricWindow),
}

pub fn parse_synced(synced: &str) -> Vec<SyncedLine> {
    let mut lines: Vec<SyncedLine> = synced.lines().filter_map(|line| {
        let (time, text) = line.strip_prefix('[')?.split_once(']')?;
        let (minutes, seconds) = time.split_once(':')?;
        let timestamp_ms = minutes.parse::<u64>().ok()?.saturating_mul(60_000)
            .saturating_add((seconds.parse::<f64>().ok()? * 1000.0) as u64);
        Some(SyncedLine { timestamp_ms, text: text.trim().to_owned() })
    }).collect();
    lines.sort_by_key(|line| line.timestamp_ms);
    lines
}

fn track_hash(track: &Track) -> u64 {
    let mut h = DefaultHasher::new();
    track.hash(&mut h);
    h.finish()
}

pub fn window_at(lines: &[SyncedLine], track_id: u64, position_ms: u64) -> Lyric {
    if lines.is_empty() {
        return Lyric::Missing;
    }
    let next_idx = lines.partition_point(|line| line.timestamp_ms <= position_ms);
    let get = |idx: Option<usize>| idx.and_then(|i| lines.get(i)).map_or_else(String::new, |l| l.text.clone());
    match next_idx.checked_sub(1) {
        Some(i) => Lyric::Lines(LyricWindow {
            track_id,
            index: Some(i),
            prev2: get(i.checked_sub(2)),
            prev: get(i.checked_sub(1)),
            current: lines[i].text.clone(),
            next: get(Some(next_idx)),
        }),
        // Before the first line: show what is coming in the next slot.
        None => Lyric::Lines(LyricWindow {
            track_id,
            index: None,
            prev2: String::new(),
            prev: String::new(),
            current: String::new(),
            next: lines[0].text.clone(),
        }),
    }
}

pub fn current(position_ms: u64) -> Lyric {
    if !crate::config::current_payload().config.island.lyrics {
        return Lyric::Off;
    }
    STATE.with(|slot| {
        let state = slot.borrow();
        let Some(track) = state.current.as_ref() else {
            return Lyric::Waiting;
        };
        match state.cache.get(track) {
            Some(Some(lines)) => window_at(lines, track_hash(track), position_ms),
            // shortcut: a failed request also reads as "no lyrics" until the cache clears.
            Some(None) => Lyric::Missing,
            None => Lyric::Waiting,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{clean_terms, parse_synced, pick, window_at, Lyric, LyricWindow};

    #[test]
    fn builds_three_line_window_with_prev2_around_timestamp() {
        let lines = parse_synced("[00:01.00] one\n[00:03.00] two\n[00:05.00] three\n[00:07.00] four");
        assert_eq!(
            window_at(&lines, 7, 500),
            Lyric::Lines(LyricWindow {
                track_id: 7,
                index: None,
                prev2: String::new(),
                prev: String::new(),
                current: String::new(),
                next: "one".into(),
            })
        );
        assert_eq!(
            window_at(&lines, 7, 2_000),
            Lyric::Lines(LyricWindow {
                track_id: 7,
                index: Some(0),
                prev2: String::new(),
                prev: String::new(),
                current: "one".into(),
                next: "two".into(),
            })
        );
        assert_eq!(
            window_at(&lines, 7, 6_000),
            Lyric::Lines(LyricWindow {
                track_id: 7,
                index: Some(2),
                prev2: "one".into(),
                prev: "two".into(),
                current: "three".into(),
                next: "four".into(),
            })
        );
        assert_eq!(window_at(&parse_synced("plain text"), 7, 0), Lyric::Missing);
    }

    #[test]
    fn cleans_video_titles_and_picks_the_nearest_length() {
        assert_eq!(clean_terms("Ariana Grande - 7 rings (Official Video)", "ArianaGrandeVevo"), ("7 rings".into(), "Ariana Grande".into()));
        assert_eq!(clean_terms("Hello (From the Vault) [Official Audio]", "Adele - Topic"), ("Hello (From the Vault)".into(), "Adele".into()));
        let hits: Vec<serde_json::Value> = serde_json::from_str(
            r#"[{"duration":263,"syncedLyrics":"long"},{"duration":200,"syncedLyrics":null},{"duration":201,"syncedLyrics":"near"}]"#).unwrap();
        assert_eq!(pick(&hits, 200_000), Some("near".into()));
    }
}
