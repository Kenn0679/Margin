use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{BOOL, E_FAIL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, MapWindowPoints, StretchDIBits,
    BITMAPINFO, BI_RGB, DIB_RGB_COLORS, HDC, PAINTSTRUCT, SRCCOPY};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{RegisterPowerSettingNotification, POWERBROADCAST_SETTING};
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{ColorMode, MarginConfig, WallpaperConfig, WallpaperMode, WallpaperPreset};
use crate::logger;
use crate::ui::surface::ImageData;

mod audio;
mod render;
mod cache;
pub(crate) mod feeds;
pub(crate) mod live;
mod video;

/// Live video wallpaper audio volume (`0..=100`). Applied immediately without restarting video.
static LIVE_VIDEO_VOLUME: AtomicU32 = AtomicU32::new(0);

/// Sets live video wallpaper audio volume (`0..=100`) and wakes the primary wallpaper worker.
pub fn set_live_video_volume(volume: u32) {
    let clamped = volume.min(100);
    if LIVE_VIDEO_VOLUME.swap(clamped, Ordering::AcqRel) != clamped {
        CONTROLLER.with(|controller| {
            if let Ok(c) = controller.try_borrow() {
                for (req, worker) in c.displays.values() {
                    if req.is_primary && req.config.mode == WallpaperMode::Video {
                        worker.signal.wake();
                    }
                }
            }
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VideoStatus {
    Unselected,
    Missing,
    Undecodable,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VideoFileStamp {
    volume: u32,
    identity: u64,
    written: u64,
    size: u64,
}

pub(crate) fn video_file_stamp(config: &WallpaperConfig) -> Option<VideoFileStamp> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    if config.mode != WallpaperMode::Video || config.video_path.is_empty() { return None; }
    let file = std::fs::File::open(&config.video_path).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info).ok()?; }
    let wide = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    Some(VideoFileStamp {
        volume: info.dwVolumeSerialNumber,
        identity: wide(info.nFileIndexHigh, info.nFileIndexLow),
        written: wide(info.ftLastWriteTime.dwHighDateTime, info.ftLastWriteTime.dwLowDateTime),
        size: wide(info.nFileSizeHigh, info.nFileSizeLow),
    })
}

pub(crate) fn settings_preview(display: &str, config: &WallpaperConfig) -> (VideoStatus, Option<ImageData>) {
    match config.mode {
        WallpaperMode::Video if config.video_path.is_empty() => (VideoStatus::Unselected, None),
        WallpaperMode::Video => {
            let path = std::path::Path::new(&config.video_path);
            if !path.is_file() { return (VideoStatus::Missing, None); }
            let image = in_com(|| video::preview(path)).ok();
            let status = if image.is_some() { VideoStatus::Ready } else { VideoStatus::Undecodable };
            (status, image)
        }
        WallpaperMode::Static => {
            let image = feeds::current(display, config).and_then(|path| in_com(|| {
                let bounds = RECT { left: 0, top: 0, right: 640, bottom: 360 };
                cache::raster(&path, bounds, &[bounds])
            }).ok());
            (VideoStatus::Unselected, image)
        }
        WallpaperMode::InkShader => (VideoStatus::Unselected, Some(shader_still(config.shader_preset))),
    }
}

pub(crate) fn raster_glass_wallpaper(path: &std::path::Path, bounds: RECT) -> Result<ImageData> {
    cache::raster_glass(path, bounds)
}

fn in_com<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()?; }
    let _apartment = Apartment;
    work()
}

pub(crate) fn shader_still(preset: WallpaperPreset) -> ImageData {
    let (width, height) = (320, 180);
    let mut pbgra = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
            let strength = match preset {
                WallpaperPreset::Topographic => {
                    let f = (u * 8.0).sin() + (v * 7.0).cos() + ((u + v) * 9.0).sin() * 0.35;
                    1.0 - (f * 14.0).sin().abs().min(1.0)
                }
                WallpaperPreset::InkEmbers => {
                    let f = ((u * 18.0 + v * 7.0).sin() * (v * 23.0).cos()).abs();
                    f.powi(10) * (1.0 - v)
                }
                WallpaperPreset::AudioWaves => {
                    let band = ((v - 0.5) * 75.0 + (u * 13.0).sin() * 3.0).sin().abs();
                    (1.0 - band).powi(4) * (1.0 - (v - 0.5).abs() * 2.0).powi(5)
                }
            };
            pbgra.extend_from_slice(&[21 + (44.0 * strength) as u8, 20 + (47.0 * strength) as u8,
                18 + (173.0 * strength) as u8, 255]);
        }
    }
    ImageData { width: width as u32, height: height as u32, pbgra }
}

