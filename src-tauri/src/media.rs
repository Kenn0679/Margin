use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use crate::app::AppHandle;
use windows::core::{HSTRING, PCWSTR};
use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
use windows::Media::Control::{
    CurrentSessionChangedEventArgs, GlobalSystemMediaTransportControlsSession,
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionMediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus, MediaPropertiesChangedEventArgs,
    PlaybackInfoChangedEventArgs, SessionsChangedEventArgs, TimelinePropertiesChangedEventArgs,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY};

use crate::logger;
use crate::ui::surface::ImageData;

/// Maximum cover art payload we accept from an external media player (512 KiB).
pub const MAX_COVER_ART_BYTES: usize = 512 * 1024;
/// Maximum source pixel dimension accepted before decoding (blocks decompression bombs).
pub const MAX_COVER_ART_SRC_DIM: u32 = 4096;
/// Maximum source pixel area accepted before decoding (16 megapixels).
pub const MAX_COVER_ART_SRC_PIXELS: u64 = 16 * 1024 * 1024;
/// Maximum decoded pixel dimension kept in memory for the native Island (46 DIP at >250% DPI).
pub const MAX_COVER_ART_DECODED_PX: u32 = 128;
const MAX_TEXT_CHARS: usize = 256;
const WINDOWS_TO_UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
const TICKS_PER_MS: i64 = 10_000;
const MAX_TRUSTED_CLOCK_DRIFT_MS: u64 = 5_000;
const MAX_TRUSTED_UPDATE_AGE_MS: u64 = 86_400_000;
const THUMBNAIL_CHUNK_BYTES: u32 = 65_536;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaybackState {
    #[default]
    Idle,
    Playing,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaAction {
    Previous,
    PlayPause,
    Seek(u64),
    Next,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MediaControls {
    pub can_previous: bool,
    pub can_play_pause: bool,
    pub can_next: bool,
    pub can_seek: bool,
}

/// Observable identity of the currently playing track.
/// Used to distinguish genuine track changes from repeated property/timeline notifications.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackIdentity {
    pub source_app_id: String,
    pub title: String,
    pub artist: String,
}

impl TrackIdentity {
    pub fn new(source_app_id: &str, title: &str, artist: &str) -> Self {
        Self {
            source_app_id: source_app_id.trim().to_string(),
            title: title.trim().to_string(),
            artist: artist.trim().to_string(),
        }
    }
}

/// Compares two optional track identities using normalized (trimmed) fields.
pub fn same_track(a: Option<&TrackIdentity>, b: Option<&TrackIdentity>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            x.source_app_id.trim() == y.source_app_id.trim()
                && x.title.trim() == y.title.trim()
                && x.artist.trim() == y.artist.trim()
        }
        _ => false,
    }
}

/// Formats a media duration/position in milliseconds as `M:SS` or `H:MM:SS`.
pub fn format_media_time(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

/// Strips control characters, trims, and caps untrusted text coming from external players.
pub fn sanitize_media_text(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(MAX_TEXT_CHARS));
    let mut prev_space = true;
    let mut char_count = 0usize;

    for ch in raw.chars() {
        let mapped = if ch.is_control() || ch == '\u{2028}' || ch == '\u{2029}' {
            ' '
        } else {
            ch
        };
        if mapped.is_whitespace() {
            if !prev_space && char_count < MAX_TEXT_CHARS {
                cleaned.push(' ');
                char_count += 1;
                prev_space = true;
            }
        } else {
            if char_count >= MAX_TEXT_CHARS {
                break;
            }
            cleaned.push(mapped);
            char_count += 1;
            prev_space = false;
        }
    }

    cleaned.trim_end().to_string()
}

/// Sniffs magic bytes to allow only safe raster image MIME types (never SVG/HTML).
pub fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 2 && bytes.starts_with(b"BM") {
        return Some("image/bmp");
    }
    None
}

/// Computes bounded decoded dimensions for untrusted cover art, preserving aspect ratio while
/// capping the longest side at [`MAX_COVER_ART_DECODED_PX`] and rejecting degenerate or huge
/// decompression-bomb source dimensions.
pub fn bounded_cover_art_size(src_w: u32, src_h: u32) -> Option<(u32, u32)> {
    if src_w == 0
        || src_h == 0
        || src_w > MAX_COVER_ART_SRC_DIM
        || src_h > MAX_COVER_ART_SRC_DIM
    {
        return None;
    }
    let area = (src_w as u64).checked_mul(src_h as u64)?;
    if area > MAX_COVER_ART_SRC_PIXELS {
        return None;
    }
    let max_dim = src_w.max(src_h);
    if max_dim <= MAX_COVER_ART_DECODED_PX {
        return Some((src_w, src_h));
    }
    let scale = MAX_COVER_ART_DECODED_PX as f64 / max_dim as f64;
    let dst_w = ((src_w as f64 * scale).round() as u32).clamp(1, MAX_COVER_ART_DECODED_PX);
    let dst_h = ((src_h as f64 * scale).round() as u32).clamp(1, MAX_COVER_ART_DECODED_PX);
    Some((dst_w, dst_h))
}

/// Decodes untrusted raster cover-art bytes via WIC into a bounded premultiplied BGRA32 bitmap
/// (`<= 128x128`, <= 64 KiB). Runs strictly on the background media worker thread (never UI).
pub fn decode_cover_art_bounded(bytes: &[u8], wic: &IWICImagingFactory) -> Option<ImageData> {
    if bytes.is_empty() || bytes.len() > MAX_COVER_ART_BYTES {
        return None;
    }
    sniff_image_mime(bytes)?;

    unsafe {
        let stream = wic.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = wic
            .CreateDecoderFromStream(&stream, ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut src_w = 0u32;
        let mut src_h = 0u32;
        frame.GetSize(&mut src_w, &mut src_h).ok()?;

        let (dst_w, dst_h) = bounded_cover_art_size(src_w, src_h)?;
        let base_src: IWICBitmapSource = windows::core::Interface::cast(&frame).ok()?;
        let source: IWICBitmapSource = if dst_w != src_w || dst_h != src_h {
            let scaler = wic.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&base_src, dst_w, dst_h, WICBitmapInterpolationModeFant)
                .ok()?;
            windows::core::Interface::cast(&scaler).ok()?
        } else {
            base_src
        };

        let converter = wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let stride = dst_w.checked_mul(4)?;
        let byte_len = (stride as usize).checked_mul(dst_h as usize)?;
        let mut pbgra = vec![0u8; byte_len];
        converter.CopyPixels(ptr::null(), stride, &mut pbgra).ok()?;

        Some(ImageData {
            width: dst_w,
            height: dst_h,
            pbgra,
        })
    }
}

