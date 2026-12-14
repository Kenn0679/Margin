// Adapted from PixelPerch (MIT, (c) Rover1218)
//! The Island Panel's Widgets tab: weather, drives and a countdown, side by side.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use windows::core::{Result, PCWSTR};
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
use windows::Win32::System::SystemInformation::GetTickCount64;

use crate::config::WeatherUnits;
use crate::ui::draw::Painter;
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::tokens::{FontWeight, Theme, TypeStyle};
use crate::ui::widgets::weather_icon_glyph;
use crate::ui::window::{CursorKind, HitMap, PointerEvent};
use crate::ui::{Point, Rect};
use crate::weather::{WeatherPayload, WeatherStatus};

const HIT_EDIT_CITY: u32 = 530;
const HIT_UNITS: u32 = 531;
const HIT_PAUSE: u32 = 532;
const HIT_STOP: u32 = 533;
const HIT_FOCUS: u32 = 505;
const HIT_MINUTES: u32 = 540;
const MINUTES: [u32; 4] = [5, 15, 25, 60];

const TOP: f32 = 123.0;
const HEIGHT: f32 = 250.0;
const WEATHER: Rect = Rect::new(16.0, TOP, 212.0, HEIGHT);
const DRIVES: Rect = Rect::new(236.0, TOP, 148.0, HEIGHT);
const TIMER: Rect = Rect::new(392.0, TOP, 132.0, HEIGHT);
const PAD: f32 = 14.0;
const RING: f32 = 104.0;

const GLYPH_EDIT: char = '\u{E70F}';
const GLYPH_PAUSE: char = '\u{E769}';
const GLYPH_PLAY: char = '\u{E768}';
const GLYPH_STOP: char = '\u{E711}';
const GLYPH_DONE: char = '\u{E73E}';
const DAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Timer {
    #[default]
    Idle,
    Running { end: u64, total: u64 },
    Paused { left: u64, total: u64 },
    /// Ran out, not yet dismissed.
    Done,
}

impl Timer {
    pub fn start(minutes: u32, now: u64) -> Self {
        let total = u64::from(minutes) * 60_000;
        Self::Running { end: now + total, total }
    }

    pub fn pause_or_go_on(self, now: u64) -> Self {
        match self {
            Self::Running { end, total } => Self::Paused { left: end.saturating_sub(now), total },
            Self::Paused { left, total } => Self::Running { end: now + left, total },
            other => other,
        }
    }

    /// What is left and the whole span, while there is a countdown.
    fn left(self, now: u64) -> Option<(u64, u64)> {
        match self {
            Self::Running { end, total } => Some((end.saturating_sub(now), total)),
            Self::Paused { left, total } => Some((left, total)),
            Self::Idle | Self::Done => None,
        }
    }
}

/// "24:59", "1:00:00"; a started second counts whole.
fn left_text(ms: u64) -> String {
    let s = ms.div_ceil(1000);
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

thread_local! { static TIMER_STATE: Cell<Timer> = const { Cell::new(Timer::Idle) }; }
/// Bumped on every change, so an older waiting thread gives up.
static RUN: AtomicU64 = AtomicU64::new(0);
/// The tab is open, so the countdown is on screen.
static WATCHED: AtomicBool = AtomicBool::new(false);
thread_local! { static WAITER: Cell<Option<std::thread::Thread>> = const { Cell::new(None) }; }

fn wake_waiter() {
    if let Some(thread) = WAITER.take() {
        thread.unpark();
        WAITER.set(Some(thread));
    }
}

pub fn watch(open: bool) {
    WATCHED.store(open, Ordering::SeqCst);
    wake_waiter();
}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// Changes the timer; a running one gets a thread that ticks the open tab and rings at the end.
fn set_timer(timer: Timer) {
    TIMER_STATE.set(timer);
    let run = RUN.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(thread) = WAITER.take() {
        thread.unpark();
    }
    let Timer::Running { end, .. } = timer else { return };
    let spawned = std::thread::Builder::new().name("margin-countdown".into()).spawn(move || loop {
        let left = end.saturating_sub(now_ms());
        // Unwatched, a minute at most: a park does not count time asleep.
        let step = if WATCHED.load(Ordering::SeqCst) { 1000 } else { 60_000 };
        std::thread::park_timeout(Duration::from_millis(left.min(step)));
        if RUN.load(Ordering::SeqCst) != run {
            return;
        }
        let done = now_ms() >= end;
        let _ = crate::app::AppHandle.run_on_main_thread(move || {
            if done && RUN.load(Ordering::SeqCst) == run {
                TIMER_STATE.set(Timer::Done);
                crate::pomodoro::play_notification_sound();
                crate::island::announce("Timer: time's up".to_owned());
            }
            crate::island::redraw_tab();
        });
        if done {
            return;
        }
    });
    match spawned {
        Ok(handle) => WAITER.set(Some(handle.thread().clone())),
        Err(_) => TIMER_STATE.set(Timer::Idle),
    }
}

#[derive(Clone)]
pub struct Drive {
    pub letter: char,
    pub used: f32,
    pub free_gb: f64,
}

pub fn drives() -> Vec<Drive> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let letter = char::from(b'A' + i);
            let root = [letter as u16, u16::from(b':'), u16::from(b'\\'), 0];
            let root = PCWSTR(root.as_ptr());
            // 3 is DRIVE_FIXED.
            if unsafe { GetDriveTypeW(root) } != 3 {
                return None;
            }
            let (mut total, mut free) = (0, 0);
            unsafe { GetDiskFreeSpaceExW(root, None, Some(&mut total), Some(&mut free)) }.ok()?;
            (total > 0).then(|| Drive {
                letter,
                used: (total - free.min(total)) as f32 / total as f32,
                free_gb: free as f64 / (1u64 << 30) as f64,
            })
        })
        .collect()
}

