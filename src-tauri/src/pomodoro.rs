//! Focus timer (Pomodoro) state machine and Rust-owned runtime.
//!
//! Timekeeping uses Windows monotonic milliseconds (`GetTickCount64`), which is unaffected by
//! wall-clock adjustments (NTP/DST/manual changes) and **includes time spent in PC sleep or
//! hibernation** (decision: sleeping time counts toward an active timer). Remaining time is always
//! derived from `started_at_ms` + `base_remaining_ms` via saturating subtraction rather than by
//! counting ticks, so sleeping across a phase boundary never produces a negative or stale
//! remaining time: upon wake the running phase completes once, stops, advances to the next phase,
//! waits for Start, and plays the Windows notification sound once.
//!
//! When the timer is not running (`Idle`, `Paused`, or `Finished`), the worker thread parks on a
//! `Condvar` with zero periodic ticks or wakeups.

use std::ffi::c_void;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use windows::core::w;
use windows::Win32::System::SystemInformation::GetTickCount64;

use crate::config::{PomodoroWidgetConfig, WidgetsConfig};
use crate::logger;
use crate::widgets::WidgetId;

pub const ROUNDS_PER_CYCLE: u8 = 4;
const MS_PER_MINUTE: u64 = 60_000;
const MIN_RECHECK_WAIT_MS: u64 = 16;

const SND_ASYNC: u32 = 0x0001;
const SND_NODEFAULT: u32 = 0x0002;
const SND_ALIAS: u32 = 0x0001_0000;

