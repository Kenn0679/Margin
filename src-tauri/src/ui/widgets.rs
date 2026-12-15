//! Native Direct2D + DirectWrite desktop widget cards (Clock, Now Playing, System, Batteries,
//! Focus timer, Weather, Notes).
//!
//! All live `LayeredWindow` instances live strictly on the main UI thread (`thread_local!`),
//! so no cross-thread mutex is ever held across Win32 calls or main-thread dispatches.
//! Positioning, multi-monitor clamping, snapping, drag physics, desktop-shell ownership, and
//! config persistence stay centralized in `crate::widgets`.

use crate::app::AppHandle;
use windows::core::{PCWSTR, Result};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{
    GetLocaleInfoEx, GetTimeFormatEx, LOCALE_SSHORTTIME, TIME_FORMAT_FLAGS,
};

use crate::bar::ms_until_next_clock_tick;
use crate::batteries::{BatteriesPayload, BatteryDeviceKind};
#[cfg(test)]
use crate::config::WeatherUnits;
#[cfg(test)]
use crate::island::{
    advance_island_timers, can_send_media_control, compute_progress_fraction,
    create_initial_island_state, format_media_subtitle, format_media_title,
    format_pomodoro_phase, format_pomodoro_time, interpolate_position_ms, next_island_deadline_ms,
    next_progress_tick_delay_ms, reduce_hover_control, reduce_media_payload, IslandControllerState,
};
use crate::notes::NotesPayload;
use crate::media::NativeMediaSnapshot;
#[cfg(test)]
use crate::media::{MediaAction, MediaControls, MediaPayload, PlaybackState};
use crate::pomodoro::PomodoroPayload;
#[cfg(test)]
use crate::pomodoro::PomodoroStatus;
use crate::system_stats::SystemStatsPayload;
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{TextAlign, TextOptions};
#[cfg(test)]
use crate::ui::fonts::VertAlign;
#[cfg(test)]
use crate::ui::surface::ImageData;
use crate::ui::tokens::{radii, spacing, FontWeight, Theme, TypeStyle};
#[cfg(test)]
use crate::ui::tokens::with_alpha;
#[cfg(test)]
use crate::ui::window::{CursorKind, HitMap};
use crate::ui::{Point, Rect, Size};
use crate::weather::{WeatherIcon, WeatherPayload, WeatherStatus};
use crate::widgets::{self, WidgetId};

// ---------------------------------------------------------------------------
// Shared Ink desktop widget card metrics (matching src/styles.css)
// ---------------------------------------------------------------------------

#[cfg(test)]
pub const CARD_WIDTH: f32 = spacing::WIDGET_W;
pub const CARD_RADIUS: f32 = radii::WIDGET_CARD;
pub const CARD_BORDER: f32 = spacing::BORDER_WIDTH;
pub const CONTENT_LEFT: f32 = CARD_BORDER + spacing::WIDGET_PAD_X; // 21px
pub const CONTENT_TOP: f32 = CARD_BORDER + spacing::WIDGET_PAD_Y; // 19px
#[cfg(test)]
pub const CONTENT_WIDTH: f32 = CARD_WIDTH - CONTENT_LEFT * 2.0; // 278px

const PERIPHERAL_COLUMNS: usize = 3;
const PERIPHERAL_ROW_H: f32 = 58.0;
const BATTERY_RING_SIZE: f32 = 44.0;
#[cfg(test)]
pub const MEDIA_ART_SIZE: f32 = 54.0;
const BATTERY_RING_STROKE: f32 = 3.0;
pub const BATTERY_WARN_THRESHOLD: u8 = 20;

#[cfg(test)]
pub const MEDIA_ART_RADIUS: f32 = radii::COVER_LG; // 10px
#[cfg(test)]
pub const WIDGET_CTL_BTN_W: f32 = 44.0;
#[cfg(test)]
pub const WIDGET_CTL_BTN_H: f32 = 36.0;
#[cfg(test)]
pub const WIDGET_CTL_BTN_GAP: f32 = 16.0;
#[cfg(test)]
pub const WIDGET_CTL_ICON_SIZE: f32 = 16.0;

#[cfg(test)]
const HIT_WIDGET_CARD: u32 = 1;
#[cfg(test)]
const HIT_BTN_DISABLED: u32 = 2;
#[cfg(test)]
const HIT_MEDIA_PREV: u32 = 10;
#[cfg(test)]
const HIT_MEDIA_PLAY_PAUSE: u32 = 11;
#[cfg(test)]
const HIT_MEDIA_NEXT: u32 = 12;
#[cfg(test)]
const HIT_POMODORO_TOGGLE: u32 = 20;
#[cfg(test)]
const HIT_POMODORO_RESET: u32 = 21;
#[cfg(test)]
const HIT_POMODORO_SKIP: u32 = 22;

const FULL_DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

const FULL_MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

// ---------------------------------------------------------------------------
// Pure formatting helpers (ported from src/modules/*.ts and unit-tested)
// ---------------------------------------------------------------------------

/// Formats local time with the current Windows user's Short time pattern.
pub(crate) fn format_widget_clock_time(st: &SYSTEMTIME) -> String {
    let locale = PCWSTR::null();
    let mut pattern = [0; 128];
    if unsafe { GetLocaleInfoEx(locale, LOCALE_SSHORTTIME, Some(&mut pattern)) } > 1 {
        if let Some(time) = format_clock_pattern(st, locale, PCWSTR(pattern.as_ptr())) {
            return time;
        }
    }
    format!("{:02}:{:02}", st.wHour, st.wMinute)
}

fn format_clock_pattern(st: &SYSTEMTIME, locale: PCWSTR, pattern: PCWSTR) -> Option<String> {
    let mut text = [0; 128];
    let length = unsafe {
        GetTimeFormatEx(locale, TIME_FORMAT_FLAGS(0), Some(st), pattern, Some(&mut text))
    };
    (length > 1).then(|| String::from_utf16_lossy(&text[..length as usize - 1]))
}

/// Formats the long English date for the desktop Clock widget (e.g. `"Friday, 11 December"`).
pub fn format_widget_date(st: &SYSTEMTIME) -> String {
    let day_idx = (st.wDayOfWeek as usize).min(6);
    let month_idx = (st.wMonth.saturating_sub(1) as usize).min(11);
    format!("{}, {} {}", FULL_DAYS[day_idx], st.wDay, FULL_MONTHS[month_idx])
}

/// Wall-clock milliseconds until just past the next minute boundary.
pub fn ms_until_next_widget_minute(st: &SYSTEMTIME) -> u32 {
    ms_until_next_clock_tick(st, false)
}

#[cfg(test)]
/// Clamps an arbitrary numeric percentage to `0..=100`, matching `clampPercent` in JS.
pub fn clamp_percent_f64(value: Option<f64>) -> u8 {
    match value {
        Some(v) if v.is_finite() => v.round().clamp(0.0, 100.0) as u8,
        _ => 0,
    }
}

/// Formats CPU percentage (`"--%"` while warming up, otherwise `"42%"`).
pub fn format_cpu_percent(cpu_percent: Option<u8>) -> String {
    match cpu_percent {
        Some(v) => format!("{}%", v.min(100)),
        None => "--%".to_string(),
    }
}

/// Converts raw bytes to gibibytes (`bytes / 1024^3`).
pub fn bytes_to_gib(bytes: u64) -> f64 {
    const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    (bytes as f64) / BYTES_PER_GIB
}

/// Formats gibibytes to 1 decimal place (half-up for positive values, matching JS `toFixed(1)`),
/// optionally stripping a trailing `".0"` (e.g. `32.0 -> "32"`, `31.8 -> "31.8"`).
pub fn format_gigabytes(gib: f64, strip_whole_zero: bool) -> String {
    let safe = if gib.is_finite() && gib > 0.0 {
        gib
    } else {
        0.0
    };
    let tenths = (safe * 10.0).round() as u64;
    let whole = tenths / 10;
    let frac = tenths % 10;
    if strip_whole_zero && frac == 0 {
        format!("{whole}")
    } else {
        format!("{whole}.{frac}")
    }
}

