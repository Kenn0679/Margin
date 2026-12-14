use std::cell::{Cell, RefCell};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::{w, Error, Result};
use windows::Win32::Foundation::{BOOL, E_FAIL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::MapWindowPoints;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::{ColorMode, MarginConfig, WallpaperConfig, WallpaperMode, WallpaperPreset};
use crate::logger;
use crate::ui::surface::ImageData;

mod render;
mod cache;
pub(crate) mod feeds;
mod video;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VideoStatus {
    Unselected,
    Missing,
    Undecodable,
    Ready,
}

pub(crate) fn settings_preview(config: &WallpaperConfig) -> (VideoStatus, Option<ImageData>) {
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
            let image = feeds::current(config).and_then(|path| in_com(|| {
                let bounds = RECT { left: 0, top: 0, right: 640, bottom: 360 };
                cache::raster(&path, bounds, &[bounds])
            }).ok());
            (VideoStatus::Unselected, image)
        }
        WallpaperMode::InkShader => (VideoStatus::Unselected, Some(shader_still(config.shader_preset))),
    }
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
    let (status, frame) = settings_preview(&config);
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
    monitors: Vec<RECT>,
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
    request: Option<Request>,
    worker: Option<Worker>,
    registered: bool,
    locked: bool,
}

struct Worker {
    signal: Arc<Signal>,
    thread: JoinHandle<()>,
}

struct Signal {
    wake: OwnedHandle,
    pause: AtomicBool,
    stop: AtomicBool,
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
    feeds::configure(&cfg.wallpaper);
    let image = feeds::current(&cfg.wallpaper);
    if cfg.wallpaper.mode == WallpaperMode::Static && image.is_none() {
        shutdown();
        return;
    }
    let monitors = crate::monitor::enumerate_monitors();
    let Some(bounds) = monitors.iter().map(|m| m.bounds).reduce(|a, b| RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }) else {
        return;
    };
    let request = Request {
        config: cfg.wallpaper.clone(),
        theme: cfg.appearance.mode,
        bounds,
        monitors: monitors.iter().map(|m| m.bounds).collect(),
        image,
    };
    CONTROLLER.with(|controller| {
        let mut controller = controller.borrow_mut();
        if !controller.registered {
            let hwnd = SESSION_WINDOW.with(Cell::get);
            match unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) } {
                Ok(()) => controller.registered = true,
                Err(error) => logger::warn(format!("wallpaper session notifications: {error}")),
            }
        }
        if controller.request.as_ref() == Some(&request) {
            return;
        }
        controller.stop();
        controller.request = Some(request);
        controller.start();
    });
}

pub fn shell_changed() {
    CONTROLLER.with(|controller| {
        let mut controller = controller.borrow_mut();
        controller.stop();
        controller.start();
    });
}

pub fn display_changed() {
    let enabled = CONTROLLER.with(|controller| controller.borrow().request.is_some());
    if enabled {
        apply_config(&crate::config::current_payload().config);
    }
}

pub fn visibility_changed() {
    CONTROLLER.with(|controller| controller.borrow().sync_pause());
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

pub fn shutdown() {
    CONTROLLER.with(|controller| {
        let mut controller = controller.borrow_mut();
        controller.stop();
        controller.request = None;
        if controller.registered {
            let _ = unsafe { WTSUnRegisterSessionNotification(SESSION_WINDOW.with(Cell::get)) };
            controller.registered = false;
        }
    });
}

impl Controller {
    fn system_paused(&self) -> bool {
        self.locked || crate::appbar::any_monitor_fullscreen() || crate::launcher::game_running()
    }

    fn sync_pause(&self) {
        if let Some(worker) = &self.worker {
            worker.signal.set_paused(self.system_paused());
        }
    }

    fn start(&mut self) {
        let Some(request) = self.request.clone() else {
            return;
        };
        if request.config.mode == WallpaperMode::Video && request.config.video_path.is_empty() {
            return;
        }
        let start = || -> Result<Worker> {
            let event = unsafe { CreateEventW(None, false, false, None)? };
            let signal = Arc::new(Signal {
                wake: unsafe { OwnedHandle::from_raw_handle(event.0) },
                stop: AtomicBool::new(false),
                pause: AtomicBool::new(self.system_paused()),
            });
            let run_signal = signal.clone();
            let thread = thread::Builder::new()
                .name("margin-wallpaper".into())
                .spawn(move || {
                    if let Err(error) = run(&request, &run_signal) {
                        logger::warn(format!("wallpaper renderer: {error}"));
                    }
                })
                .map_err(|error| Error::new(E_FAIL, error.to_string()))?;
            Ok(Worker { signal, thread })
        };
        match start() {
            Ok(worker) => self.worker = Some(worker),
            Err(error) => logger::warn(format!("wallpaper startup: {error}")),
        }
    }

    fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.signal.stop.store(true, Ordering::Release);
            worker.signal.wake();
            let _ = worker.thread.join();
        }
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn run(request: &Request, signal: &Signal) -> Result<()> {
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
    let host = DesktopWindow::create(request.bounds)?;
    let mut surface = render::Renderer::new(host.0, request)?;
    let mut visibility = RunState::default();
    let interval = Duration::from_secs_f64(1.0 / f64::from(request.config.fps_cap));
    let mut next_frame = Instant::now();
    let mut elapsed = Duration::ZERO;
    let mut prior_frame = None;
    let mut shown = false;
    while !signal.stop.load(Ordering::Acquire) && unsafe { IsWindow(host.0).as_bool() } {
        pump_messages();
        if shown && request.image.is_some() {
            wait(INFINITE);
            continue;
        }
        visibility.paused_by_system = signal.pause.load(Ordering::Acquire);
        match visibility.tick() {
            Tick::Paused => {
                prior_frame = None;
                wait(INFINITE);
            }
            Tick::CheckOcclusion => {
                prior_frame = None;
                visibility.occluded = surface.occluded()?;
                if visibility.occluded {
                    wait(500);
                }
            }
            Tick::Render => {
                let now = Instant::now();
                if now < next_frame {
                    wait(((next_frame - now).as_millis() as u32).max(1));
                    continue;
                }
                if let Some(previous) = prior_frame.replace(now) {
                    elapsed += now - previous;
                }
                if let Some(occluded) = surface.draw(elapsed)? {
                    visibility.occluded = occluded;
                    if !shown && !occluded {
                        let _ = unsafe { ShowWindow(host.0, SW_SHOWNOACTIVATE) };
                        shown = true;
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

struct DesktopWindow(HWND);

impl DesktopWindow {
    fn create(bounds: RECT) -> Result<Self> {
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
            } else {
                WS_EX_NOREDIRECTIONBITMAP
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
                let host = Self(hwnd);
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
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
