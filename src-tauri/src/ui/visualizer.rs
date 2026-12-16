use std::cell::RefCell;
use std::f32::consts::TAU;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{Error, Result};
use windows::Win32::Foundation::{E_FAIL, HANDLE, HWND, POINT, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_TRANSPARENT,
};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};

use crate::app::AppHandle;
use crate::ui::draw::Painter;
use crate::ui::tokens::Theme;
use crate::ui::window::{
    HitMap, LayeredWindow, WindowConfig, WindowCtx, WindowHandler, WindowMode,
};
use crate::ui::{DpiScale, Rect, Size};

const BANDS: usize = 20;
const SAMPLES: usize = 512;
const HEIGHT: f32 = 24.0;
const WIDTH: f32 = 132.0;
const REVEAL: u32 = 1;
const FADE: u32 = 2;
const DROP: u32 = 3;
/// Strip height at the screen edge while the dock is hidden.
const COMPACT: f32 = 8.0;
const TRANSITION: Duration = Duration::from_millis(160);
const RESTART_AFTER: Duration = Duration::from_secs(30);
const FRAME: Duration = Duration::from_millis(32);
type Levels = [f32; BANDS];

#[derive(Clone, Copy, PartialEq)]
struct Anchor {
    rect: RECT,
    dpi: u32,
    /// Where the window ends: the screen edge over a bottom dock, else 6px over `rect`.
    floor: i32,
    /// The dock is hidden, so the strip sits at the floor.
    low: bool,
}

impl Anchor {
    fn new(rect: RECT, dpi: u32, drop: Option<(i32, bool)>) -> Self {
        let rest = rect.top - DpiScale::from_dpi(dpi).dip_to_px(6.0);
        let (floor, low) = drop.unwrap_or((rest, false));
        Self { rect, dpi, floor, low }
    }

    fn position(self) -> POINT {
        let dpi = DpiScale::from_dpi(self.dpi);
        POINT {
            x: (self.rect.left + self.rect.right - dpi.dip_to_px(WIDTH)) / 2,
            y: self.rect.top - dpi.dip_to_px(HEIGHT + 6.0),
        }
    }

    fn size(self) -> Size {
        let height = DpiScale::from_dpi(self.dpi).px_to_dip(self.floor - self.position().y);
        Size::new(WIDTH, height.max(HEIGHT))
    }
}

/// The strip's bottom and height inside a `window`-tall window, `t` of the way to the floor.
fn strip_box(t: f32, window: f32) -> (f32, f32) {
    (HEIGHT + (window - HEIGHT) * t, HEIGHT + (COMPACT - HEIGHT) * t)
}

struct Frame {
    phase: Option<Levels>,
    posted: bool,
}

struct Capture {
    stop: Arc<OwnedHandle>,
    worker: Option<std::thread::JoinHandle<()>>,
    frames: Arc<Mutex<Frame>>,
    endpoint: String,
    started: Instant,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = unsafe { SetEvent(event_handle(&self.stop)) };
    }
}

struct Strip {
    theme: Theme,
    levels: Levels,
    peaks: Levels,
    sounding: bool,
    /// Drop towards the floor: `0.0` over the dock, `1.0` compact at the screen edge.
    from: f32,
    to: f32,
    window: f32,
}

impl Strip {
    fn drop_at(&self, eased: f32) -> f32 {
        self.from + (self.to - self.from) * eased
    }
}

impl WindowHandler for Arc<Mutex<Strip>> {
    fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        _: &mut HitMap,
        ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        let strip = self.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        let scale = if strip.sounding {
            ctx.animations.eased_progress(REVEAL, now)
        } else {
            1.0 - ctx.animations.eased_progress(FADE, now)
        };
        if scale > 0.0 {
            let t = strip.drop_at(ctx.animations.eased_progress(DROP, now));
            paint_strip(painter, strip.theme, &strip.levels, &strip.peaks, scale, strip_box(t, strip.window))?;
        }
        Ok(())
    }

    fn on_animation_tick(&mut self, now: Instant, ctx: &mut WindowCtx<'_>) {
        if !self.lock().unwrap_or_else(|p| p.into_inner()).sounding && ctx.animations.progress(FADE, now) >= 1.0 {
            // The layered window has no hit regions and will be hidden after this frame.
            let _ = AppHandle.run_on_main_thread(hide_if_silent);
        }
    }
}

