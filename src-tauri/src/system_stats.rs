use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::logger;
use crate::widgets::WidgetId;

const INITIAL_CPU_WARMUP: Duration = Duration::from_millis(250);
const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTimes {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SystemStatsPayload {
    pub cpu_percent: Option<u8>,
    pub ram_used_bytes: u64,
    pub ram_total_bytes: u64,
    pub ram_percent: u8,
}

enum SystemCmd {
    SetActive(bool),
    SetState { active: bool, paused: bool },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct SamplerState {
    active: bool,
    paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SamplerTransition {
    NoOp,
    StartInitial,
    Resume,
    Pause,
    Deactivate,
}

impl SamplerState {
    const fn is_running(self) -> bool {
        self.active && !self.paused
    }

    fn apply_batch(
        &mut self,
        next_active: bool,
        next_paused: bool,
        saw_pause_or_deactivate: bool,
    ) -> SamplerTransition {
        let was_active = self.active;
        let was_running = self.is_running();
        self.active = next_active;
        self.paused = next_paused;
        let is_running = self.is_running();

        if !next_active {
            if was_active {
                SamplerTransition::Deactivate
            } else {
                SamplerTransition::NoOp
            }
        } else if is_running && (!was_running || saw_pause_or_deactivate) {
            if was_active {
                SamplerTransition::Resume
            } else {
                SamplerTransition::StartInitial
            }
        } else if was_running && !is_running {
            SamplerTransition::Pause
        } else {
            SamplerTransition::NoOp
        }
    }
}

static LATEST: OnceLock<Mutex<SystemStatsPayload>> = OnceLock::new();
static CMD_TX: OnceLock<mpsc::Sender<SystemCmd>> = OnceLock::new();
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn latest_lock() -> &'static Mutex<SystemStatsPayload> {
    LATEST.get_or_init(|| Mutex::new(SystemStatsPayload::default()))
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

/// Computes total CPU utilization percentage (0..=100) from two consecutive `GetSystemTimes`
/// snapshots. On Windows, `kernel` time includes `idle` time, so total elapsed CPU time is
/// `delta_kernel + delta_user` and busy time is `total - delta_idle`.
pub fn compute_cpu_percent(prev: CpuTimes, curr: CpuTimes) -> Option<u8> {
    if curr.idle < prev.idle || curr.kernel < prev.kernel || curr.user < prev.user {
        return None;
    }

    let delta_idle = curr.idle - prev.idle;
    let delta_kernel = curr.kernel - prev.kernel;
    let delta_user = curr.user - prev.user;
    let delta_total = delta_kernel.saturating_add(delta_user);
    if delta_total == 0 {
        return None;
    }

    let busy = delta_total.saturating_sub(delta_idle);
    let pct = ((busy as f64 / delta_total as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8;
    Some(pct)
}

/// Computes RAM utilization percentage (0..=100) from used and total physical memory bytes.
pub fn compute_ram_percent(used_bytes: u64, total_bytes: u64) -> u8 {
    if total_bytes == 0 {
        return 0;
    }
    let clamped_used = used_bytes.min(total_bytes);
    ((clamped_used as f64 / total_bytes as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8
}

/// Computes `(used_bytes, total_bytes, percent)` from `GlobalMemoryStatusEx` fields.
pub fn compute_memory_usage(total_phys: u64, avail_phys: u64) -> (u64, u64, u8) {
    let used = total_phys.saturating_sub(avail_phys);
    let pct = compute_ram_percent(used, total_phys);
    (used, total_phys, pct)
}

fn read_cpu_times() -> Option<CpuTimes> {
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    match unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) } {
        Ok(()) => Some(CpuTimes {
            idle: filetime_to_u64(idle),
            kernel: filetime_to_u64(kernel),
            user: filetime_to_u64(user),
        }),
        Err(e) => {
            logger::warn(format!("system_stats: GetSystemTimes failed: {e}"));
            None
        }
    }
}

fn read_memory_usage() -> Option<(u64, u64, u8)> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    match unsafe { GlobalMemoryStatusEx(&mut status) } {
        Ok(()) => Some(compute_memory_usage(status.ullTotalPhys, status.ullAvailPhys)),
        Err(e) => {
            logger::warn(format!("system_stats: GlobalMemoryStatusEx failed: {e}"));
            None
        }
    }
}

pub fn init(app: AppHandle) {
    let (tx, rx) = mpsc::channel::<SystemCmd>();
    if CMD_TX.set(tx).is_err() {
        return;
    }

    if let Err(e) = thread::Builder::new()
        .name("margin-system-stats".to_string())
        .spawn(move || run_worker(app, rx))
    {
        logger::error(format!("system_stats: failed to spawn worker thread: {e}"));
    }
}

pub fn set_active(active: bool) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(SystemCmd::SetActive(active));
    }
}

pub fn set_state(active: bool, paused: bool) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(SystemCmd::SetState { active, paused });
    }
}

pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(SystemCmd::Shutdown);
    }
}

