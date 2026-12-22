use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use serde_json::Value;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
use crate::config::{WallpaperConfig, WallpaperMode, WallpaperSection, WallpaperSource};
use super::cache;

pub(crate) const TIMER: usize = 0x4e20;
thread_local! {
    static PENDING: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}

fn selected(config: &WallpaperConfig) -> Option<(WallpaperSource, WallpaperSection)> {
    if config.mode != WallpaperMode::Static || config.source == WallpaperSource::Local { return None; }
    Some((config.source, if config.source == WallpaperSource::Wallhaven { config.section } else { WallpaperSection::Daily }))
}

pub fn current(display: &str, config: &WallpaperConfig) -> Option<PathBuf> {
    let (source, section) = selected(config)?;
    cache::load(display, source, section).ok().and_then(|record| cache::current(&record))
        .or_else(|| cache::load("", source, section).ok().and_then(|record| cache::current(&record)))
}

/// Fill the cache before committing a newly selected online source or section.
pub(crate) fn prepare(display: &str, config: &WallpaperConfig) -> Result<(), String> {
    let Some((source, section)) = selected(config) else { return Ok(()); };
    if current(display, config).is_some() { return Ok(()); }
    let (bytes, caption) = download(source, section)?;
    super::in_com(|| {
        cache::store(display, source, section, &bytes, caption)
            .map_err(|error| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, error))
    }).map_err(|error| error.to_string())?;
    Ok(())
}

pub(crate) fn configure<'a>(configs: impl Iterator<Item = (&'a str, &'a WallpaperConfig)>) {
    let hwnd = crate::app::dispatcher_window();
    let _ = unsafe { KillTimer(hwnd, TIMER) };
    let mut daily = false;
    for (display, config) in configs.filter(|(_, config)| selected(config).is_some()) {
        daily |= config.daily;
        if config.daily || current(display, config).is_none() {
            request(display, config, false);
        }
    }
    if daily {
        let now = crate::date_input::local_seconds();
        let wait = (86_400 - now % 86_400) * 1000;
        unsafe { SetTimer(hwnd, TIMER, wait as u32, None); }
    }
}

pub(crate) fn due() {
    super::display_changed();
}

fn online() -> bool {
    use windows::Win32::Networking::NetworkListManager::{INetworkListManager, NetworkListManager};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    unsafe {
        CoCreateInstance::<_, INetworkListManager>(&NetworkListManager, None, CLSCTX_ALL)
            .and_then(|manager| manager.IsConnectedToInternet())
            .map_or(true, |connected| connected.as_bool())
    }
}

pub(crate) fn request(display: &str, config: &WallpaperConfig, manual: bool) {
    let Some((source, section)) = selected(config) else { return };
    if PENDING.with(|pending| pending.borrow().contains(display)) || !online() {
        if manual { crate::settings::wallpaper_refreshed(display, false); }
        return;
    }
    let day = crate::date_input::today();
    let mut record = match cache::load(display, source, section) {
        Ok(record) => record,
        Err(error) => {
            crate::logger::warn(format!("wallpaper cache read failed: {error}"));
            if manual {
                crate::settings::wallpaper_refreshed(display, false);
                crate::island::announce("Wallpaper cache could not be read".into());
            }
            return;
        }
    };
    if !manual && record.attempt_day == Some(day) { return; }
    record.attempt_day = Some(day);
    if let Err(error) = cache::save(display, source, section, &record) {
        crate::logger::warn(format!("wallpaper cache save failed: {error}"));
        if manual {
            crate::settings::wallpaper_refreshed(display, false);
            crate::island::announce("Wallpaper cache could not be saved".into());
        }
        return;
    }
    let target = display.to_owned();
    PENDING.with(|pending| pending.borrow_mut().insert(target.clone()));
    let spawned = std::thread::Builder::new().name("margin-wallpaper-feed".into()).spawn(move || {
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let result = download(source, section).and_then(|(bytes, attribution)| cache::store(&target, source, section, &bytes, attribution));
        if com { unsafe { CoUninitialize(); } }
        let _ = crate::app::AppHandle.run_on_main_thread(move || {
            PENDING.with(|pending| pending.borrow_mut().remove(&target));
            let live = crate::config::current_payload().config;
            if let Err(ref error) = result {
                crate::logger::warn(format!("wallpaper: {error}"));
            }
            if manual && selected(live.wallpaper_for(&target)) == Some((source, section)) {
                crate::settings::wallpaper_refreshed(&target, result.is_ok());
                crate::island::announce(if result.is_ok() { "Wallpaper updated" } else { "Wallpaper unavailable" }.into());
            }
            super::apply_config(&live);
        });
    });
    if spawned.is_err() {
        PENDING.with(|pending| pending.borrow_mut().remove(display));
        if manual { crate::settings::wallpaper_refreshed(display, false); }
    }
}