fn paint_strip(
    p: &Painter<'_>,
    theme: Theme,
    levels: &Levels,
    peaks: &Levels,
    scale: f32,
    (bottom, full): (f32, f32),
) -> Result<()> {
    let step = WIDTH / BANDS as f32;
    let mut ink = theme.palette.ink;
    let mut accent = theme.palette.accent;
    ink.a *= scale;
    accent.a *= scale;
    for (i, (&level, &peak)) in levels.iter().zip(peaks).enumerate() {
        let x = (i as f32 + 0.5) * step - 1.0;
        let height = (2.0 + level * (full - 3.0)) * scale;
        p.fill_rect(Rect::new(x, bottom - height, 2.0, height), ink)?;
        let cap = (2.0 + peak * (full - 3.0)) * scale;
        p.fill_rect(
            Rect::new(x, (bottom - cap - 1.0).max(bottom - full), 2.0, 1.0),
            accent,
        )?;
    }
    Ok(())
}

struct Visualizer {
    enabled: bool,
    theme: Theme,
    anchor: Option<Anchor>,
    capture: Option<Capture>,
    visual: Option<(LayeredWindow, Arc<Mutex<Strip>>)>,
}

thread_local! {
    static STATE: RefCell<Option<Visualizer>> = const { RefCell::new(None) };
}

pub fn apply_config(cfg: &crate::config::MarginConfig) {
    STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if !cfg.widgets.audio_visualizer_active() {
            *slot = None;
            return;
        }
        let theme = Theme::from_config(cfg);
        let viz = slot.get_or_insert_with(|| Visualizer {
            enabled: true,
            theme,
            anchor: None,
            capture: None,
            visual: None,
        });
        viz.enabled = true;
        viz.theme = theme;
        if let Some((window, strip)) = &viz.visual {
            strip.lock().unwrap_or_else(|p| p.into_inner()).theme = theme;
            window.request_redraw();
        }
    });
    refresh();
}

pub fn refresh() {
    STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(viz) = &mut *slot else { return };
        let anchor = viz.enabled.then(crate::dock::visualizer_anchor).flatten()
            .map(|(rect, dpi, drop)| Anchor::new(rect, dpi, drop));
        let anchor = anchor.or_else(|| {
            if viz.enabled && !crate::config::current_payload().config.dock.enabled {
                let m = crate::monitor::resolve_primary_monitor(Default::default())?;
                if !crate::appbar::is_monitor_fullscreen(&m.name) {
                    let dpi = DpiScale::from_dpi(m.dpi);
                    let work = crate::widgets::effective_work_area(&m);
                    let rect = RECT {
                        top: work.bottom - dpi.dip_to_px(60.0),
                        ..work
                    };
                    return Some(Anchor::new(rect, m.dpi, None));
                }
            }
            None
        });
        if anchor != viz.anchor {
            viz.anchor = anchor;
            if let Some((window, strip)) = &viz.visual {
                if let Some(anchor) = anchor {
                    let now = Instant::now();
                    let to = if anchor.low { 1.0 } else { 0.0 };
                    let slide = {
                        let mut strip = strip.lock().unwrap_or_else(|p| p.into_inner());
                        strip.window = anchor.size().height;
                        let changed = strip.to != to;
                        if changed {
                            strip.from = strip.drop_at(window.eased_progress(DROP, now));
                            strip.to = to;
                        }
                        changed
                    };
                    if slide {
                        let speed = crate::config::current_payload().config.dock.speed;
                        window.start_transition(DROP, Duration::from_millis(speed.slide_ms()), now);
                    }
                    window.set_bounds_dip(anchor.position(), anchor.size(), anchor.dpi);
                } else {
                    viz.visual = None;
                }
            }
        }
        if anchor.is_none() {
            viz.capture = None;
            return;
        }
        let audio = crate::audio_devices::snapshot();
        let endpoint = audio.output.iter().find(|d| d.selected);
        if let (Some(capture), Some(endpoint)) = (&viz.capture, endpoint) {
            let alive = capture.worker.as_ref().is_some_and(|w| !w.is_finished());
            // A dead capture is retried, but not on every dock or window event.
            if capture.endpoint == endpoint.id && (alive || capture.started.elapsed() < RESTART_AFTER) {
                return;
            }
        }
        viz.capture = None;
        viz.visual = None;
        if let Some(endpoint) = endpoint {
            match start_capture(endpoint.id.clone()) {
                Ok(capture) => viz.capture = Some(capture),
                Err(error) => crate::logger::warn(format!("audio visualizer: {error}")),
            }
        }
    });
}