#[cfg(test)]
#[test]
fn settings_wallpaper_media_foundation_decodes_local_fixture() {
    let Some(path) = std::env::var_os("MARGIN_WALLPAPER_SMOKE_VIDEO") else { return; };
    let config = WallpaperConfig { mode: WallpaperMode::Video, video_path: path.to_string_lossy().into_owned(), ..WallpaperConfig::default() };
    let (status, frame) = settings_preview("DISPLAY1", &config);
    assert_eq!(status, VideoStatus::Ready, "{}", config.video_path);
    let frame = frame.unwrap();
    assert!(frame.width > 0 && frame.width <= 640 && frame.height > 0 && frame.height <= 360);
    assert!(frame.pbgra.as_chunks::<4>().0.iter().any(|pixel| pixel[..3] != [0, 0, 0]));
}

const DESKTOP_SPAWN_WORKER: u32 = 0x052c;
const SESSION_LOCK: usize = 0x7;
const SESSION_UNLOCK: usize = 0x8;

#[derive(Clone, PartialEq, Eq)]
struct Request {
    config: WallpaperConfig,
    theme: ColorMode,
    bounds: RECT,
    is_primary: bool,
    shader_phase_ms: u64,
    image: Option<std::path::PathBuf>,
}

#[derive(Default)]
struct RunState {
    paused_by_system: bool,
    occluded: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Tick {
    Paused,
    CheckOcclusion,
    Render,
}

impl RunState {
    fn tick(&self) -> Tick {
        if self.paused_by_system {
            Tick::Paused
        } else if self.occluded {
            Tick::CheckOcclusion
        } else {
            Tick::Render
        }
    }
}

#[derive(Default)]
struct Controller {
    displays: BTreeMap<String, (Request, Worker)>,
    modes: BTreeMap<String, WallpaperMode>,
    locked: bool,
    display_off: bool,
    power: bool,
    maximized: Vec<String>,
    failures: BTreeMap<String, u8>,
}

struct Worker {
    signal: Arc<Signal>,
    thread: JoinHandle<()>,
}

struct Signal {
    wake: OwnedHandle,
    pause: AtomicBool,
    stop: AtomicBool,
    failed: AtomicBool,
    shown: AtomicBool,
}

impl Signal {
    fn wake(&self) {
        let _ = unsafe {
            SetEvent(windows::Win32::Foundation::HANDLE(
                self.wake.as_raw_handle(),
            ))
        };
    }

