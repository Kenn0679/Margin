//! Audio-only `IMFMediaEngine` playback for local video wallpapers on the primary display.
//! Never created when `video_volume == 0`; fades over 300 ms when auto-muted by system pause
//! (lock, display off, fullscreen, maximize) or by another application playing audio.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{implement, BSTR, Error, Result};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL, CLSCTX_INPROC_SERVER};

use crate::config::WallpaperMode;

pub(crate) const FADE_DURATION: Duration = Duration::from_millis(300);
const SYNC_DRIFT_SECS: f64 = 1.5;
const OTHER_AUDIO_HOLD: Duration = Duration::from_millis(1200);

/// Only the primary display in Video mode with non-zero volume creates an audio engine.
pub(crate) fn should_play_audio_on_display(is_primary: bool, mode: WallpaperMode, volume: u32) -> bool {
    is_primary && mode == WallpaperMode::Video && volume > 0
}

/// Auto-mute when the wallpaper is paused by system rules (lock, display off, fullscreen,
/// maximize), when another app is playing audio, or when volume is 0.
/// Ordinary windows covering the desktop (`occluded`) do NOT mute audio.
pub(crate) fn should_mute_audio(paused_by_system: bool, other_app_audio: bool, volume: u32) -> bool {
    volume == 0 || paused_by_system || other_app_audio
}

/// Target linear gain (`0.0..=1.0`) for the current mute and volume state.
pub(crate) fn target_gain(paused_by_system: bool, other_app_audio: bool, volume: u32) -> f32 {
    if should_mute_audio(paused_by_system, other_app_audio, volume) {
        0.0
    } else {
        (volume.min(100) as f32) / 100.0
    }
}

/// Smooth 300 ms linear volume ramp used for auto-mute and unmute transitions.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VolumeFade {
    current: f32,
    target: f32,
    from: f32,
    started_at: Option<Instant>,
}

impl Default for VolumeFade {
    fn default() -> Self {
        Self { current: 0.0, target: 0.0, from: 0.0, started_at: None }
    }
}

impl VolumeFade {
    pub(crate) fn set_target(&mut self, next_target: f32, now: Instant) {
        let next = next_target.clamp(0.0, 1.0);
        if (next - self.target).abs() < 0.001 {
            return;
        }
        let cur = self.sample(now);
        self.from = cur;
        self.target = next;
        if (next - cur).abs() < 0.001 {
            self.current = next;
            self.started_at = None;
        } else {
            self.started_at = Some(now);
        }
    }

    pub(crate) fn set_immediate(&mut self, level: f32) {
        let v = level.clamp(0.0, 1.0);
        self.current = v;
        self.target = v;
        self.from = v;
        self.started_at = None;
    }

    pub(crate) fn sample(&mut self, now: Instant) -> f32 {
        if let Some(start) = self.started_at {
            let elapsed = now.saturating_duration_since(start);
            if elapsed >= FADE_DURATION {
                self.current = self.target;
                self.started_at = None;
            } else {
                let t = elapsed.as_secs_f32() / FADE_DURATION.as_secs_f32();
                self.current = self.from + (self.target - self.from) * t;
            }
        }
        self.current
    }

    pub(crate) fn is_fading(&self) -> bool {
        self.started_at.is_some()
    }
}

#[implement(IMFMediaEngineNotify)]
struct AudioNotify {
    ready: Arc<AtomicBool>,
    error: Arc<AtomicBool>,
}

impl IMFMediaEngineNotify_Impl for AudioNotify_Impl {
    fn EventNotify(&self, event: u32, _param1: usize, _param2: u32) -> Result<()> {
        match MF_MEDIA_ENGINE_EVENT(event as i32) {
            MF_MEDIA_ENGINE_EVENT_CANPLAY | MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA => {
                self.ready.store(true, Ordering::Release);
            }
            MF_MEDIA_ENGINE_EVENT_ERROR => {
                self.error.store(true, Ordering::Release);
            }
            _ => {}
        }
        Ok(())
    }
}