pub fn shutdown() {
    let capture = STATE.with(|slot| slot.borrow_mut().take().and_then(|viz| viz.capture));
    if let Some(mut capture) = capture {
        let worker = capture.worker.take();
        drop(capture);
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

fn hide_if_silent() {
    STATE.with(|slot| {
        if let Some((window, strip)) = slot.borrow().as_ref().and_then(|viz| viz.visual.as_ref()) {
            if !strip.lock().unwrap_or_else(|p| p.into_inner()).sounding {
                window.set_visible(false);
            }
        }
    });
}

/// The strip takes no input, so clicks reach whatever it is drawn over.
fn click_through(hwnd: HWND) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_TRANSPARENT.0 as isize);
    }
}

fn render(frames: &Arc<Mutex<Frame>>) {
    let phase = {
        let mut frames = frames.lock().unwrap_or_else(|p| p.into_inner());
        frames.posted = false;
        frames.phase
    };
    STATE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(viz) = slot.as_mut() else { return };
        if !viz
            .capture
            .as_ref()
            .is_some_and(|capture| Arc::ptr_eq(frames, &capture.frames))
        {
            return;
        }
        if let Some(anchor) = viz.anchor {
            if viz.visual.is_none() && phase.is_some() {
                let Some(gfx) = crate::ui::surface::shared_graphics() else {
                    return;
                };
                let cfg = WindowConfig {
                    title: "Margin Audio Visualizer".into(),
                    mode: WindowMode::Topmost,
                    position_px: anchor.position(),
                    logical_size: anchor.size(),
                    dpi: anchor.dpi,
                    visible: false,
                };
                let strip = Arc::new(Mutex::new(Strip {
                    theme: viz.theme,
                    levels: [0.0; BANDS],
                    peaks: [0.0; BANDS],
                    sounding: false,
                    from: if anchor.low { 1.0 } else { 0.0 },
                    to: if anchor.low { 1.0 } else { 0.0 },
                    window: anchor.size().height,
                }));
                match LayeredWindow::create(gfx, cfg, strip.clone()) {
                    Ok(window) => {
                        click_through(window.hwnd());
                        viz.visual = Some((window, strip));
                    }
                    Err(error) => crate::logger::warn(format!("audio visualizer window: {error}")),
                }
            }
        }
        let Some((window, strip)) = &viz.visual else {
            return;
        };
        let mut strip = strip.lock().unwrap_or_else(|p| p.into_inner());
        let was_sounding = strip.sounding;
        strip.sounding = phase.is_some();
        if let Some(levels) = phase {
            for (i, level) in levels.into_iter().enumerate() {
                strip.levels[i] = (strip.levels[i] * 0.68).max(level);
                strip.peaks[i] = (strip.peaks[i] - 0.035).max(strip.levels[i]);
            }
        }
        drop(strip);
        if phase.is_some() && !was_sounding {
            window.start_transition(REVEAL, TRANSITION, Instant::now());
            window.set_visible(true);
        } else if phase.is_none() && was_sounding {
            if window.is_animations_enabled() {
                window.start_transition(FADE, TRANSITION, Instant::now());
            } else {
                window.set_visible(false);
            }
        }
        window.request_redraw();
    });
}

fn send_frame(frames: &Arc<Mutex<Frame>>, phase: Option<Levels>) {
    let mut frame = frames.lock().unwrap_or_else(|p| p.into_inner());
    frame.phase = phase;
    if !frame.posted {
        frame.posted = true;
        let frames = frames.clone();
        let _ = AppHandle.run_on_main_thread(move || render(&frames));
    }
}

