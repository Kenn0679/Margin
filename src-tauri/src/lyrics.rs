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

pub fn current_line(position_ms: u64) -> Option<String> {
    if !crate::config::current_payload().config.island.lyrics {
        return None;
    }
    STATE.with(|slot| {
        let state = slot.borrow();
        let lyrics = state.cache.get(state.current.as_ref()?)?.as_deref()?;
        lyrics.lines().filter_map(|line| {
            let (time, text) = line.strip_prefix('[')?.split_once(']')?;
            let (minutes, seconds) = time.split_once(':')?;
            let timestamp = minutes.parse::<u64>().ok()?.saturating_mul(60_000)
                .saturating_add((seconds.parse::<f64>().ok()? * 1000.0) as u64);
            (timestamp <= position_ms).then_some((timestamp, text))
        }).max_by_key(|(timestamp, _)| *timestamp).map(|(_, text)| text.to_owned())
    })
}