/// Formats the System widget RAM summary (`"18.4 / 32 GB · 58%"` or `"-- / -- GB"`).
pub fn format_ram_summary(used_bytes: u64, total_bytes: u64, ram_percent: u8) -> String {
    if total_bytes == 0 {
        return "-- / -- GB".to_string();
    }
    let used_gib = bytes_to_gib(used_bytes.min(total_bytes));
    let total_gib = bytes_to_gib(total_bytes);
    format!(
        "{} / {} GB · {}%",
        format_gigabytes(used_gib, false),
        format_gigabytes(total_gib, true),
        ram_percent.min(100)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryRingTone {
    None,
    Accent,
    Warn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryCaption {
    pub text: String,
    pub is_plugged_in: bool,
}

pub fn clamp_battery_percent(percent: Option<u8>) -> Option<u8> {
    percent.map(|p| p.min(100))
}

/// Per `.claude/DESIGN_FROZEN.md`:
/// - Track only when there is no battery (`percent == None`).
/// - Arc accent when normal or charging.
/// - Warn at 20% or less (when not charging).
pub fn get_battery_ring_tone(percent: Option<u8>, charging: bool) -> BatteryRingTone {
    let Some(clean) = clamp_battery_percent(percent) else {
        return BatteryRingTone::None;
    };
    if charging {
        return BatteryRingTone::Accent;
    }
    if clean <= BATTERY_WARN_THRESHOLD {
        BatteryRingTone::Warn
    } else {
        BatteryRingTone::Accent
    }
}

pub fn format_battery_caption(percent: Option<u8>) -> BatteryCaption {
    match clamp_battery_percent(percent) {
        None => BatteryCaption {
            text: "Plugged in".to_string(),
            is_plugged_in: true,
        },
        Some(pct) => BatteryCaption {
            text: format!("{pct}%"),
            is_plugged_in: false,
        },
    }
}

pub const fn battery_device_icon(kind: BatteryDeviceKind) -> Icon {
    match kind {
        BatteryDeviceKind::Pc => Icon::DevicePc,
        BatteryDeviceKind::Headphones => Icon::DeviceHeadphones,
        BatteryDeviceKind::Speaker => Icon::DeviceSpeaker,
        BatteryDeviceKind::Mouse => Icon::DeviceMouse,
        BatteryDeviceKind::Keyboard => Icon::DeviceKeyboard,
        BatteryDeviceKind::Gamepad => Icon::DeviceGamepad,
        BatteryDeviceKind::Phone => Icon::DevicePhone,
        BatteryDeviceKind::Bluetooth => Icon::DeviceBluetooth,
    }
}

pub const fn weather_icon_glyph(icon: WeatherIcon) -> Icon {
    match icon {
        WeatherIcon::ClearDay => Icon::WeatherClearDay,
        WeatherIcon::ClearNight => Icon::WeatherClearNight,
        WeatherIcon::PartlyCloudyDay => Icon::WeatherPartlyCloudyDay,
        WeatherIcon::PartlyCloudyNight => Icon::WeatherPartlyCloudyNight,
        WeatherIcon::Cloudy => Icon::WeatherCloudy,
        WeatherIcon::Fog => Icon::WeatherFog,
        WeatherIcon::Drizzle => Icon::WeatherDrizzle,
        WeatherIcon::Rain => Icon::WeatherRain,
        WeatherIcon::Snow => Icon::WeatherSnow,
        WeatherIcon::Thunderstorm => Icon::WeatherThunderstorm,
    }
}

/// Formats an integer temperature (`"31°"`, `"-6°"`, `"--°"`).
pub fn format_temperature(value: Option<i32>) -> String {
    match value {
        Some(v) => format!("{v}°"),
        None => "--°".to_string(),
    }
}

#[cfg(test)]
/// Formats a floating-point temperature with `-0.0` normalized to `0°`.
pub fn format_temperature_f64(value: Option<f64>) -> String {
    match value {
        Some(v) if v.is_finite() => {
            let rounded = v.round() as i32;
            format!("{rounded}°")
        }
        _ => "--°".to_string(),
    }
}

/// Formats daily high/low line (`"H 33° · L 25°"`, `"H 33°"`, `"L 25°"`, or `None`).
pub fn format_high_low(high: Option<i32>, low: Option<i32>) -> Option<String> {
    match (high, low) {
        (Some(h), Some(l)) => Some(format!("H {h}° · L {l}°")),
        (Some(h), None) => Some(format!("H {h}°")),
        (None, Some(l)) => Some(format!("L {l}°")),
        (None, None) => None,
    }
}

#[cfg(test)]
/// Formats the offline last-updated timestamp (`"Offline · 14:30"` or `"Offline"`).
pub fn format_offline_time(updated_at: Option<&str>) -> Option<String> {
    let raw = updated_at?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Some("Offline".to_string())
    } else {
        Some(format!("Offline · {trimmed}"))
    }
}

#[cfg(test)]
/// Formats an accessible summary string matching `formatWeatherAriaLabel` in JS.
pub fn format_weather_aria_label(payload: &WeatherPayload) -> String {
    if payload.status == WeatherStatus::NoCity {
        return "Weather: Set a city in Settings".to_string();
    }
    if payload.status == WeatherStatus::Ready {
        if let Some(ref r) = payload.reading {
            let unit_symbol = match r.units {
                WeatherUnits::Fahrenheit => "°F",
                WeatherUnits::Celsius => "°C",
            };
            let mut parts = vec![
                format!("{}: {}{unit_symbol}", r.city, r.temperature),
                r.condition.clone(),
            ];
            if let Some(hilo) = format_high_low(r.high, r.low) {
                parts.push(hilo);
            }
            if payload.offline {
                if let Some(off) = format_offline_time(Some(&r.updated_at)) {
                    parts.push(off);
                }
            }
            return parts.join(", ");
        }
    }
    if payload.status == WeatherStatus::Unavailable {
        return match payload.configured_city.as_deref().filter(|s| !s.is_empty()) {
            Some(city) => format!("{city}: Weather unavailable"),
            None => "Weather unavailable".to_string(),
        };
    }
    match payload.configured_city.as_deref().filter(|s| !s.is_empty()) {
        Some(city) => format!("{city}: Loading weather"),
        None => "Loading weather".to_string(),
    }
}

#[cfg(test)]
/// Formats the Focus timer round caption (e.g. `"2 of 4"`), clamping out-of-range inputs safely.
pub fn format_pomodoro_round(round: u8, total_rounds: u8) -> String {
    let safe_total = if total_rounds >= 1 { total_rounds } else { 4 };
    let safe_round = round.clamp(1, safe_total);
    format!("{safe_round} of {safe_total}")
}

#[cfg(test)]
/// Formats a floating-point remaining duration in milliseconds as `MM:SS` (clamping negative/NaN to `00:00`).
pub fn format_pomodoro_time_f64(remaining_ms: f64) -> String {
    let clamped_ms = if remaining_ms.is_finite() && remaining_ms > 0.0 {
        remaining_ms.ceil() as u64
    } else {
        0
    };
    format_pomodoro_time(clamped_ms)
}

#[cfg(test)]
/// Returns `true` when the desktop Now Playing widget card should be visible at `now_ms`
/// (playing or paused, including inside the 2s track-skip / fallback grace window).
pub fn is_widget_media_visible(state: &IslandControllerState, now_ms: u64) -> bool {
    advance_island_timers(state.clone(), now_ms)
        .display_media
        .status
        != PlaybackState::Idle
}

#[cfg(test)]
/// Returns `true` strictly when the 1-second progress tick timer should run on the Now Playing
/// desktop widget: playing, visible, not covered by fullscreen, and before track end.
pub fn should_run_now_playing_progress_timer(
    status: PlaybackState,
    visible: bool,
    paused_for_fullscreen: bool,
    position_ms: u64,
    duration_ms: u64,
) -> bool {
    visible
        && !paused_for_fullscreen
        && status == PlaybackState::Playing
        && (duration_ms == 0 || position_ms < duration_ms)
}

// ---------------------------------------------------------------------------
// Pure card layout geometry (unit-tested, shared by paint & hit-testing)
// ---------------------------------------------------------------------------

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockCardLayout {
    pub card: Rect,
    pub time_rect: Rect,
    pub dot_center: Point,
    pub dot_radius: f32,
    pub date_rect: Rect,
}

#[cfg(test)]
pub const fn clock_card_height() -> f32 {
    136.0
}

#[cfg(test)]
pub fn layout_clock_card(origin: Point) -> ClockCardLayout {
    let x = origin.x + CONTENT_LEFT;
    let y = origin.y + 32.0;
    let time_rect = Rect::new(x, y, CONTENT_WIDTH, 72.0);
    let date_y = time_rect.bottom() + 3.0;
    let date_h = 18.0;
    let dot_r = spacing::WIDGET_CLOCK_DOT * 0.5;
    let dot_center = Point::new(x + dot_r, date_y + date_h * 0.5);
    let date_x = x + spacing::WIDGET_CLOCK_DOT + 8.0;
    let date_rect = Rect::new(date_x, date_y, CONTENT_WIDTH - (date_x - x), date_h);
    ClockCardLayout {
        card: Rect::new(origin.x, origin.y, CARD_WIDTH, clock_card_height()),
        time_rect,
        dot_center,
        dot_radius: dot_r,
        date_rect,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SystemRowLayout {
    pub name_rect: Rect,
    pub val_rect: Rect,
    pub track_rect: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SystemCardLayout {
    pub card: Rect,
    pub cpu: SystemRowLayout,
    pub ram: SystemRowLayout,
}

pub const fn system_card_height() -> f32 {
    widgets::DEFAULT_SYSTEM_LOGICAL_HEIGHT as f32
}

pub fn layout_system_card(origin: Point) -> SystemCardLayout {
    let width = widgets::SYSTEM_LOGICAL_WIDTH as f32;
    let content_width = width - CONTENT_LEFT * 2.0;
    let x = origin.x + CONTENT_LEFT;
    let make_row = |y: f32| SystemRowLayout {
        name_rect: Rect::new(x, y, 40.0, 18.0),
        val_rect: Rect::new(x + 40.0, y, content_width - 40.0, 18.0),
        track_rect: Rect::new(x, y + 22.0, content_width, 2.0),
    };
    let cpu = make_row(origin.y + 44.0);
    let ram = make_row(cpu.track_rect.bottom() + 10.0);
    SystemCardLayout {
        card: Rect::new(origin.x, origin.y, width, system_card_height()),
        cpu,
        ram,
    }
}

pub fn batteries_card_height(device_count: usize) -> f32 {
    let rows = device_count.saturating_sub(1).div_ceil(PERIPHERAL_COLUMNS);
    widgets::DEFAULT_BATTERIES_LOGICAL_HEIGHT as f32 + rows as f32 * PERIPHERAL_ROW_H
}

pub const fn weather_card_height() -> f32 {
    widgets::DEFAULT_WEATHER_LOGICAL_HEIGHT as f32
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NowPlayingCardLayout {
    pub card: Rect,
    pub art_rect: Rect,
    pub title_only_rect: Rect,
    pub title_with_sub_rect: Rect,
    pub sub_rect: Rect,
    pub bar_rect: Rect,
    pub prev_btn: Rect,
    pub play_pause_btn: Rect,
    pub next_btn: Rect,
}

#[cfg(test)]
pub const fn now_playing_card_height() -> f32 {
    180.0
}

#[cfg(test)]
pub fn layout_now_playing_card(origin: Point) -> NowPlayingCardLayout {
    let x = origin.x + CONTENT_LEFT;
    let y = origin.y + 38.0;
    let art_rect = Rect::new(x, y, MEDIA_ART_SIZE, MEDIA_ART_SIZE);

    let meta_x = art_rect.right() + 14.0;
    let meta_w = (CONTENT_WIDTH - MEDIA_ART_SIZE - 14.0).max(0.0);
    let title_h = 20.0;
    let sub_h = 17.0;
    let meta_gap = 4.0;
    let stacked_h = title_h + meta_gap + sub_h;
    let stacked_y = y + (MEDIA_ART_SIZE - stacked_h) * 0.5;

    let title_only_rect = Rect::new(meta_x, y + (MEDIA_ART_SIZE - title_h) * 0.5, meta_w, title_h);
    let title_with_sub_rect = Rect::new(meta_x, stacked_y, meta_w, title_h);
    let sub_rect = Rect::new(meta_x, stacked_y + title_h + meta_gap, meta_w, sub_h);

    let bar_rect = Rect::new(x, art_rect.bottom() + 10.0, CONTENT_WIDTH, 18.0);
    let ctl_y = bar_rect.bottom() + 10.0;
    let total_ctl_w = WIDGET_CTL_BTN_W * 3.0 + WIDGET_CTL_BTN_GAP * 2.0;
    let ctl_x = origin.x + (CARD_WIDTH - total_ctl_w) * 0.5;
    let step = WIDGET_CTL_BTN_W + WIDGET_CTL_BTN_GAP;

    NowPlayingCardLayout {
        card: Rect::new(origin.x, origin.y, CARD_WIDTH, now_playing_card_height()),
        art_rect,
        title_only_rect,
        title_with_sub_rect,
        sub_rect,
        bar_rect,
        prev_btn: Rect::new(ctl_x, ctl_y, WIDGET_CTL_BTN_W, WIDGET_CTL_BTN_H),
        play_pause_btn: Rect::new(ctl_x + step, ctl_y, WIDGET_CTL_BTN_W, WIDGET_CTL_BTN_H),
        next_btn: Rect::new(ctl_x + step * 2.0, ctl_y, WIDGET_CTL_BTN_W, WIDGET_CTL_BTN_H),
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PomodoroCardLayout {
    pub card: Rect,
    pub phase_rect: Rect,
    pub round_rect: Rect,
    pub time_rect: Rect,
    pub toggle_btn: Rect,
    pub reset_btn: Rect,
    pub skip_btn: Rect,
}

#[cfg(test)]
pub const fn pomodoro_card_height() -> f32 {
    // 19 top + 16 header + 12 gap + 48 time + 12 gap + 36 controls + 19 bottom = 162
    162.0
}

#[cfg(test)]
pub fn layout_pomodoro_card(origin: Point) -> PomodoroCardLayout {
    let x = origin.x + CONTENT_LEFT;
    let y = origin.y + CONTENT_TOP;
    let phase_rect = Rect::new(x, y, 170.0, 16.0);
    let round_rect = Rect::new(x + 178.0, y, CONTENT_WIDTH - 178.0, 16.0);
    let time_rect = Rect::new(x, phase_rect.bottom() + 12.0, CONTENT_WIDTH, 48.0);
    let ctl_y = time_rect.bottom() + 12.0;
    let total_ctl_w = WIDGET_CTL_BTN_W * 3.0 + WIDGET_CTL_BTN_GAP * 2.0;
    let ctl_x = origin.x + (CARD_WIDTH - total_ctl_w) * 0.5;
    let step = WIDGET_CTL_BTN_W + WIDGET_CTL_BTN_GAP;

    PomodoroCardLayout {
        card: Rect::new(origin.x, origin.y, CARD_WIDTH, pomodoro_card_height()),
        phase_rect,
        round_rect,
        time_rect,
        toggle_btn: Rect::new(ctl_x, ctl_y, WIDGET_CTL_BTN_W, WIDGET_CTL_BTN_H),
        reset_btn: Rect::new(ctl_x + step, ctl_y, WIDGET_CTL_BTN_W, WIDGET_CTL_BTN_H),
        skip_btn: Rect::new(ctl_x + step * 2.0, ctl_y, WIDGET_CTL_BTN_W, WIDGET_CTL_BTN_H),
    }
}

/// Populates interactive hit regions for the Now Playing widget card:
/// - Unlocked: full rounded card (`CursorKind::Move`), disabled buttons absorb clicks (`CursorKind::Arrow`)
///   so they never trigger a drag, enabled buttons sit on top (`CursorKind::Hand`).
/// - Locked: only enabled buttons accept clicks (`CursorKind::Hand`); the rest passes through.
#[cfg(test)]
pub fn populate_now_playing_hits(
    hits: &mut HitMap,
    origin: Point,
    locked: bool,
    status: PlaybackState,
    controls: &MediaControls,
) {
    if status == PlaybackState::Idle {
        return;
    }
    let layout = layout_now_playing_card(origin);
    if !locked {
        hits.push_rounded(HIT_WIDGET_CARD, layout.card, CARD_RADIUS, CursorKind::Move);
    }

    let btns = [
        (HIT_MEDIA_PREV, layout.prev_btn, controls.can_previous),
        (
            HIT_MEDIA_PLAY_PAUSE,
            layout.play_pause_btn,
            controls.can_play_pause,
        ),
        (HIT_MEDIA_NEXT, layout.next_btn, controls.can_next),
    ];
    for (hit_id, rect, enabled) in btns {
        if enabled {
            hits.push_rounded(hit_id, rect, radii::WIDGET_BTN, CursorKind::Hand);
        } else if !locked {
            hits.push_rounded(HIT_BTN_DISABLED, rect, radii::WIDGET_BTN, CursorKind::Arrow);
        }
    }
}

/// Populates interactive hit regions for the Focus timer (Pomodoro) widget card:
/// - Unlocked: full rounded card (`CursorKind::Move`) with Start/Pause, Reset, Skip on top (`CursorKind::Hand`).
/// - Locked: only Start/Pause, Reset, Skip accept clicks (`CursorKind::Hand`); the rest passes through.
#[cfg(test)]
pub fn populate_pomodoro_hits(hits: &mut HitMap, origin: Point, locked: bool) {
    let layout = layout_pomodoro_card(origin);
    if !locked {
        hits.push_rounded(HIT_WIDGET_CARD, layout.card, CARD_RADIUS, CursorKind::Move);
    }
    hits.push_rounded(
        HIT_POMODORO_TOGGLE,
        layout.toggle_btn,
        radii::WIDGET_BTN,
        CursorKind::Hand,
    );
    hits.push_rounded(
        HIT_POMODORO_RESET,
        layout.reset_btn,
        radii::WIDGET_BTN,
        CursorKind::Hand,
    );
    hits.push_rounded(
        HIT_POMODORO_SKIP,
        layout.skip_btn,
        radii::WIDGET_BTN,
        CursorKind::Hand,
    );
}

// ---------------------------------------------------------------------------
// Direct2D card painting (used by BOTH live native windows and offscreen gallery)
// ---------------------------------------------------------------------------

#[cfg(test)]
pub fn paint_clock_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    time: &str,
    date: &str,
) -> Result<Size> {
    let pal = &theme.palette;
    let layout = layout_clock_card(origin);

    painter.fill_and_stroke_rounded_rect(layout.card, CARD_RADIUS, pal.surface(), pal.line)?;
    paint_widget_header(painter, theme, card_header(layout.card), "CLOCK", "LOCAL")?;
    let options = TextOptions { exact_line_height: true, ..TextOptions::default() };
    let mut style = theme.text.widget_clock_time;
    let (width, _) = painter.measure_text(time, style, options, 4096.0, layout.time_rect.height)?;
    if width > layout.time_rect.width {
        style.size *= layout.time_rect.width / width;
    }
    painter.draw_text(
        time,
        layout.time_rect,
        style,
        pal.ink,
        options,
    )?;
    painter.fill_circle(layout.dot_center, layout.dot_radius, pal.accent)?;
    painter.draw_text(
        date,
        layout.date_rect,
        theme.text.widget_clock_date,
        pal.text_muted,
        TextOptions::single_line(),
    )?;

    Ok(Size::new(layout.card.width, layout.card.height))
}

pub fn paint_widget_header(
    painter: &Painter<'_>,
    theme: &Theme,
    row: Rect,
    title: &str,
    status: &str,
) -> Result<()> {
    let pal = &theme.palette;
    let badge_font = TypeStyle::mono(10.5, 1.1);
    let max_badge_w = row.width * 0.58;
    let badge_w = if status.is_empty() {
        0.0
    } else {
        let (width, _) = painter.measure_text(
            status,
            badge_font,
            TextOptions::single_line(),
            max_badge_w,
            row.height,
        )?;
        (width.ceil() + 14.0).min(max_badge_w)
    };
    let title_box = Rect::new(row.x, row.y, row.width - badge_w - 8.0, row.height);
    painter.draw_text(
        title,
        title_box,
        TypeStyle::inter(FontWeight::SemiBold, 11.0, 1.2),
        pal.muted,
        TextOptions {
            tracking: 1.2,
            ..TextOptions::single_line()
        },
    )?;
    if badge_w > 0.0 {
        let badge = Rect::new(row.right() - badge_w, row.y, badge_w, row.height);
        painter.fill_and_stroke_rounded_rect(badge, 5.0, pal.line, pal.line)?;
        painter.draw_text(
            status,
            badge.inset(5.0, 0.0),
            badge_font,
            pal.muted,
            TextOptions {
                align: TextAlign::Center,
                ..TextOptions::single_line()
            },
        )?;
    }
    Ok(())
}

fn card_header(card: Rect) -> Rect {
    Rect::new(card.x + 16.0, card.y + 14.0, card.width - 32.0, 18.0)
}

fn card_entry_text() -> TextOptions {
    TextOptions {
        align: TextAlign::End,
        ..TextOptions::single_line()
    }
}

#[cfg(test)]
pub fn paint_system_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    stats: &SystemStatsPayload,
) -> Result<Size> {
    paint_system_meter(painter, theme, origin, stats, None)
}

#[cfg(test)]
pub(crate) fn paint_system_meter(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    stats: &SystemStatsPayload,
    motion: Option<(&SystemStatsPayload, f32)>,
) -> Result<Size> {
    paint_system_content(painter, theme, origin, stats, motion, true)
}

pub(crate) fn paint_system_content(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    stats: &SystemStatsPayload,
    motion: Option<(&SystemStatsPayload, f32)>,
    framed: bool,
) -> Result<Size> {
    let pal = &theme.palette;
    let layout = layout_system_card(origin);
    let live = stats.cpu_percent.is_some() || stats.ram_total_bytes > 0;
    if framed {
        painter.fill_and_stroke_rounded_rect(layout.card, CARD_RADIUS, pal.surface(), pal.line)?;
    }
    paint_widget_header(
        painter,
        theme,
        card_header(layout.card),
        "SYSTEM",
        if live { "LIVE" } else { "WAITING" },
    )?;

    let readouts = [
        ("CPU", &layout.cpu, format_cpu_percent(stats.cpu_percent)),
        (
            "RAM",
            &layout.ram,
            format_ram_summary(
                stats.ram_used_bytes,
                stats.ram_total_bytes,
                stats.ram_percent,
            ),
        ),
    ];
    for (name, row, value) in readouts {
        painter.draw_text(
            name,
            row.name_rect,
            theme.text.widget_row_name,
            pal.ink,
            TextOptions::single_line(),
        )?;
        painter.draw_text(
            &value,
            row.val_rect,
            theme.text.widget_mono_stat,
            pal.ink,
            card_entry_text(),
        )?;
    }

    let graph = Rect::new(
        layout.cpu.name_rect.right() + 10.0,
        layout.cpu.name_rect.y + 1.0,
        98.0,
        16.0,
    );
    let step = graph.width / (crate::system_stats::CPU_HISTORY_LEN - 1) as f32;
    let base_x = graph.right() - step * stats.cpu_history.len().saturating_sub(1) as f32;
    let point = |index: usize| {
        let percent = stats.cpu_history[index];
        let (previous, progress) = motion.map_or((percent, 1.0), |(from, progress)| {
            let offset = stats.cpu_history.len() - index;
            let previous = from.cpu_history.len().checked_sub(offset)
                .and_then(|i| from.cpu_history.get(i)).copied().unwrap_or(percent);
            (previous, progress)
        });
        let percent = interpolate_percent(previous, percent, progress);
        Point::new(base_x + step * index as f32, graph.bottom() - graph.height * percent)
    };
    for i in 1..stats.cpu_history.len() {
        painter.draw_line(point(i - 1), point(i), 1.0, pal.accent)?;
    }
    let percent = stats.cpu_percent.unwrap_or(0);
    let (previous, progress) = motion.map_or((percent, 1.0), |(from, progress)| {
        (from.cpu_percent.unwrap_or(0), progress)
    });
    let cpu = interpolate_percent(previous, percent, progress);
    painter.draw_progress_line(layout.cpu.track_rect, cpu, pal.line, pal.accent)?;

    let track = layout.ram.track_rect;
    let total = stats.ram_total_bytes;
    painter.fill_rounded_rect(track, 1.0, pal.line)?;
    if total > 0 {
        let used = stats.ram_used_bytes.min(total);
        let standby = stats.ram_standby_bytes.unwrap_or(0).min(total - used);
        let occupied = track.width * (used + standby) as f32 / total as f32;
        let active = track.width * used as f32 / total as f32;
        painter.with_rounded_clip(track, 1.0, |p| {
            if standby > 0 {
                p.fill_rect(
                    Rect::new(track.x, track.y, occupied, track.height),
                    pal.metadata,
                )?;
            }
            if used > 0 {
                p.fill_rect(
                    Rect::new(track.x, track.y, active, track.height),
                    pal.accent,
                )?;
            }
            Ok(())
        })?;
    }
    if stats.ram_standby_bytes.is_some() {
        let y = track.bottom() + 7.0;
        let col_w = track.width / 3.0;
        for (i, (label, color)) in [
            ("Active", pal.accent), ("Standby", pal.metadata), ("Free", pal.line),
        ].into_iter().enumerate() {
            let x = track.x + i as f32 * col_w;
            painter.fill_rounded_rect(Rect::new(x, y + 4.0, 7.0, 5.0), 1.0, color)?;
            painter.draw_text(label, Rect::new(x + 12.0, y, col_w - 12.0, 13.0),
                theme.text.widget_battery_caption, pal.muted, TextOptions::single_line())?;
        }
    }
    Ok(Size::new(layout.card.width, layout.card.height))
}

fn interpolate_percent(from: u8, to: u8, progress: f32) -> f32 {
    let from = f32::from(from.min(100));
    (from + (f32::from(to.min(100)) - from) * progress) / 100.0
}

#[cfg(test)]
pub fn paint_batteries_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    payload: &BatteriesPayload,
) -> Result<Size> {
    paint_power_meter(painter, theme, origin, payload, None)
}

#[cfg(test)]
pub(crate) fn paint_power_meter(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    payload: &BatteriesPayload,
    motion: Option<(u8, f32)>,
) -> Result<Size> {
    paint_power_content(painter, theme, origin, payload, motion, true)
}

pub(crate) fn paint_power_content(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    payload: &BatteriesPayload,
    motion: Option<(u8, f32)>,
    framed: bool,
) -> Result<Size> {
    let pal = &theme.palette;
    let fallback = BatteriesPayload::default();
    let (pc, peripherals) = payload
        .devices
        .split_first()
        .unwrap_or_else(|| fallback.devices.split_first().expect("default PC battery"));
    let width = widgets::BATTERIES_LOGICAL_WIDTH as f32;
    let height = batteries_card_height(1 + peripherals.len());
    let card = Rect::new(origin.x, origin.y, width, height);
    if framed {
        painter.fill_and_stroke_rounded_rect(card, CARD_RADIUS, pal.surface(), pal.line)?;
    }

    let pct = clamp_battery_percent(pc.percent);
    let ac = pc.pc_power.and_then(|power| power.ac_connected);
    let status = match (ac, pct) {
        (Some(true), Some(percent)) => format!("AC · {percent}%"),
        (Some(true), None) => "AC".to_string(),
        (Some(false), _) => "BATTERY".to_string(),
        (None, _) => "POWER STATUS".to_string(),
    };
    let title = match (ac, pct) {
        (Some(true), _) => "Plugged In".to_string(),
        (_, Some(percent)) => format!("{percent}%"),
        (Some(false), None) => "On battery".to_string(),
        (None, None) => "Power unavailable".to_string(),
    };
    let detail = if pct == Some(100) {
        Some("Full capacity".to_string())
    } else if pc.charging {
        Some("Charging".to_string())
    } else {
        pc.pc_power
            .and_then(|power| power.remaining_secs)
            .map(|secs| {
                let minutes = secs / 60;
                match minutes {
                    0 => "<1 min remaining".into(),
                    1..=59 => format!("{minutes} min remaining"),
                    _ => format!("{}h {:02}m remaining", minutes / 60, minutes % 60),
                }
            })
    };
    paint_widget_header(painter, theme, card_header(card), "POWER", &status)?;
    let center = Point::new(origin.x + 38.0, origin.y + 65.0);
    painter.draw_ring(
        center,
        BATTERY_RING_SIZE,
        BATTERY_RING_STROKE,
        pct.map(|percent| {
            let (from, progress) = motion.unwrap_or((percent, 1.0));
            interpolate_percent(from, percent, progress)
        }),
        pal.line,
        pal.accent,
    )?;
    let icon = if ac == Some(true) {
        Icon::Plug
    } else {
        Icon::Battery
    };
    painter.draw_icon(
        icon,
        Rect::new(center.x - 10.0, center.y - 10.0, 20.0, 20.0),
        pal.ink,
    )?;
    let hero_y = if detail.is_some() { 42.0 } else { 50.0 };
    painter.draw_text(
        &title,
        Rect::new(origin.x + 72.0, origin.y + hero_y, width - 88.0, 25.0),
        TypeStyle::inter_tabular(FontWeight::SemiBold, 20.0, 1.2),
        pal.ink,
        TextOptions::single_line(),
    )?;
    if let Some(detail) = detail {
        painter.draw_text(
            &detail,
            Rect::new(origin.x + 72.0, origin.y + 68.0, width - 88.0, 16.0),
            theme.text.widget_battery_caption,
            pal.muted,
            TextOptions::single_line(),
        )?;
    }

    let x = origin.x + 16.0;
    let inner_w = width - 32.0;
    if !peripherals.is_empty() {
        let y = origin.y + 98.0;
        painter.draw_line(Point::new(x, y), Point::new(x + inner_w, y), 1.0, pal.line)?;
    }
    let col_w = inner_w / PERIPHERAL_COLUMNS as f32;
    let center_text = TextOptions {
        align: TextAlign::Center,
        ..TextOptions::single_line()
    };
    for (i, device) in peripherals.iter().enumerate() {
        let x = x + (i % PERIPHERAL_COLUMNS) as f32 * col_w;
        let y = origin.y + 105.0 + (i / PERIPHERAL_COLUMNS) as f32 * PERIPHERAL_ROW_H;
        let pct = clamp_battery_percent(device.percent);
        let value = format_battery_caption(pct);
        painter.draw_icon(
            battery_device_icon(device.kind),
            Rect::new(x + col_w * 0.5 - 8.0, y, 16.0, 16.0),
            pal.muted,
        )?;
        painter.draw_text(
            &device.name,
            Rect::new(x + 2.0, y + 18.0, col_w - 4.0, 14.0),
            theme.text.widget_battery_name,
            pal.ink,
            center_text,
        )?;
        let color = if get_battery_ring_tone(pct, device.charging) == BatteryRingTone::Warn {
            pal.accent
        } else {
            pal.muted
        };
        painter.draw_text(
            &value.text,
            Rect::new(x, y + 33.0, col_w, 14.0),
            theme.text.widget_mono_detail,
            color,
            center_text,
        )?;
    }
    Ok(Size::new(width, height))
}

#[cfg(test)]
pub fn paint_weather_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    payload: &WeatherPayload,
) -> Result<Size> {
    paint_weather_content(painter, theme, origin, payload, true)
}

pub(crate) fn paint_weather_content(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    payload: &WeatherPayload,
    framed: bool,
) -> Result<Size> {
    let pal = &theme.palette;
    let width = widgets::WEATHER_LOGICAL_WIDTH as f32;
    let height = weather_card_height();
    let card = Rect::new(origin.x, origin.y, width, height);
    let x = origin.x + 16.0;
    let inner_w = width - 32.0;
    let y = origin.y;
    let one = TextOptions::single_line();
    let reading = payload.reading.as_ref();
    let location = reading
        .map(|r| r.city.as_str())
        .or(payload.configured_city.as_deref());
    let status = if payload.offline {
        "OFFLINE"
    } else {
        location.unwrap_or("NO CITY")
    };
    if framed {
        painter.fill_and_stroke_rounded_rect(card, CARD_RADIUS, pal.surface(), pal.line)?;
    }
    paint_widget_header(painter, theme, card_header(card), "WEATHER", status)?;

    if let Some(reading) = reading {
        let glyph = Rect::new(x, y + 46.0, 39.0, 39.0);
        painter.draw_icon(weather_icon_glyph(reading.icon), glyph, pal.ink)?;
        painter.draw_text(
            &format_temperature(Some(reading.temperature)),
            Rect::new(x + 48.0, y + 38.0, 104.0, 51.0),
            TypeStyle::inter_tabular(FontWeight::Bold, 42.0, 1.15),
            pal.ink,
            one,
        )?;
        if let Some(high_low) = format_high_low(reading.high, reading.low) {
            painter.draw_text(
                &high_low,
                Rect::new(x + 119.0, y + 88.0, inner_w - 119.0, 17.0),
                theme.text.widget_mono_detail,
                pal.muted,
                card_entry_text(),
            )?;
        }
        painter.draw_text(
            &reading.condition,
            Rect::new(x, y + 88.0, 119.0, 17.0),
            theme.text.widget_body,
            pal.ink,
            one,
        )?;
        if payload.offline {
            painter.draw_text(
                &reading.city,
                Rect::new(x + 155.0, y + 40.0, inner_w - 155.0, 16.0),
                theme.text.widget_battery_caption,
                pal.muted,
                card_entry_text(),
            )?;
            painter.draw_text(
                &reading.updated_at,
                Rect::new(x + 155.0, y + 57.0, inner_w - 155.0, 16.0),
                theme.text.widget_mono_detail,
                pal.muted,
                card_entry_text(),
            )?;
        }
    } else {
        let message = match payload.status {
            WeatherStatus::NoCity => "Set a city in Settings",
            WeatherStatus::Unavailable => "Weather unavailable",
            _ => "Loading weather…",
        };
        painter.draw_icon(
            Icon::WeatherCloudy,
            Rect::new(x, y + 50.0, 33.0, 33.0),
            pal.muted,
        )?;
        painter.draw_text(
            message,
            Rect::new(x + 44.0, y + 49.0, inner_w - 44.0, 35.0),
            theme.text.widget_body,
            pal.muted,
            one,
        )?;
    }

    painter.draw_line(
        Point::new(x, y + 113.0),
        Point::new(x + inner_w, y + 113.0),
        1.0,
        pal.line,
    )?;
    let slot_w = inner_w / 3.0;
    for (i, hour) in crate::weather::FORECAST_HOURS.into_iter().enumerate() {
        let cell_x = x + i as f32 * slot_w;
        let forecast = reading.and_then(|r| r.forecast[i]);
        let center = TextOptions {
            align: TextAlign::Center,
            ..one
        };
        if i > 0 {
            painter.draw_line(
                Point::new(cell_x, y + 124.0),
                Point::new(cell_x, y + 162.0),
                1.0,
                pal.line,
            )?;
        }
        painter.draw_text(
            &format!("+{hour}h"),
            Rect::new(cell_x, y + 120.0, slot_w, 16.0),
            theme.text.widget_mono_detail,
            pal.muted,
            center,
        )?;
        if let Some(point) = forecast {
            painter.draw_icon(
                weather_icon_glyph(point.icon),
                Rect::new(cell_x + 15.0, y + 140.0, 17.0, 17.0),
                pal.muted,
            )?;
            painter.draw_text(
                &format_temperature(Some(point.temperature)),
                Rect::new(cell_x + 38.0, y + 139.0, slot_w - 42.0, 19.0),
                theme.text.widget_mono_stat,
                pal.ink,
                one,
            )?;
        } else {
            painter.draw_text(
                "—",
                Rect::new(cell_x, y + 139.0, slot_w, 19.0),
                theme.text.widget_mono_stat,
                pal.muted,
                center,
            )?;
        }
    }
    Ok(Size::new(width, height))
}

#[cfg(test)]
pub struct NowPlayingPaintInput<'a> {
    pub media: &'a MediaPayload,
    pub cover_art: Option<&'a ImageData>,
    pub display_position_ms: u64,
    pub hovered_button: Option<MediaAction>,
}

#[cfg(test)]
pub fn paint_now_playing_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    input: &NowPlayingPaintInput<'_>,
) -> Result<Size> {
    let pal = &theme.palette;
    let layout = layout_now_playing_card(origin);
    let is_idle = input.media.status == PlaybackState::Idle;
    let is_playing = input.media.status == PlaybackState::Playing;

    painter.fill_and_stroke_rounded_rect(layout.card, CARD_RADIUS, pal.surface(), pal.line)?;

    let badge = match input.media.status {
        PlaybackState::Idle => "IDLE",
        PlaybackState::Playing => "PLAYING",
        PlaybackState::Paused => "PAUSED",
    };
    paint_widget_header(painter, theme, card_header(layout.card), "NOW PLAYING", badge)?;

    // Cover art (64x64, radius 10; neutral line square when missing)
    painter.fill_rounded_rect(layout.art_rect, MEDIA_ART_RADIUS, pal.line)?;
    if !is_idle {
        if let Some(img) = input.cover_art {
            painter.draw_image(img, layout.art_rect, MEDIA_ART_RADIUS)?;
        }
    }

    // Title and artist, with the player name as a fallback.
    // 2. Title & "artist · app" subtitle (both truncated single-line with ellipsis)
    let title = format_media_title(input.media);
    let subtitle = if is_idle {
        String::new()
    } else {
        let artist = format_media_subtitle(&title, &input.media.artist, "");
        if artist.is_empty() {
            format_media_subtitle(&title, "", &input.media.app_name)
        } else {
            artist
        }
    };
    if subtitle.is_empty() {
        painter.draw_text(
            &title,
            layout.title_only_rect,
            theme.text.widget_media_title,
            pal.ink,
            TextOptions::single_line(),
        )?;
    } else {
        painter.draw_text(
            &title,
            layout.title_with_sub_rect,
            theme.text.widget_media_title,
            pal.ink,
            TextOptions::single_line(),
        )?;
        painter.draw_text(
            &subtitle,
            layout.sub_rect,
            theme.text.widget_media_sub,
            pal.text_muted,
            TextOptions::single_line(),
        )?;
    }

    // Progress and elapsed / total time.
    let elapsed_text = if is_idle {
        "--:--".to_string()
    } else {
        crate::media::format_media_time(input.display_position_ms)
    };
    let total_text = if !is_idle && input.media.duration_ms > 0 {
        crate::media::format_media_time(input.media.duration_ms)
    } else {
        "--:--".to_string()
    };

    let mono_style = theme.text.widget_mono_detail;
    let timestamps = Rect::new(
        layout.bar_rect.x,
        layout.bar_rect.y + 6.0,
        layout.bar_rect.width,
        15.0,
    );
    let half = timestamps.width * 0.5;
    painter.draw_text(
        &elapsed_text,
        Rect::new(timestamps.x, timestamps.y, half, timestamps.height),
        mono_style,
        pal.text_muted,
        TextOptions::single_line(),
    )?;
    painter.draw_text(
        &total_text,
        Rect::new(timestamps.x + half, timestamps.y, half, timestamps.height),
        mono_style,
        pal.text_muted,
        TextOptions {
            align: TextAlign::End,
            ..TextOptions::single_line()
        },
    )?;

    let progress_frac = if is_idle {
        0.0
    } else {
        compute_progress_fraction(input.display_position_ms, input.media.duration_ms)
    };
    painter.draw_progress_line(
        Rect::new(
            layout.bar_rect.x,
            layout.bar_rect.y,
            layout.bar_rect.width,
            spacing::PROGRESS_HEIGHT,
        ),
        progress_frac,
        pal.line,
        pal.accent,
    )?;

    // 4. Controls row: Previous, Play/Pause, Next (44x36 targets, 16px icons, radius 10)
    let specs = [
        (
            MediaAction::Previous,
            Icon::Prev,
            layout.prev_btn,
            !is_idle && input.media.controls.can_previous,
        ),
        (
            MediaAction::PlayPause,
            if is_playing { Icon::Pause } else { Icon::Play },
            layout.play_pause_btn,
            !is_idle && input.media.controls.can_play_pause,
        ),
        (
            MediaAction::Next,
            Icon::Next,
            layout.next_btn,
            !is_idle && input.media.controls.can_next,
        ),
    ];

    for (action, icon, rect, enabled) in specs {
        let mut icon_color = if enabled { pal.ink } else { pal.disabled_ink() };
        if enabled && action == MediaAction::PlayPause {
            let hovered = input.hovered_button == Some(action);
            let fill = if hovered {
                with_alpha(pal.accent, 0.8)
            } else {
                pal.accent
            };
            painter.fill_circle(
                Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5),
                17.0,
                fill,
            )?;
            icon_color = pal.on_accent;
        } else if enabled && input.hovered_button == Some(action) {
            painter.fill_rounded_rect(rect, radii::WIDGET_BTN, pal.line)?;
        }
        let icon_rect = Rect::new(
            rect.x + (rect.width - WIDGET_CTL_ICON_SIZE) * 0.5,
            rect.y + (rect.height - WIDGET_CTL_ICON_SIZE) * 0.5,
            WIDGET_CTL_ICON_SIZE,
            WIDGET_CTL_ICON_SIZE,
        );
        painter.draw_icon(icon, icon_rect, icon_color)?;
    }

    Ok(Size::new(layout.card.width, layout.card.height))
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PomodoroButton {
    Toggle,
    Reset,
    Skip,
}

#[cfg(test)]
pub fn paint_pomodoro_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    payload: &PomodoroPayload,
    hovered_button: Option<PomodoroButton>,
) -> Result<Size> {
    let pal = &theme.palette;
    let layout = layout_pomodoro_card(origin);

    painter.fill_and_stroke_rounded_rect(layout.card, CARD_RADIUS, pal.surface(), pal.line)?;

    let phase = format_pomodoro_phase(payload.phase).to_uppercase();
    let round = format_pomodoro_round(payload.round, payload.total_rounds).to_uppercase();
    paint_widget_header(painter, theme, card_header(layout.card), "FOCUS", &format!("{phase} · {round}"))?;

    // 2. Time MM:SS in Inter 48px/600 tabular, centred
    let time_text = format_pomodoro_time(payload.remaining_ms);
    painter.draw_text(
        &time_text,
        layout.time_rect,
        theme.text.widget_display_num,
        pal.ink,
        TextOptions {
            align: TextAlign::Center,
            valign: VertAlign::Center,
            exact_line_height: true,
            ..TextOptions::default()
        },
    )?;

    // 3. Controls: Start/Pause (accent play icon), Reset, Skip (44x36 targets, 16px icons)
    let is_running = payload.status == PomodoroStatus::Running;
    let specs = [
        (
            PomodoroButton::Toggle,
            if is_running { Icon::Pause } else { Icon::Play },
            if is_running { pal.ink } else { pal.accent },
            layout.toggle_btn,
        ),
        (PomodoroButton::Reset, Icon::Reset, pal.ink, layout.reset_btn),
        (PomodoroButton::Skip, Icon::Next, pal.ink, layout.skip_btn),
    ];

    for (btn, icon, icon_color, rect) in specs {
        if hovered_button == Some(btn) {
            painter.fill_rounded_rect(rect, radii::WIDGET_BTN, pal.line)?;
        }
        let icon_rect = Rect::new(
            rect.x + (rect.width - WIDGET_CTL_ICON_SIZE) * 0.5,
            rect.y + (rect.height - WIDGET_CTL_ICON_SIZE) * 0.5,
            WIDGET_CTL_ICON_SIZE,
            WIDGET_CTL_ICON_SIZE,
        );
        painter.draw_icon(icon, icon_rect, icon_color)?;
    }

    Ok(Size::new(layout.card.width, layout.card.height))
}

/// Edit Dashboard mode decoration: a dashed accent border and a two-line grip in the bottom-right
/// corner (inside the card radius). `size` is the surface's unscaled size.
pub fn paint_edit_overlay(painter: &Painter<'_>, theme: &Theme, size: Size) -> Result<()> {
    let pal = &theme.palette;
    let card = Rect::from_size(size.width, size.height);
    painter.stroke_dashed_rounded_rect(card, CARD_RADIUS, 1.0, pal.accent)?;
    let (w, h) = (size.width, size.height);
    let grip = Rect::new(w - 19.0, h - 19.0, 12.0, 12.0);
    painter.fill_rounded_rect(grip, 4.0, pal.accent)?;
    for c in [12.0, 16.0] {
        painter.draw_line(
            Point::new(w - c, h - 9.0),
            Point::new(w - 9.0, h - c),
            1.0,
            pal.on_accent,
        )?;
    }
    Ok(())
}

/// Pushes an updated media snapshot to live desktop surfaces on the main UI thread.
pub fn notify_media_updated(app: &AppHandle, _snapshot: NativeMediaSnapshot) {
    let _ = app.run_on_main_thread(move || {
        crate::rail::on_data_changed(WidgetId::NowPlaying);
    });
}

/// Pushes updated Focus timer (Pomodoro) state to live desktop surfaces on the main UI thread.
pub fn notify_pomodoro_updated(app: &AppHandle, _payload: PomodoroPayload) {
    let _ = app.run_on_main_thread(move || {
        crate::rail::on_data_changed(WidgetId::Pomodoro);
    });
}

/// Pushes updated CPU/RAM stats to live desktop surfaces on the main UI thread.
pub fn notify_system_stats_updated(app: &AppHandle, _payload: SystemStatsPayload) {
    let _ = app.run_on_main_thread(move || {
        crate::rail::on_data_changed(WidgetId::System);
    });
}

/// Pushes updated power/battery state to live desktop surfaces on the main UI thread.
pub fn notify_batteries_updated(app: &AppHandle, _payload: BatteriesPayload) {
    let _ = app.run_on_main_thread(move || {
        crate::rail::on_data_changed(WidgetId::Batteries);
    });
}

/// Pushes updated weather state to live desktop surfaces on the main UI thread.
pub fn notify_weather_updated(app: &AppHandle, _payload: WeatherPayload) {
    let _ = app.run_on_main_thread(move || {
        crate::rail::on_data_changed(WidgetId::Weather);
    });
}

/// Pushes an updated notes list to the Dashboard and Zen Rail popup on the main UI thread.
pub fn notify_notes_updated(app: &AppHandle, payload: NotesPayload) {
    let _ = app.run_on_main_thread(move || {
        super::dashboard::on_notes_changed(payload.clone());
        crate::rail::on_notes_changed(payload);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::DpiScale;
    use crate::weather::WeatherReading;

    fn sys_time(date: (u16, u16, u16, u16), time: (u16, u16, u16, u16)) -> SYSTEMTIME {
        SYSTEMTIME {
            wYear: date.0,
            wMonth: date.1,
            wDayOfWeek: date.2,
            wDay: date.3,
            wHour: time.0,
            wMinute: time.1,
            wSecond: time.2,
            wMilliseconds: time.3,
        }
    }

    #[test]
    fn clock_widget_formatting_minute_timer_and_layout_match_spec() {
        // Friday 11 December 2026 09:05:12.250
        let sample = sys_time((2026, 12, 5, 11), (9, 5, 12, 250));
        assert_eq!(format_widget_date(&sample), "Friday, 11 December");
        assert_eq!(
            ms_until_next_widget_minute(&sample),
            (60 - 12) * 1000 - 250 + 50
        );

        let sunday = sys_time((2026, 1, 0, 4), (0, 0, 59, 999));
        assert_eq!(format_widget_date(&sunday), "Sunday, 4 January");
        assert_eq!(ms_until_next_widget_minute(&sunday), 51);

        let layout = layout_clock_card(Point::default());
        assert_eq!(layout.card, Rect::new(0.0, 0.0, 320.0, 136.0));
        assert_eq!(layout.time_rect.height, 72.0);
        assert_eq!(layout.dot_radius, 4.0);
        assert_eq!(layout.date_rect.y - layout.time_rect.bottom(), 3.0);
        assert!(layout.date_rect.x > layout.dot_center.x + layout.dot_radius);
        assert!(layout.date_rect.right() <= layout.card.right() - CONTENT_LEFT + 0.01);
    }

    #[test]
    fn clock_honors_twelve_and_twenty_four_hour_patterns() {
        use windows::core::w;
        let locale = w!("");
        let afternoon = sys_time((2026, 12, 5, 11), (14, 5, 0, 0));
        let midnight = sys_time((2026, 12, 5, 11), (0, 0, 0, 0));
        assert_eq!(
            format_clock_pattern(&afternoon, locale, w!("h:mm tt")).as_deref(),
            Some("2:05 PM")
        );
        assert_eq!(
            format_clock_pattern(&afternoon, locale, w!("HH:mm")).as_deref(),
            Some("14:05")
        );
        assert_eq!(
            format_clock_pattern(&midnight, locale, w!("h:mm tt")).as_deref(),
            Some("12:00 AM")
        );
    }

    #[test]
    fn system_stats_formats_cpu_gib_ram_summary_and_layout_safely() {
        // Ported from tests/widgets.test.mjs
        assert_eq!(format_cpu_percent(None), "--%");
        assert_eq!(format_cpu_percent(Some(0)), "0%");
        assert_eq!(format_cpu_percent(Some(42)), "42%");
        assert_eq!(format_cpu_percent(Some(120)), "100%");
        assert_eq!(clamp_percent_f64(Some(42.4)), 42);
        assert_eq!(clamp_percent_f64(Some(-5.0)), 0);
        assert_eq!(clamp_percent_f64(Some(f64::NAN)), 0);
        assert_eq!(clamp_percent_f64(None), 0);

        let gib: u64 = 1024 * 1024 * 1024;
        assert!((bytes_to_gib(32 * gib) - 32.0).abs() < 1e-9);
        assert_eq!(format_gigabytes(32.0, true), "32");
        assert_eq!(format_gigabytes(31.8, true), "31.8");
        assert_eq!(format_gigabytes(18.0, false), "18.0");
        assert_eq!(format_gigabytes(f64::NAN, false), "0.0");

        let used_18_4 = (18.4 * gib as f64).round() as u64;
        assert_eq!(
            format_ram_summary(used_18_4, 32 * gib, 58),
            "18.4 / 32 GB · 58%"
        );
        let used_12_25 = (12.25 * gib as f64).round() as u64;
        let total_15_9 = (15.9 * gib as f64).round() as u64;
        assert_eq!(
            format_ram_summary(used_12_25, total_15_9, 77),
            "12.3 / 15.9 GB · 77%"
        );
        assert_eq!(format_ram_summary(0, 0, 0), "-- / -- GB");

        let layout = layout_system_card(Point::default());
        assert_eq!(layout.card, Rect::new(0.0, 0.0, 272.0, 128.0));
        assert_eq!(layout.cpu.track_rect.height, 2.0);
        assert_eq!(layout.ram.track_rect.height, 2.0);
        assert!(layout.ram.name_rect.y > layout.cpu.track_rect.bottom());
        assert!(layout.ram.track_rect.bottom() < layout.card.bottom());
    }

    #[test]
    fn batteries_ring_geometry_tone_thresholds_captions_and_wrapping_match_design_frozen() {
        // Ported from tests/widgets.test.mjs
        assert_eq!(BATTERY_RING_SIZE, 44.0);
        assert_eq!(BATTERY_RING_STROKE, 3.0);

        // Track-only when no battery ("Plugged in").
        assert_eq!(get_battery_ring_tone(None, false), BatteryRingTone::None);
        assert_eq!(
            format_battery_caption(None),
            BatteryCaption {
                text: "Plugged in".to_string(),
                is_plugged_in: true,
            }
        );

        // Warn at 20% or less when not charging; accent above 20% or whenever charging.
        assert_eq!(get_battery_ring_tone(Some(20), false), BatteryRingTone::Warn);
        assert_eq!(get_battery_ring_tone(Some(5), false), BatteryRingTone::Warn);
        assert_eq!(get_battery_ring_tone(Some(0), false), BatteryRingTone::Warn);
        assert_eq!(
            get_battery_ring_tone(Some(21), false),
            BatteryRingTone::Accent
        );
        assert_eq!(
            get_battery_ring_tone(Some(100), false),
            BatteryRingTone::Accent
        );
        assert_eq!(
            get_battery_ring_tone(Some(12), true),
            BatteryRingTone::Accent
        );
        assert_eq!(
            get_battery_ring_tone(Some(20), true),
            BatteryRingTone::Accent
        );

        assert_eq!(
            format_battery_caption(Some(85)),
            BatteryCaption {
                text: "85%".to_string(),
                is_plugged_in: false,
            }
        );
        assert_eq!(clamp_battery_percent(Some(150)), Some(100));

        assert_eq!(batteries_card_height(1), 100.0);
        assert_eq!(batteries_card_height(4), 158.0);
        assert_eq!(batteries_card_height(5), 216.0);
    }

    #[test]
    fn weather_formatting_states_aria_labels_and_heights_match_spec() {
        // Ported from tests/widgets.test.mjs
        assert_eq!(weather_card_height(), 176.0);
        assert_eq!(format_temperature_f64(Some(31.4)), "31°");
        assert_eq!(format_temperature_f64(Some(-0.2)), "0°");
        assert_eq!(format_temperature_f64(Some(-5.6)), "-6°");
        assert_eq!(format_temperature_f64(None), "--°");
        assert_eq!(format_temperature_f64(Some(f64::NAN)), "--°");
        assert_eq!(format_temperature(Some(31)), "31°");
        assert_eq!(format_temperature(None), "--°");

        assert_eq!(format_high_low(Some(33), Some(25)).as_deref(), Some("H 33° · L 25°"));
        assert_eq!(format_high_low(Some(33), None).as_deref(), Some("H 33°"));
        assert_eq!(format_high_low(None, Some(25)).as_deref(), Some("L 25°"));
        assert_eq!(format_high_low(None, None), None);

        assert_eq!(
            format_offline_time(Some("14:30")).as_deref(),
            Some("Offline · 14:30")
        );
        assert_eq!(format_offline_time(Some("  ")).as_deref(), Some("Offline"));
        assert_eq!(format_offline_time(None), None);

        let no_city = WeatherPayload::default();
        assert_eq!(
            format_weather_aria_label(&no_city),
            "Weather: Set a city in Settings"
        );

        let unavail = WeatherPayload {
            status: WeatherStatus::Unavailable,
            configured_city: Some("Ho Chi Minh City".to_string()),
            units: WeatherUnits::Celsius,
            offline: true,
            reading: None,
        };
        assert_eq!(
            format_weather_aria_label(&unavail),
            "Ho Chi Minh City: Weather unavailable"
        );

        let loading = WeatherPayload {
            status: WeatherStatus::Loading,
            configured_city: Some("Da Nang".to_string()),
            units: WeatherUnits::Celsius,
            offline: false,
            reading: None,
        };
        assert_eq!(
            format_weather_aria_label(&loading),
            "Da Nang: Loading weather"
        );

        let ready_offline = WeatherPayload {
            status: WeatherStatus::Ready,
            configured_city: Some("Ho Chi Minh City".to_string()),
            units: WeatherUnits::Celsius,
            offline: true,
            reading: Some(WeatherReading {
                city: "Ho Chi Minh City".to_string(),
                temperature: 31,
                high: Some(34),
                low: Some(26),
                units: WeatherUnits::Celsius,
                weather_code: 2,
                condition: "Partly cloudy".to_string(),
                icon: WeatherIcon::PartlyCloudyDay,
                updated_at: "14:30".to_string(),
                forecast: [None; 3],
                feels_like: None,
                days: [None; 4],
            }),
        };
        assert_eq!(
            format_weather_aria_label(&ready_offline),
            "Ho Chi Minh City: 31°C, Partly cloudy, H 34° · L 26°, Offline · 14:30"
        );
    }

    fn make_media_payload(
        status: PlaybackState,
        title: &str,
        artist: &str,
        app_name: &str,
        source_app_id: &str,
        art_revision: u64,
    ) -> MediaPayload {
        MediaPayload {
            status,
            title: title.to_string(),
            artist: artist.to_string(),
            app_name: app_name.to_string(),
            source_app_id: source_app_id.to_string(),
            position_ms: 15_000,
            duration_ms: 210_000,
            playback_rate: 1.0,
            controls: MediaControls {
                can_previous: true,
                can_play_pause: true,
                can_next: true,
                can_seek: false,
            },
            art_revision,
            cover_art: None,
        }
    }

    fn make_test_art(seed: u8) -> std::sync::Arc<ImageData> {
        std::sync::Arc::new(ImageData {
            width: 2,
            height: 2,
            pbgra: vec![seed; 16],
        })
    }

    #[test]
    fn now_playing_track_skip_grace_and_second_player_fallback_preserve_track_across_brief_gaps() {
        // Ported from tests/media.test.mjs
        use crate::island::{idle_media_payload, IDLE_GRACE_MS};

        let art_a = make_test_art(1);
        let art_b = make_test_art(2);
        let track_a = make_media_payload(
            PlaybackState::Playing,
            "Song A",
            "Artist A",
            "YouTube Music",
            "MSEdge",
            1,
        );
        let paused_b = make_media_payload(
            PlaybackState::Paused,
            "Song B",
            "Artist B",
            "Spotify",
            "SpotifyAB.SpotifyMusic!Spotify",
            3,
        );

        let mut s = create_initial_island_state(0);
        assert!(!is_widget_media_visible(&s, 0));

        s = reduce_media_payload(s, track_a, Some(art_a.clone()), true, 100, true);
        assert!(is_widget_media_visible(&s, 100));
        assert_eq!(format_media_title(&s.display_media), "Song A");

        // Brief idle gap during track skip -> stays visible with Song A inside 2s grace.
        let mut idle_gap = idle_media_payload();
        idle_gap.art_revision = 2;
        s = reduce_media_payload(s, idle_gap, None, true, 1000, true);
        assert!(is_widget_media_visible(&s, 1000 + IDLE_GRACE_MS - 1));
        assert_eq!(s.display_media.title, "Song A");
        assert!(std::sync::Arc::ptr_eq(
            s.display_cover_art.as_ref().unwrap(),
            &art_a
        ));
        assert_eq!(next_island_deadline_ms(&s, 1500), Some(1000 + IDLE_GRACE_MS));
        assert!(!can_send_media_control(&s, 1500));

        // Fallback to paused B during grace -> stays on Song A until grace expires.
        s = reduce_media_payload(s, paused_b, Some(art_b.clone()), true, 1050, true);
        assert!(is_widget_media_visible(&s, 2000));
        assert_eq!(s.display_media.title, "Song A");

        // Grace expires -> switches to paused B with its cover art and re-enables controls.
        let after_grace = 1000 + IDLE_GRACE_MS;
        assert!(is_widget_media_visible(&s, after_grace));
        s = advance_island_timers(s, after_grace);
        assert_eq!(s.display_media.title, "Song B");
        assert!(std::sync::Arc::ptr_eq(
            s.display_cover_art.as_ref().unwrap(),
            &art_b
        ));
        assert!(can_send_media_control(&s, after_grace));

        // Real stop -> hidden after grace expires.
        s = reduce_media_payload(s, idle_media_payload(), None, true, 5000, true);
        assert!(is_widget_media_visible(&s, 5000 + IDLE_GRACE_MS - 1));
        assert!(!is_widget_media_visible(&s, 5000 + IDLE_GRACE_MS));
    }

    #[test]
    fn now_playing_recently_controlled_paused_session_is_shielded_and_uncontrolled_switch_is_immediate()
    {
        // Ported from tests/media.test.mjs
        use crate::island::{CONTROL_GRACE_MS, IDLE_GRACE_MS};

        let art_a = make_test_art(1);
        let art_b = make_test_art(2);
        let paused_a = make_media_payload(
            PlaybackState::Paused,
            "A Song",
            "Artist A",
            "YouTube Music",
            "MSEdge",
            1,
        );
        let paused_b = make_media_payload(
            PlaybackState::Paused,
            "B Song",
            "Artist B",
            "Spotify",
            "SpotifyAB.SpotifyMusic!Spotify",
            3,
        );

        let mut s = create_initial_island_state(0);
        s = reduce_media_payload(s, paused_a.clone(), Some(art_a.clone()), true, 0, true);
        s = reduce_hover_control(s, 1000);
        s = reduce_media_payload(s, paused_b.clone(), Some(art_b.clone()), true, 1500, true);
        assert_eq!(s.display_media.title, "A Song");
        assert!(!can_send_media_control(&s, 1600));

        s = advance_island_timers(s, 1500 + IDLE_GRACE_MS);
        assert_eq!(s.display_media.title, "B Song");

        // Uncontrolled paused switch after CONTROL_GRACE_MS is immediate.
        let mut direct = create_initial_island_state(0);
        direct = reduce_media_payload(direct, paused_a, Some(art_a), true, 0, true);
        direct = reduce_media_payload(
            direct,
            paused_b,
            Some(art_b),
            true,
            CONTROL_GRACE_MS + 100,
            true,
        );
        assert_eq!(direct.display_media.title, "B Song");
        assert_eq!(direct.idle_since_ms, None);
    }

    #[test]
    fn now_playing_merge_cover_art_formatting_interpolation_and_same_app_match_spec() {
        // Ported from tests/media.test.mjs
        use crate::island::{
            compute_progress_percent, idle_media_payload, merge_cover_art, same_media_app,
        };
        use crate::media::format_media_time;

        let art = make_test_art(7);
        let (kept, rev_same, resync_same) = merge_cover_art(Some(art.clone()), 2, 2, None, false);
        assert!(std::sync::Arc::ptr_eq(kept.as_ref().unwrap(), &art));
        assert_eq!(rev_same, 2);
        assert!(!resync_same);

        let (stale, rev_new, resync_new) = merge_cover_art(Some(art.clone()), 2, 3, None, false);
        assert!(std::sync::Arc::ptr_eq(stale.as_ref().unwrap(), &art));
        assert_eq!(rev_new, 2);
        assert!(resync_new);

        assert_eq!(format_media_time(0), "0:00");
        assert_eq!(format_media_time(102_000), "1:42");
        assert_eq!(format_media_time(3_725_000), "1:02:05");

        assert_eq!(
            interpolate_position_ms(30_000, 120_000, 5_000, PlaybackState::Playing, 1.5),
            37_500
        );
        assert_eq!(
            interpolate_position_ms(30_000, 120_000, 5_000, PlaybackState::Paused, 1.0),
            30_000
        );
        assert_eq!(compute_progress_percent(60_000, 120_000), 50.0);
        assert_eq!(compute_progress_percent(10_000, 0), 0.0);

        assert_eq!(
            format_media_subtitle("Song", "Sample Artist", "YouTube Music"),
            "Sample Artist · YouTube Music"
        );
        assert_eq!(format_media_subtitle("Song", "Sample Artist", ""), "Sample Artist");
        assert_eq!(format_media_subtitle("Song", "", "Spotify"), "Spotify");
        assert_eq!(format_media_title(&idle_media_payload()), "nothing playing");
        let app_only = make_media_payload(
            PlaybackState::Playing,
            "",
            "",
            "Spotify",
            "Spotify",
            1,
        );
        assert_eq!(format_media_title(&app_only), "Spotify");

        let edge_a = make_media_payload(PlaybackState::Playing, "T", "A", "Edge", "MSEdge", 1);
        let chrome_b = make_media_payload(PlaybackState::Playing, "T", "A", "Chrome", "Chrome", 1);
        let edge_pad = make_media_payload(PlaybackState::Playing, "T", "A", "Edge", " MSEdge ", 1);
        assert!(!same_media_app(&edge_a, &chrome_b));
        assert!(same_media_app(&edge_a, &edge_pad));

        assert_eq!(next_progress_tick_delay_ms(1000, 60_000, 1.0), Some(1000));
        assert_eq!(next_progress_tick_delay_ms(1400, 60_000, 1.0), Some(616));
        assert_eq!(next_progress_tick_delay_ms(60_000, 60_000, 1.0), None);
    }

    #[test]
    fn now_playing_layout_progress_timer_gating_and_hit_testing_match_spec() {
        // Progress timer runs ONLY while playing, visible, not fullscreen-paused, and before duration.
        assert!(should_run_now_playing_progress_timer(
            PlaybackState::Playing,
            true,
            false,
            10_000,
            60_000
        ));
        assert!(should_run_now_playing_progress_timer(
            PlaybackState::Playing,
            true,
            false,
            10_000,
            0
        ));
        assert!(!should_run_now_playing_progress_timer(
            PlaybackState::Paused,
            true,
            false,
            10_000,
            60_000
        ));
        assert!(!should_run_now_playing_progress_timer(
            PlaybackState::Idle,
            true,
            false,
            0,
            0
        ));
        assert!(!should_run_now_playing_progress_timer(
            PlaybackState::Playing,
            false,
            false,
            10_000,
            60_000
        ));
        assert!(!should_run_now_playing_progress_timer(
            PlaybackState::Playing,
            true,
            true,
            10_000,
            60_000
        ));
        assert!(!should_run_now_playing_progress_timer(
            PlaybackState::Playing,
            true,
            false,
            60_000,
            60_000
        ));

        // Layout dimensions match DESIGN_FROZEN (320px wide, 54px art, 44x36 controls).
        let layout = layout_now_playing_card(Point::default());
        assert_eq!(layout.card, Rect::new(0.0, 0.0, 320.0, 180.0));
        assert_eq!(layout.art_rect.width, 54.0);
        assert_eq!(layout.art_rect.height, 54.0);
        assert_eq!(layout.prev_btn.width, 44.0);
        assert_eq!(layout.prev_btn.height, 36.0);
        assert_eq!(layout.play_pause_btn.width, 44.0);
        assert_eq!(layout.next_btn.width, 44.0);
        assert_eq!(layout.play_pause_btn.x - layout.prev_btn.right(), 16.0);
        assert_eq!(layout.next_btn.x - layout.play_pause_btn.right(), 16.0);

        let partial = MediaControls {
            can_previous: false,
            can_play_pause: true,
            can_next: true,
            can_seek: false,
        };
        let prev_center = Point::new(
            layout.prev_btn.x + layout.prev_btn.width * 0.5,
            layout.prev_btn.y + layout.prev_btn.height * 0.5,
        );
        let pp_center = Point::new(
            layout.play_pause_btn.x + layout.play_pause_btn.width * 0.5,
            layout.play_pause_btn.y + layout.play_pause_btn.height * 0.5,
        );
        let next_center = Point::new(
            layout.next_btn.x + layout.next_btn.width * 0.5,
            layout.next_btn.y + layout.next_btn.height * 0.5,
        );
        let bg_point = Point::new(30.0, 30.0);
        let corner_point = Point::new(2.0, 2.0);

        // Unlocked: card background drags, disabled prev does NOT drag (Arrow), enabled buttons get Hand.
        let mut unlocked_hits = HitMap::default();
        populate_now_playing_hits(
            &mut unlocked_hits,
            Point::default(),
            false,
            PlaybackState::Playing,
            &partial,
        );
        assert_eq!(
            unlocked_hits
                .hit_test_dip(bg_point, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_WIDGET_CARD, CursorKind::Move))
        );
        assert_eq!(
            unlocked_hits
                .hit_test_dip(prev_center, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_BTN_DISABLED, CursorKind::Arrow))
        );
        assert_eq!(
            unlocked_hits
                .hit_test_dip(pp_center, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_MEDIA_PLAY_PAUSE, CursorKind::Hand))
        );
        assert_eq!(
            unlocked_hits
                .hit_test_dip(next_center, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_MEDIA_NEXT, CursorKind::Hand))
        );
        assert!(unlocked_hits
            .hit_test_dip(corner_point, DpiScale::STANDARD)
            .is_none());

        // Locked: enabled buttons still work (Hand), disabled button & card background pass through.
        let mut locked_hits = HitMap::default();
        populate_now_playing_hits(
            &mut locked_hits,
            Point::default(),
            true,
            PlaybackState::Playing,
            &partial,
        );
        assert!(locked_hits.hit_test_dip(bg_point, DpiScale::STANDARD).is_none());
        assert!(locked_hits
            .hit_test_dip(prev_center, DpiScale::STANDARD)
            .is_none());
        assert_eq!(
            locked_hits
                .hit_test_dip(pp_center, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_MEDIA_PLAY_PAUSE, CursorKind::Hand))
        );
        assert_eq!(
            locked_hits
                .hit_test_dip(next_center, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_MEDIA_NEXT, CursorKind::Hand))
        );

        // Idle: completely click-through even when unlocked.
        let mut idle_hits = HitMap::default();
        populate_now_playing_hits(
            &mut idle_hits,
            Point::default(),
            false,
            PlaybackState::Idle,
            &partial,
        );
        assert!(idle_hits.is_empty());
    }

    #[test]
    fn pomodoro_formatting_layout_and_hit_testing_match_spec() {
        // Ported from tests/widgets.test.mjs
        use crate::pomodoro::PomodoroPhase;

        assert_eq!(format_pomodoro_phase(PomodoroPhase::Focus), "Focus");
        assert_eq!(format_pomodoro_phase(PomodoroPhase::Break), "Break");
        assert_eq!(format_pomodoro_phase(PomodoroPhase::LongBreak), "Long break");

        assert_eq!(format_pomodoro_round(1, 4), "1 of 4");
        assert_eq!(format_pomodoro_round(2, 4), "2 of 4");
        assert_eq!(format_pomodoro_round(4, 4), "4 of 4");
        assert_eq!(format_pomodoro_round(0, 4), "1 of 4");
        assert_eq!(format_pomodoro_round(9, 4), "4 of 4");
        assert_eq!(format_pomodoro_round(2, 0), "2 of 4");

        assert_eq!(format_pomodoro_time(25 * 60 * 1000), "25:00");
        assert_eq!(format_pomodoro_time(5 * 60 * 1000), "05:00");
        assert_eq!(format_pomodoro_time(15 * 60 * 1000), "15:00");
        assert_eq!(format_pomodoro_time(180 * 60 * 1000), "180:00");
        assert_eq!(format_pomodoro_time(1001), "00:02");
        assert_eq!(format_pomodoro_time(1000), "00:01");
        assert_eq!(format_pomodoro_time(1), "00:01");
        assert_eq!(format_pomodoro_time(0), "00:00");
        assert_eq!(format_pomodoro_time_f64(-5000.0), "00:00");
        assert_eq!(format_pomodoro_time_f64(f64::NAN), "00:00");

        let layout = layout_pomodoro_card(Point::default());
        assert_eq!(layout.card, Rect::new(0.0, 0.0, 320.0, 162.0));
        assert_eq!(layout.time_rect.height, 48.0);
        assert_eq!(layout.toggle_btn.width, 44.0);
        assert_eq!(layout.toggle_btn.height, 36.0);
        assert_eq!(layout.reset_btn.x - layout.toggle_btn.right(), 16.0);
        assert_eq!(layout.skip_btn.x - layout.reset_btn.right(), 16.0);

        let toggle_center = Point::new(
            layout.toggle_btn.x + layout.toggle_btn.width * 0.5,
            layout.toggle_btn.y + layout.toggle_btn.height * 0.5,
        );
        let reset_center = Point::new(
            layout.reset_btn.x + layout.reset_btn.width * 0.5,
            layout.reset_btn.y + layout.reset_btn.height * 0.5,
        );
        let skip_center = Point::new(
            layout.skip_btn.x + layout.skip_btn.width * 0.5,
            layout.skip_btn.y + layout.skip_btn.height * 0.5,
        );
        let bg_point = Point::new(40.0, 60.0);
        let corner_point = Point::new(2.0, 2.0);

        // Unlocked: card background drags (Move), buttons take Hand, corners pass through.
        let mut unlocked_hits = HitMap::default();
        populate_pomodoro_hits(&mut unlocked_hits, Point::default(), false);
        assert_eq!(
            unlocked_hits
                .hit_test_dip(bg_point, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_WIDGET_CARD, CursorKind::Move))
        );
        assert_eq!(
            unlocked_hits
                .hit_test_dip(toggle_center, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_POMODORO_TOGGLE, CursorKind::Hand))
        );
        assert_eq!(
            unlocked_hits
                .hit_test_dip(reset_center, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_POMODORO_RESET, CursorKind::Hand))
        );
        assert_eq!(
            unlocked_hits
                .hit_test_dip(skip_center, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_POMODORO_SKIP, CursorKind::Hand))
        );
        assert!(unlocked_hits
            .hit_test_dip(corner_point, DpiScale::STANDARD)
            .is_none());

        // Locked: buttons still take Hand, card background passes through.
        let mut locked_hits = HitMap::default();
        populate_pomodoro_hits(&mut locked_hits, Point::default(), true);
        assert!(locked_hits.hit_test_dip(bg_point, DpiScale::STANDARD).is_none());
        assert_eq!(
            locked_hits
                .hit_test_dip(toggle_center, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_POMODORO_TOGGLE, CursorKind::Hand))
        );
        assert_eq!(
            locked_hits
                .hit_test_dip(reset_center, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_POMODORO_RESET, CursorKind::Hand))
        );
        assert_eq!(
            locked_hits
                .hit_test_dip(skip_center, DpiScale::STANDARD)
                .map(|r| (r.id, r.cursor)),
            Some((HIT_POMODORO_SKIP, CursorKind::Hand))
        );
    }
}