fn new_event() -> Result<OwnedHandle> {
    let handle = unsafe { CreateEventW(None, false, false, None)? };
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

fn event_handle(event: &OwnedHandle) -> HANDLE {
    HANDLE(event.as_raw_handle())
}

fn start_capture(endpoint: String) -> std::io::Result<Capture> {
    let stop = Arc::new(new_event().map_err(std::io::Error::other)?);
    let frames = Arc::new(Mutex::new(Frame {
        phase: None,
        posted: false,
    }));
    let (worker_stop, worker_frames) = (stop.clone(), frames.clone());
    let worker_endpoint = endpoint.clone();
    let worker = std::thread::Builder::new()
        .name("margin-wasapi-loopback".into())
        .spawn(move || {
            if let Err(error) = capture_loop(&worker_endpoint, &worker_stop, &worker_frames) {
                crate::logger::warn(format!("WASAPI loopback: {error}"));
                send_frame(&worker_frames, None);
            }
        })?;
    Ok(Capture {
        stop,
        worker: Some(worker),
        frames,
        endpoint,
        started: Instant::now(),
    })
}

struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct MixFormat(*mut WAVEFORMATEX);
impl Drop for MixFormat {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

#[derive(Clone, Copy)]
enum Encoding {
    Float,
    I16,
    I24,
    I32,
}

impl Encoding {
    fn sample(self, bytes: &[u8]) -> f32 {
        match self {
            Self::Float => bytes
                .get(..4)
                .and_then(|s| s.try_into().ok())
                .map_or(0.0, f32::from_le_bytes),
            Self::I16 => bytes
                .get(..2)
                .and_then(|s| s.try_into().ok())
                .map_or(0.0, |b| f32::from(i16::from_le_bytes(b)) / 32768.0),
            Self::I24 => match bytes.get(..3) {
                Some(&[b0, b1, b2]) => i32::from_le_bytes([0, b0, b1, b2]) as f32 / 2147483648.0,
                _ => 0.0,
            },
            Self::I32 => bytes
                .get(..4)
                .and_then(|s| s.try_into().ok())
                .map_or(0.0, |b| i32::from_le_bytes(b) as f32 / 2147483648.0),
        }
    }
}

fn capture_loop(endpoint: &str, stop: &OwnedHandle, frames: &Arc<Mutex<Frame>>) -> Result<()> {
    let signal = new_event()?;
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let _com = Com;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let id: Vec<u16> = endpoint.encode_utf16().chain([0]).collect();
    let device = unsafe { enumerator.GetDevice(windows::core::PCWSTR(id.as_ptr()))? };
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
    let mix = MixFormat(unsafe { client.GetMixFormat()? });
    let fmt = unsafe { mix.0.read_unaligned() };
    let tag = if fmt.wFormatTag == 0xfffe && fmt.cbSize >= 22 {
        let extended = unsafe { mix.0.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() };
        let guid = extended.SubFormat;
        guid.data1 as u16
    } else {
        fmt.wFormatTag
    };
    let encoding = match (tag, fmt.wBitsPerSample) {
        (3, 32) => Encoding::Float,
        (1, 16) => Encoding::I16,
        (1, 24) => Encoding::I24,
        (1, 32) => Encoding::I32,
        _ => return Err(Error::new(E_FAIL, "Unsupported loopback mix format")),
    };
    let block = fmt.nBlockAlign as usize;
    let channels = fmt.nChannels as usize;
    let bytes_per_sample = (fmt.wBitsPerSample / 8) as usize;
    if channels == 0 || block < channels * bytes_per_sample {
        return Err(Error::new(E_FAIL, "Invalid loopback mix format"));
    }
    let stride = (fmt.nSamplesPerSec / 12_000).max(1) as usize;
    let rate = fmt.nSamplesPerSec as f32 / stride as f32;
    let analyzer = Spectrum::new(rate);
    let mut samples = [0.0_f32; SAMPLES];
    let mut next = 0;
    let mut step = 0;
    let mut meaningful = false;
    let mut showing = false;
    let mut last_signal = Instant::now();
    let mut last_frame = last_signal;
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            0,
            0,
            mix.0,
            None,
        )?;
        client.SetEventHandle(event_handle(&signal))?;
    }
    let capture: IAudioCaptureClient = unsafe { client.GetService()? };
    unsafe { client.Start()? };
    let result = (|| loop {
        let timeout = if showing { 120 } else { INFINITE };
        let event = unsafe {
            WaitForMultipleObjects(&[event_handle(stop), event_handle(&signal)], false, timeout)
        };
        if event == WAIT_OBJECT_0 {
            return Ok(());
        }
        if event.0 == WAIT_OBJECT_0.0 + 1 {
            while unsafe { capture.GetNextPacketSize()? } > 0 {
                let (mut data, mut count, mut flags) = (std::ptr::null_mut(), 0, 0);
                unsafe { capture.GetBuffer(&mut data, &mut count, &mut flags, None, None)? };
                let silent = data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                while step < count as usize {
                    let sample = if silent {
                        0.0
                    } else {
                        let bytes =
                            unsafe { std::slice::from_raw_parts(data.add(step * block), block) };
                        bytes
                            .chunks_exact(bytes_per_sample)
                            .take(channels)
                            .map(|bytes| encoding.sample(bytes))
                            .sum::<f32>()
                            / channels as f32
                    };
                    let sample = if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    meaningful |= sample.abs() > 0.001;
                    samples[next] = sample;
                    next = (next + 1) % SAMPLES;
                    step += stride;
                }
                step -= count as usize;
                unsafe { capture.ReleaseBuffer(count)? };
            }
        } else if event != WAIT_TIMEOUT {
            return Err(Error::from_win32());
        }
        let now = Instant::now();
        if meaningful {
            last_signal = now;
        }
        if now.duration_since(last_frame) >= FRAME && meaningful {
            send_frame(frames, Some(analyzer.measure(&samples, next)));
            last_frame = now;
            meaningful = false;
            showing = true;
        } else if showing && now.duration_since(last_signal) >= Duration::from_millis(120) {
            send_frame(frames, None);
            showing = false;
        }
    })();
    let _ = unsafe { client.Stop() };
    result
}