pub struct Input<'a> {
    pub weather: &'a WeatherPayload,
    pub drives: &'a [Drive],
    pub timer: Timer,
    pub now_ms: u64,
}

fn inter(weight: FontWeight, size: f32) -> TypeStyle {
    TypeStyle::inter(weight, size, 1.25)
}

fn line_of(align: TextAlign) -> TextOptions {
    TextOptions { align, valign: VertAlign::Center, ..TextOptions::single_line() }
}

pub fn paint_tab(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    paint(p, hits, theme, &Input {
        weather: &crate::weather::current_payload(),
        drives: &drives(),
        timer: TIMER_STATE.get(),
        now_ms: now_ms(),
    })
}

pub fn paint(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Input<'_>) -> Result<()> {
    for tile in [WEATHER, DRIVES, TIMER] {
        p.fill_rounded_rect(tile, 14.0, theme.palette.line)?;
    }
    paint_weather(p, hits, theme, input.weather)?;
    paint_drives(p, theme, input.drives)?;
    paint_timer(p, hits, theme, input)
}

fn paint_weather(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, weather: &WeatherPayload) -> Result<()> {
    let pal = &theme.palette;
    let r = WEATHER.inset(PAD, PAD);
    let Some(w) = &weather.reading else {
        let note = match weather.status {
            WeatherStatus::NoCity => "Set your city in Settings",
            WeatherStatus::Unavailable => "The weather service didn't answer",
            _ => "Looking outside…",
        };
        p.draw_text("Weather", Rect::new(r.x, r.y + 80.0, r.width, 20.0), inter(FontWeight::SemiBold, 14.0), pal.ink, line_of(TextAlign::Center))?;
        p.draw_text(note, Rect::new(r.x, r.y + 102.0, r.width, 18.0), inter(FontWeight::Regular, 11.0), pal.text_muted, line_of(TextAlign::Center))?;
        hits.push_rounded(HIT_EDIT_CITY, WEATHER, 14.0, CursorKind::Hand);
        return Ok(());
    };
    p.draw_text(&w.city, Rect::new(r.x, r.y, r.width - 22.0, 18.0), inter(FontWeight::SemiBold, 13.0), pal.ink, TextOptions::single_line())?;
    let edit = Rect::new(r.right() - 18.0, r.y - 2.0, 22.0, 22.0);
    p.draw_glyph(GLYPH_EDIT, edit, 11.0, pal.text_muted)?;
    hits.push_rect(HIT_EDIT_CITY, edit, CursorKind::Hand);

    let unit = if w.units == WeatherUnits::Fahrenheit { "F" } else { "C" };
    let temp = Rect::new(r.x, r.y + 22.0, r.width - 56.0, 48.0);
    p.draw_text(&format!("{}°{unit}", w.temperature), temp, inter(FontWeight::SemiBold, 38.0), pal.ink, TextOptions::single_line())?;
    hits.push_rect(HIT_UNITS, temp, CursorKind::Hand);
    p.draw_icon(weather_icon_glyph(w.icon), Rect::new(r.right() - 46.0, r.y + 24.0, 44.0, 44.0), pal.ink)?;

    let feels = w.feels_like.map_or_else(|| w.condition.clone(), |f| format!("{}, feels like {f}°", w.condition));
    p.draw_text(&feels, Rect::new(r.x, r.y + 76.0, r.width, 16.0), inter(FontWeight::Regular, 11.0), pal.ink, TextOptions::single_line())?;
    let today = match (w.low, w.high) {
        _ if weather.offline => format!("Offline · as of {}", w.updated_at),
        (Some(low), Some(high)) => format!("Today {low}° to {high}°"),
        _ => String::new(),
    };
    p.draw_text(&today, Rect::new(r.x, r.y + 94.0, r.width, 16.0), inter(FontWeight::Regular, 11.0), pal.text_muted, TextOptions::single_line())?;

    let column = r.width / 4.0;
    for (i, day) in w.days.iter().flatten().enumerate() {
        let x = r.x + column * i as f32;
        p.draw_text(DAY_NAMES[usize::from(day.weekday % 7)], Rect::new(x, r.y + 130.0, column, 16.0),
            inter(FontWeight::SemiBold, 11.0), pal.text_muted, line_of(TextAlign::Center))?;
        p.draw_icon(weather_icon_glyph(day.icon), Rect::new(x + column / 2.0 - 12.0, r.y + 150.0, 24.0, 24.0), pal.ink)?;
        p.draw_text(&format!("{}°", day.high), Rect::new(x, r.y + 180.0, column, 16.0),
            inter(FontWeight::SemiBold, 11.0), pal.ink, line_of(TextAlign::Center))?;
        p.draw_text(&format!("{}°", day.low), Rect::new(x, r.y + 196.0, column, 16.0),
            inter(FontWeight::Regular, 11.0), pal.text_muted, line_of(TextAlign::Center))?;
    }
    Ok(())
}