fn remote(url: &str, allowed: &[&str]) -> Option<Vec<u8>> {
    let (host, path) = url.strip_prefix("https://")?.split_once('/')?;
    if path.contains(['#', '\\']) { return None; }
    crate::weather::https_get_image(host, &format!("/{path}"), allowed, cache::MAX_BYTES).ok()
}

fn json(host: &str, endpoint: &str) -> Option<Value> {
    let body = crate::weather::https_get(host, endpoint, 512 * 1024, true).ok()?;
    serde_json::from_slice(&body).ok()
}

fn choose(data: &[Value], seed: u64) -> Option<&Value> {
    (!data.is_empty()).then(|| &data[seed as usize % data.len()])
}

fn download(source: WallpaperSource, section: WallpaperSection) -> Result<(Vec<u8>, String), String> {
    let fetch = || -> Option<(Vec<u8>, String)> {
        let seed = crate::date_input::local_seconds();
        match source {
            WallpaperSource::Wallhaven => {
                let query = match section {
                    WallpaperSection::Daily => "", WallpaperSection::Calm => "minimalism",
                    WallpaperSection::Nature => "nature", WallpaperSection::Space => "space",
                };
                let data = json("wallhaven.cc", &format!("/api/v1/search?purity=100&sorting=toplist&q={query}"))?;
                let candidates: Vec<_> = data["data"].as_array()?.iter().filter(|item| item["purity"] == "sfw").cloned().collect();
                let item = choose(&candidates, seed)?;
                let caption = format!("Wallhaven · {}", item["id"].as_str().unwrap_or("Wallpaper"));
                Some((remote(item["path"].as_str()?, &["w.wallhaven.cc", "th.wallhaven.cc"] )?, caption))
            }
            WallpaperSource::BingDaily => {
                let data = json("www.bing.com", "/HPImageArchive.aspx?format=js&idx=0&n=1")?;
                let item = data["images"].as_array()?.first()?;
                let path = item["url"].as_str()?;
                if item["wp"] != true || !path.starts_with("/th?") { return None; }
                let caption = item["copyright"].as_str().unwrap_or("Bing Daily").to_owned();
                Some((remote(&format!("https://www.bing.com{path}"), &["www.bing.com"] )?, caption))
            }
            WallpaperSource::Picsum => {
                let data = json("picsum.photos", "/v2/list?limit=30")?;
                let item = choose(data.as_array()?, seed)?;
                let id = item["id"].as_str()?;
                if !id.bytes().all(|ch| ch.is_ascii_digit()) { return None; }
                let author = item["author"].as_str().unwrap_or("Picsum");
                Some((remote(&format!("https://picsum.photos/id/{id}/3840/2160"),
                    &["picsum.photos", "fastly.picsum.photos"] )?, format!("{author} · Picsum")))
            }
            WallpaperSource::Local => None,
        }
    };
    fetch().ok_or_else(|| "Wallpaper provider is unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn file_rotation_uses_a_provider_specific_section_and_static_mode() {
        let mut config = WallpaperConfig { source: WallpaperSource::Picsum, section: WallpaperSection::Nature, ..WallpaperConfig::default() };
        assert_eq!(selected(&config), Some((WallpaperSource::Picsum, WallpaperSection::Daily)));
        config.source = WallpaperSource::Wallhaven;
        assert_eq!(selected(&config), Some((WallpaperSource::Wallhaven, WallpaperSection::Nature)));
        config.mode = WallpaperMode::Video;
        assert!(selected(&config).is_none());
    }
    #[test]
    fn a_seed_picks_one_candidate_and_empty_lists_pick_none() {
        let data = vec![Value::from(1), Value::from(2), Value::from(3)];
        assert_eq!(choose(&data, 4), Some(&Value::from(2)));
        assert_eq!(choose(&[], 4), None);
    }
}