struct Spectrum {
    coefficients: Levels,
    window: [f32; SAMPLES],
}

impl Spectrum {
    fn new(rate: f32) -> Self {
        let top = (rate * 0.35).min(5400.0);
        let coefficients = std::array::from_fn(|i| {
            let freq = 62.0 * (top / 62.0).powf(i as f32 / (BANDS - 1) as f32);
            2.0 * (TAU * freq / rate).cos()
        });
        let window = std::array::from_fn(|i| 0.5 - 0.5 * (TAU * i as f32 / SAMPLES as f32).cos());
        Self {
            coefficients,
            window,
        }
    }

    fn measure(&self, samples: &[f32; SAMPLES], start: usize) -> Levels {
        let weighted: [f32; SAMPLES] =
            std::array::from_fn(|i| samples[(start + i) % SAMPLES] * self.window[i]);
        self.coefficients.map(|coefficient| {
            let (mut q1, mut q2) = (0.0, 0.0);
            for sample in weighted {
                let next = sample + coefficient * q1 - q2;
                q2 = q1;
                q1 = next;
            }
            let magnitude =
                (q1 * q1 + q2 * q2 - coefficient * q1 * q2).max(0.0).sqrt() / SAMPLES as f32;
            (magnitude * 4.0).sqrt().clamp(0.0, 1.0)
        })
    }
}

#[cfg(test)]
pub fn paint_preview(painter: &Painter<'_>, theme: Theme) -> Result<()> {
    let levels = [
        0.08, 0.17, 0.36, 0.75, 0.52, 0.82, 0.58, 0.42, 0.67, 0.35, 0.79, 0.45, 0.70, 0.49, 0.62,
        0.32, 0.39, 0.23, 0.28, 0.11,
    ];
    let peaks = levels.map(|level: f32| (level + 0.08).min(1.0));
    paint_strip(painter, theme, &levels, &peaks, 1.0, strip_box(0.0, HEIGHT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_dock_strip_ends_compact_on_the_floor() {
        let rect = RECT { left: 0, top: 1000, right: 400, bottom: 1052 };
        let rest = Anchor::new(rect, 96, None);
        assert_eq!(rest.size().height, HEIGHT);
        let follow = Anchor::new(rect, 96, Some((1080, true)));
        assert_eq!(follow.position().y + follow.size().height as i32, 1080);
        assert_eq!(strip_box(0.0, follow.size().height), (HEIGHT, HEIGHT));
        assert_eq!(strip_box(1.0, follow.size().height), (follow.size().height, COMPACT));
    }

    #[test]
    fn silence_has_no_levels_and_tone_has_a_peak() {
        let analyzer = Spectrum::new(12_000.0);
        assert_eq!(analyzer.measure(&[0.0; SAMPLES], 0), [0.0; BANDS]);
        let tone = std::array::from_fn(|i| (i as f32 * TAU * 62.0 / 12_000.0).sin());
        let levels = analyzer.measure(&tone, 0);
        assert!(levels[0] > 0.8);
        assert!(levels[BANDS - 1] < 0.05);
    }
}