pub fn current_payload() -> SystemStatsPayload {
    latest_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

fn publish_and_emit(app: &AppHandle, payload: SystemStatsPayload) {
    {
        let mut guard = latest_lock().lock().unwrap_or_else(|p| p.into_inner());
        *guard = payload.clone();
    }

    for label in crate::widgets::window_labels_for(WidgetId::System) {
        if let Err(e) = app.emit_to(&label, "system-stats-updated", &payload) {
            logger::warn(format!(
                "system_stats: emit_to('{label}') failed: {e}"
            ));
        }
    }
}

fn sample_and_publish(app: &AppHandle, prev_cpu: &mut Option<CpuTimes>) {
    let curr_cpu = read_cpu_times();
    let cpu_percent = match (*prev_cpu, curr_cpu) {
        (Some(prev), Some(curr)) => compute_cpu_percent(prev, curr),
        _ => None,
    };
    if let Some(curr) = curr_cpu {
        *prev_cpu = Some(curr);
    }

    let (ram_used_bytes, ram_total_bytes, ram_percent) = read_memory_usage().unwrap_or_else(|| {
        let prev = latest_lock().lock().unwrap_or_else(|p| p.into_inner());
        (prev.ram_used_bytes, prev.ram_total_bytes, prev.ram_percent)
    });

    let effective_cpu = cpu_percent.or_else(|| {
        latest_lock()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cpu_percent
    });

    publish_and_emit(
        app,
        SystemStatsPayload {
            cpu_percent: effective_cpu,
            ram_used_bytes,
            ram_total_bytes,
            ram_percent,
        },
    );
}

fn run_worker(app: AppHandle, rx: mpsc::Receiver<SystemCmd>) {
    let mut state = SamplerState::default();
    let mut prev_cpu: Option<CpuTimes> = None;
    let mut next_sample_at: Option<Instant> = None;
    let mut batch: Vec<SystemCmd> = Vec::with_capacity(4);

    loop {
        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            break;
        }

        let (first_cmd, timed_out) = if !state.is_running() {
            match rx.recv() {
                Ok(cmd) => (Some(cmd), false),
                Err(_) => break,
            }
        } else {
            let wait = next_sample_at
                .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                .unwrap_or(SAMPLE_INTERVAL);
            match rx.recv_timeout(wait) {
                Ok(cmd) => (Some(cmd), false),
                Err(mpsc::RecvTimeoutError::Timeout) => (None, true),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };

        batch.clear();
        if let Some(cmd) = first_cmd {
            batch.push(cmd);
        }
        while let Ok(cmd) = rx.try_recv() {
            batch.push(cmd);
        }

        let mut stop = false;
        let mut desired_active = state.active;
        let mut desired_paused = state.paused;
        let mut saw_pause_or_deactivate = false;
        for cmd in batch.drain(..) {
            match cmd {
                SystemCmd::SetActive(next) => {
                    if !next {
                        saw_pause_or_deactivate = true;
                    }
                    desired_active = next;
                }
                SystemCmd::SetState { active, paused } => {
                    if !active || paused {
                        saw_pause_or_deactivate = true;
                    }
                    desired_active = active;
                    desired_paused = paused;
                }
                SystemCmd::Shutdown => {
                    stop = true;
                    break;
                }
            }
        }
        if stop || SHUTTING_DOWN.load(Ordering::SeqCst) {
            break;
        }

        match state.apply_batch(desired_active, desired_paused, saw_pause_or_deactivate) {
            SamplerTransition::StartInitial => {
                prev_cpu = read_cpu_times();
                if let Some((used, total, pct)) = read_memory_usage() {
                    publish_and_emit(
                        &app,
                        SystemStatsPayload {
                            cpu_percent: None,
                            ram_used_bytes: used,
                            ram_total_bytes: total,
                            ram_percent: pct,
                        },
                    );
                }
                next_sample_at = Some(Instant::now() + INITIAL_CPU_WARMUP);
            }
            SamplerTransition::Resume => {
                prev_cpu = read_cpu_times();
                if let Some((used, total, pct)) = read_memory_usage() {
                    let existing_cpu = latest_lock()
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .cpu_percent;
                    publish_and_emit(
                        &app,
                        SystemStatsPayload {
                            cpu_percent: existing_cpu,
                            ram_used_bytes: used,
                            ram_total_bytes: total,
                            ram_percent: pct,
                        },
                    );
                }
                next_sample_at = Some(Instant::now() + INITIAL_CPU_WARMUP);
            }
            SamplerTransition::Pause => {
                prev_cpu = None;
                next_sample_at = None;
            }
            SamplerTransition::Deactivate => {
                prev_cpu = None;
                next_sample_at = None;
                let mut guard = latest_lock().lock().unwrap_or_else(|p| p.into_inner());
                guard.cpu_percent = None;
            }
            SamplerTransition::NoOp => {
                if timed_out && state.is_running() {
                    sample_and_publish(&app, &mut prev_cpu);
                    next_sample_at = Some(Instant::now() + SAMPLE_INTERVAL);
                }
            }
        }
    }

    logger::info("system_stats: worker stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_from_deltas_handles_idle_busy_rounding_and_edge_cases() {
        // 0% busy: kernel delta == idle delta, user delta == 0.
        let prev = CpuTimes {
            idle: 1_000,
            kernel: 2_000,
            user: 500,
        };
        assert_eq!(
            compute_cpu_percent(
                prev,
                CpuTimes {
                    idle: 2_000,
                    kernel: 3_000,
                    user: 500,
                }
            ),
            Some(0)
        );

        // 100% busy: idle delta == 0, kernel delta == 400, user delta == 600.
        assert_eq!(
            compute_cpu_percent(
                prev,
                CpuTimes {
                    idle: 1_000,
                    kernel: 2_400,
                    user: 1_100,
                }
            ),
            Some(100)
        );

        // 25% busy: total = 600 (kernel) + 200 (user) = 800; idle = 600; busy = 200 -> 25%.
        assert_eq!(
            compute_cpu_percent(
                prev,
                CpuTimes {
                    idle: 1_600,
                    kernel: 2_600,
                    user: 700,
                }
            ),
            Some(25)
        );

        // Rounding: busy = 1, total = 3 -> 33.33% -> 33%; busy = 2, total = 3 -> 66.67% -> 67%.
        assert_eq!(
            compute_cpu_percent(
                CpuTimes {
                    idle: 0,
                    kernel: 0,
                    user: 0,
                },
                CpuTimes {
                    idle: 2,
                    kernel: 2,
                    user: 1,
                }
            ),
            Some(33)
        );
        assert_eq!(
            compute_cpu_percent(
                CpuTimes {
                    idle: 0,
                    kernel: 0,
                    user: 0,
                },
                CpuTimes {
                    idle: 1,
                    kernel: 2,
                    user: 1,
                }
            ),
            Some(67)
        );

        // Zero total delta -> None (avoid divide by zero).
        assert_eq!(compute_cpu_percent(prev, prev), None);

        // Idle delta slightly exceeds total due to multi-core skew -> clamped cleanly to 0%.
        assert_eq!(
            compute_cpu_percent(
                prev,
                CpuTimes {
                    idle: 2_500,
                    kernel: 2_200,
                    user: 500,
                }
            ),
            Some(0)
        );

        // Counter regression -> None.
        assert_eq!(
            compute_cpu_percent(
                prev,
                CpuTimes {
                    idle: 999,
                    kernel: 3_000,
                    user: 600,
                }
            ),
            None
        );
        assert_eq!(
            compute_cpu_percent(
                prev,
                CpuTimes {
                    idle: 1_000,
                    kernel: 1_999,
                    user: 600,
                }
            ),
            None
        );
    }

    #[test]
    fn memory_usage_computes_used_and_percent_safely() {
        let gib = 1024_u64 * 1024 * 1024;
        assert_eq!(compute_memory_usage(32 * gib, 16 * gib), (16 * gib, 32 * gib, 50));
        assert_eq!(compute_memory_usage(32 * gib, 0), (32 * gib, 32 * gib, 100));
        assert_eq!(compute_memory_usage(32 * gib, 32 * gib), (0, 32 * gib, 0));
        // Zero total memory -> 0% without panic.
        assert_eq!(compute_memory_usage(0, 0), (0, 0, 0));
        // Avail > Total anomaly -> saturating_sub yields 0 used, 0%.
        assert_eq!(compute_memory_usage(100, 200), (0, 100, 0));
    }

    #[test]
    fn sampler_state_handles_pause_resume_disable_and_startup_while_fullscreen() {
        let mut s = SamplerState::default();
        assert!(!s.is_running());

        // Starting while already fullscreen stays paused without sampling.
        assert_eq!(s.apply_batch(true, true, true), SamplerTransition::NoOp);
        assert!(!s.is_running());

        // Leaving fullscreen resumes immediately.
        assert_eq!(s.apply_batch(true, false, false), SamplerTransition::Resume);
        assert!(s.is_running());

        // Redundant active+unpaused update keeps cadence steady.
        assert_eq!(s.apply_batch(true, false, false), SamplerTransition::NoOp);

        // Entering fullscreen pauses sampling.
        assert_eq!(s.apply_batch(true, true, true), SamplerTransition::Pause);
        assert!(!s.is_running());

        // Redundant pause is a no-op.
        assert_eq!(s.apply_batch(true, true, true), SamplerTransition::NoOp);

        // Exiting fullscreen triggers immediate resume sample.
        assert_eq!(s.apply_batch(true, false, false), SamplerTransition::Resume);
        assert!(s.is_running());

        // Rapid pause+resume coalesced in one batch still triggers Resume so we sample fresh.
        assert_eq!(s.apply_batch(true, false, true), SamplerTransition::Resume);

        // Disabling while paused still deactivates cleanly.
        assert_eq!(s.apply_batch(true, true, true), SamplerTransition::Pause);
        assert_eq!(s.apply_batch(false, true, true), SamplerTransition::Deactivate);
        assert!(!s.is_running());

        // Re-enabling while unpaused starts fresh initial warmup.
        assert_eq!(
            s.apply_batch(true, false, false),
            SamplerTransition::StartInitial
        );
        assert!(s.is_running());
    }
}