/// Pure fallback formatter when `SHCreateItemFromParsingName` cannot resolve an AUMID.
pub fn format_source_app_fallback(aumid: &str) -> String {
    let trimmed = aumid.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let candidate = if let Some((pkg, app_id)) = trimmed.split_once('!') {
        let app_clean = app_id.trim();
        let pkg_stem = pkg.split('_').next().unwrap_or(pkg);
        if !app_clean.is_empty()
            && !app_clean.eq_ignore_ascii_case("app")
            && !app_clean.eq_ignore_ascii_case("application")
        {
            app_clean.rsplit('.').next().unwrap_or(app_clean)
        } else {
            pkg_stem.rsplit('.').next().unwrap_or(pkg_stem)
        }
    } else {
        let file = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
        // Reverse-DNS ids ("com.riotgames.RiotClient"): the last part is the readable one.
        if file.len() > 4 && file.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("com.")) {
            file.rsplit('.').next().unwrap_or(file)
        } else {
            file
        }
    };

    let without_exe = candidate
        .len()
        .checked_sub(4)
        .filter(|&at| at > 0 && candidate.get(at..).is_some_and(|s| s.eq_ignore_ascii_case(".exe")))
        .map_or(candidate, |at| &candidate[..at]);

    let friendly = match without_exe.to_ascii_lowercase().as_str() {
        "msedge" => "Microsoft Edge",
        "chrome" => "Google Chrome",
        "brave" => "Brave",
        "firefox" => "Firefox",
        "spotify" => "Spotify",
        "vlc" => "VLC",
        _ => without_exe,
    };

    sanitize_media_text(friendly)
}

/// True for text that is a package, AUMID or process id rather than something a person reads:
/// starts with `com.`, contains `!`, is an exe or path, or equals the session's source app id or
/// its process name. Players such as Riot Client put their id in the artist field.
pub fn is_raw_app_id(text: &str, source_app_id: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("com.") || t.contains(['!', '\\']) || lower.ends_with(".exe") {
        return true;
    }
    let src = source_app_id.trim();
    let file = src.rsplit(['\\', '/']).next().unwrap_or(src);
    let process = file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file);
    !src.is_empty() && (t.eq_ignore_ascii_case(src) || t.eq_ignore_ascii_case(process))
}

/// A readable app name for the session: `app_name` unless it is itself an id, else a name
/// derived from the id (never the raw id).
pub fn friendly_app_name(app_name: &str, source_app_id: &str) -> String {
    let name = app_name.trim();
    let looks_raw = |t: &str| {
        let l = t.to_ascii_lowercase();
        l.starts_with("com.") || t.contains(['!', '\\']) || l.ends_with(".exe")
    };
    if !name.is_empty() && !looks_raw(name) {
        return name.to_string();
    }
    let derived = format_source_app_fallback(if name.is_empty() { source_app_id } else { name });
    if looks_raw(&derived) {
        String::new()
    } else {
        derived
    }
}

/// Computes `(effective_position_ms, duration_ms)` from Windows GSMTC 100ns timeline ticks.
#[allow(clippy::too_many_arguments)]
pub fn compute_timeline_position_ms(
    start_ticks: i64,
    end_ticks: i64,
    pos_ticks: i64,
    last_updated_ticks: i64,
    status: PlaybackState,
    playback_rate: f64,
    now_unix_ms: u64,
    trust_last_updated: bool,
) -> (u64, u64) {
    let duration_ms = (end_ticks.saturating_sub(start_ticks).max(0) / TICKS_PER_MS) as u64;
    let base_pos_ms = (pos_ticks.saturating_sub(start_ticks).max(0) / TICKS_PER_MS) as u64;

    let rate = if playback_rate.is_finite() && playback_rate > 0.0 {
        playback_rate
    } else {
        1.0
    };

    let raw_pos = if status == PlaybackState::Playing
        && trust_last_updated
        && last_updated_ticks > WINDOWS_TO_UNIX_EPOCH_TICKS
    {
        let updated_unix_ms =
            ((last_updated_ticks - WINDOWS_TO_UNIX_EPOCH_TICKS) / TICKS_PER_MS) as u64;
        let not_in_future = updated_unix_ms <= now_unix_ms.saturating_add(MAX_TRUSTED_CLOCK_DRIFT_MS);
        let age_ms = now_unix_ms.saturating_sub(updated_unix_ms);
        if not_in_future && age_ms <= MAX_TRUSTED_UPDATE_AGE_MS {
            let delta_ms = (age_ms as f64 * rate).round().max(0.0) as u64;
            base_pos_ms.saturating_add(delta_ms)
        } else {
            base_pos_ms
        }
    } else {
        base_pos_ms
    };

    let clamped_pos = if duration_ms > 0 {
        raw_pos.min(duration_ms)
    } else {
        raw_pos
    };

    (clamped_pos, duration_ms)
}

/// Payload sent over IPC (`media-updated` event and `get_media_state` command).
///
/// `cover_art`:
/// - `None`: omitted from JSON -> cover art is unchanged (frontend keeps its cached art).
/// - `Some(None)`: serialized as `null` -> no cover art (frontend renders neutral square).
/// - `Some(Some(uri))`: serialized as a `data:` URI string.
#[derive(Debug, Clone, Serialize)]
pub struct MediaPayload {
    pub status: PlaybackState,
    pub title: String,
    pub artist: String,
    pub app_name: String,
    pub source_app_id: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub playback_rate: f64,
    pub controls: MediaControls,
    pub art_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_art: Option<Option<String>>,
}

/// Snapshot handed directly to the native Direct2D Island (with pre-decoded bounded cover art).
#[derive(Debug, Clone)]
pub struct NativeMediaSnapshot {
    pub payload: MediaPayload,
    pub cover_art_image: Option<Arc<ImageData>>,
    pub art_included: bool,
}

struct StoredMediaState {
    status: PlaybackState,
    track: Option<TrackIdentity>,
    app_name: String,
    base_position_ms: u64,
    base_position_at: Instant,
    duration_ms: u64,
    playback_rate: f64,
    controls: MediaControls,
    art_revision: u64,
    decoded_cover_art: Option<Arc<ImageData>>,
}

impl Default for StoredMediaState {
    fn default() -> Self {
        Self {
            status: PlaybackState::Idle,
            track: None,
            app_name: String::new(),
            base_position_ms: 0,
            base_position_at: Instant::now(),
            duration_ms: 0,
            playback_rate: 1.0,
            controls: MediaControls::default(),
            art_revision: 0,
            decoded_cover_art: None,
        }
    }
}