struct Foundation;
impl Drop for Foundation {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

pub(crate) struct WallpaperAudio {
    engine: IMFMediaEngine,
    ready: Arc<AtomicBool>,
    error: Arc<AtomicBool>,
    playing: bool,
    last_gain: f32,
    last_sync: Instant,
    last_video_pos: Option<f64>,
    _foundation: Foundation,
}

impl WallpaperAudio {
    pub(crate) fn open(path: &str) -> Result<Self> {
        let abs = std::path::absolute(Path::new(path))
            .map_err(|e| Error::new(E_FAIL, e.to_string()))?;
        let raw = abs.to_string_lossy();
        let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        let uri = format!("file:///{}", clean.replace('\\', "/"));

        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?; }
        let foundation = Foundation;
        let ready = Arc::new(AtomicBool::new(false));
        let error = Arc::new(AtomicBool::new(false));
        let notify: IMFMediaEngineNotify = AudioNotify {
            ready: ready.clone(),
            error: error.clone(),
        }
        .into();

        let engine: IMFMediaEngine = unsafe {
            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 2)?;
            let attrs = attrs.ok_or(E_FAIL)?;
            attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            let engine = factory.CreateInstance(MF_MEDIA_ENGINE_AUDIOONLY.0 as u32, &attrs)?;
            let _ = engine.SetLoop(true);
            let _ = engine.SetVolume(0.0);
            engine.SetSource(&BSTR::from(uri))?;
            let _ = engine.Load();
            engine
        };

        Ok(Self {
            engine,
            ready,
            error,
            playing: false,
            last_gain: 0.0,
            last_sync: Instant::now() - Duration::from_secs(10),
            last_video_pos: None,
            _foundation: foundation,
        })
    }

    pub(crate) fn has_error(&self) -> bool {
        self.error.load(Ordering::Acquire)
    }

    pub(crate) fn apply(&mut self, gain: f32, should_run: bool, video_pos_secs: Option<f64>, now: Instant) {
        let g = gain.clamp(0.0, 1.0);
        if (g - self.last_gain).abs() >= 0.002 || (g == 0.0 && self.last_gain != 0.0) {
            let _ = unsafe { self.engine.SetVolume(f64::from(g)) };
            self.last_gain = g;
        }
        if !should_run && g <= 0.001 {
            if self.playing {
                let _ = unsafe { self.engine.Pause() };
                self.playing = false;
            }
            return;
        }
        if !self.ready.load(Ordering::Acquire) {
            return;
        }
        if !self.playing {
            if let Some(pos) = video_pos_secs {
                let _ = unsafe { self.engine.SetCurrentTime(pos.max(0.0)) };
                self.last_sync = now;
            }
            if unsafe { self.engine.Play() }.is_ok() {
                self.playing = true;
            }
            return;
        }
        if let Some(pos) = video_pos_secs {
            let video_looped = self.last_video_pos.is_some_and(|prev| pos + 1.0 < prev);
            self.last_video_pos = Some(pos);
            if video_looped || now.saturating_duration_since(self.last_sync) >= Duration::from_secs(2) {
                self.last_sync = now;
                let cur = unsafe { self.engine.GetCurrentTime() };
                if cur.is_finite() && (video_looped || (cur - pos).abs() > SYNC_DRIFT_SECS) {
                    let _ = unsafe { self.engine.SetCurrentTime(pos.max(0.0)) };
                }
            }
        } else {
            self.last_video_pos = None;
        }
    }
}

impl Drop for WallpaperAudio {
    fn drop(&mut self) {
        unsafe {
            let _ = self.engine.SetVolume(0.0);
            let _ = self.engine.Pause();
            let _ = self.engine.Shutdown();
        }
    }
}

/// Debounces other-app audio detection so brief silences between words/tracks never cause
/// rapid duck/unduck stuttering.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct AudioHold {
    last_active: Option<Instant>,
}