fn paint_drives(p: &Painter<'_>, theme: &Theme, drives: &[Drive]) -> Result<()> {
    const MOST: usize = 5;
    let pal = &theme.palette;
    let r = DRIVES.inset(PAD, PAD);
    p.draw_text("Drives", Rect::new(r.x, r.y, r.width, 18.0), inter(FontWeight::SemiBold, 13.0), pal.ink, TextOptions::single_line())?;
    if drives.len() > MOST {
        p.draw_text(&format!("+{} more", drives.len() - MOST), Rect::new(r.x, r.y, r.width, 18.0),
            inter(FontWeight::Regular, 11.0), pal.text_muted, line_of(TextAlign::End))?;
    }
    let shown = drives.len().min(MOST);
    let step = (r.height - 22.0) / shown.max(3) as f32;
    for (i, drive) in drives.iter().take(shown).enumerate() {
        let y = r.y + 22.0 + step * i as f32 + (step - 26.0) / 2.0;
        let line = Rect::new(r.x, y, r.width, 16.0);
        p.draw_text(&format!("Drive {}", drive.letter), line, inter(FontWeight::Regular, 11.0), pal.ink, TextOptions::single_line())?;
        p.draw_text(&format!("{:.0} GB free", drive.free_gb), line, inter(FontWeight::Regular, 11.0), pal.text_muted, line_of(TextAlign::End))?;
        p.draw_progress_line(Rect::new(r.x, y + 21.0, r.width, 4.0), drive.used, pal.line, pal.accent)?;
    }
    Ok(())
}