impl StoredMediaState {
    fn live_position_ms(&self, now: Instant) -> u64 {
        if self.status != PlaybackState::Playing {
            return if self.duration_ms > 0 {
                self.base_position_ms.min(self.duration_ms)
            } else {
                self.base_position_ms
            };
        }
        let elapsed_ms = now.saturating_duration_since(self.base_position_at).as_millis() as f64;
        let rate = if self.playback_rate.is_finite() && self.playback_rate > 0.0 {
            self.playback_rate
        } else {
            1.0
        };
        let extrapolated = self
            .base_position_ms
            .saturating_add((elapsed_ms * rate).round().max(0.0) as u64);
        if self.duration_ms > 0 {
            extrapolated.min(self.duration_ms)
        } else {
            extrapolated
        }
    }

    fn to_payload(&self, now: Instant) -> MediaPayload {
        let (source_app_id, title, artist) = match &self.track {
            Some(t) => (t.source_app_id.clone(), t.title.clone(), t.artist.clone()),
            None => (String::new(), String::new(), String::new()),
        };
        // What the Island and the Now Playing card render: never a raw package or process id.
        let readable = |s: String| if is_raw_app_id(&s, &source_app_id) { String::new() } else { s };
        MediaPayload {
            status: self.status,
            title: readable(title),
            artist: readable(artist),
            app_name: friendly_app_name(&self.app_name, &source_app_id),
            source_app_id,
            position_ms: self.live_position_ms(now),
            duration_ms: self.duration_ms,
            playback_rate: self.playback_rate,
            controls: self.controls.clone(),
            art_revision: self.art_revision,
            cover_art: None,
        }
    }
}

enum MediaCmd {
    CurrentSessionChanged,
    SessionsChanged,
    MediaPropertiesChanged(u64),
    PlaybackInfoChanged(u64),
    TimelinePropertiesChanged(u64),
    Control(MediaAction, Option<String>),
    Shutdown,
}

static MEDIA_STATE: OnceLock<Mutex<StoredMediaState>> = OnceLock::new();
static WORKER_TX: OnceLock<mpsc::Sender<MediaCmd>> = OnceLock::new();
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn state_lock() -> &'static Mutex<StoredMediaState> {
    MEDIA_STATE.get_or_init(|| Mutex::new(StoredMediaState::default()))
}

pub fn init(app: AppHandle) {
    let (tx, rx) = mpsc::channel::<MediaCmd>();
    if WORKER_TX.set(tx.clone()).is_err() {
        return;
    }

    let spawn_res = thread::Builder::new()
        .name("margin-media".to_string())
        .spawn(move || {
            run_media_worker(app, tx, rx);
        });
    if let Err(e) = spawn_res {
        logger::error(format!("media: failed to spawn worker thread: {e}"));
    }
}

pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    if let Some(tx) = WORKER_TX.get() {
        let _ = tx.send(MediaCmd::Shutdown);
    }
}

/// Non-blocking snapshot for the native Island and Now Playing widget (always includes pre-decoded
/// bounded cover art).
pub fn current_native_snapshot() -> NativeMediaSnapshot {
    let now = Instant::now();
    let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    NativeMediaSnapshot {
        payload: guard.to_payload(now),
        cover_art_image: guard.decoded_cover_art.clone(),
        art_included: true,
    }
}

/// Returns true when a playback control request is allowed to target `current_aumid`.
/// When `expected_source_app_id` is provided (non-empty), a mismatch prevents a click
/// intended for player A from accidentally controlling a fallback session B.
pub fn control_matches_session(
    current_aumid: &str,
    expected_source_app_id: Option<&str>,
) -> bool {
    match expected_source_app_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(expected) => current_aumid.trim() == expected,
        None => true,
    }
}

/// Queues a playback control action to run on the GSMTC worker thread without blocking UI.
pub fn send_control(action: MediaAction, expected_source_app_id: Option<String>) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }
    if let Some(tx) = WORKER_TX.get() {
        let _ = tx.send(MediaCmd::Control(action, expected_source_app_id));
    }
}

struct ComRoGuard {
    initialized: bool,
}

impl ComRoGuard {
    fn init_mta() -> Self {
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Self { initialized: true },
            Err(e) => {
                logger::warn(format!("media: RoInitialize(MTA) returned {e}"));
                Self { initialized: false }
            }
        }
    }
}

impl Drop for ComRoGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                RoUninitialize();
            }
        }
    }
}

struct HookedSession {
    session: GlobalSystemMediaTransportControlsSession,
    aumid: String,
    props_token: Option<EventRegistrationToken>,
    playback_token: Option<EventRegistrationToken>,
    timeline_token: Option<EventRegistrationToken>,
}

impl HookedSession {
    fn attach(
        session: GlobalSystemMediaTransportControlsSession,
        generation: u64,
        tx: &mpsc::Sender<MediaCmd>,
    ) -> Self {
        let aumid = session
            .SourceAppUserModelId()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default();

        let tx_props = tx.clone();
        let props_token = session
            .MediaPropertiesChanged(&TypedEventHandler::<
                GlobalSystemMediaTransportControlsSession,
                MediaPropertiesChangedEventArgs,
            >::new(move |_, _| {
                let _ = tx_props.send(MediaCmd::MediaPropertiesChanged(generation));
                Ok(())
            }))
            .ok();

        let tx_playback = tx.clone();
        let playback_token = session
            .PlaybackInfoChanged(&TypedEventHandler::<
                GlobalSystemMediaTransportControlsSession,
                PlaybackInfoChangedEventArgs,
            >::new(move |_, _| {
                let _ = tx_playback.send(MediaCmd::PlaybackInfoChanged(generation));
                Ok(())
            }))
            .ok();

        let tx_timeline = tx.clone();
        let timeline_token = session
            .TimelinePropertiesChanged(&TypedEventHandler::<
                GlobalSystemMediaTransportControlsSession,
                TimelinePropertiesChangedEventArgs,
            >::new(move |_, _| {
                let _ = tx_timeline.send(MediaCmd::TimelinePropertiesChanged(generation));
                Ok(())
            }))
            .ok();

        Self {
            session,
            aumid,
            props_token,
            playback_token,
            timeline_token,
        }
    }

    fn detach(self) {
        if let Some(tok) = self.props_token {
            let _ = self.session.RemoveMediaPropertiesChanged(tok);
        }
        if let Some(tok) = self.playback_token {
            let _ = self.session.RemovePlaybackInfoChanged(tok);
        }
        if let Some(tok) = self.timeline_token {
            let _ = self.session.RemoveTimelinePropertiesChanged(tok);
        }
    }
}

struct WorkerModel {
    status: PlaybackState,
    track: Option<TrackIdentity>,
    app_name: String,
    position_ms: u64,
    duration_ms: u64,
    playback_rate: f64,
    controls: MediaControls,
    last_timeline_updated_ticks: i64,
    last_art_bytes: Option<Vec<u8>>,
    decoded_cover_art: Option<Arc<ImageData>>,
    art_revision: u64,
    app_name_cache: HashMap<String, String>,
}