impl AudioHold {
    pub(crate) fn update(&mut self, active_now: bool, now: Instant) -> bool {
        if active_now {
            self.last_active = Some(now);
            true
        } else if let Some(since) = self.last_active {
            if now.saturating_duration_since(since) < OTHER_AUDIO_HOLD {
                true
            } else {
                self.last_active = None;
                false
            }
        } else {
            false
        }
    }
}

/// Checks Core Audio sessions on the worker thread to detect if another app (not Margin) is
/// actively playing audio, with a short release hold to avoid stutter.
pub(crate) struct OtherAudioProbe {
    enumerator: Option<IMMDeviceEnumerator>,
    own_pid: u32,
    last_check: Instant,
    hold: AudioHold,
    last_result: bool,
}

impl Default for OtherAudioProbe {
    fn default() -> Self {
        Self {
            enumerator: None,
            own_pid: std::process::id(),
            last_check: Instant::now() - Duration::from_secs(10),
            hold: AudioHold::default(),
            last_result: false,
        }
    }
}

impl OtherAudioProbe {
    pub(crate) fn is_other_app_playing(&mut self, now: Instant) -> bool {
        if now.saturating_duration_since(self.last_check) < Duration::from_millis(250) {
            return self.last_result;
        }
        self.last_check = now;
        if self.enumerator.is_none() {
            self.enumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok() };
        }
        let active_now = self
            .enumerator
            .as_ref()
            .is_some_and(|e| crate::app_volume::other_app_playing(e, self.own_pid));
        self.last_result = self.hold.update(active_now, now);
        self.last_result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_primary_video_with_positive_volume_enables_audio() {
        assert!(!should_play_audio_on_display(true, WallpaperMode::Video, 0));
        assert!(!should_play_audio_on_display(false, WallpaperMode::Video, 60));
        assert!(!should_play_audio_on_display(true, WallpaperMode::InkShader, 60));
        assert!(!should_play_audio_on_display(true, WallpaperMode::Static, 60));
        assert!(should_play_audio_on_display(true, WallpaperMode::Video, 1));
        assert!(should_play_audio_on_display(true, WallpaperMode::Video, 80));
    }

    #[test]
    fn mute_decision_respects_system_pause_and_other_app_audio_but_not_occlusion() {
        assert!(should_mute_audio(false, false, 0));
        assert!(should_mute_audio(true, false, 50));
        assert!(should_mute_audio(false, true, 50));
        assert!(should_mute_audio(true, true, 50));
        assert!(!should_mute_audio(false, false, 50));
        assert!((target_gain(false, false, 40) - 0.4).abs() < 1e-5);
        assert_eq!(target_gain(true, false, 40), 0.0);
        assert_eq!(target_gain(false, true, 40), 0.0);
    }

    #[test]
    fn volume_fade_ramps_over_300ms_and_stops() {
        let t0 = Instant::now();
        let mut fade = VolumeFade::default();
        fade.set_immediate(0.6);
        assert!(!fade.is_fading());
        fade.set_target(0.0, t0);
        assert!(fade.is_fading());
        let mid = fade.sample(t0 + Duration::from_millis(150));
        assert!((mid - 0.3).abs() < 0.02, "expected ~0.3 at 150ms, got {mid}");
        assert!(fade.is_fading());
        let end = fade.sample(t0 + Duration::from_millis(300));
        assert_eq!(end, 0.0);
        assert!(!fade.is_fading());
    }

    #[test]
    fn audio_hold_prevents_rapid_duck_unduck_during_brief_silences() {
        let t0 = Instant::now();
        let mut hold = AudioHold::default();
        assert!(!hold.update(false, t0));
        assert!(hold.update(true, t0));
        // Brief silence (< 1200 ms) keeps muted to prevent stutter.
        assert!(hold.update(false, t0 + Duration::from_millis(500)));
        assert!(hold.update(false, t0 + Duration::from_millis(1100)));
        // After 1200 ms of silence, release cleanly.
        assert!(!hold.update(false, t0 + Duration::from_millis(1250)));
    }
}