fn paint_timer(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Input<'_>) -> Result<()> {
    let pal = &theme.palette;
    let r = TIMER.inset(PAD, PAD);
    let button = |p: &Painter<'_>, hits: &mut HitMap, id, rect: Rect, radius| -> Result<()> {
        p.fill_rounded_rect(rect, radius, pal.line)?;
        hits.push_rounded(id, rect, radius, CursorKind::Hand);
        Ok(())
    };
    if input.timer == Timer::Idle {
        p.draw_text("Timer", Rect::new(r.x, r.y, r.width, 18.0), inter(FontWeight::SemiBold, 13.0), pal.ink, line_of(TextAlign::Center))?;
        let (w, h) = ((r.width - 8.0) / 2.0, 76.0);
        for (i, minutes) in MINUTES.into_iter().enumerate() {
            let b = Rect::new(r.x + (i % 2) as f32 * (w + 8.0), r.y + 28.0 + (i / 2) as f32 * (h + 8.0), w, h);
            button(p, hits, HIT_MINUTES + i as u32, b, 14.0)?;
            p.draw_text(&minutes.to_string(), Rect::new(b.x, b.y + h / 2.0 - 20.0, w, 24.0), inter(FontWeight::SemiBold, 18.0), pal.ink, line_of(TextAlign::Center))?;
            p.draw_text("min", Rect::new(b.x, b.y + h / 2.0 + 3.0, w, 14.0), inter(FontWeight::Regular, 11.0), pal.text_muted, line_of(TextAlign::Center))?;
        }
        let focus = Rect::new(r.x, r.bottom() - 28.0, r.width, 28.0);
        button(p, hits, HIT_FOCUS, focus, 14.0)?;
        p.draw_text("Start Focus", focus, inter(FontWeight::SemiBold, 11.0), pal.ink, line_of(TextAlign::Center))?;
        return Ok(());
    }
    let left = input.timer.left(input.now_ms);
    let center = Point::new(r.x + r.width / 2.0, r.y + 12.0 + RING / 2.0);
    let fraction = left.map_or(1.0, |(left, total)| left as f32 / total.max(1) as f32);
    p.draw_ring(center, RING, 6.0, Some(fraction), pal.line, pal.accent)?;
    let face = Rect::new(center.x - RING / 2.0, center.y - 16.0, RING, 32.0);
    match left {
        Some((left, _)) => p.draw_text(&left_text(left), face, TypeStyle::mono(if left > 3_600_000 { 16.0 } else { 20.0 }, 1.25), pal.ink, line_of(TextAlign::Center))?,
        None => p.draw_text("Time's up", face, inter(FontWeight::SemiBold, 14.0), pal.ink, line_of(TextAlign::Center))?,
    }
    let y = r.bottom() - 32.0;
    let round = |x: f32| Rect::new(x - 16.0, y, 32.0, 32.0);
    if input.timer == Timer::Done {
        button(p, hits, HIT_STOP, round(center.x), 16.0)?;
        p.draw_glyph(GLYPH_DONE, round(center.x), 13.0, pal.ink)?;
    } else {
        let running = matches!(input.timer, Timer::Running { .. });
        button(p, hits, HIT_PAUSE, round(center.x - 22.0), 16.0)?;
        p.draw_glyph(if running { GLYPH_PAUSE } else { GLYPH_PLAY }, round(center.x - 22.0), 13.0, pal.ink)?;
        button(p, hits, HIT_STOP, round(center.x + 22.0), 16.0)?;
        p.draw_glyph(GLYPH_STOP, round(center.x + 22.0), 12.0, pal.ink)?;
    }
    Ok(())
}

pub fn pointer(event: PointerEvent) {
    let PointerEvent::Click { id, .. } = event else { return };
    match id {
        HIT_EDIT_CITY => crate::settings::request_open(),
        HIT_UNITS => {
            let to = if crate::config::current_payload().config.widgets.weather.units == WeatherUnits::Fahrenheit { "celsius" } else { "fahrenheit" };
            if let Err(error) = crate::config::update_config_key("widgets.weather", "units", to) {
                crate::logger::warn(error);
            }
        }
        HIT_FOCUS => crate::pomodoro::handle_action(crate::pomodoro::PomodoroAction::Start),
        HIT_PAUSE => set_timer(TIMER_STATE.get().pause_or_go_on(now_ms())),
        HIT_STOP => set_timer(Timer::Idle),
        id => match id.checked_sub(HIT_MINUTES).and_then(|i| MINUTES.get(i as usize)) {
            Some(minutes) => set_timer(Timer::start(*minutes, now_ms())),
            None => return,
        },
    }
    crate::island::redraw_tab();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pausing_keeps_what_is_left() {
        let paused = Timer::start(5, 1_000).pause_or_go_on(61_000);
        assert_eq!(paused.left(900_000), Some((240_000, 300_000)));
        assert_eq!(paused.pause_or_go_on(900_000).left(1_020_000), Some((120_000, 300_000)));
        assert_eq!(left_text(240_000), "4:00");
        assert_eq!(left_text(3_600_000), "1:00:00");
    }
}