impl Default for WorkerModel {
    fn default() -> Self {
        Self {
            status: PlaybackState::Idle,
            track: None,
            app_name: String::new(),
            position_ms: 0,
            duration_ms: 0,
            playback_rate: 1.0,
            controls: MediaControls::default(),
            last_timeline_updated_ticks: 0,
            last_art_bytes: None,
            decoded_cover_art: None,
            art_revision: 0,
            app_name_cache: HashMap::new(),
        }
    }
}

impl WorkerModel {
    fn reset_to_idle(&mut self) -> bool {
        let was_active = self.status != PlaybackState::Idle
            || self.track.is_some()
            || self.decoded_cover_art.is_some();
        let art_changed = self.decoded_cover_art.is_some();

        self.status = PlaybackState::Idle;
        self.track = None;
        self.app_name.clear();
        self.position_ms = 0;
        self.duration_ms = 0;
        self.playback_rate = 1.0;
        self.controls = MediaControls::default();
        self.last_timeline_updated_ticks = 0;
        self.last_art_bytes = None;
        self.decoded_cover_art = None;
        if art_changed {
            self.art_revision = self.art_revision.wrapping_add(1);
        }
        was_active
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn resolve_aumid_via_shell(aumid: &str) -> Option<String> {
    if aumid.trim().is_empty() {
        return None;
    }
    let parsing = HSTRING::from(format!("shell:AppsFolder\\{}", aumid.trim()));
    let item: IShellItem =
        unsafe { SHCreateItemFromParsingName(PCWSTR(parsing.as_ptr()), None) }.ok()?;
    let pwstr = unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }.ok()?;
    if pwstr.0.is_null() {
        return None;
    }
    let name = unsafe { pwstr.to_string() }.ok();
    unsafe {
        CoTaskMemFree(Some(pwstr.0 as *const c_void));
    }
    let cleaned = name.map(|s| sanitize_media_text(&s)).unwrap_or_default();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn resolve_source_app_name(aumid: &str, cache: &mut HashMap<String, String>) -> String {
    if let Some(cached) = cache.get(aumid) {
        return cached.clone();
    }
    let resolved =
        resolve_aumid_via_shell(aumid).unwrap_or_else(|| format_source_app_fallback(aumid));
    cache.insert(aumid.to_string(), resolved.clone());
    resolved
}

fn read_thumbnail_bytes(
    props: &GlobalSystemMediaTransportControlsSessionMediaProperties,
) -> Option<Vec<u8>> {
    let thumb_ref = props.Thumbnail().ok()?;
    let stream = thumb_ref.OpenReadAsync().ok()?.get().ok()?;
    let reported_size = stream.Size().unwrap_or(0);
    if reported_size > MAX_COVER_ART_BYTES as u64 {
        logger::warn(format!(
            "media: cover art rejected (reported size {} > {} bytes)",
            reported_size, MAX_COVER_ART_BYTES
        ));
        let _ = stream.Close();
        return None;
    }

    let reader = match DataReader::CreateDataReader(&stream) {
        Ok(r) => r,
        Err(_) => {
            let _ = stream.Close();
            return None;
        }
    };

    let mut out = Vec::with_capacity((reported_size as usize).min(MAX_COVER_ART_BYTES));
    loop {
        let loaded = match reader.LoadAsync(THUMBNAIL_CHUNK_BYTES).and_then(|op| op.get()) {
            Ok(n) => n as usize,
            Err(_) => {
                let _ = reader.Close();
                let _ = stream.Close();
                return None;
            }
        };
        if loaded == 0 {
            break;
        }
        if out.len() + loaded > MAX_COVER_ART_BYTES {
            logger::warn("media: cover art exceeded 512 KiB while reading; ignoring");
            let _ = reader.Close();
            let _ = stream.Close();
            return None;
        }
        let start = out.len();
        out.resize(start + loaded, 0);
        if reader.ReadBytes(&mut out[start..]).is_err() {
            let _ = reader.Close();
            let _ = stream.Close();
            return None;
        }
    }

    let _ = reader.Close();
    let _ = stream.Close();

    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn map_playback_status(
    raw: GlobalSystemMediaTransportControlsSessionPlaybackStatus,
    prev: PlaybackState,
) -> PlaybackState {
    match raw {
        GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing => PlaybackState::Playing,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused => PlaybackState::Paused,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus::Changing => prev,
        _ => PlaybackState::Idle,
    }
}

fn read_playback_info(
    session: &GlobalSystemMediaTransportControlsSession,
    prev_status: PlaybackState,
) -> (PlaybackState, f64, MediaControls) {
    let Ok(info) = session.GetPlaybackInfo() else {
        return (PlaybackState::Idle, 1.0, MediaControls::default());
    };

    let status = info
        .PlaybackStatus()
        .map(|s| map_playback_status(s, prev_status))
        .unwrap_or(PlaybackState::Idle);

    let rate = info
        .PlaybackRate()
        .and_then(|r| r.Value())
        .ok()
        .filter(|&v| v.is_finite() && v > 0.0)
        .unwrap_or(1.0);

    let controls = match info.Controls() {
        Ok(c) => {
            let can_previous = c.IsPreviousEnabled().unwrap_or(false);
            let can_next = c.IsNextEnabled().unwrap_or(false);
            let can_toggle = c.IsPlayPauseToggleEnabled().unwrap_or(false);
            let can_play = c.IsPlayEnabled().unwrap_or(false);
            let can_pause = c.IsPauseEnabled().unwrap_or(false);
            let can_play_pause = match status {
                PlaybackState::Playing => can_pause || can_toggle,
                PlaybackState::Paused => can_play || can_toggle,
                PlaybackState::Idle => false,
            };
            MediaControls {
                can_previous,
                can_play_pause,
                can_next,
                can_seek: c.IsPlaybackPositionEnabled().unwrap_or(false),
            }
        }
        Err(_) => MediaControls::default(),
    };

    (status, rate, controls)
}

fn read_timeline(
    session: &GlobalSystemMediaTransportControlsSession,
    status: PlaybackState,
    playback_rate: f64,
    prev_status: PlaybackState,
    prev_updated_ticks: i64,
) -> (u64, u64, i64) {
    let Ok(tl) = session.GetTimelineProperties() else {
        return (0, 0, 0);
    };

    let start_ticks = tl.StartTime().map(|t| t.Duration).unwrap_or(0);
    let end_ticks = tl.EndTime().map(|t| t.Duration).unwrap_or(0);
    let pos_ticks = tl.Position().map(|t| t.Duration).unwrap_or(0);
    let updated_ticks = tl.LastUpdatedTime().map(|t| t.UniversalTime).unwrap_or(0);

    // If a player resumes from Paused -> Playing without refreshing LastUpdatedTime,
    // extrapolating from the stale pause timestamp would jump forward by the paused duration.
    let stale_after_resume = prev_status == PlaybackState::Paused
        && status == PlaybackState::Playing
        && updated_ticks == prev_updated_ticks
        && updated_ticks != 0;

    let (pos_ms, dur_ms) = compute_timeline_position_ms(
        start_ticks,
        end_ticks,
        pos_ticks,
        updated_ticks,
        status,
        playback_rate,
        now_unix_ms(),
        !stale_after_resume,
    );

    (pos_ms, dur_ms, updated_ticks)
}

fn execute_control(session: &GlobalSystemMediaTransportControlsSession, action: MediaAction) {
    let Ok(info) = session.GetPlaybackInfo() else {
        return;
    };
    let Ok(controls) = info.Controls() else {
        return;
    };
    let status = info
        .PlaybackStatus()
        .unwrap_or(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Closed);

    match action {
        MediaAction::Seek(ms) => {
            if !controls.IsPlaybackPositionEnabled().unwrap_or(false) { return; }
            let Ok(timeline) = session.GetTimelineProperties() else { return };
            let start = timeline.StartTime().map(|value| value.Duration).unwrap_or(0);
            let end = timeline.EndTime().map(|value| value.Duration).unwrap_or(start);
            if end > start {
                let relative = i64::try_from(ms.saturating_mul(10_000)).unwrap_or(i64::MAX);
                let ticks = start.saturating_add(relative).min(end);
                let _ = session.TryChangePlaybackPositionAsync(ticks).and_then(|action| action.get());
            }
        }
        MediaAction::Previous => {
            if controls.IsPreviousEnabled().unwrap_or(false) {
                if let Err(e) = session.TrySkipPreviousAsync().and_then(|op| op.get()) {
                    logger::warn(format!("media: TrySkipPreviousAsync failed: {e}"));
                }
            }
        }
        MediaAction::Next => {
            if controls.IsNextEnabled().unwrap_or(false) {
                if let Err(e) = session.TrySkipNextAsync().and_then(|op| op.get()) {
                    logger::warn(format!("media: TrySkipNextAsync failed: {e}"));
                }
            }
        }
        MediaAction::PlayPause => {
            let can_toggle = controls.IsPlayPauseToggleEnabled().unwrap_or(false);
            let mut handled = false;
            if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing {
                if controls.IsPauseEnabled().unwrap_or(false) {
                    handled = session
                        .TryPauseAsync()
                        .and_then(|op| op.get())
                        .unwrap_or(false);
                }
            } else if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused
                && controls.IsPlayEnabled().unwrap_or(false)
            {
                handled = session
                    .TryPlayAsync()
                    .and_then(|op| op.get())
                    .unwrap_or(false);
            }

            if !handled && can_toggle {
                if let Err(e) = session.TryTogglePlayPauseAsync().and_then(|op| op.get()) {
                    logger::warn(format!("media: TryTogglePlayPauseAsync failed: {e}"));
                }
            }
        }
    }
}

fn publish_state(app: &AppHandle, model: &WorkerModel, art_changed: bool) {
    let now = Instant::now();
    let (native_snapshot, log_line) = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        let prev_status = guard.status;
        let prev_track = guard.track.clone();
        let track_changed = !same_track(prev_track.as_ref(), model.track.as_ref());

        guard.status = model.status;
        guard.track = model.track.clone();
        guard.app_name = model.app_name.clone();
        guard.base_position_ms = model.position_ms;
        guard.base_position_at = now;
        guard.duration_ms = model.duration_ms;
        guard.playback_rate = model.playback_rate;
        guard.controls = model.controls.clone();
        guard.art_revision = model.art_revision;
        guard.decoded_cover_art = model.decoded_cover_art.clone();

        // Untrusted track titles and artists MUST NEVER be written to any log.
        let log_line = if prev_status != model.status || track_changed {
            match model.status {
                PlaybackState::Idle => Some("media: idle (no active session)".to_string()),
                PlaybackState::Playing | PlaybackState::Paused => {
                    let state_str = if model.status == PlaybackState::Playing {
                        "playing"
                    } else {
                        "paused"
                    };
                    let dur = format_media_time(model.duration_ms);
                    Some(format!("media: {state_str} ({dur}) via {}", model.app_name))
                }
            }
        } else {
            None
        };

        let native_snapshot = NativeMediaSnapshot {
            payload: guard.to_payload(now),
            cover_art_image: if art_changed {
                guard.decoded_cover_art.clone()
            } else {
                None
            },
            art_included: art_changed,
        };
        (native_snapshot, log_line)
    };

    // Lock is released before logging or dispatching to the native Island and Now Playing widget.
    if let Some(msg) = log_line {
        logger::info(msg);
    }

    crate::island::notify_media_updated(native_snapshot.clone());
    crate::ui::widgets::notify_media_updated(app, native_snapshot);
}

fn refresh_session_state(
    app: &AppHandle,
    hooked: &HookedSession,
    model: &mut WorkerModel,
    wic: Option<&IWICImagingFactory>,
    read_props: bool,
    read_playback: bool,
    read_timeline_now: bool,
) {
    let prev_status = model.status;
    let mut art_changed = false;

    if read_playback {
        let (status, rate, controls) = read_playback_info(&hooked.session, prev_status);
        if status == PlaybackState::Idle {
            let had_art = model.decoded_cover_art.is_some();
            if model.reset_to_idle() {
                publish_state(app, model, had_art);
            }
            return;
        }
        model.status = status;
        model.playback_rate = rate;
        model.controls = controls;
    } else if model.status == PlaybackState::Idle {
        // Re-check playback if we are currently idle but got a properties/timeline event.
        let (status, rate, controls) = read_playback_info(&hooked.session, prev_status);
        if status == PlaybackState::Idle {
            return;
        }
        model.status = status;
        model.playback_rate = rate;
        model.controls = controls;
    }

    if read_props {
        model.app_name = resolve_source_app_name(&hooked.aumid, &mut model.app_name_cache);

        match hooked
            .session
            .TryGetMediaPropertiesAsync()
            .and_then(|op| op.get())
        {
            Ok(props) => {
                let raw_title = props
                    .Title()
                    .map(|s| s.to_string_lossy())
                    .unwrap_or_default();
                let raw_artist = props
                    .Artist()
                    .map(|s| s.to_string_lossy())
                    .unwrap_or_default();
                let title = sanitize_media_text(&raw_title);
                let artist = sanitize_media_text(&raw_artist);

                let new_identity = TrackIdentity::new(&hooked.aumid, &title, &artist);
                let track_changed = !same_track(model.track.as_ref(), Some(&new_identity));
                model.track = Some(new_identity);

                let new_art_bytes = read_thumbnail_bytes(&props);
                if new_art_bytes != model.last_art_bytes {
                    let new_decoded = match (new_art_bytes.as_deref(), wic) {
                        (Some(raw), Some(factory)) => {
                            decode_cover_art_bounded(raw, factory).map(Arc::new)
                        }
                        _ => None,
                    };
                    let decoded_changed = match (&new_decoded, &model.decoded_cover_art) {
                        (None, None) => false,
                        (Some(a), Some(b)) => {
                            a.width != b.width || a.height != b.height || a.pbgra != b.pbgra
                        }
                        _ => true,
                    };
                    model.last_art_bytes = new_art_bytes;
                    if decoded_changed {
                        model.decoded_cover_art = new_decoded;
                        model.art_revision = model.art_revision.wrapping_add(1);
                        art_changed = true;
                    }
                } else if track_changed
                    && model.decoded_cover_art.is_some()
                    && new_art_bytes.is_none()
                {
                    model.decoded_cover_art = None;
                    model.art_revision = model.art_revision.wrapping_add(1);
                    art_changed = true;
                }
            }
            Err(e) => {
                logger::warn(format!("media: TryGetMediaPropertiesAsync failed: {e}"));
                let different_session = model
                    .track
                    .as_ref()
                    .map(|t| t.source_app_id != hooked.aumid)
                    .unwrap_or(true);
                if different_session {
                    model.track = Some(TrackIdentity::new(&hooked.aumid, "", ""));
                    model.last_art_bytes = None;
                    if model.decoded_cover_art.take().is_some() {
                        model.art_revision = model.art_revision.wrapping_add(1);
                        art_changed = true;
                    }
                }
            }
        }
    }

    if read_timeline_now || read_props || read_playback {
        let (pos_ms, dur_ms, updated_ticks) = read_timeline(
            &hooked.session,
            model.status,
            model.playback_rate,
            prev_status,
            model.last_timeline_updated_ticks,
        );
        model.position_ms = pos_ms;
        model.duration_ms = dur_ms;
        model.last_timeline_updated_ticks = updated_ticks;
    }

    publish_state(app, model, art_changed);
}

/// Returns `true` if the session was switched or detached (and state was already refreshed).
#[allow(clippy::too_many_arguments)]
fn attach_current_session(
    app: &AppHandle,
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    tx: &mpsc::Sender<MediaCmd>,
    current: &mut Option<HookedSession>,
    generation: &mut u64,
    model: &mut WorkerModel,
    wic: Option<&IWICImagingFactory>,
    force_reattach: bool,
) -> bool {
    let next_session = manager.GetCurrentSession().ok();

    match next_session {
        None => {
            if let Some(old) = current.take() {
                old.detach();
            }
            let had_art = model.decoded_cover_art.is_some();
            if model.reset_to_idle() {
                publish_state(app, model, had_art);
            }
            true
        }
        Some(session) => {
            let same_existing = !force_reattach
                && current
                    .as_ref()
                    .map(|cur| cur.session == session)
                    .unwrap_or(false);
            if same_existing {
                return false;
            }

            if let Some(old) = current.take() {
                old.detach();
            }
            *generation = generation.wrapping_add(1);
            let hooked = HookedSession::attach(session, *generation, tx);
            refresh_session_state(app, &hooked, model, wic, true, true, true);
            *current = Some(hooked);
            true
        }
    }
}

fn run_media_worker(
    app: AppHandle,
    tx: mpsc::Sender<MediaCmd>,
    rx: mpsc::Receiver<MediaCmd>,
) {
    let _com = ComRoGuard::init_mta();
    let wic: Option<IWICImagingFactory> =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };

    let manager = match GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .and_then(|op| op.get())
    {
        Ok(m) => m,
        Err(e) => {
            logger::error(format!(
                "media: GlobalSystemMediaTransportControlsSessionManager::RequestAsync failed: {e}"
            ));
            return;
        }
    };

    let tx_cur = tx.clone();
    let cur_token = manager
        .CurrentSessionChanged(&TypedEventHandler::<
            GlobalSystemMediaTransportControlsSessionManager,
            CurrentSessionChangedEventArgs,
        >::new(move |_, _| {
            let _ = tx_cur.send(MediaCmd::CurrentSessionChanged);
            Ok(())
        }))
        .ok();

    let tx_all = tx.clone();
    let sessions_token = manager
        .SessionsChanged(&TypedEventHandler::<
            GlobalSystemMediaTransportControlsSessionManager,
            SessionsChangedEventArgs,
        >::new(move |_, _| {
            let _ = tx_all.send(MediaCmd::SessionsChanged);
            Ok(())
        }))
        .ok();

    logger::info("media: GSMTC session manager initialized");

    let mut current: Option<HookedSession> = None;
    let mut generation: u64 = 0;
    let mut model = WorkerModel::default();

    // Pick up any session that was already playing before Margin started.
    attach_current_session(
        &app,
        &manager,
        &tx,
        &mut current,
        &mut generation,
        &mut model,
        wic.as_ref(),
        true,
    );

    while let Ok(first) = rx.recv() {
        let mut shutdown_requested = false;
        let mut current_session_changed = false;
        let mut sessions_changed = false;
        let mut props_changed = false;
        let mut playback_changed = false;
        let mut timeline_changed = false;
        let mut controls_queue: Vec<(MediaAction, Option<String>)> = Vec::new();

        let mut ingest = |cmd: MediaCmd, active_gen: u64| -> bool {
            match cmd {
                MediaCmd::Shutdown => {
                    shutdown_requested = true;
                    return true;
                }
                MediaCmd::CurrentSessionChanged => current_session_changed = true,
                MediaCmd::SessionsChanged => sessions_changed = true,
                MediaCmd::MediaPropertiesChanged(g) if g == active_gen => props_changed = true,
                MediaCmd::PlaybackInfoChanged(g) if g == active_gen => playback_changed = true,
                MediaCmd::TimelinePropertiesChanged(g) if g == active_gen => {
                    timeline_changed = true
                }
                MediaCmd::MediaPropertiesChanged(_)
                | MediaCmd::PlaybackInfoChanged(_)
                | MediaCmd::TimelinePropertiesChanged(_) => {}
                MediaCmd::Control(action, expected_source_app_id) => {
                    controls_queue.push((action, expected_source_app_id));
                }
            }
            false
        };

        if !ingest(first, generation) {
            while let Ok(next) = rx.try_recv() {
                if ingest(next, generation) {
                    break;
                }
            }
        }

        if shutdown_requested || SHUTTING_DOWN.load(Ordering::SeqCst) {
            break;
        }

        let reattached = if current_session_changed || sessions_changed {
            attach_current_session(
                &app,
                &manager,
                &tx,
                &mut current,
                &mut generation,
                &mut model,
                wic.as_ref(),
                current_session_changed,
            )
        } else {
            false
        };

        if !reattached && (props_changed || playback_changed || timeline_changed) {
            if let Some(hooked) = current.as_ref() {
                refresh_session_state(
                    &app,
                    hooked,
                    &mut model,
                    wic.as_ref(),
                    props_changed,
                    playback_changed,
                    timeline_changed,
                );
            }
        }

        for (action, expected_source_app_id) in controls_queue {
            if let Some(hooked) = current.as_ref() {
                if control_matches_session(&hooked.aumid, expected_source_app_id.as_deref()) {
                    execute_control(&hooked.session, action);
                } else {
                    logger::info(format!(
                        "media: ignored {:?} control targeting '{}' while current session is '{}'",
                        action,
                        expected_source_app_id.as_deref().unwrap_or(""),
                        hooked.aumid
                    ));
                }
            }
        }
    }

    if let Some(old) = current.take() {
        old.detach();
    }
    if let Some(tok) = cur_token {
        let _ = manager.RemoveCurrentSessionChanged(tok);
    }
    if let Some(tok) = sessions_token {
        let _ = manager.RemoveSessionsChanged(tok);
    }
    logger::info("media: GSMTC worker stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_identity_compares_normalized_fields() {
        let a = TrackIdentity::new("Spotify.exe", "Night Drive", "Sample Artist");
        let b = TrackIdentity::new("  Spotify.exe ", "Night Drive  ", " Sample Artist");
        let diff_title = TrackIdentity::new("Spotify.exe", "Other Song", "Sample Artist");
        let diff_artist = TrackIdentity::new("Spotify.exe", "Night Drive", "Other Artist");
        let diff_app = TrackIdentity::new("Chrome", "Night Drive", "Sample Artist");

        assert!(same_track(None, None));
        assert!(!same_track(None, Some(&a)));
        assert!(!same_track(Some(&a), None));
        assert!(same_track(Some(&a), Some(&b)));
        assert!(!same_track(Some(&a), Some(&diff_title)));
        assert!(!same_track(Some(&a), Some(&diff_artist)));
        assert!(!same_track(Some(&a), Some(&diff_app)));
    }

    #[test]
    fn format_media_time_formats_seconds_minutes_and_hours() {
        assert_eq!(format_media_time(0), "0:00");
        assert_eq!(format_media_time(999), "0:00");
        assert_eq!(format_media_time(5_000), "0:05");
        assert_eq!(format_media_time(59_999), "0:59");
        assert_eq!(format_media_time(60_000), "1:00");
        assert_eq!(format_media_time(102_000), "1:42");
        assert_eq!(format_media_time(243_000), "4:03");
        assert_eq!(format_media_time(3_599_000), "59:59");
        assert_eq!(format_media_time(3_600_000), "1:00:00");
        assert_eq!(format_media_time(3_725_000), "1:02:05");
    }

    #[test]
    fn cover_art_sniffer_accepts_safe_rasters_and_rejects_svg() {
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
        assert_eq!(sniff_image_mime(png), Some("image/png"));

        let jpeg = [0xFFu8, 0xD8, 0xFF, 0xE0];
        assert_eq!(sniff_image_mime(&jpeg), Some("image/jpeg"));

        let webp = b"RIFF\x24\x00\x00\x00WEBPVP8 ";
        assert_eq!(sniff_image_mime(webp), Some("image/webp"));

        let gif = b"GIF89a\x01\x00";
        assert_eq!(sniff_image_mime(gif), Some("image/gif"));

        let bmp = b"BM\x36\x00";
        assert_eq!(sniff_image_mime(bmp), Some("image/bmp"));

        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>";
        assert_eq!(sniff_image_mime(svg), None);
    }

    #[test]
    fn sanitize_media_text_strips_controls_and_caps_length() {
        assert_eq!(
            sanitize_media_text("  Night\r\nDrive\t\tRemix  "),
            "Night Drive Remix"
        );
        assert_eq!(sanitize_media_text("hello\0world"), "hello world");

        let long = "a".repeat(MAX_TEXT_CHARS + 50);
        assert_eq!(sanitize_media_text(&long).chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn source_app_fallback_handles_uwp_and_win32_aumids() {
        assert_eq!(
            format_source_app_fallback("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"),
            "Spotify"
        );
        assert_eq!(
            format_source_app_fallback("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"),
            "ZuneMusic"
        );
        assert_eq!(format_source_app_fallback("MSEdge"), "Microsoft Edge");
        assert_eq!(
            format_source_app_fallback(r"C:\Program Files\VideoLAN\VLC\vlc.exe"),
            "VLC"
        );
        assert_eq!(format_source_app_fallback("foobar2000.exe"), "foobar2000");
    }

    #[test]
    fn raw_ids_never_reach_the_title_artist_or_app_name() {
        let riot = "com.riotgames.RiotClient";
        assert!(is_raw_app_id(riot, ""));
        assert!(is_raw_app_id("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", ""));
        assert!(is_raw_app_id("Spotify.exe", "x"));
        assert!(is_raw_app_id("RiotClientServices", "RiotClientServices.exe"), "the process name");
        assert!(is_raw_app_id("msedge", "MSEdge"), "the source app id");
        assert!(!is_raw_app_id("Sample Artist", "Spotify.exe"));
        assert!(!is_raw_app_id("Mr. Brightside", "Spotify.exe"));
        assert!(!is_raw_app_id("AC/DC", "Spotify.exe"));
        assert!(!is_raw_app_id("", riot));

        assert_eq!(friendly_app_name("Riot Client", riot), "Riot Client");
        assert_eq!(friendly_app_name("", riot), "RiotClient");
        assert_eq!(friendly_app_name(riot, riot), "RiotClient");
        assert_eq!(friendly_app_name("", "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "ZuneMusic");
        assert_eq!(friendly_app_name("", ""), "");

        let mut st = StoredMediaState { status: PlaybackState::Playing, app_name: "Riot Client".into(), ..Default::default() };
        st.track = Some(TrackIdentity::new(riot, "Arcane Theme", riot));
        let p = st.to_payload(Instant::now());
        assert_eq!((p.title.as_str(), p.artist.as_str(), p.app_name.as_str()), ("Arcane Theme", "", "Riot Client"));
        assert_eq!(p.source_app_id, riot, "controls still target the real session");
        st.track = Some(TrackIdentity::new(riot, riot, ""));
        st.app_name = riot.into();
        let p = st.to_payload(Instant::now());
        assert_eq!((p.title.as_str(), p.app_name.as_str()), ("", "RiotClient"));
    }

    #[test]
    fn timeline_position_extrapolates_only_while_playing_and_clamps() {
        let now_unix_ms = 1_700_000_010_000u64;
        // 5 seconds ago in Windows FILETIME ticks
        let updated_ticks =
            WINDOWS_TO_UNIX_EPOCH_TICKS + ((now_unix_ms - 5_000) as i64 * TICKS_PER_MS);
        let end_ticks = 240_000 * TICKS_PER_MS;
        let pos_ticks = 30_000 * TICKS_PER_MS;

        // Playing: 30s + 5s = 35s
        assert_eq!(
            compute_timeline_position_ms(
                0,
                end_ticks,
                pos_ticks,
                updated_ticks,
                PlaybackState::Playing,
                1.0,
                now_unix_ms,
                true
            ),
            (35_000, 240_000)
        );

        // Paused: stays at 30s
        assert_eq!(
            compute_timeline_position_ms(
                0,
                end_ticks,
                pos_ticks,
                updated_ticks,
                PlaybackState::Paused,
                1.0,
                now_unix_ms,
                true
            ),
            (30_000, 240_000)
        );

        // Untrusted LastUpdatedTime (e.g. stale after resume): stays at 30s
        assert_eq!(
            compute_timeline_position_ms(
                0,
                end_ticks,
                pos_ticks,
                updated_ticks,
                PlaybackState::Playing,
                1.0,
                now_unix_ms,
                false
            ),
            (30_000, 240_000)
        );

        // Clamps to duration
        let near_end_ticks = 238_000 * TICKS_PER_MS;
        assert_eq!(
            compute_timeline_position_ms(
                0,
                end_ticks,
                near_end_ticks,
                updated_ticks,
                PlaybackState::Playing,
                1.0,
                now_unix_ms,
                true
            ),
            (240_000, 240_000)
        );
    }

    #[test]
    fn payload_omits_cover_art_when_unchanged_and_serializes_null_when_cleared() {
        let unchanged = MediaPayload {
            status: PlaybackState::Playing,
            title: "Night Drive".to_string(),
            artist: "Sample".to_string(),
            app_name: "Spotify".to_string(),
            source_app_id: "SpotifyAB.SpotifyMusic!Spotify".to_string(),
            position_ms: 10_000,
            duration_ms: 200_000,
            playback_rate: 1.0,
            controls: MediaControls {
                can_previous: true,
                can_play_pause: true,
                can_next: true,
                can_seek: false,
            },
            art_revision: 2,
            cover_art: None,
        };
        let json = serde_json::to_value(&unchanged).unwrap();
        assert!(json.get("cover_art").is_none());
        assert_eq!(
            json.get("source_app_id"),
            Some(&serde_json::Value::String(
                "SpotifyAB.SpotifyMusic!Spotify".to_string()
            ))
        );

        let cleared = MediaPayload {
            cover_art: Some(None),
            ..unchanged
        };
        let json_cleared = serde_json::to_value(&cleared).unwrap();
        assert_eq!(json_cleared.get("cover_art"), Some(&serde_json::Value::Null));
    }

    #[test]
    fn control_matches_session_guards_against_fallback_player_mismatch() {
        assert!(control_matches_session("MSEdge", Some("MSEdge")));
        assert!(control_matches_session(" MSEdge ", Some("MSEdge")));
        assert!(!control_matches_session("Spotify.exe", Some("MSEdge")));
        assert!(control_matches_session("Spotify.exe", None));
        assert!(control_matches_session("Spotify.exe", Some("")));
        assert!(control_matches_session("Spotify.exe", Some("   ")));
    }

    #[test]
    fn bounded_cover_art_size_scales_down_and_rejects_bombs() {
        assert_eq!(bounded_cover_art_size(0, 100), None);
        assert_eq!(bounded_cover_art_size(100, 0), None);
        assert_eq!(bounded_cover_art_size(MAX_COVER_ART_SRC_DIM + 1, 100), None);
        assert_eq!(bounded_cover_art_size(100, MAX_COVER_ART_SRC_DIM + 1), None);

        // Within limit: preserved as-is.
        assert_eq!(bounded_cover_art_size(64, 64), Some((64, 64)));
        assert_eq!(bounded_cover_art_size(128, 96), Some((128, 96)));

        // Larger than 128px: downscaled preserving aspect ratio.
        assert_eq!(bounded_cover_art_size(512, 512), Some((128, 128)));
        assert_eq!(bounded_cover_art_size(1000, 500), Some((128, 64)));
        assert_eq!(bounded_cover_art_size(300, 600), Some((64, 128)));
    }

    #[test]
    fn decode_cover_art_bounded_decodes_and_scales_png_and_rejects_svg() {
        let gfx = crate::ui::surface::Graphics::new().expect("Graphics::new failed");
        let wic: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .expect("WIC factory");

        // Render a 256x128 synthetic PNG via DibSurface -> temp file -> read bytes.
        let tmp = std::env::temp_dir().join(format!(
            "margin-cover-art-test-{}.png",
            std::process::id()
        ));
        crate::ui::surface::DibSurface::render_to_png(
            gfx,
            256.0,
            128.0,
            96,
            crate::ui::tokens::rgb(0xE0, 0x40, 0x2F),
            &tmp,
            |_| Ok(()),
        )
        .expect("write test PNG");
        let png_bytes = std::fs::read(&tmp).expect("read test PNG");
        let _ = std::fs::remove_file(&tmp);

        let decoded = decode_cover_art_bounded(&png_bytes, &wic).expect("decode bounded PNG");
        assert_eq!((decoded.width, decoded.height), (128, 64));
        assert_eq!(decoded.pbgra.len(), (128 * 64 * 4) as usize);

        // SVG and oversized payloads are rejected before touching WIC.
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><rect width='10' height='10'/></svg>";
        assert!(decode_cover_art_bounded(svg, &wic).is_none());
        let mut oversized = vec![0u8; MAX_COVER_ART_BYTES + 1];
        oversized[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        assert!(decode_cover_art_bounded(&oversized, &wic).is_none());
    }
}

#[cfg(test)]
mod non_ascii_source_tests {
    #[test]
    fn non_ascii_app_ids_do_not_split_a_character() {
        assert_eq!(super::format_source_app_fallback("Nhạc.exe"), "Nhạc");
        assert_eq!(super::format_source_app_fallback("abcạ"), "abcạ");
        assert_eq!(super::format_source_app_fallback("ạ.EXE"), "ạ");
    }
}