    fn set_paused(&self, paused: bool) {
        if self.pause.swap(paused, Ordering::AcqRel) != paused {
            self.wake();
        }
    }
}

thread_local! {
    static CONTROLLER: RefCell<Controller> = RefCell::new(Controller::default());
    static SESSION_WINDOW: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

pub fn init(hwnd: HWND, cfg: &MarginConfig) {
    SESSION_WINDOW.with(|window| window.set(hwnd));
    apply_config(cfg);
}

pub fn apply_config(cfg: &MarginConfig) {
    set_live_video_volume(cfg.wallpaper.video_volume);
    let monitors = crate::monitor::enumerate_monitors();
    let requests = display_requests(cfg, &monitors);
    let modes = monitors.iter().map(|monitor| {
        (monitor.name.clone(), cfg.wallpaper_for(&monitor.name).mode)
    }).collect();
    feeds::configure(monitors.iter().map(|monitor| (monitor.name.as_str(), cfg.wallpaper_for(&monitor.name))));
    if CONTROLLER.with(|controller| {
        let mut controller = controller.borrow_mut();
        // An invalid or empty live source may not produce a worker request.
        let old_modes = std::mem::replace(&mut controller.modes, modes);
        controller.reconcile(requests) || old_modes != controller.modes
    }) {
        crate::ui::liquid_capture::invalidate(None);
    }
    watch_display_power();
}

fn display_requests(cfg: &MarginConfig, monitors: &[crate::monitor::MonitorInfo]) -> BTreeMap<String, Request> {
    monitors.iter().filter_map(|monitor| {
        let config = cfg.wallpaper_for(&monitor.name);
        let image = feeds::current(&monitor.name, config);
        match config.mode {
            WallpaperMode::Static if image.is_none() => return None,
            WallpaperMode::Video if config.video_path.is_empty() => return None,
            _ => {}
        }
        let phase = monitor.name.bytes().fold(0_u64, |value, byte| (value * 31 + u64::from(byte)) % 8000);
        let shader_phase_ms = if config.mode == WallpaperMode::InkShader && !monitor.is_primary { phase } else { 0 };
        let mut normalized = config.clone();
        // Volume is applied live via LIVE_VIDEO_VOLUME and must never restart the video renderer.
        normalized.video_volume = 0;
        Some((monitor.name.clone(), Request {
            config: normalized, theme: cfg.appearance.mode, bounds: monitor.bounds, is_primary: monitor.is_primary, shader_phase_ms, image,
        }))
    }).collect()
}

pub fn shell_changed() {
    CONTROLLER.with(|controller| controller.borrow_mut().stop_all());
    display_changed();
}

pub fn display_changed() {
    apply_config(&crate::config::current_payload().config);
}

pub fn visibility_changed(maximized: Vec<String>) {
    CONTROLLER.with(|controller| {
        let mut controller = controller.borrow_mut();
        controller.maximized = maximized;
        controller.sync_pause();
    });
}

pub fn session_changed(event: usize) {
    if matches!(event, SESSION_LOCK | SESSION_UNLOCK) {
        CONTROLLER.with(|controller| {
            let mut controller = controller.borrow_mut();
            controller.locked = event == SESSION_LOCK;
            controller.sync_pause();
        });
    }
}

/// Registered once a wallpaper runs, for the life of the process. Windows reports the current
/// state at once, so no `CONTROLLER` borrow may be held here.
fn watch_display_power() {
    let wanted = CONTROLLER.with(|c| {
        let c = c.borrow();
        !c.power && !c.displays.is_empty()
    });
    if !wanted {
        return;
    }
    let window = windows::Win32::Foundation::HANDLE(SESSION_WINDOW.with(Cell::get).0);
    match unsafe { RegisterPowerSettingNotification(window, &GUID_CONSOLE_DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE) } {
        Ok(_) => CONTROLLER.with(|c| c.borrow_mut().power = true),
        Err(error) => logger::warn(format!("wallpaper display notifications: {error}")),
    }
}

/// `PBT_POWERSETTINGCHANGE` from the registration above; 0 is display off.
///
/// # Safety
/// `lparam` must be the message's `POWERBROADCAST_SETTING` pointer.
pub unsafe fn power_setting(lparam: LPARAM) {
    let Some(setting) = (unsafe { (lparam.0 as *const POWERBROADCAST_SETTING).as_ref() }) else { return };
    if setting.PowerSetting == GUID_CONSOLE_DISPLAY_STATE && setting.DataLength >= 1 {
        let off = setting.Data[0] == 0;
        CONTROLLER.with(|controller| {
            if let Ok(mut controller) = controller.try_borrow_mut() {
                controller.display_off = off;
                controller.sync_pause();
            }
        });
    }
}

pub fn shutdown() {
    CONTROLLER.with(|controller| {
        let mut controller = controller.borrow_mut();
        controller.stop_all();
    });
}

impl Controller {
    fn should_pause(&self, display: &str) -> bool {
        self.locked || self.display_off || crate::appbar::is_monitor_fullscreen(display) || self.maximized.iter().any(|name| name == display)
    }

    fn sync_pause(&self) {
        for (display, (_, worker)) in &self.displays {
            worker.signal.set_paused(self.should_pause(display));
        }
    }

    fn reconcile(&mut self, requests: BTreeMap<String, Request>) -> bool {
        let displays = &self.displays;
        let failures = &mut self.failures;
        // A changed request starts with a clean count.
        failures.retain(|display, _| {
            displays.get(display).is_none_or(|(active, _)| requests.get(display) == Some(active))
        });
        let stale: Vec<_> = displays.iter().filter(|(display, (active, worker))| {
            requests.get(*display) != Some(active)
                || worker.thread.is_finished() && !worker.signal.failed.load(Ordering::Acquire)
        }).map(|(display, _)| display.clone()).collect();
        let changed = !stale.is_empty() || requests.keys().any(|display| !displays.contains_key(display));
        for display in stale {
            if let Some((_, worker)) = self.displays.remove(&display) { worker.stop(); }
        }
        for (display, request) in requests {
            if self.displays.contains_key(&display) { continue; }
            let paused = self.should_pause(&display);
            match Worker::start(display.clone(), request.clone(), paused) {
                Ok(worker) => { self.displays.insert(display, (request, worker)); }
                Err(error) => {
                    logger::warn(format!("wallpaper startup on {display}: {error}"));
                }
            }
        }
        self.sync_pause();
        changed
    }

    /// Drops the failed worker so the next reconcile starts a new one, unless it was already
    /// replaced or has failed too often.
    fn retry(&mut self, display: &str, signal: &Arc<Signal>, ran: Duration) -> bool {
        let current = self.displays.get(display).is_some_and(|(_, worker)| Arc::ptr_eq(&worker.signal, signal));
        if !current || !allow_retry(self.failures.entry(display.to_owned()).or_default(), ran) {
            return false;
        }
        if let Some((_, worker)) = self.displays.remove(display) { worker.stop(); }
        true
    }

    fn stop_all(&mut self) {
        for (_, (_, worker)) in std::mem::take(&mut self.displays) { worker.stop(); }
    }
}

impl Worker {
    fn start(display: String, request: Request, paused: bool) -> Result<Self> {
        let event = unsafe { CreateEventW(None, false, false, None)? };
        let signal = Arc::new(Signal {
            wake: unsafe { OwnedHandle::from_raw_handle(event.0) },
            stop: AtomicBool::new(false),
            pause: AtomicBool::new(paused),
            failed: AtomicBool::new(false),
            shown: AtomicBool::new(false),
        });
        let run_signal = signal.clone();
        let thread = thread::Builder::new().name(format!("margin-wallpaper-{display}"))
            .spawn(move || {
                let started = Instant::now();
                if let Err(error) = run(&display, &request, &run_signal) {
                    logger::warn(format!("wallpaper renderer on {display}: {error}"));
                    retry_later(display, started.elapsed(), &run_signal);
                }
            }).map_err(|error| Error::new(E_FAIL, error.to_string()))?;
        Ok(Self { signal, thread })
    }

    fn stop(self) {
        self.signal.stop.store(true, Ordering::Release);
        self.signal.wake();
        let _ = self.thread.join();
    }
}

const RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_RETRIES: u8 = 3;

/// Runs on the dying worker: give the driver time to come back, then ask for a new renderer.
fn retry_later(display: String, ran: Duration, signal: &Arc<Signal>) {
    // Set first: an unrelated reconcile must leave this worker to the retry.
    signal.failed.store(true, Ordering::Release);
    let wake = windows::Win32::Foundation::HANDLE(signal.wake.as_raw_handle());
    let deadline = Instant::now() + RETRY_DELAY;
    while !signal.stop.load(Ordering::Acquire) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            let signal = signal.clone();
            let _ = crate::app::AppHandle.run_on_main_thread(move || {
                let again = CONTROLLER.with(|c| c.borrow_mut().retry(&display, &signal, ran));
                if again {
                    display_changed();
                }
            });
            return;
        }
        unsafe { windows::Win32::System::Threading::WaitForSingleObject(wake, left.as_millis() as u32) };
    }
}