#[link(name = "winmm")]
extern "system" {
    fn PlaySoundW(psz_sound: *const u16, hmod: *mut c_void, fdw_sound: u32) -> i32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PomodoroPhase {
    Focus,
    Break,
    LongBreak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PomodoroStatus {
    Idle,
    Running,
    Paused,
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PomodoroAction {
    Toggle,
    Start,
    Pause,
    Reset,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PomodoroDurations {
    pub focus_minutes: u32,
    pub break_minutes: u32,
    pub long_break_minutes: u32,
}

impl Default for PomodoroDurations {
    fn default() -> Self {
        Self {
            focus_minutes: crate::config::DEFAULT_POMODORO_FOCUS_MINUTES,
            break_minutes: crate::config::DEFAULT_POMODORO_BREAK_MINUTES,
            long_break_minutes: crate::config::DEFAULT_POMODORO_LONG_BREAK_MINUTES,
        }
    }
}

impl PomodoroDurations {
    pub fn from_config(cfg: &PomodoroWidgetConfig) -> Self {
        Self {
            focus_minutes: cfg.focus_minutes,
            break_minutes: cfg.break_minutes,
            long_break_minutes: cfg.long_break_minutes,
        }
    }

    pub const fn duration_ms(self, phase: PomodoroPhase) -> u64 {
        let mins = match phase {
            PomodoroPhase::Focus => self.focus_minutes,
            PomodoroPhase::Break => self.break_minutes,
            PomodoroPhase::LongBreak => self.long_break_minutes,
        };
        (mins as u64).saturating_mul(MS_PER_MINUTE)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PomodoroPayload {
    pub phase: PomodoroPhase,
    pub round: u8,
    pub total_rounds: u8,
    pub status: PomodoroStatus,
    pub remaining_ms: u64,
    pub phase_duration_ms: u64,
    pub show_in_island: bool,
    pub island_visible: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineOutcome {
    pub changed: bool,
    pub play_sound: bool,
}

/// Pure, monotonic-time-driven Pomodoro timer state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PomodoroEngine {
    active: bool,
    durations: PomodoroDurations,
    show_in_island: bool,
    phase: PomodoroPhase,
    round: u8,
    status: PomodoroStatus,
    phase_duration_ms: u64,
    base_remaining_ms: u64,
    started_at_ms: Option<u64>,
}

impl PomodoroEngine {
    pub fn new(active: bool, durations: PomodoroDurations, show_in_island: bool) -> Self {
        let initial_ms = durations.duration_ms(PomodoroPhase::Focus);
        Self {
            active,
            durations,
            show_in_island,
            phase: PomodoroPhase::Focus,
            round: 1,
            status: PomodoroStatus::Idle,
            phase_duration_ms: initial_ms,
            base_remaining_ms: initial_ms,
            started_at_ms: None,
        }
    }

    pub fn from_widgets_config(cfg: &WidgetsConfig) -> Self {
        Self::new(
            cfg.is_widget_active("pomodoro"),
            PomodoroDurations::from_config(&cfg.pomodoro),
            cfg.pomodoro.show_in_island,
        )
    }

    pub fn is_running(&self) -> bool {
        self.status == PomodoroStatus::Running
    }

    /// Computes remaining milliseconds at monotonic timestamp `now_ms`.
    /// Never returns a negative value; saturates cleanly to `0` if time elapsed past the deadline
    /// (for example while the PC was asleep).
    pub fn remaining_ms(&self, now_ms: u64) -> u64 {
        if self.status == PomodoroStatus::Running {
            if let Some(started_at) = self.started_at_ms {
                let elapsed = now_ms.saturating_sub(started_at);
                return self.base_remaining_ms.saturating_sub(elapsed);
            }
        }
        self.base_remaining_ms
    }

    /// Rounded-up whole seconds shown in `MM:SS` (`1..=1000ms` displays as `00:01`, `0ms` as `00:00`).
    pub fn displayed_seconds(&self, now_ms: u64) -> u64 {
        self.remaining_ms(now_ms).div_ceil(1000)
    }

    pub fn island_visible(&self) -> bool {
        self.active
            && self.show_in_island
            && matches!(self.status, PomodoroStatus::Running | PomodoroStatus::Finished)
    }

    pub fn payload(&self, now_ms: u64) -> PomodoroPayload {
        PomodoroPayload {
            phase: self.phase,
            round: self.round,
            total_rounds: ROUNDS_PER_CYCLE,
            status: self.status,
            remaining_ms: self.remaining_ms(now_ms),
            phase_duration_ms: self.phase_duration_ms,
            show_in_island: self.show_in_island,
            island_visible: self.island_visible(),
        }
    }

    /// Returns milliseconds until the next whole-second display boundary or phase completion,
    /// or `None` when not running (so the worker sleeps with zero tick work).
    pub fn next_wakeup_ms(&self, now_ms: u64) -> Option<u64> {
        if self.status != PomodoroStatus::Running {
            return None;
        }
        let rem = self.remaining_ms(now_ms);
        if rem == 0 {
            return Some(0);
        }
        let displayed_secs = self.displayed_seconds(now_ms);
        let next_boundary_rem = (displayed_secs - 1).saturating_mul(1000);
        Some(rem.saturating_sub(next_boundary_rem))
    }

    fn next_phase(&self) -> (PomodoroPhase, u8) {
        match self.phase {
            PomodoroPhase::Focus => {
                if self.round >= ROUNDS_PER_CYCLE {
                    (PomodoroPhase::LongBreak, ROUNDS_PER_CYCLE)
                } else {
                    (PomodoroPhase::Break, self.round)
                }
            }
            PomodoroPhase::Break => (PomodoroPhase::Focus, (self.round % ROUNDS_PER_CYCLE) + 1),
            PomodoroPhase::LongBreak => (PomodoroPhase::Focus, 1),
        }
    }

    fn advance_phase(&mut self, next_status: PomodoroStatus) {
        let (next_phase, next_round) = self.next_phase();
        let next_dur = self.durations.duration_ms(next_phase);
        self.phase = next_phase;
        self.round = next_round;
        self.status = next_status;
        self.phase_duration_ms = next_dur;
        self.base_remaining_ms = next_dur;
        self.started_at_ms = None;
    }

    /// Checks whether a running phase has reached zero at `now_ms`.
    /// On phase end: stops, advances to the next phase, waits for Start (`Finished`), and requests
    /// playing the Windows notification sound once.
    pub fn poll(&mut self, now_ms: u64) -> EngineOutcome {
        if self.status != PomodoroStatus::Running {
            return EngineOutcome::default();
        }
        if self.remaining_ms(now_ms) == 0 {
            self.advance_phase(PomodoroStatus::Finished);
            return EngineOutcome {
                changed: true,
                play_sound: true,
            };
        }
        EngineOutcome::default()
    }

    /// Applies a user action (`Toggle`, `Start`, `Pause`, `Reset`, `Skip`) at `now_ms`.
    pub fn apply_action(&mut self, action: PomodoroAction, now_ms: u64) -> EngineOutcome {
        if !self.active {
            return EngineOutcome::default();
        }

        let resolved = match action {
            PomodoroAction::Toggle => {
                if self.status == PomodoroStatus::Running {
                    PomodoroAction::Pause
                } else {
                    PomodoroAction::Start
                }
            }
            other => other,
        };

        match resolved {
            PomodoroAction::Start => {
                if self.status == PomodoroStatus::Running {
                    return self.poll(now_ms);
                }
                if self.base_remaining_ms == 0 {
                    let dur = self.durations.duration_ms(self.phase);
                    self.phase_duration_ms = dur;
                    self.base_remaining_ms = dur;
                }
                self.status = PomodoroStatus::Running;
                self.started_at_ms = Some(now_ms);
                EngineOutcome {
                    changed: true,
                    play_sound: false,
                }
            }
            PomodoroAction::Pause => {
                if self.status != PomodoroStatus::Running {
                    return EngineOutcome::default();
                }
                let poll_out = self.poll(now_ms);
                if poll_out.changed {
                    return poll_out;
                }
                self.base_remaining_ms = self.remaining_ms(now_ms);
                self.started_at_ms = None;
                self.status = PomodoroStatus::Paused;
                EngineOutcome {
                    changed: true,
                    play_sound: false,
                }
            }
            PomodoroAction::Reset => {
                let dur = self.durations.duration_ms(self.phase);
                let changed = self.status != PomodoroStatus::Idle
                    || self.base_remaining_ms != dur
                    || self.phase_duration_ms != dur
                    || self.started_at_ms.is_some();
                self.status = PomodoroStatus::Idle;
                self.phase_duration_ms = dur;
                self.base_remaining_ms = dur;
                self.started_at_ms = None;
                EngineOutcome {
                    changed,
                    play_sound: false,
                }
            }
            PomodoroAction::Skip => {
                self.advance_phase(PomodoroStatus::Idle);
                EngineOutcome {
                    changed: true,
                    play_sound: false,
                }
            }
            PomodoroAction::Toggle => unreachable!("Toggle resolved above"),
        }
    }

    /// Applies updated widget activation, phase durations, and `show_in_island` flag.
    /// - Disabling the widget (or master switch) stops and resets to Focus round 1 (`Idle`) with no sound.
    /// - Changing durations while `Running` or `Paused` does not alter the in-progress phase.
    /// - Changing durations while `Idle` or `Finished` updates the waiting phase's duration immediately.
    pub fn apply_config(
        &mut self,
        active: bool,
        durations: PomodoroDurations,
        show_in_island: bool,
        now_ms: u64,
    ) -> EngineOutcome {
        if !active {
            let focus_ms = durations.duration_ms(PomodoroPhase::Focus);
            let changed = self.active
                || self.durations != durations
                || self.show_in_island != show_in_island
                || self.phase != PomodoroPhase::Focus
                || self.round != 1
                || self.status != PomodoroStatus::Idle
                || self.phase_duration_ms != focus_ms
                || self.base_remaining_ms != focus_ms
                || self.started_at_ms.is_some();

            self.active = false;
            self.durations = durations;
            self.show_in_island = show_in_island;
            self.phase = PomodoroPhase::Focus;
            self.round = 1;
            self.status = PomodoroStatus::Idle;
            self.phase_duration_ms = focus_ms;
            self.base_remaining_ms = focus_ms;
            self.started_at_ms = None;

            return EngineOutcome {
                changed,
                play_sound: false,
            };
        }

        let poll_out = if self.status == PomodoroStatus::Running {
            self.poll(now_ms)
        } else {
            EngineOutcome::default()
        };

        let mut changed = poll_out.changed
            || !self.active
            || self.durations != durations
            || self.show_in_island != show_in_island;

        self.active = true;
        self.durations = durations;
        self.show_in_island = show_in_island;

        if matches!(self.status, PomodoroStatus::Idle | PomodoroStatus::Finished) {
            let dur = self.durations.duration_ms(self.phase);
            if self.phase_duration_ms != dur || self.base_remaining_ms != dur {
                self.phase_duration_ms = dur;
                self.base_remaining_ms = dur;
                changed = true;
            }
        }

        EngineOutcome {
            changed,
            play_sound: poll_out.play_sound,
        }
    }
}

struct SharedState {
    engine: PomodoroEngine,
    last_emitted_key: Option<(PomodoroPhase, u8, PomodoroStatus, u64, bool, bool)>,
    last_island_visible: bool,
    shutting_down: bool,
}

impl SharedState {
    fn new(engine: PomodoroEngine) -> Self {
        Self {
            engine,
            last_emitted_key: None,
            last_island_visible: false,
            shutting_down: false,
        }
    }

    fn emit_key(payload: &PomodoroPayload) -> (PomodoroPhase, u8, PomodoroStatus, u64, bool, bool) {
        (
            payload.phase,
            payload.round,
            payload.status,
            payload.remaining_ms.div_ceil(1000),
            payload.show_in_island,
            payload.island_visible,
        )
    }

    fn prepare_emit(&mut self, now_ms: u64, force: bool) -> Option<(PomodoroPayload, bool)> {
        let payload = self.engine.payload(now_ms);
        let key = Self::emit_key(&payload);
        if !force && self.last_emitted_key == Some(key) {
            return None;
        }
        let notify_island = payload.island_visible || self.last_island_visible;
        self.last_emitted_key = Some(key);
        self.last_island_visible = payload.island_visible;
        Some((payload, notify_island))
    }
}

struct PomodoroRuntime {
    state: Mutex<SharedState>,
    cvar: Condvar,
}

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static RUNTIME: OnceLock<PomodoroRuntime> = OnceLock::new();

fn monotonic_now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

fn play_notification_sound() {
    let flags = SND_ALIAS | SND_ASYNC | SND_NODEFAULT;
    let played = unsafe { PlaySoundW(w!("Notification.Default").as_ptr(), std::ptr::null_mut(), flags) };
    if played == 0 {
        let _ = unsafe {
            PlaySoundW(
                w!("SystemNotification").as_ptr(),
                std::ptr::null_mut(),
                flags,
            )
        };
    }
}

fn emit_payload(app: &AppHandle, payload: &PomodoroPayload, notify_island: bool) {
    for label in crate::widgets::window_labels_for(WidgetId::Pomodoro) {
        if let Err(e) = app.emit_to(&label, "pomodoro-updated", payload) {
            logger::warn(format!("pomodoro: emit_to('{label}') failed: {e}"));
        }
    }
    if notify_island {
        if let Err(e) = app.emit_to("island", "pomodoro-updated", payload) {
            logger::warn(format!("pomodoro: emit_to('island') failed: {e}"));
        }
    }
}

pub fn init(app: AppHandle, initial_widgets: &WidgetsConfig) {
    let _ = APP_HANDLE.set(app.clone());
    let engine = PomodoroEngine::from_widgets_config(initial_widgets);
    if RUNTIME
        .set(PomodoroRuntime {
            state: Mutex::new(SharedState::new(engine)),
            cvar: Condvar::new(),
        })
        .is_err()
    {
        return;
    }

    if let Err(e) = thread::Builder::new()
        .name("margin-pomodoro".to_string())
        .spawn(move || run_worker(app))
    {
        logger::error(format!("pomodoro: failed to spawn worker thread: {e}"));
    }
}

pub fn current_payload() -> PomodoroPayload {
    let Some(rt) = RUNTIME.get() else {
        return PomodoroEngine::new(true, PomodoroDurations::default(), true).payload(0);
    };
    let now_ms = monotonic_now_ms();
    let guard = rt.state.lock().unwrap_or_else(|p| p.into_inner());
    let payload = guard.engine.payload(now_ms);
    if guard.engine.is_running() && payload.remaining_ms == 0 {
        rt.cvar.notify_one();
    }
    payload
}

pub fn handle_action(action: PomodoroAction) {
    let Some(rt) = RUNTIME.get() else {
        return;
    };
    let now_ms = monotonic_now_ms();
    let (emit_data, play_sound) = {
        let mut guard = rt.state.lock().unwrap_or_else(|p| p.into_inner());
        if guard.shutting_down {
            return;
        }
        let outcome = guard.engine.apply_action(action, now_ms);
        let emit_data = if outcome.changed {
            guard.prepare_emit(now_ms, true)
        } else {
            None
        };
        if outcome.changed {
            rt.cvar.notify_one();
        }
        (emit_data, outcome.play_sound)
    };

    if let Some((payload, notify_island)) = emit_data {
        if let Some(app) = APP_HANDLE.get() {
            emit_payload(app, &payload, notify_island);
        }
    }
    if play_sound {
        play_notification_sound();
    }
}

pub fn apply_config(cfg: &WidgetsConfig) {
    let Some(rt) = RUNTIME.get() else {
        return;
    };
    let now_ms = monotonic_now_ms();
    let active = cfg.is_widget_active("pomodoro");
    let durations = PomodoroDurations::from_config(&cfg.pomodoro);
    let show_in_island = cfg.pomodoro.show_in_island;

    let (emit_data, play_sound) = {
        let mut guard = rt.state.lock().unwrap_or_else(|p| p.into_inner());
        if guard.shutting_down {
            return;
        }
        let outcome = guard
            .engine
            .apply_config(active, durations, show_in_island, now_ms);
        let emit_data = if outcome.changed {
            guard.prepare_emit(now_ms, true)
        } else {
            None
        };
        if outcome.changed {
            rt.cvar.notify_one();
        }
        (emit_data, outcome.play_sound)
    };

    if let Some((payload, notify_island)) = emit_data {
        if let Some(app) = APP_HANDLE.get() {
            emit_payload(app, &payload, notify_island);
        }
    }
    if play_sound {
        play_notification_sound();
    }
}

pub fn shutdown() {
    let Some(rt) = RUNTIME.get() else {
        return;
    };
    let mut guard = rt.state.lock().unwrap_or_else(|p| p.into_inner());
    guard.shutting_down = true;
    rt.cvar.notify_all();
}

fn run_worker(app: AppHandle) {
    let Some(rt) = RUNTIME.get() else {
        return;
    };

    loop {
        let (emit_data, play_sound) = {
            let mut guard = rt.state.lock().unwrap_or_else(|p| p.into_inner());
            if guard.shutting_down {
                break;
            }

            if !guard.engine.is_running() {
                // Zero tick work when not running: block indefinitely until a command wakes us.
                let _guard = rt.cvar.wait(guard).unwrap_or_else(|p| p.into_inner());
                continue;
            }

            let now_ms = monotonic_now_ms();
            let outcome = guard.engine.poll(now_ms);
            if outcome.changed {
                let emit_data = guard.prepare_emit(now_ms, true);
                (emit_data, outcome.play_sound)
            } else if let Some(emit_data) = guard.prepare_emit(now_ms, false) {
                (Some(emit_data), false)
            } else {
                let Some(raw_wait_ms) = guard.engine.next_wakeup_ms(now_ms) else {
                    continue;
                };
                let wait_ms = if raw_wait_ms == 0 {
                    0
                } else {
                    raw_wait_ms.max(MIN_RECHECK_WAIT_MS)
                };
                if wait_ms > 0 {
                    let (_guard, _) = rt
                        .cvar
                        .wait_timeout(guard, Duration::from_millis(wait_ms))
                        .unwrap_or_else(|p| p.into_inner());
                }
                continue;
            }
        };

        if let Some((payload, notify_island)) = emit_data {
            emit_payload(&app, &payload, notify_island);
        }
        if play_sound {
            play_notification_sound();
        }
    }

    logger::info("pomodoro: worker stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_engine() -> PomodoroEngine {
        PomodoroEngine::new(true, PomodoroDurations::default(), true)
    }

    #[test]
    fn full_four_round_cycle_advances_through_short_breaks_and_long_break() {
        let mut engine = default_engine();
        let mut t = 1_000_u64;

        for expected_round in 1..=4_u8 {
            let p = engine.payload(t);
            assert_eq!(p.phase, PomodoroPhase::Focus);
            assert_eq!(p.round, expected_round);
            assert_eq!(p.total_rounds, 4);
            assert_eq!(p.remaining_ms, 25 * MS_PER_MINUTE);

            // Start focus
            let start_out = engine.apply_action(PomodoroAction::Toggle, t);
            assert!(start_out.changed);
            assert!(!start_out.play_sound);
            assert!(engine.is_running());
            assert!(engine.island_visible());

            // Advance to exact end of focus
            t += 25 * MS_PER_MINUTE;
            let end_out = engine.poll(t);
            assert!(end_out.changed);
            assert!(end_out.play_sound);
            assert!(!engine.is_running());
            assert_eq!(engine.next_wakeup_ms(t), None);

            let after_focus = engine.payload(t);
            assert_eq!(after_focus.status, PomodoroStatus::Finished);
            assert_eq!(after_focus.round, expected_round);
            assert!(after_focus.island_visible);

            let (expected_break_phase, expected_break_mins) = if expected_round == 4 {
                (PomodoroPhase::LongBreak, 15_u64)
            } else {
                (PomodoroPhase::Break, 5_u64)
            };
            assert_eq!(after_focus.phase, expected_break_phase);
            assert_eq!(after_focus.remaining_ms, expected_break_mins * MS_PER_MINUTE);

            // Subsequent poll while waiting for Start does nothing and does not replay sound.
            t += 60_000;
            assert_eq!(engine.poll(t), EngineOutcome::default());

            // Start break
            let break_start = engine.apply_action(PomodoroAction::Start, t);
            assert!(break_start.changed);
            assert!(!break_start.play_sound);

            // Finish break
            t += expected_break_mins * MS_PER_MINUTE;
            let break_end = engine.poll(t);
            assert!(break_end.changed);
            assert!(break_end.play_sound);
            assert_eq!(engine.payload(t).status, PomodoroStatus::Finished);
        }

        // After 4th round's long break, wraps back to Focus 1 of 4 waiting for Start.
        let wrapped = engine.payload(t);
        assert_eq!(wrapped.phase, PomodoroPhase::Focus);
        assert_eq!(wrapped.round, 1);
        assert_eq!(wrapped.status, PomodoroStatus::Finished);
        assert_eq!(wrapped.remaining_ms, 25 * MS_PER_MINUTE);
    }

    #[test]
    fn pause_resume_reset_and_skip_semantics() {
        let mut engine = default_engine();
        let mut t = 10_000_u64;

        // Idle -> no wakeup scheduled, island hidden.
        assert_eq!(engine.next_wakeup_ms(t), None);
        assert!(!engine.island_visible());

        // Start and run 3.5 seconds.
        engine.apply_action(PomodoroAction::Start, t);
        t += 3_500;
        assert_eq!(engine.remaining_ms(t), 25 * MS_PER_MINUTE - 3_500);
        assert_eq!(engine.displayed_seconds(t), 25 * 60 - 3);
        assert_eq!(engine.next_wakeup_ms(t), Some(500));

        // Pause freezes exact remaining time, clears island, and stops ticks.
        let pause_out = engine.apply_action(PomodoroAction::Toggle, t);
        assert!(pause_out.changed);
        assert!(!pause_out.play_sound);
        assert_eq!(engine.payload(t).status, PomodoroStatus::Paused);
        assert!(!engine.island_visible());
        assert_eq!(engine.next_wakeup_ms(t), None);

        // Time passing while paused does not reduce remaining time.
        t += 120_000;
        assert_eq!(engine.remaining_ms(t), 25 * MS_PER_MINUTE - 3_500);

        // Resume continues from paused remaining time.
        engine.apply_action(PomodoroAction::Toggle, t);
        assert!(engine.island_visible());
        t += 500;
        assert_eq!(engine.remaining_ms(t), 25 * MS_PER_MINUTE - 4_000);

        // Skip advances to Break 1 without sound, stops, and clears island.
        let skip_out = engine.apply_action(PomodoroAction::Skip, t);
        assert!(skip_out.changed);
        assert!(!skip_out.play_sound);
        let p = engine.payload(t);
        assert_eq!(p.phase, PomodoroPhase::Break);
        assert_eq!(p.round, 1);
        assert_eq!(p.status, PomodoroStatus::Idle);
        assert_eq!(p.remaining_ms, 5 * MS_PER_MINUTE);
        assert!(!p.island_visible);

        // Start Break, run 10s, then Reset restores Break 1 (not Focus 1) without sound.
        engine.apply_action(PomodoroAction::Start, t);
        t += 10_000;
        let reset_out = engine.apply_action(PomodoroAction::Reset, t);
        assert!(reset_out.changed);
        assert!(!reset_out.play_sound);
        let after_reset = engine.payload(t);
        assert_eq!(after_reset.phase, PomodoroPhase::Break);
        assert_eq!(after_reset.round, 1);
        assert_eq!(after_reset.status, PomodoroStatus::Idle);
        assert_eq!(after_reset.remaining_ms, 5 * MS_PER_MINUTE);
        assert!(!after_reset.island_visible);
    }

    #[test]
    fn sleep_across_phase_boundary_counts_sleep_time_and_finishes_once_without_negative_time() {
        let mut engine = default_engine();
        let t0 = 5_000_u64;
        engine.apply_action(PomodoroAction::Start, t0);

        // PC sleeps for 3 hours (well past 25 min Focus).
        let after_sleep = t0 + 3 * 60 * MS_PER_MINUTE;
        assert_eq!(engine.remaining_ms(after_sleep), 0);
        assert_eq!(engine.next_wakeup_ms(after_sleep), Some(0));

        // Polling once ends Focus cleanly, advances only one phase (to Break 1), plays sound once,
        // and waits for Start.
        let out = engine.poll(after_sleep);
        assert!(out.changed);
        assert!(out.play_sound);

        let p = engine.payload(after_sleep);
        assert_eq!(p.phase, PomodoroPhase::Break);
        assert_eq!(p.round, 1);
        assert_eq!(p.status, PomodoroStatus::Finished);
        assert_eq!(p.remaining_ms, 5 * MS_PER_MINUTE);
        assert!(p.island_visible);
        assert_eq!(engine.next_wakeup_ms(after_sleep), None);

        // Defensive monotonic check: if a smaller timestamp is ever queried while running,
        // remaining time saturates safely and never underflows or exceeds phase duration.
        let mut engine2 = default_engine();
        engine2.apply_action(PomodoroAction::Start, 50_000);
        assert_eq!(engine2.remaining_ms(40_000), 25 * MS_PER_MINUTE);
    }

    #[test]
    fn duration_changes_do_not_alter_running_or_paused_phase_but_update_idle_and_next_phase() {
        let mut engine = default_engine();
        let mut t = 1_000_u64;

        // While Idle, changing focus_minutes updates immediately.
        let custom = PomodoroDurations {
            focus_minutes: 30,
            break_minutes: 7,
            long_break_minutes: 20,
        };
        let out = engine.apply_config(true, custom, true, t);
        assert!(out.changed);
        assert_eq!(engine.payload(t).remaining_ms, 30 * MS_PER_MINUTE);

        // Start running at 30 minutes, advance 1 minute -> 29 minutes remaining.
        engine.apply_action(PomodoroAction::Start, t);
        t += MS_PER_MINUTE;
        assert_eq!(engine.remaining_ms(t), 29 * MS_PER_MINUTE);

        // Change durations while running -> running phase MUST NOT change!
        let updated = PomodoroDurations {
            focus_minutes: 50,
            break_minutes: 10,
            long_break_minutes: 25,
        };
        let cfg_out = engine.apply_config(true, updated, true, t);
        assert!(cfg_out.changed);
        assert!(!cfg_out.play_sound);
        assert_eq!(engine.remaining_ms(t), 29 * MS_PER_MINUTE);
        assert_eq!(engine.payload(t).phase_duration_ms, 30 * MS_PER_MINUTE);

        // Pause -> still preserves 29 minutes even if config changes again.
        engine.apply_action(PomodoroAction::Pause, t);
        let updated2 = PomodoroDurations {
            focus_minutes: 45,
            break_minutes: 8,
            long_break_minutes: 20,
        };
        engine.apply_config(true, updated2, true, t);
        assert_eq!(engine.remaining_ms(t), 29 * MS_PER_MINUTE);

        // Resume and finish the remaining 29 minutes -> next phase (Break) uses the new 8-min config!
        engine.apply_action(PomodoroAction::Start, t);
        t += 29 * MS_PER_MINUTE;
        let end_out = engine.poll(t);
        assert!(end_out.play_sound);
        let p = engine.payload(t);
        assert_eq!(p.phase, PomodoroPhase::Break);
        assert_eq!(p.status, PomodoroStatus::Finished);
        assert_eq!(p.remaining_ms, 8 * MS_PER_MINUTE);

        // While waiting in Finished, editing break_minutes updates the unstarted Break immediately.
        engine.apply_config(
            true,
            PomodoroDurations {
                focus_minutes: 45,
                break_minutes: 12,
                long_break_minutes: 20,
            },
            true,
            t,
        );
        assert_eq!(engine.payload(t).remaining_ms, 12 * MS_PER_MINUTE);
    }

    #[test]
    fn disabling_widget_or_show_in_island_clears_island_and_disable_resets_timer() {
        let mut engine = default_engine();
        let mut t = 1_000_u64;

        // Advance to round 2 Focus and start running.
        engine.apply_action(PomodoroAction::Skip, t); // Break 1
        engine.apply_action(PomodoroAction::Skip, t); // Focus 2
        engine.apply_action(PomodoroAction::Start, t);
        t += 5_000;
        assert!(engine.island_visible());

        // Turning off show_in_island hides the island without stopping the timer.
        let hide_out = engine.apply_config(true, PomodoroDurations::default(), false, t);
        assert!(hide_out.changed);
        assert!(!hide_out.play_sound);
        assert!(engine.is_running());
        assert!(!engine.island_visible());

        // Turning show_in_island back on restores island visibility.
        engine.apply_config(true, PomodoroDurations::default(), true, t);
        assert!(engine.island_visible());

        // Disabling the widget (or master switch) stops, resets to Focus 1 Idle, clears island, no sound.
        let dis_out = engine.apply_config(false, PomodoroDurations::default(), true, t);
        assert!(dis_out.changed);
        assert!(!dis_out.play_sound);
        let p = engine.payload(t);
        assert_eq!(p.phase, PomodoroPhase::Focus);
        assert_eq!(p.round, 1);
        assert_eq!(p.status, PomodoroStatus::Idle);
        assert_eq!(p.remaining_ms, 25 * MS_PER_MINUTE);
        assert!(!p.island_visible);
        assert_eq!(engine.next_wakeup_ms(t), None);

        // Actions while disabled are ignored.
        assert_eq!(
            engine.apply_action(PomodoroAction::Start, t),
            EngineOutcome::default()
        );
        assert!(!engine.is_running());
    }

    #[test]
    fn toggle_after_sleep_expiry_finishes_phase_instead_of_starting_next() {
        let mut engine = default_engine();
        let t0 = 1_000_u64;
        engine.apply_action(PomodoroAction::Start, t0);

        let after_expiry = t0 + 30 * MS_PER_MINUTE;
        let out = engine.apply_action(PomodoroAction::Toggle, after_expiry);
        assert!(out.changed);
        assert!(out.play_sound);
        let p = engine.payload(after_expiry);
        assert_eq!(p.phase, PomodoroPhase::Break);
        assert_eq!(p.status, PomodoroStatus::Finished);
        assert!(!engine.is_running());
    }
}