/// Three quick failures in a row stop the retries, so a broken video cannot loop.
fn allow_retry(failures: &mut u8, ran: Duration) -> bool {
    if ran > Duration::from_secs(60) {
        *failures = 0;
    }
    *failures = failures.saturating_add(1);
    *failures <= MAX_RETRIES
}

fn show_host(hwnd: HWND, display: &str, bounds: RECT) -> Result<()> {
    unsafe {
        SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
    }
    logger::info(format!("wallpaper visible on {display}: {},{} {}x{}", bounds.left, bounds.top,
        bounds.right - bounds.left, bounds.bottom - bounds.top));
    Ok(())
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn run(display: &str, request: &Request, signal: &Signal) -> Result<()> {
    let wake = windows::Win32::Foundation::HANDLE(signal.wake.as_raw_handle());
    let wait = |milliseconds| unsafe {
        MsgWaitForMultipleObjectsEx(
            Some(&[wake]),
            milliseconds,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        )
    };
    while signal.pause.load(Ordering::Acquire) && !signal.stop.load(Ordering::Acquire) {
        wait(INFINITE);
        pump_messages();
    }
    if signal.stop.load(Ordering::Acquire) {
        return Ok(());
    }

    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let _apartment = Apartment;
    if let Some(path) = request.image.as_deref() {
        let image = cache::raster(path, request.bounds, &[request.bounds])?;
        let host = DesktopWindow::create(request.bounds, Some(image))?;
        if signal.stop.load(Ordering::Acquire) { return Ok(()); }
        show_host(host.0, display, request.bounds)?;
        signal.shown.store(true, Ordering::Release);
        while !signal.stop.load(Ordering::Acquire) && unsafe { IsWindow(host.0).as_bool() } {
            pump_messages();
            if !signal.stop.load(Ordering::Acquire) && unsafe { IsWindow(host.0).as_bool() } {
                wait(INFINITE);
            }
        }
        return Ok(());
    }
    let host = DesktopWindow::create(request.bounds, None)?;
    let mut surface = render::Renderer::new(host.0, request)?;
    let mut visibility = RunState::default();
    let interval = Duration::from_secs_f64(1.0 / f64::from(request.config.fps_cap));
    let mut next_frame = Instant::now();
    let mut elapsed = Duration::from_millis(request.shader_phase_ms);
    let mut prior_frame = None;
    let mut shown = false;
    let mut audio_engine: Option<audio::WallpaperAudio> = None;
    let mut audio_failed = false;
    let mut audio_fade = audio::VolumeFade::default();
    let mut other_audio = audio::OtherAudioProbe::default();
    let mut last_vol_seen = LIVE_VIDEO_VOLUME.load(Ordering::Acquire);
    while !signal.stop.load(Ordering::Acquire) && unsafe { IsWindow(host.0).as_bool() } {
        pump_messages();
        visibility.paused_by_system = signal.pause.load(Ordering::Acquire);
        let now = Instant::now();
        let vol = LIVE_VIDEO_VOLUME.load(Ordering::Acquire);
        let want_audio = audio::should_play_audio_on_display(request.is_primary, request.config.mode, vol);
        if !want_audio {
            if audio_engine.take().is_some() {
                audio_fade.set_immediate(0.0);
            }
            audio_failed = false;
        } else if audio_engine.is_none() && !audio_failed {
            match audio::WallpaperAudio::open(&request.config.video_path) {
                Ok(engine) => {
                    audio_engine = Some(engine);
                    audio_fade.set_immediate(0.0);
                }
                Err(error) => {
                    logger::warn(format!("wallpaper audio unavailable on {display}: {error}"));
                    audio_failed = true;
                }
            }
        }
        if let Some(engine) = audio_engine.as_mut() {
            if engine.has_error() {
                logger::warn(format!("wallpaper audio playback error on {display}"));
                audio_engine = None;
                audio_failed = true;
            } else {
                let other_playing = other_audio.is_other_app_playing(now);
                let target = audio::target_gain(visibility.paused_by_system, other_playing, vol);
                if vol != last_vol_seen && !audio::should_mute_audio(visibility.paused_by_system, other_playing, vol) {
                    // Live slider drag updates audible volume immediately without 300 ms lag.
                    audio_fade.set_immediate(target);
                } else {
                    audio_fade.set_target(target, now);
                }
                let gain = audio_fade.sample(now);
                let should_run = !visibility.paused_by_system;
                // Only sync audio position to video while video is actively rendering (not occluded).
                let sync_pos = (!visibility.occluded && should_run)
                    .then(|| surface.video_position_secs())
                    .flatten();
                engine.apply(gain, should_run, sync_pos, now);
            }
        }
        last_vol_seen = vol;
        let audio_active = audio_engine.is_some();
        let audio_fading = audio_active && audio_fade.is_fading();

        match visibility.tick() {
            Tick::Paused => {
                prior_frame = None;
                surface.idle();
                if audio_fading {
                    wait(33);
                } else {
                    wait(INFINITE);
                }
            }
            Tick::CheckOcclusion => {
                prior_frame = None;
                surface.idle();
                visibility.occluded = surface.occluded()?;
                if visibility.occluded {
                    // Ordinary windows covering desktop do NOT mute audio: keep fade/probe responsive.
                    wait(if audio_fading { 33 } else if audio_active { 250 } else { 500 });
                }
            }
            Tick::Render => {
                let now = Instant::now();
                if now < next_frame {
                    let until_frame = ((next_frame - now).as_millis() as u32).max(1);
                    wait(if audio_fading { until_frame.min(33) } else { until_frame });
                    continue;
                }
                if let Some(previous) = prior_frame.replace(now) {
                    elapsed += now - previous;
                }
                if let Some(occluded) = surface.draw(elapsed)? {
                    visibility.occluded = occluded;
                    if !shown && !occluded {
                        show_host(host.0, display, request.bounds)?;
                        shown = true;
                        signal.shown.store(true, Ordering::Release);
                    }
                }
                next_frame = now + interval;
            }
        }
    }
    Ok(())
}

fn pump_messages() {
    unsafe {
        let mut message = MSG::default();
        while PeekMessageW(&mut message, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Explorer's raised desktop keeps icons and its wallpaper sibling in Progman.
/// Older shell layouts put the icon view and background WorkerW in separate top-level windows.
fn desktop_layer(progman: HWND) -> Result<(HWND, HWND)> {
    let child = |parent, name| unsafe { FindWindowExW(parent, HWND::default(), name, None) };
    if let Ok(icons) = child(progman, w!("SHELLDLL_DefView")) {
        return Ok((progman, icons));
    }
    if let Ok(worker) = child(progman, w!("WorkerW")) {
        if child(worker, w!("SHELLDLL_DefView")).is_err() {
            return Ok((worker, HWND_TOP));
        }
    }

    unsafe extern "system" fn find_icon_host(hwnd: HWND, data: LPARAM) -> BOOL {
        if unsafe { FindWindowExW(hwnd, HWND::default(), w!("SHELLDLL_DefView"), None).is_ok() } {
            unsafe { *(data.0 as *mut HWND) = hwnd };
            BOOL(0)
        } else {
            BOOL(1)
        }
    }
    let mut icon_host = HWND::default();
    let _ = unsafe {
        EnumWindows(
            Some(find_icon_host),
            LPARAM((&mut icon_host as *mut HWND) as isize),
        )
    };
    if !icon_host.0.is_null() {
        let mut after = icon_host;
        while let Ok(worker) = unsafe { FindWindowExW(HWND::default(), after, w!("WorkerW"), None) }
        {
            if child(worker, w!("SHELLDLL_DefView")).is_err() {
                return Ok((worker, HWND_TOP));
            }
            after = worker;
        }
    }
    Err(Error::new(
        E_FAIL,
        "Explorer did not expose a wallpaper layer beneath its desktop icons",
    ))
}

struct DesktopWindow(HWND, Option<Box<ImageData>>);

impl DesktopWindow {
    fn create(bounds: RECT, image: Option<ImageData>) -> Result<Self> {
        unsafe {
            let progman = FindWindowW(w!("Progman"), None)
                .map_err(|error| Error::new(E_FAIL, format!("FindWindow Progman: {error}")))?;
            SendMessageTimeoutW(
                progman,
                DESKTOP_SPAWN_WORKER,
                WPARAM(0xD),
                LPARAM(1),
                SMTO_ABORTIFHUNG,
                1000,
                None,
            );
            let (parent, after) = match desktop_layer(progman) {
                Ok(layer) => layer,
                Err(_) => {
                    SendMessageTimeoutW(
                        progman,
                        DESKTOP_SPAWN_WORKER,
                        WPARAM(0),
                        LPARAM(0),
                        SMTO_ABORTIFHUNG,
                        1000,
                        None,
                    );
                    desktop_layer(progman)?
                }
            };

            let instance = GetModuleHandleW(None)?.into();
            let class = w!("MarginWallpaper");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wallpaper_window_proc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let previous_dpi = SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(parent));
            let raised = parent == progman;
            let composited = if raised {
                WS_EX_LAYERED
            } else if image.is_none() {
                WS_EX_NOREDIRECTIONBITMAP
            } else {
                WINDOW_EX_STYLE::default()
            };
            let created = CreateWindowExW(
                composited | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
                class,
                w!("Margin Live Wallpaper"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                HWND::default(),
                None,
                instance,
                None,
            );
            let attached = created.map(|hwnd| {
                let host = Self(hwnd, image.map(Box::new));
                SetWindowLongPtrW(host.0, GWL_STYLE, WS_CHILD.0 as isize);
                let parent_result = SetParent(host.0, parent);
                (host, parent_result)
            });
            if !previous_dpi.0.is_null() {
                SetThreadDpiAwarenessContext(previous_dpi);
            }
            let (host, parent_result) = attached
                .map_err(|error| Error::new(E_FAIL, format!("Create wallpaper child: {error}")))?;
            if GetParent(host.0).ok() != Some(parent) {
                return Err(Error::new(
                    E_FAIL,
                    format!("SetParent wallpaper: {parent_result:?}"),
                ));
            }
            if raised {
                SetLayeredWindowAttributes(
                    host.0,
                    windows::Win32::Foundation::COLORREF(0),
                    255,
                    LWA_ALPHA,
                )
                .map_err(|error| Error::new(E_FAIL, format!("Wallpaper layer opacity: {error}")))?;
            }
            if let Some(image) = host.1.as_deref() {
                SetWindowLongPtrW(host.0, GWLP_USERDATA, image as *const ImageData as isize);
            }
            let mut origin = [POINT {
                x: bounds.left,
                y: bounds.top,
            }];
            MapWindowPoints(HWND::default(), parent, &mut origin);
            SetWindowPos(
                host.0,
                after,
                origin[0].x,
                origin[0].y,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                SWP_NOACTIVATE,
            )
            .map_err(|error| Error::new(E_FAIL, format!("Wallpaper bounds: {error}")))?;
            Ok(host)
        }
    }
}

impl Drop for DesktopWindow {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

fn paint_bitmap(dc: HDC, width: i32, height: i32, image: &ImageData) {
    let mut bitmap = BITMAPINFO::default();
    bitmap.bmiHeader.biSize = std::mem::size_of_val(&bitmap.bmiHeader) as u32;
    bitmap.bmiHeader.biWidth = image.width as i32;
    bitmap.bmiHeader.biHeight = -(image.height as i32);
    bitmap.bmiHeader.biPlanes = 1;
    bitmap.bmiHeader.biBitCount = 32;
    bitmap.bmiHeader.biCompression = BI_RGB.0;
    unsafe {
        StretchDIBits(dc, 0, 0, width, height, 0, 0, image.width as i32, image.height as i32,
            Some(image.pbgra.as_ptr().cast()), &bitmap, DIB_RGB_COLORS, SRCCOPY);
    }
}

unsafe extern "system" fn wallpaper_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => unsafe {
            let image = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ImageData;
            if let Some(image) = image.as_ref() {
                let mut paint = PAINTSTRUCT::default();
                let mut client = RECT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                let _ = GetClientRect(hwnd, &mut client);
                paint_bitmap(dc, client.right, client.bottom, image);
                let _ = EndPaint(hwnd, &paint);
                LRESULT(0)
            } else { DefWindowProcW(hwnd, msg, wparam, lparam) }
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_renderer_stops_retrying_and_a_healthy_run_resets_the_count() {
        let mut failures = 0;
        let quick = Duration::from_secs(1);
        assert!((0..3).all(|_| allow_retry(&mut failures, quick)));
        assert!(!allow_retry(&mut failures, quick));
        assert!(allow_retry(&mut failures, Duration::from_secs(3600)));
    }


    #[test]
    fn only_unoccluded_and_unlocked_wallpaper_renders() {
        let mut state = RunState::default();
        assert_eq!(state.tick(), Tick::Render);
        state.occluded = true;
        assert_eq!(state.tick(), Tick::CheckOcclusion);
        state.paused_by_system = true;
        assert_eq!(state.tick(), Tick::Paused);
        state.paused_by_system = false;
        assert_eq!(state.tick(), Tick::CheckOcclusion);
        state.occluded = false;
        assert_eq!(state.tick(), Tick::Render);
    }

    #[test]
    fn video_file_stamp_can_detect_a_change_without_decoding() {
        let path = std::env::temp_dir().join(format!("margin-video-stamp-{}.mp4", std::process::id()));
        let config = WallpaperConfig {
            mode: WallpaperMode::Video, video_path: path.to_string_lossy().into_owned(), ..WallpaperConfig::default()
        };
        std::fs::write(&path, b"test").unwrap();
        let original = video_file_stamp(&config).unwrap();
        assert_eq!(video_file_stamp(&config), Some(original));
        std::fs::write(&path, b"replacement").unwrap();
        assert_ne!(video_file_stamp(&config), Some(original));
        std::fs::remove_file(path).unwrap();
        assert_eq!(video_file_stamp(&config), None);
    }

    #[test]
    fn static_wallpaper_paints_the_bitmap_with_gdi() {
        use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, CreateDIBSection, DeleteDC,
            DeleteObject, GetPixel, SelectObject};
        let image = ImageData { width: 1, height: 2, pbgra: vec![0, 0, 255, 255, 255, 0, 0, 255] };
        unsafe {
            let dc = CreateCompatibleDC(None);
            assert!(!dc.is_invalid());
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = std::mem::size_of_val(&info.bmiHeader) as u32;
            info.bmiHeader.biWidth = 2;
            info.bmiHeader.biHeight = -4;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = std::ptr::null_mut();
            let target = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let previous = SelectObject(dc, target);
            paint_bitmap(dc, 2, 4, &image);
            let top = GetPixel(dc, 0, 0).0;
            let bottom = GetPixel(dc, 1, 3).0;
            SelectObject(dc, previous);
            let _ = DeleteObject(target);
            let _ = DeleteDC(dc);
            // HALFTONE scales this 1x2 image. Its output can dither differently
            // across drivers, so check that the two rows keep their dominant colors.
            let dominant = |pixel: u32, shift: u32| {
                let expected = (pixel >> shift) & 0xff;
                (pixel & 0xff000000) == 0 && expected >= 192
                    && [0, 8, 16].into_iter().filter(|channel| *channel != shift)
                        .all(|channel| (pixel >> channel) & 0xff <= 63)
            };
            assert!(dominant(top, 0) && dominant(bottom, 16), "{top:#010x}, {bottom:#010x}");
        }
    }

    #[test]
    fn wallpaper_defaults_and_opts_in_through_toml() {
        assert_eq!(
            toml::from_str::<MarginConfig>("").unwrap().wallpaper,
            WallpaperConfig::default()
        );
        let cfg = crate::config::parse_and_validate(
            "[wallpaper]\nmode='ink_shader'\nshader_preset='audio_waves'\nfps_cap=60",
        )
        .unwrap();
        assert_eq!(cfg.wallpaper.mode, WallpaperMode::InkShader);
        assert_eq!(
            cfg.wallpaper.shader_preset,
            crate::config::WallpaperPreset::AudioWaves
        );
        assert_eq!(cfg.wallpaper.fps_cap, 60);
        assert!(crate::config::parse_and_validate("[wallpaper]\nfps_cap=0").is_err());
        assert!(crate::config::parse_and_validate("[wallpaper]\nvideo_path='Desktop.MP4'").is_ok());
        assert!(
            crate::config::parse_and_validate("[wallpaper]\nvideo_path='Desktop.html'").is_err()
        );
    }

    #[test]
    fn stacked_displays_keep_separate_bounds_and_wallpapers() {
        use crate::monitor::MonitorInfo;
        let primary = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let secondary = RECT { left: -240, top: -1200, right: 1360, bottom: 0 };
        let displays = [
            MonitorInfo { name: "DISPLAY1".into(), bounds: primary, work: primary, dpi: 96, is_primary: true },
            MonitorInfo { name: "DISPLAY2".into(), bounds: secondary, work: secondary, dpi: 120, is_primary: false },
        ];
        let mut cfg = MarginConfig::default();
        cfg.wallpaper.mode = WallpaperMode::InkShader;
        let initial = display_requests(&cfg, &displays);
        assert_eq!(initial["DISPLAY1"].bounds, primary);
        assert_eq!(initial["DISPLAY2"].bounds, secondary);
        assert_ne!(initial["DISPLAY1"].shader_phase_ms, initial["DISPLAY2"].shader_phase_ms);
        cfg.wallpaper_displays.insert("DISPLAY2".into(), WallpaperConfig {
            mode: WallpaperMode::Video, video_path: "second.mp4".into(), ..WallpaperConfig::default()
        });
        let updated = display_requests(&cfg, &displays);
        assert!(updated["DISPLAY1"] == initial["DISPLAY1"]);
        assert_eq!(updated["DISPLAY2"].config.video_path, "second.mp4");
        assert_eq!(updated["DISPLAY2"].shader_phase_ms, 0);
        cfg.wallpaper_displays.insert("DISPLAY2".into(), WallpaperConfig::default());
        assert_eq!(display_requests(&cfg, &displays).len(), 1);
    }
}
