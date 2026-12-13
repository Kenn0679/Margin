//! Native Direct2D + DirectWrite desktop widget cards (Clock, Now Playing, System, Batteries,
//! Focus timer, Weather, Notes).
//!
//! All live `LayeredWindow` instances live strictly on the main UI thread (`thread_local!`),
//! so no cross-thread mutex is ever held across Win32 calls or main-thread dispatches.
//! Positioning, multi-monitor clamping, snapping, drag physics, desktop-shell ownership, and
//! config persistence stay centralized in `crate::widgets`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::app::AppHandle;
use windows::core::Result;
use windows::Win32::Foundation::{HWND, POINT, RECT, SYSTEMTIME};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, SetTimer, SetWindowPos, ShowWindow, HWND_BOTTOM, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE,
};

use crate::bar::{current_local_time, ms_until_next_clock_tick};
use crate::batteries::{BatteriesPayload, BatteryDeviceKind, BatteryEntry};
use crate::config::{ConfigPayload, MarginConfig, WeatherUnits};
use crate::island::{
    advance_island_timers, can_send_media_control, compute_progress_fraction,
    create_initial_island_state, format_media_subtitle, format_media_title,
    format_pomodoro_phase, format_pomodoro_time, interpolate_position_ms, next_island_deadline_ms,
    next_progress_tick_delay_ms, reduce_hover_control, reduce_media_payload, IslandControllerState,
};
use crate::logger;
use crate::notes::NotesPayload;
use crate::ui::notes_card::{
    decode_notes_hit, paint_notes_card, populate_notes_hits, scroll_after_wheel_in, FieldShared,
    NotesCardState, NotesFieldHost, NotesHit, NOTES_FIELD_TIMER_ID,
};
use crate::media::{MediaAction, MediaControls, MediaPayload, NativeMediaSnapshot, PlaybackState};
use crate::pomodoro::{PomodoroAction, PomodoroPayload, PomodoroStatus};
use crate::system_stats::SystemStatsPayload;
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::surface::{shared_graphics, ImageData};
use crate::ui::tokens::{radii, spacing, with_alpha, FontWeight, Theme, TypeStyle};
use crate::ui::window::{
    CursorKind, HitMap, LayeredWindow, PointerEvent, WindowConfig, WindowCtx, WindowHandler,
    WindowMode,
};
use crate::ui::{DpiScale, Point, Rect, Size};
use crate::weather::{WeatherIcon, WeatherPayload, WeatherStatus};
use crate::widgets::{self, WidgetId};

// ---------------------------------------------------------------------------
// Shared Ink desktop widget card metrics (matching src/styles.css)
// ---------------------------------------------------------------------------

pub const CARD_WIDTH: f32 = spacing::WIDGET_W;
pub const CARD_RADIUS: f32 = radii::WIDGET_CARD;
pub const CARD_BORDER: f32 = spacing::BORDER_WIDTH;
pub const CONTENT_LEFT: f32 = CARD_BORDER + spacing::WIDGET_PAD_X; // 21px
pub const CONTENT_TOP: f32 = CARD_BORDER + spacing::WIDGET_PAD_Y; // 19px
pub const CONTENT_WIDTH: f32 = CARD_WIDTH - CONTENT_LEFT * 2.0; // 278px

pub const BATTERY_COLUMNS: usize = 4;
pub const BATTERY_COL_GAP: f32 = 6.0;
pub const BATTERY_ROW_GAP: f32 = 14.0;
pub const BATTERY_RING_SIZE: f32 = spacing::BATTERY_RING_SIZE;
pub const BATTERY_RING_STROKE: f32 = spacing::BATTERY_RING_STROKE;
pub const BATTERY_RING_RADIUS: f32 = (BATTERY_RING_SIZE - BATTERY_RING_STROKE) * 0.5; // 25.5px
pub const BATTERY_WARN_THRESHOLD: u8 = 20;
pub const BATTERY_ICON_SIZE: f32 = 18.0;
pub const BATTERY_BOLT_SIZE: f32 = 10.0;
pub const BATTERY_CELL_HEIGHT: f32 = 78.0;

pub const WEATHER_ICON_SIZE: f32 = spacing::WEATHER_ICON_SIZE; // 40px

pub const MEDIA_ART_SIZE: f32 = spacing::WIDGET_COVER_SIZE; // 64px
pub const MEDIA_ART_RADIUS: f32 = radii::COVER_LG; // 10px
pub const WIDGET_CTL_BTN_W: f32 = 44.0;
pub const WIDGET_CTL_BTN_H: f32 = 36.0;
pub const WIDGET_CTL_BTN_GAP: f32 = 16.0;
pub const WIDGET_CTL_ICON_SIZE: f32 = 16.0;

const CLOCK_MINUTE_TIMER_ID: usize = 6301;
const NATIVE_DRAG_TIMER_ID: usize = 6302;
const NOW_PLAYING_GRACE_TIMER_ID: usize = 6303;
const NOW_PLAYING_PROGRESS_TIMER_ID: usize = 6304;

const HIT_WIDGET_CARD: u32 = 1;
const HIT_BTN_DISABLED: u32 = 2;
/// Bottom-right resize handle (Edit Widgets mode only).
const HIT_WIDGET_RESIZE: u32 = 3;
/// Edit Widgets mode resize handle size (logical px of the card on screen).
const RESIZE_HANDLE: f32 = 21.0;
const HIT_MEDIA_PREV: u32 = 10;
const HIT_MEDIA_PLAY_PAUSE: u32 = 11;
const HIT_MEDIA_NEXT: u32 = 12;
const HIT_POMODORO_TOGGLE: u32 = 20;
const HIT_POMODORO_RESET: u32 = 21;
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

/// Formats local time as `HH:MM` for the Clock desktop widget.
pub fn format_widget_clock_time(st: &SYSTEMTIME) -> String {
    format!("{:02}:{:02}", st.wHour, st.wMinute)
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

/// Formats the Focus timer round caption (e.g. `"2 of 4"`), clamping out-of-range inputs safely.
pub fn format_pomodoro_round(round: u8, total_rounds: u8) -> String {
    let safe_total = if total_rounds >= 1 { total_rounds } else { 4 };
    let safe_round = round.clamp(1, safe_total);
    format!("{safe_round} of {safe_total}")
}

/// Formats a floating-point remaining duration in milliseconds as `MM:SS` (clamping negative/NaN to `00:00`).
pub fn format_pomodoro_time_f64(remaining_ms: f64) -> String {
    let clamped_ms = if remaining_ms.is_finite() && remaining_ms > 0.0 {
        remaining_ms.ceil() as u64
    } else {
        0
    };
    format_pomodoro_time(clamped_ms)
}

/// Returns `true` when the desktop Now Playing widget card should be visible at `now_ms`
/// (playing or paused, including inside the 2s track-skip / fallback grace window).
pub fn is_widget_media_visible(state: &IslandControllerState, now_ms: u64) -> bool {
    advance_island_timers(state.clone(), now_ms)
        .display_media
        .status
        != PlaybackState::Idle
}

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

fn monotonic_now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

// ---------------------------------------------------------------------------
// Pure card layout geometry (unit-tested, shared by paint & hit-testing)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockCardLayout {
    pub card: Rect,
    pub time_rect: Rect,
    pub dot_center: Point,
    pub dot_radius: f32,
    pub date_rect: Rect,
}

pub const fn clock_card_height() -> f32 {
    // 19 top + 72 time + 8 gap + 18 date + 19 bottom = 136
    136.0
}

pub fn layout_clock_card(origin: Point) -> ClockCardLayout {
    let x = origin.x + CONTENT_LEFT;
    let y = origin.y + CONTENT_TOP;
    let time_rect = Rect::new(x, y, CONTENT_WIDTH, 72.0);
    let date_y = time_rect.bottom() + 8.0;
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
        track_rect: Rect::new(x, y + 23.0, content_width, 3.0),
    };
    let cpu = make_row(origin.y + CONTENT_TOP);
    let ram = make_row(cpu.track_rect.bottom() + 13.0);
    SystemCardLayout {
        card: Rect::new(origin.x, origin.y, width, system_card_height()),
        cpu,
        ram,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BatteryCellLayout {
    pub column: usize,
    pub row: usize,
    pub cell_rect: Rect,
    pub ring_center: Point,
    pub icon_rect: Rect,
    pub name_rect: Rect,
    pub caption_rect: Rect,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BatteriesCardLayout {
    pub card: Rect,
    pub label_rect: Rect,
    pub cells: Vec<BatteryCellLayout>,
}

pub fn batteries_card_height(device_count: usize) -> f32 {
    let count = device_count.max(1);
    let rows = count.div_ceil(BATTERY_COLUMNS);
    widgets::DEFAULT_BATTERIES_LOGICAL_HEIGHT as f32
        + rows.saturating_sub(1) as f32 * (BATTERY_CELL_HEIGHT + BATTERY_ROW_GAP)
}

pub fn layout_batteries_card(origin: Point, device_count: usize) -> BatteriesCardLayout {
    let count = device_count.max(1);
    let x0 = origin.x + CONTENT_LEFT;
    let y0 = origin.y + CONTENT_TOP;
    let width = widgets::BATTERIES_LOGICAL_WIDTH as f32;
    let content_width = width - CONTENT_LEFT * 2.0;
    let label_rect = Rect::new(x0, y0 - 3.0, content_width, 16.0);
    let grid_y = label_rect.bottom() + 5.0;
    let col_w = (content_width - BATTERY_COL_GAP * (BATTERY_COLUMNS as f32 - 1.0))
        / (BATTERY_COLUMNS as f32);

    let mut cells = Vec::with_capacity(count);
    for i in 0..count {
        let col = i % BATTERY_COLUMNS;
        let row = i / BATTERY_COLUMNS;
        let cx_left = x0 + (col as f32) * (col_w + BATTERY_COL_GAP);
        let cy_top = grid_y + (row as f32) * (BATTERY_CELL_HEIGHT + BATTERY_ROW_GAP);
        let ring_center = Point::new(cx_left + col_w * 0.5, cy_top + BATTERY_RING_SIZE * 0.5);
        let icon_rect = Rect::new(
            ring_center.x - BATTERY_ICON_SIZE * 0.5,
            ring_center.y - BATTERY_ICON_SIZE * 0.5,
            BATTERY_ICON_SIZE,
            BATTERY_ICON_SIZE,
        );
        let name_rect = Rect::new(cx_left, cy_top + BATTERY_RING_SIZE + 6.0, col_w, 14.0);
        let caption_rect = Rect::new(cx_left, name_rect.bottom() + 2.0, col_w, 14.0);

        cells.push(BatteryCellLayout {
            column: col,
            row,
            cell_rect: Rect::new(cx_left, cy_top, col_w, BATTERY_CELL_HEIGHT),
            ring_center,
            icon_rect,
            name_rect,
            caption_rect,
        });
    }

    BatteriesCardLayout {
        card: Rect::new(origin.x, origin.y, width, batteries_card_height(count)),
        label_rect,
        cells,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum WeatherCardVariant {
    NoCity {
        message_rect: Rect,
    },
    Ready {
        city_rect: Rect,
        main_rect: Rect,
        condition_rect: Rect,
        footer_rect: Option<Rect>,
    },
    Unavailable {
        city_rect: Option<Rect>,
        message_rect: Rect,
    },
    Loading {
        city_rect: Option<Rect>,
        temp_rect: Rect,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct WeatherCardLayout {
    pub card: Rect,
    pub variant: WeatherCardVariant,
}

pub const fn weather_card_height() -> f32 {
    widgets::DEFAULT_WEATHER_LOGICAL_HEIGHT as f32
}

pub fn layout_weather_card(origin: Point, payload: &WeatherPayload) -> WeatherCardLayout {
    let x = origin.x + CONTENT_LEFT;
    let y = origin.y + CONTENT_TOP;
    let main_x = x + WEATHER_ICON_SIZE + 18.0;
    let main_width = CONTENT_WIDTH - (main_x - x);
    let city = Rect::new(main_x, y, main_width, 17.0);
    let temp = Rect::new(main_x, y + 21.0, main_width, 48.0);
    let has_city = payload
        .configured_city
        .as_deref()
        .is_some_and(|s| !s.is_empty());
    let variant = if payload.status == WeatherStatus::NoCity {
        WeatherCardVariant::NoCity {
            message_rect: Rect::new(x, y + 42.0, CONTENT_WIDTH, 20.0),
        }
    } else if let Some(reading) = &payload.reading {
        let has_footer = reading.high.is_some() || reading.low.is_some() || payload.offline;
        WeatherCardVariant::Ready {
            city_rect: city,
            main_rect: temp,
            condition_rect: Rect::new(main_x, y + 72.0, main_width, 18.0),
            footer_rect: has_footer.then_some(Rect::new(x, y + 94.0, CONTENT_WIDTH, 15.0)),
        }
    } else if payload.status == WeatherStatus::Unavailable {
        WeatherCardVariant::Unavailable {
            city_rect: has_city.then_some(city),
            message_rect: Rect::new(main_x, y + 35.0, main_width, 20.0),
        }
    } else {
        WeatherCardVariant::Loading {
            city_rect: has_city.then_some(city),
            temp_rect: temp,
        }
    };
    WeatherCardLayout {
        card: Rect::new(origin.x, origin.y, CARD_WIDTH, weather_card_height()),
        variant,
    }
}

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

pub const fn now_playing_card_height() -> f32 {
    // 19 top + 64 head + 14 gap + 18 progress bar + 10 gap + 36 controls + 19 bottom = 180
    180.0
}

pub fn layout_now_playing_card(origin: Point) -> NowPlayingCardLayout {
    let x = origin.x + CONTENT_LEFT;
    let y = origin.y + CONTENT_TOP;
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

    let bar_rect = Rect::new(x, art_rect.bottom() + 14.0, CONTENT_WIDTH, 18.0);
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

pub const fn pomodoro_card_height() -> f32 {
    // 19 top + 16 header + 12 gap + 48 time + 12 gap + 36 controls + 19 bottom = 162
    162.0
}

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

pub fn paint_clock_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    time: &str,
    date: &str,
) -> Result<Size> {
    let pal = &theme.palette;
    let layout = layout_clock_card(origin);

    painter.fill_and_stroke_rounded_rect(layout.card, CARD_RADIUS, pal.surface, pal.line)?;
    painter.draw_text(
        time,
        layout.time_rect,
        theme.text.widget_clock_time,
        pal.ink,
        TextOptions {
            exact_line_height: true,
            ..TextOptions::default()
        },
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

pub fn paint_system_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    stats: &SystemStatsPayload,
) -> Result<Size> {
    let pal = &theme.palette;
    let layout = layout_system_card(origin);

    let cpu_frac = stats.cpu_percent.map_or(0.0, |v| (v.min(100) as f32) / 100.0);
    let cpu_text = format_cpu_percent(stats.cpu_percent);
    let ram_frac = if stats.ram_total_bytes > 0 {
        (stats.ram_percent.min(100) as f32) / 100.0
    } else {
        0.0
    };
    let ram_text = format_ram_summary(
        stats.ram_used_bytes,
        stats.ram_total_bytes,
        stats.ram_percent,
    );

    painter.fill_and_stroke_rounded_rect(layout.card, CARD_RADIUS, pal.surface, pal.line)?;

    let name_opts = TextOptions {
        align: TextAlign::Start,
        valign: VertAlign::Center,
        ..TextOptions::default()
    };
    let val_opts = TextOptions {
        align: TextAlign::End,
        valign: VertAlign::Center,
        ..TextOptions::default()
    };

    // CPU row
    painter.draw_text(
        "CPU",
        layout.cpu.name_rect,
        theme.text.widget_row_name,
        pal.ink,
        name_opts,
    )?;
    painter.draw_text(
        &cpu_text,
        layout.cpu.val_rect,
        theme.text.widget_mono_stat,
        pal.text_muted,
        val_opts,
    )?;
    painter.draw_progress_line(layout.cpu.track_rect, cpu_frac, pal.line, pal.accent)?;

    // RAM row
    painter.draw_text(
        "RAM",
        layout.ram.name_rect,
        theme.text.widget_row_name,
        pal.ink,
        name_opts,
    )?;
    painter.draw_text(
        &ram_text,
        layout.ram.val_rect,
        theme.text.widget_mono_stat,
        pal.text_muted,
        val_opts,
    )?;
    painter.draw_progress_line(layout.ram.track_rect, ram_frac, pal.line, pal.accent)?;

    Ok(Size::new(layout.card.width, layout.card.height))
}

pub fn paint_batteries_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    payload: &BatteriesPayload,
) -> Result<Size> {
    let pal = &theme.palette;
    let fallback;
    let devices: &[BatteryEntry] = if payload.devices.is_empty() {
        fallback = BatteriesPayload::default();
        &fallback.devices
    } else {
        &payload.devices
    };

    let layout = layout_batteries_card(origin, devices.len());
    painter.fill_and_stroke_rounded_rect(layout.card, CARD_RADIUS, pal.surface, pal.line)?;
    if let [device] = devices {
        let pct = clamp_battery_percent(device.percent);
        let color = if get_battery_ring_tone(pct, device.charging) == BatteryRingTone::Warn {
            pal.warn
        } else {
            pal.accent
        };
        let icon = if pct.is_some() {
            Icon::Battery
        } else {
            Icon::Plug
        };
        let x = layout.card.x + CONTENT_LEFT;
        let y = layout.card.y + CONTENT_TOP;
        painter.fill_rounded_rect(Rect::new(x, y + 12.0, 50.0, 58.0), 11.0, pal.line)?;
        painter.draw_icon(icon, Rect::new(x + 10.0, y + 26.0, 30.0, 30.0), color)?;
        let text_x = x + 66.0;
        let width = layout.card.right() - CONTENT_LEFT - text_x;
        painter.draw_text(
            &device.name,
            Rect::new(text_x, y + 6.0, width, 18.0),
            theme.text.widget_label,
            pal.text_muted,
            TextOptions::single_line(),
        )?;
        let caption = format_battery_caption(pct);
        let style = if pct.is_some() {
            TypeStyle::inter_tabular(FontWeight::Medium, 36.0, 1.15)
        } else {
            theme.text.widget_body
        };
        painter.draw_text(
            &caption.text,
            Rect::new(text_x, y + 25.0, width, 44.0),
            style,
            pal.ink,
            TextOptions {
                valign: VertAlign::Center,
                ..TextOptions::single_line()
            },
        )?;
        if device.charging && pct.is_some() {
            painter.draw_icon(
                Icon::Bolt,
                Rect::new(text_x, y + 74.0, 13.0, 13.0),
                pal.accent,
            )?;
            painter.draw_text(
                "Charging",
                Rect::new(text_x + 18.0, y + 72.0, width - 18.0, 17.0),
                theme.text.widget_battery_caption,
                pal.text_muted,
                TextOptions::single_line(),
            )?;
        }
        return Ok(Size::new(layout.card.width, layout.card.height));
    }
    painter.draw_text(
        "Batteries",
        layout.label_rect,
        theme.text.widget_label,
        pal.text_muted,
        TextOptions::single_line(),
    )?;

    let center_opts = TextOptions {
        align: TextAlign::Center,
        valign: VertAlign::Center,
        ellipsis: true,
        ..TextOptions::default()
    };

    for (device, cell) in devices.iter().zip(layout.cells.iter()) {
        let pct = clamp_battery_percent(device.percent);
        let tone = get_battery_ring_tone(pct, device.charging);
        let arc_color = match tone {
            BatteryRingTone::Warn => pal.warn,
            BatteryRingTone::Accent | BatteryRingTone::None => pal.accent,
        };
        let fraction = match (tone, pct) {
            (BatteryRingTone::None, _) => None,
            (_, Some(p)) if p > 0 => Some((p as f32) / 100.0),
            _ => None,
        };

        painter.draw_ring(
            cell.ring_center,
            BATTERY_RING_SIZE,
            BATTERY_RING_STROKE,
            fraction,
            pal.line,
            arc_color,
        )?;
        painter.draw_icon(battery_device_icon(device.kind), cell.icon_rect, pal.ink)?;
        painter.draw_text(
            &device.name,
            cell.name_rect,
            theme.text.widget_battery_name,
            pal.ink,
            center_opts,
        )?;

        let caption = format_battery_caption(pct);
        if caption.is_plugged_in {
            painter.draw_text(
                &caption.text,
                cell.caption_rect,
                theme.text.widget_battery_caption,
                pal.text_muted,
                center_opts,
            )?;
        } else if device.charging {
            let (text_w, _) = painter
                .measure_text(
                    &caption.text,
                    theme.text.widget_mono_detail,
                    TextOptions::default(),
                    cell.caption_rect.width,
                    cell.caption_rect.height,
                )
                .unwrap_or((24.0, 12.0));
            let gap = 2.0;
            let total_w = (BATTERY_BOLT_SIZE + gap + text_w.ceil()).min(cell.caption_rect.width);
            let start_x = cell.caption_rect.x + ((cell.caption_rect.width - total_w) * 0.5).max(0.0);
            let bolt_rect = Rect::new(
                start_x,
                cell.caption_rect.y + (cell.caption_rect.height - BATTERY_BOLT_SIZE) * 0.5,
                BATTERY_BOLT_SIZE,
                BATTERY_BOLT_SIZE,
            );
            painter.draw_icon(Icon::Bolt, bolt_rect, pal.accent)?;
            let text_x = start_x + BATTERY_BOLT_SIZE + gap;
            let text_rect = Rect::new(
                text_x,
                cell.caption_rect.y,
                (cell.caption_rect.right() - text_x).max(0.0),
                cell.caption_rect.height,
            );
            painter.draw_text(
                &caption.text,
                text_rect,
                theme.text.widget_mono_detail,
                pal.text_muted,
                TextOptions {
                    align: TextAlign::Start,
                    valign: VertAlign::Center,
                    ..TextOptions::default()
                },
            )?;
        } else {
            painter.draw_text(
                &caption.text,
                cell.caption_rect,
                theme.text.widget_mono_detail,
                pal.text_muted,
                center_opts,
            )?;
        }
    }

    Ok(Size::new(layout.card.width, layout.card.height))
}

pub fn paint_weather_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    payload: &WeatherPayload,
) -> Result<Size> {
    let pal = &theme.palette;
    let layout = layout_weather_card(origin, payload);
    painter.fill_and_stroke_rounded_rect(layout.card, CARD_RADIUS, pal.surface, pal.line)?;

    let message_style = TypeStyle::inter(theme.text.widget_label.weight, 13.0, 1.3);

    match &layout.variant {
        WeatherCardVariant::NoCity { message_rect } => {
            let icon = Rect::new(message_rect.x, message_rect.y - 38.0, 27.0, 27.0);
            painter.draw_icon(Icon::WeatherCloudy, icon, pal.accent)?;
            painter.draw_text(
                "Set a city in Settings",
                *message_rect,
                message_style,
                pal.text_muted,
                TextOptions::single_line(),
            )?;
        }
        WeatherCardVariant::Ready {
            city_rect,
            main_rect,
            condition_rect,
            footer_rect,
        } => {
            if let Some(ref reading) = payload.reading {
                painter.draw_text(
                    &reading.city,
                    *city_rect,
                    theme.text.widget_label,
                    pal.text_muted,
                    TextOptions::single_line(),
                )?;

                let temp_text = format_temperature(Some(reading.temperature));
                painter.draw_text(
                    &temp_text,
                    *main_rect,
                    theme.text.widget_display_num,
                    pal.ink,
                    TextOptions {
                        exact_line_height: true,
                        ..TextOptions::single_line()
                    },
                )?;
                let icon_rect = Rect::new(
                    layout.card.x + CONTENT_LEFT,
                    main_rect.y + (main_rect.height - WEATHER_ICON_SIZE) * 0.5,
                    WEATHER_ICON_SIZE,
                    WEATHER_ICON_SIZE,
                );
                painter.draw_icon(weather_icon_glyph(reading.icon), icon_rect, pal.accent)?;

                painter.draw_text(
                    &reading.condition,
                    *condition_rect,
                    theme.text.widget_weather_cond,
                    pal.ink,
                    TextOptions::single_line(),
                )?;

                if let Some(frect) = footer_rect {
                    let hilo = format_high_low(reading.high, reading.low);
                    let offline = if payload.offline {
                        format_offline_time(Some(&reading.updated_at))
                    } else {
                        None
                    };
                    match (hilo, offline) {
                        (Some(hilo_s), Some(off_s)) => {
                            let (off_w, _) = painter
                                .measure_text(
                                    &off_s,
                                    theme.text.widget_mono_stat,
                                    TextOptions::default(),
                                    frect.width,
                                    frect.height,
                                )
                                .unwrap_or((100.0, 14.0));
                            let off_box_w = off_w.ceil().min(frect.width * 0.6);
                            let hilo_box_w = (frect.width - off_box_w - 10.0).max(0.0);
                            if hilo_box_w > 1.0 {
                                painter.draw_text(
                                    &hilo_s,
                                    Rect::new(frect.x, frect.y, hilo_box_w, frect.height),
                                    theme.text.widget_mono_stat,
                                    pal.text_muted,
                                    TextOptions::single_line(),
                                )?;
                            }
                            painter.draw_text(
                                &off_s,
                                Rect::new(
                                    frect.right() - off_box_w,
                                    frect.y,
                                    off_box_w,
                                    frect.height,
                                ),
                                theme.text.widget_mono_stat,
                                pal.text_muted,
                                TextOptions {
                                    align: TextAlign::End,
                                    valign: VertAlign::Center,
                                    ellipsis: true,
                                    ..TextOptions::default()
                                },
                            )?;
                        }
                        (Some(hilo_s), None) => {
                            painter.draw_text(
                                &hilo_s,
                                *frect,
                                theme.text.widget_mono_stat,
                                pal.text_muted,
                                TextOptions::single_line(),
                            )?;
                        }
                        (None, Some(off_s)) => {
                            painter.draw_text(
                                &off_s,
                                *frect,
                                theme.text.widget_mono_stat,
                                pal.text_muted,
                                TextOptions::single_line(),
                            )?;
                        }
                        (None, None) => {}
                    }
                }
            }
        }
        WeatherCardVariant::Unavailable {
            city_rect,
            message_rect,
        } => {
            if let (Some(cr), Some(city)) = (city_rect, payload.configured_city.as_deref()) {
                painter.draw_text(
                    city,
                    *cr,
                    theme.text.widget_label,
                    pal.text_muted,
                    TextOptions::single_line(),
                )?;
            }
            painter.draw_text(
                "Weather unavailable",
                *message_rect,
                message_style,
                pal.text_muted,
                TextOptions::single_line(),
            )?;
        }
        WeatherCardVariant::Loading {
            city_rect,
            temp_rect,
        } => {
            if let (Some(cr), Some(city)) = (city_rect, payload.configured_city.as_deref()) {
                painter.draw_text(
                    city,
                    *cr,
                    theme.text.widget_label,
                    pal.text_muted,
                    TextOptions::single_line(),
                )?;
            }
            painter.draw_text(
                "--°",
                *temp_rect,
                theme.text.widget_display_num,
                pal.ink,
                TextOptions {
                    exact_line_height: true,
                    ..TextOptions::default()
                },
            )?;
        }
    }

    Ok(Size::new(layout.card.width, layout.card.height))
}

pub struct NowPlayingPaintInput<'a> {
    pub media: &'a MediaPayload,
    pub cover_art: Option<&'a ImageData>,
    pub display_position_ms: u64,
    pub hovered_button: Option<MediaAction>,
}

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

    painter.fill_and_stroke_rounded_rect(layout.card, CARD_RADIUS, pal.surface, pal.line)?;

    // 1. Cover art (64x64, radius 10; neutral line square when missing)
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PomodoroButton {
    Toggle,
    Reset,
    Skip,
}

pub fn paint_pomodoro_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    payload: &PomodoroPayload,
    hovered_button: Option<PomodoroButton>,
) -> Result<Size> {
    let pal = &theme.palette;
    let layout = layout_pomodoro_card(origin);

    painter.fill_and_stroke_rounded_rect(layout.card, CARD_RADIUS, pal.surface, pal.line)?;

    // 1. Header: phase label left ("Focus", "Break", "Long break") + round right ("2 of 4")
    let phase_label = format_pomodoro_phase(payload.phase);
    let round_label = format_pomodoro_round(payload.round, payload.total_rounds);
    let round_style = TypeStyle::inter_tabular(FontWeight::Medium, 13.0, 1.2);

    painter.draw_text(
        phase_label,
        layout.phase_rect,
        theme.text.widget_label,
        pal.text_muted,
        TextOptions::single_line(),
    )?;
    painter.draw_text(
        &round_label,
        layout.round_rect,
        round_style,
        pal.text_muted,
        TextOptions {
            align: TextAlign::End,
            valign: VertAlign::Center,
            ..TextOptions::single_line()
        },
    )?;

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

// ---------------------------------------------------------------------------
// Live native widget window host (main thread only; zero idle CPU)
// ---------------------------------------------------------------------------

enum NativeWidgetContent {
    Clock {
        time: String,
        date: String,
    },
    NowPlaying {
        controller: Box<IslandControllerState>,
        visible: bool,
    },
    System(SystemStatsPayload),
    Batteries(BatteriesPayload),
    Pomodoro(PomodoroPayload),
    Weather(WeatherPayload),
    Notes(Box<NotesCardState>),
}

impl NativeWidgetContent {
    fn logical_size(&self) -> Size {
        let (id, height) = match self {
            Self::Clock { .. } => (WidgetId::Clock, clock_card_height()),
            Self::NowPlaying { .. } => (WidgetId::NowPlaying, now_playing_card_height()),
            Self::System(_) => (WidgetId::System, system_card_height()),
            Self::Batteries(p) => (WidgetId::Batteries, batteries_card_height(p.devices.len())),
            Self::Pomodoro(_) => (WidgetId::Pomodoro, pomodoro_card_height()),
            Self::Weather(_) => (WidgetId::Weather, weather_card_height()),
            Self::Notes(n) => return n.logical_size(),
        };
        Size::new(id.default_logical_size().0 as f32, height)
    }

    fn is_visible(&self) -> bool {
        match self {
            Self::NowPlaying { visible, .. } => *visible,
            _ => true,
        }
    }
}

struct NativeWidgetState {
    id: WidgetId,
    theme: Theme,
    locked: bool,
    paused_for_fullscreen: bool,
    dirty_while_paused: bool,
    hovered_hit: Option<u32>,
    clock_timer_armed: bool,
    drag_timer_armed: bool,
    grace_timer_armed: bool,
    progress_timer_armed: bool,
    content: NativeWidgetContent,
}

fn is_button_hit(hit_id: u32) -> bool {
    matches!(
        hit_id,
        HIT_MEDIA_PREV
            | HIT_MEDIA_PLAY_PAUSE
            | HIT_MEDIA_NEXT
            | HIT_POMODORO_TOGGLE
            | HIT_POMODORO_RESET
            | HIT_POMODORO_SKIP
    )
}

impl NativeWidgetState {
    /// The Notes field popup and where it belongs (card DIPs, shown?), cloned out so callers can
    /// move it after dropping every `RefCell` borrow.
    fn notes_field(&self) -> Option<(Rc<FieldShared>, Rect, bool)> {
        let NativeWidgetContent::Notes(ref notes) = self.content else {
            return None;
        };
        let field = notes.field.as_ref()?;
        let (rect, show) = notes.field_placement();
        Some((field.shared.clone(), rect, show))
    }

    fn hovered_media_button(&self) -> Option<MediaAction> {
        match self.hovered_hit {
            Some(HIT_MEDIA_PREV) => Some(MediaAction::Previous),
            Some(HIT_MEDIA_PLAY_PAUSE) => Some(MediaAction::PlayPause),
            Some(HIT_MEDIA_NEXT) => Some(MediaAction::Next),
            _ => None,
        }
    }

    fn hovered_pomodoro_button(&self) -> Option<PomodoroButton> {
        match self.hovered_hit {
            Some(HIT_POMODORO_TOGGLE) => Some(PomodoroButton::Toggle),
            Some(HIT_POMODORO_RESET) => Some(PomodoroButton::Reset),
            Some(HIT_POMODORO_SKIP) => Some(PomodoroButton::Skip),
            _ => None,
        }
    }

    fn clear_stale_media_hover(&mut self) {
        let NativeWidgetContent::NowPlaying {
            ref controller,
            visible,
        } = self.content
        else {
            return;
        };
        if !visible || controller.display_media.status == PlaybackState::Idle {
            self.hovered_hit = None;
            return;
        }
        let controls = &controller.display_media.controls;
        let still_enabled = match self.hovered_hit {
            Some(HIT_MEDIA_PREV) => controls.can_previous,
            Some(HIT_MEDIA_PLAY_PAUSE) => controls.can_play_pause,
            Some(HIT_MEDIA_NEXT) => controls.can_next,
            _ => true,
        };
        if !still_enabled {
            self.hovered_hit = None;
        }
    }

    fn current_now_playing_position_ms(&self, now_ms: u64) -> u64 {
        let NativeWidgetContent::NowPlaying { ref controller, .. } = self.content else {
            return 0;
        };
        let media = &controller.display_media;
        if media.status == PlaybackState::Idle {
            return 0;
        }
        let elapsed = now_ms.saturating_sub(controller.position_synced_at_ms);
        interpolate_position_ms(
            media.position_ms,
            media.duration_ms,
            elapsed,
            media.status,
            media.playback_rate,
        )
    }

    fn sync_now_playing_timers(&mut self, hwnd: HWND, now_ms: u64) {
        if self.id != WidgetId::NowPlaying {
            return;
        }
        let (grace_delay, progress_delay) = {
            let NativeWidgetContent::NowPlaying {
                ref controller,
                visible,
            } = self.content
            else {
                return;
            };
            let grace = next_island_deadline_ms(controller, now_ms)
                .map(|dl| dl.saturating_sub(now_ms).saturating_add(16).clamp(16, 60_000) as u32);
            let cur_pos = self.current_now_playing_position_ms(now_ms);
            let dur = controller.display_media.duration_ms;
            let prog = if should_run_now_playing_progress_timer(
                controller.display_media.status,
                visible,
                self.paused_for_fullscreen,
                cur_pos,
                dur,
            ) {
                next_progress_tick_delay_ms(cur_pos, dur, controller.display_media.playback_rate)
                    .map(|ms| ms as u32)
            } else {
                None
            };
            (grace, prog)
        };

        if let Some(delay) = grace_delay {
            if unsafe { SetTimer(hwnd, NOW_PLAYING_GRACE_TIMER_ID, delay, None) } != 0 {
                self.grace_timer_armed = true;
            }
        } else if self.grace_timer_armed {
            unsafe {
                let _ = KillTimer(hwnd, NOW_PLAYING_GRACE_TIMER_ID);
            }
            self.grace_timer_armed = false;
        }

        if let Some(delay) = progress_delay {
            if unsafe { SetTimer(hwnd, NOW_PLAYING_PROGRESS_TIMER_ID, delay, None) } != 0 {
                self.progress_timer_armed = true;
            }
        } else if self.progress_timer_armed {
            unsafe {
                let _ = KillTimer(hwnd, NOW_PLAYING_PROGRESS_TIMER_ID);
            }
            self.progress_timer_armed = false;
        }
    }

    fn sync_clock_timer(&mut self, hwnd: HWND) {
        if self.id != WidgetId::Clock {
            return;
        }
        if self.paused_for_fullscreen {
            if self.clock_timer_armed {
                unsafe {
                    let _ = KillTimer(hwnd, CLOCK_MINUTE_TIMER_ID);
                }
                self.clock_timer_armed = false;
            }
            return;
        }
        let st = current_local_time();
        let delay = ms_until_next_widget_minute(&st);
        if unsafe { SetTimer(hwnd, CLOCK_MINUTE_TIMER_ID, delay, None) } != 0 {
            self.clock_timer_armed = true;
        }
    }

    fn refresh_clock_now(&mut self) -> bool {
        let NativeWidgetContent::Clock {
            ref mut time,
            ref mut date,
        } = self.content
        else {
            return false;
        };
        let st = current_local_time();
        let next_time = format_widget_clock_time(&st);
        let next_date = format_widget_date(&st);
        if *time != next_time || *date != next_date {
            *time = next_time;
            *date = next_date;
            true
        } else {
            false
        }
    }
}

struct NativeWidgetHandler {
    state: Rc<RefCell<NativeWidgetState>>,
}

enum NotesClick {
    Toggle(String),
    Remove(String),
    Field(Rc<FieldShared>, Rect),
}

impl WindowHandler for NativeWidgetHandler {
    fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        hits: &mut HitMap,
        _ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        let st = self.state.borrow();
        let now_ms = monotonic_now_ms();
        match &st.content {
            NativeWidgetContent::Clock { time, date } => {
                let size = paint_clock_card(painter, &st.theme, Point::default(), time, date)?;
                if !st.locked {
                    hits.push_rounded(
                        HIT_WIDGET_CARD,
                        Rect::from_size(size.width, size.height),
                        CARD_RADIUS,
                        CursorKind::Move,
                    );
                }
            }
            NativeWidgetContent::NowPlaying {
                controller,
                visible,
            } => {
                if !*visible || controller.display_media.status == PlaybackState::Idle {
                    return Ok(());
                }
                let display_pos = st.current_now_playing_position_ms(now_ms);
                let input = NowPlayingPaintInput {
                    media: &controller.display_media,
                    cover_art: controller.display_cover_art.as_deref(),
                    display_position_ms: display_pos,
                    hovered_button: st.hovered_media_button(),
                };
                paint_now_playing_card(painter, &st.theme, Point::default(), &input)?;
                populate_now_playing_hits(
                    hits,
                    Point::default(),
                    st.locked,
                    controller.display_media.status,
                    &controller.display_media.controls,
                );
            }
            NativeWidgetContent::System(stats) => {
                let size = paint_system_card(painter, &st.theme, Point::default(), stats)?;
                if !st.locked {
                    hits.push_rounded(
                        HIT_WIDGET_CARD,
                        Rect::from_size(size.width, size.height),
                        CARD_RADIUS,
                        CursorKind::Move,
                    );
                }
            }
            NativeWidgetContent::Batteries(payload) => {
                let size = paint_batteries_card(painter, &st.theme, Point::default(), payload)?;
                if !st.locked {
                    hits.push_rounded(
                        HIT_WIDGET_CARD,
                        Rect::from_size(size.width, size.height),
                        CARD_RADIUS,
                        CursorKind::Move,
                    );
                }
            }
            NativeWidgetContent::Pomodoro(payload) => {
                paint_pomodoro_card(
                    painter,
                    &st.theme,
                    Point::default(),
                    payload,
                    st.hovered_pomodoro_button(),
                )?;
                populate_pomodoro_hits(hits, Point::default(), st.locked);
            }
            NativeWidgetContent::Weather(payload) => {
                let size = paint_weather_card(painter, &st.theme, Point::default(), payload)?;
                if !st.locked {
                    hits.push_rounded(
                        HIT_WIDGET_CARD,
                        Rect::from_size(size.width, size.height),
                        CARD_RADIUS,
                        CursorKind::Move,
                    );
                }
            }
            NativeWidgetContent::Notes(notes) => {
                paint_notes_card(painter, &st.theme, Point::default(), &notes.view(st.hovered_hit))?;
                populate_notes_hits(
                    hits,
                    Point::default(),
                    &notes.payload,
                    notes.scroll,
                    notes.hint().is_some(),
                    notes.size,
                    st.locked,
                    HIT_WIDGET_CARD,
                );
            }
        }
        if !st.locked {
            let size = st.content.logical_size();
            paint_edit_overlay(painter, &st.theme, size)?;
            let handle = RESIZE_HANDLE / widgets::card_scale(st.id) as f32;
            hits.push_rect(
                HIT_WIDGET_RESIZE,
                Rect::new(size.width - handle, size.height - handle, handle, handle),
                CursorKind::ResizeNwse,
            );
        }
        Ok(())
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        let mut media_control_to_send: Option<(MediaAction, Option<String>)> = None;
        let mut pomodoro_action_to_send: Option<PomodoroAction> = None;
        let mut start_drag: Option<(WidgetId, f64, f64, bool)> = None;
        let mut step_drag_widget: Option<WidgetId> = None;
        let mut notes_action: Option<NotesClick> = None;

        match event {
            PointerEvent::HoverEnter { id: hit_id, .. } => {
                let notes_row = matches!(
                    decode_notes_hit(hit_id),
                    Some(NotesHit::Toggle(_) | NotesHit::Remove(_))
                ) && self.state.borrow().id == WidgetId::Notes;
                if is_button_hit(hit_id) || notes_row {
                    let mut st = self.state.borrow_mut();
                    if st.hovered_hit != Some(hit_id) {
                        st.hovered_hit = Some(hit_id);
                        ctx.request_redraw();
                    }
                }
            }
            PointerEvent::HoverLeave { id: hit_id } => {
                let mut st = self.state.borrow_mut();
                if st.hovered_hit == Some(hit_id) {
                    st.hovered_hit = None;
                    ctx.request_redraw();
                }
            }
            PointerEvent::MouseDown {
                id: hit @ (HIT_WIDGET_CARD | HIT_WIDGET_RESIZE),
                pos,
            } => {
                let st = self.state.borrow();
                if !st.locked {
                    // `pos` is in unscaled card DIPs; the drag anchor is in on-screen logical px.
                    let s = widgets::card_scale(st.id);
                    let resize = hit == HIT_WIDGET_RESIZE;
                    start_drag = Some((st.id, pos.x as f64 * s, pos.y as f64 * s, resize));
                }
            }
            PointerEvent::MouseUp { .. } => {
                let st = self.state.borrow();
                if st.drag_timer_armed {
                    step_drag_widget = Some(st.id);
                }
            }
            PointerEvent::Click { id: hit_id, .. } if self.state.borrow().id == WidgetId::Notes => {
                let st = self.state.borrow();
                if let NativeWidgetContent::Notes(ref notes) = st.content {
                    let item_id = |i: usize| notes.payload.items.get(i).map(|it| it.id.clone());
                    notes_action = match decode_notes_hit(hit_id) {
                        Some(NotesHit::Toggle(i)) => item_id(i).map(NotesClick::Toggle),
                        Some(NotesHit::Remove(i)) => item_id(i).map(NotesClick::Remove),
                        Some(NotesHit::Field) => st
                            .notes_field()
                            .map(|(field, rect, _)| NotesClick::Field(field, rect)),
                        None => None,
                    };
                }
            }
            PointerEvent::Click { id: hit_id, .. } => {
                let media_action = match hit_id {
                    HIT_MEDIA_PREV => Some(MediaAction::Previous),
                    HIT_MEDIA_PLAY_PAUSE => Some(MediaAction::PlayPause),
                    HIT_MEDIA_NEXT => Some(MediaAction::Next),
                    _ => None,
                };
                if let Some(action) = media_action {
                    let now_ms = monotonic_now_ms();
                    let mut st = self.state.borrow_mut();
                    if let NativeWidgetContent::NowPlaying {
                        ref mut controller,
                        visible,
                    } = st.content
                    {
                        let control_allowed = match action {
                            MediaAction::Previous => controller.display_media.controls.can_previous,
                            MediaAction::PlayPause => {
                                controller.display_media.controls.can_play_pause
                            }
                            MediaAction::Next => controller.display_media.controls.can_next,
                        };
                        if visible
                            && control_allowed
                            && can_send_media_control(controller, now_ms)
                        {
                            let expected_app = {
                                let s = controller.display_media.source_app_id.trim();
                                if s.is_empty() {
                                    None
                                } else {
                                    Some(s.to_string())
                                }
                            };
                            **controller = reduce_hover_control(
                                (**controller).clone(),
                                now_ms,
                            );
                            media_control_to_send = Some((action, expected_app));
                        }
                    }
                } else {
                    pomodoro_action_to_send = match hit_id {
                        HIT_POMODORO_TOGGLE => Some(PomodoroAction::Toggle),
                        HIT_POMODORO_RESET => Some(PomodoroAction::Reset),
                        HIT_POMODORO_SKIP => Some(PomodoroAction::Skip),
                        _ => None,
                    };
                }
            }
            PointerEvent::HoverMove { .. } | PointerEvent::MouseDown { .. } => {}
        }

        // Dispatch all side effects strictly after dropping RefCell borrows.
        if let Some((id, x, y, resize)) = start_drag {
            widgets::start_native_drag_on_main_thread(id, x, y, resize);
        }
        if let Some(id) = step_drag_widget {
            widgets::step_native_drag_on_main_thread(ctx.hwnd, id);
        }
        if let Some((action, expected_app)) = media_control_to_send {
            crate::media::send_control(action, expected_app);
        }
        if let Some(action) = pomodoro_action_to_send {
            crate::pomodoro::handle_action(action);
        }
        match notes_action {
            // Store errors are already logged by `crate::notes` (without the note text).
            Some(NotesClick::Toggle(id)) => {
                let _ = crate::notes::toggle_item(id);
            }
            Some(NotesClick::Remove(id)) => {
                let _ = crate::notes::remove_item(id);
            }
            Some(NotesClick::Field(field, rect)) => {
                field.place_over_card(rect, true);
                field.begin_input();
            }
            None => {}
        }
    }

    fn on_wheel(&mut self, delta: i32, _hit: u32, ctx: &mut WindowCtx<'_>) {
        let mut st = self.state.borrow_mut();
        let paused = st.paused_for_fullscreen;
        let NativeWidgetContent::Notes(ref mut notes) = st.content else {
            return;
        };
        let next = scroll_after_wheel_in(
            notes.scroll,
            delta,
            notes.payload.items.len(),
            notes.list_view_h(),
        );
        if (next - notes.scroll).abs() > 0.01 {
            notes.scroll = next;
            if paused {
                st.dirty_while_paused = true;
            } else {
                ctx.request_redraw();
            }
        }
    }

    fn on_capture_changed(&mut self, ctx: &mut WindowCtx<'_>) {
        let drag_id = {
            let st = self.state.borrow();
            if st.drag_timer_armed {
                Some(st.id)
            } else {
                None
            }
        };
        if let Some(id) = drag_id {
            widgets::step_native_drag_on_main_thread(ctx.hwnd, id);
        }
    }

    fn on_dpi_changed(&mut self, _dpi: DpiScale, _ctx: &mut WindowCtx<'_>) {
        let id = self.state.borrow().id;
        widgets::on_native_dpi_changed(id);
    }

    fn on_timer(&mut self, timer_id: usize, ctx: &mut WindowCtx<'_>) {
        if timer_id == NOTES_FIELD_TIMER_ID {
            // The field popup changed focus, emptiness or hint: repaint, resize for the hint line
            // and show/hide/re-pin the popup.
            unsafe {
                let _ = KillTimer(ctx.hwnd, NOTES_FIELD_TIMER_ID);
            }
            let (height_change, field) = {
                let st = self.state.borrow();
                let h = st.content.logical_size().height;
                let change = ((h - ctx.logical_size.height).abs() > 0.01).then_some(h);
                (change, st.notes_field())
            };
            if let Some(h) = height_change {
                report_layout(
                    WidgetId::Notes,
                    h,
                    true,
                );
            } else {
                ctx.request_redraw();
            }
            if let Some((field, rect, show)) = field {
                field.place_over_card(rect, show);
            }
            return;
        }
        if timer_id == CLOCK_MINUTE_TIMER_ID {
            let mut st = self.state.borrow_mut();
            if st.paused_for_fullscreen {
                st.sync_clock_timer(ctx.hwnd);
                return;
            }
            let changed = st.refresh_clock_now();
            st.sync_clock_timer(ctx.hwnd);
            if changed {
                ctx.request_redraw();
            }
            return;
        }
        if timer_id == NATIVE_DRAG_TIMER_ID {
            let id = self.state.borrow().id;
            widgets::step_native_drag_on_main_thread(ctx.hwnd, id);
            return;
        }
        if timer_id == NOW_PLAYING_GRACE_TIMER_ID {
            let now_ms = monotonic_now_ms();
            let (visibility_change, needs_redraw) = {
                let mut st = self.state.borrow_mut();
                unsafe {
                    let _ = KillTimer(ctx.hwnd, NOW_PLAYING_GRACE_TIMER_ID);
                }
                st.grace_timer_armed = false;
                apply_now_playing_update(&mut st, None, ctx.hwnd, now_ms)
            };
            if visibility_change == Some(false) {
                unsafe {
                    let _ = ShowWindow(ctx.hwnd, SW_HIDE);
                }
            }
            if let Some(vis) = visibility_change {
                report_layout(
                    WidgetId::NowPlaying,
                    now_playing_card_height(),
                    vis,
                );
            } else if needs_redraw {
                ctx.request_redraw();
            }
            return;
        }
        if timer_id == NOW_PLAYING_PROGRESS_TIMER_ID {
            let now_ms = monotonic_now_ms();
            let mut st = self.state.borrow_mut();
            unsafe {
                let _ = KillTimer(ctx.hwnd, NOW_PLAYING_PROGRESS_TIMER_ID);
            }
            st.progress_timer_armed = false;
            st.sync_now_playing_timers(ctx.hwnd, now_ms);
            if st.content.is_visible() && !st.paused_for_fullscreen {
                ctx.request_redraw();
            }
        }
    }

    fn on_time_change(&mut self, ctx: &mut WindowCtx<'_>) {
        let mut st = self.state.borrow_mut();
        if st.id != WidgetId::Clock {
            return;
        }
        let changed = st.refresh_clock_now();
        st.sync_clock_timer(ctx.hwnd);
        if changed {
            if st.paused_for_fullscreen {
                st.dirty_while_paused = true;
            } else {
                ctx.request_redraw();
            }
        }
    }

    fn on_power_resume(&mut self, ctx: &mut WindowCtx<'_>) {
        let id = self.state.borrow().id;
        if id == WidgetId::Weather {
            crate::weather::on_system_resume();
            return;
        }
        if id == WidgetId::Pomodoro {
            let _ = crate::pomodoro::current_payload();
            return;
        }
        if id == WidgetId::NowPlaying {
            let now_ms = monotonic_now_ms();
            let mut st = self.state.borrow_mut();
            st.sync_now_playing_timers(ctx.hwnd, now_ms);
            if st.content.is_visible() {
                if st.paused_for_fullscreen {
                    st.dirty_while_paused = true;
                } else {
                    ctx.request_redraw();
                }
            }
            return;
        }
        if id == WidgetId::Clock {
            let mut st = self.state.borrow_mut();
            let changed = st.refresh_clock_now();
            st.sync_clock_timer(ctx.hwnd);
            if changed {
                if st.paused_for_fullscreen {
                    st.dirty_while_paused = true;
                } else {
                    ctx.request_redraw();
                }
            }
        }
    }

    fn on_destroy(&mut self, hwnd: HWND) {
        unsafe {
            let _ = KillTimer(hwnd, CLOCK_MINUTE_TIMER_ID);
            let _ = KillTimer(hwnd, NATIVE_DRAG_TIMER_ID);
            let _ = KillTimer(hwnd, NOW_PLAYING_GRACE_TIMER_ID);
            let _ = KillTimer(hwnd, NOW_PLAYING_PROGRESS_TIMER_ID);
            let _ = KillTimer(hwnd, NOTES_FIELD_TIMER_ID);
        }
        let id = {
            let mut st = self.state.borrow_mut();
            st.clock_timer_armed = false;
            st.drag_timer_armed = false;
            st.grace_timer_armed = false;
            st.progress_timer_armed = false;
            st.hovered_hit = None;
            st.id
        };
        let raw = hwnd.0 as isize;
        // Remove stale registry entry if destruction originated externally (e.g. Explorer restart).
        NATIVE_WIDGETS.with(|slot| {
            if let Ok(mut map) = slot.try_borrow_mut() {
                if map
                    .get(&id)
                    .is_some_and(|h| h.window.hwnd().0 as isize == raw)
                {
                    map.remove(&id);
                }
            }
        });
        widgets::on_native_window_destroyed(id, raw);
    }
}

/// Applies a media snapshot (or grace timer advance when `snapshot` is `None`) to a Now Playing
/// `NativeWidgetState`, syncing its grace & 1-second progress timers and returning
/// `(visibility_change, needs_redraw)`.
fn apply_now_playing_update(
    st: &mut NativeWidgetState,
    snapshot: Option<NativeMediaSnapshot>,
    hwnd: HWND,
    now_ms: u64,
) -> (Option<bool>, bool) {
    let NativeWidgetContent::NowPlaying {
        ref mut controller,
        ref mut visible,
    } = st.content
    else {
        return (None, false);
    };

    let prev_visible = *visible;
    let next_ctrl = match snapshot {
        Some(snap) => reduce_media_payload(
            (**controller).clone(),
            snap.payload,
            snap.cover_art_image,
            snap.art_included,
            now_ms,
            true,
        ),
        None => advance_island_timers((**controller).clone(), now_ms),
    };

    let mut resolved = next_ctrl;
    if resolved.pending_resync_revision.is_some() {
        let full = crate::media::current_native_snapshot();
        resolved = reduce_media_payload(
            resolved,
            full.payload,
            full.cover_art_image,
            true,
            now_ms,
            false,
        );
    }

    let next_visible = resolved.display_media.status != PlaybackState::Idle;
    **controller = resolved;
    *visible = next_visible;

    st.clear_stale_media_hover();
    st.sync_now_playing_timers(hwnd, now_ms);

    let visibility_change = if next_visible != prev_visible {
        Some(next_visible)
    } else {
        None
    };

    let needs_redraw = if !next_visible {
        st.dirty_while_paused = false;
        false
    } else if st.paused_for_fullscreen {
        st.dirty_while_paused = true;
        false
    } else {
        visibility_change.is_none()
    };

    (visibility_change, needs_redraw)
}

struct NativeWidgetHandle {
    window: LayeredWindow,
    state: Rc<RefCell<NativeWidgetState>>,
}

thread_local! {
    static NATIVE_WIDGETS: RefCell<HashMap<WidgetId, NativeWidgetHandle>> =
        RefCell::new(HashMap::new());
}

fn initial_content_for(id: WidgetId) -> NativeWidgetContent {
    match id {
        WidgetId::Clock => {
            let st = current_local_time();
            NativeWidgetContent::Clock {
                time: format_widget_clock_time(&st),
                date: format_widget_date(&st),
            }
        }
        WidgetId::NowPlaying => {
            let now_ms = monotonic_now_ms();
            let snap = crate::media::current_native_snapshot();
            let controller = reduce_media_payload(
                create_initial_island_state(now_ms),
                snap.payload,
                snap.cover_art_image,
                true,
                now_ms,
                false,
            );
            let visible = controller.display_media.status != PlaybackState::Idle;
            NativeWidgetContent::NowPlaying {
                controller: Box::new(controller),
                visible,
            }
        }
        WidgetId::System => NativeWidgetContent::System(crate::system_stats::current_payload()),
        WidgetId::Batteries => NativeWidgetContent::Batteries(crate::batteries::current_payload()),
        WidgetId::Pomodoro => NativeWidgetContent::Pomodoro(crate::pomodoro::current_payload()),
        WidgetId::Weather => NativeWidgetContent::Weather(crate::weather::current_payload()),
        WidgetId::Notes => {
            let mut notes = NotesCardState::new(crate::notes::current_payload());
            notes.set_size(Some(notes_size_dip()));
            NativeWidgetContent::Notes(Box::new(notes))
        }
    }
}

/// Computes the current logical `(width, height)` for a native widget from its live backend state.
/// This is the on-screen size: the card's 100% size times its Edit Widgets scale step.
pub fn current_logical_size_for(id: WidgetId) -> (f64, f64) {
    let sz = initial_content_for(id).logical_size();
    let s = widgets::card_scale(id);
    (sz.width as f64 * s, sz.height as f64 * s)
}

/// Creates and pins a native layered desktop widget window on the main UI thread.
/// Returns `(hwnd, effective_owner, logical_w, logical_h, initial_visible)` on success.
pub fn create_native_widget_on_main_thread(
    id: WidgetId,
    host_hwnd: HWND,
    rect: RECT,
    dpi: u32,
    cfg: &MarginConfig,
    paused_for_fullscreen: bool,
) -> Option<(HWND, isize, f64, f64, bool)> {
    let theme = Theme::from_config(cfg).warm();
    let gfx = shared_graphics()?;

    // Destroy any stale native instance for this widget outside the borrow.
    destroy_native_widget_on_main_thread(id);

    let content = initial_content_for(id);
    let logical_size = content.logical_size();
    let initial_visible = content.is_visible();
    let s = widgets::card_scale(id);
    let (logical_w, logical_h) = (logical_size.width as f64 * s, logical_size.height as f64 * s);

    let state = Rc::new(RefCell::new(NativeWidgetState {
        id,
        theme,
        locked: !crate::edit_mode::is_active(),
        paused_for_fullscreen,
        dirty_while_paused: false,
        hovered_hit: None,
        clock_timer_armed: false,
        drag_timer_armed: false,
        grace_timer_armed: false,
        progress_timer_armed: false,
        content,
    }));

    let win_cfg = WindowConfig {
        title: id.title().to_string(),
        mode: WindowMode::DesktopPinned,
        position_px: POINT {
            x: rect.left,
            y: rect.top,
        },
        logical_size,
        dpi: scaled_dpi(dpi, s),
        visible: initial_visible,
    };

    let window = match LayeredWindow::create(
        gfx,
        win_cfg,
        NativeWidgetHandler {
            state: state.clone(),
        },
    ) {
        Ok(w) => w,
        Err(e) => {
            logger::error(format!(
                "ui::widgets: LayeredWindow::create failed for '{}': {e}",
                id.key()
            ));
            return None;
        }
    };

    let hwnd = window.hwnd();
    widgets::bind_owner_on_main_thread(hwnd, host_hwnd);
    let effective_owner = widgets::current_owner_raw(hwnd);

    match id {
        WidgetId::Clock => state.borrow_mut().sync_clock_timer(hwnd),
        WidgetId::NowPlaying => {
            let now_ms = monotonic_now_ms();
            state.borrow_mut().sync_now_playing_timers(hwnd, now_ms);
        }
        WidgetId::Notes => {
            let field = NotesFieldHost::create(
                hwnd,
                &theme,
                dpi,
                Box::new(|text| crate::notes::add_item(text).map(|_| ())),
            );
            if field.is_none() {
                logger::warn("ui::widgets: Notes field could not be created; the card is read-only");
            }
            if let NativeWidgetContent::Notes(ref mut notes) = state.borrow_mut().content {
                notes.field = field;
            }
        }
        _ => {}
    }

    NATIVE_WIDGETS.with(|slot| {
        slot.borrow_mut()
            .insert(id, NativeWidgetHandle { window, state });
    });

    Some((hwnd, effective_owner, logical_w, logical_h, initial_visible))
}

/// Destroys a single native widget window on the main UI thread (outside any `RefCell` borrow).
pub fn destroy_native_widget_on_main_thread(id: WidgetId) {
    let removed = NATIVE_WIDGETS.with(|slot| slot.borrow_mut().remove(&id));
    if let Some(handle) = removed {
        let hwnd = handle.window.hwnd();
        unsafe {
            let _ = KillTimer(hwnd, CLOCK_MINUTE_TIMER_ID);
            let _ = KillTimer(hwnd, NATIVE_DRAG_TIMER_ID);
            let _ = KillTimer(hwnd, NOW_PLAYING_GRACE_TIMER_ID);
            let _ = KillTimer(hwnd, NOW_PLAYING_PROGRESS_TIMER_ID);
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        drop(handle);
    }
}

/// Destroys all live native widget windows on the main UI thread (called on app exit).
pub fn destroy_all_native_widgets() {
    let drained: Vec<(WidgetId, NativeWidgetHandle)> =
        NATIVE_WIDGETS.with(|slot| slot.borrow_mut().drain().collect());
    for (_, handle) in drained {
        let hwnd = handle.window.hwnd();
        unsafe {
            let _ = KillTimer(hwnd, CLOCK_MINUTE_TIMER_ID);
            let _ = KillTimer(hwnd, NATIVE_DRAG_TIMER_ID);
            let _ = KillTimer(hwnd, NOW_PLAYING_GRACE_TIMER_ID);
            let _ = KillTimer(hwnd, NOW_PLAYING_PROGRESS_TIMER_ID);
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        drop(handle);
    }
}

/// Moves and/or resizes a native widget window to `(rect, logical_w, logical_h, dpi)`.
/// When only position changed on the same DPI, moves via `SetWindowPos` with zero redraw.
/// When size, DPI, or `force_redraw` changed, re-renders crisply at `dpi` and commits atomically.
pub fn sync_native_widget_bounds_on_main_thread(
    id: WidgetId,
    rect: RECT,
    logical_w: f64,
    logical_h: f64,
    dpi: u32,
    show: bool,
    force_redraw: bool,
) -> bool {
    let (synced, field) = NATIVE_WIDGETS.with(|slot| {
        let map = slot.borrow();
        let Some(handle) = map.get(&id) else {
            return (false, None);
        };
        let pos = POINT {
            x: rect.left,
            y: rect.top,
        };
        // A scaled card paints at its 100% size into a window with a raised DPI.
        let s = widgets::card_scale(id);
        if let NativeWidgetContent::Notes(ref mut notes) = handle.state.borrow_mut().content {
            notes.set_size(Some(notes_size_dip()));
        }
        let size = Size::new((logical_w / s) as f32, (logical_h / s) as f32);
        handle.window.sync_bounds_dip(pos, size, scaled_dpi(dpi, s), force_redraw);
        if show {
            unsafe {
                let _ = SetWindowPos(
                    handle.window.hwnd(),
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
        let field = handle.state.borrow().notes_field();
        (true, field)
    });
    // The Notes field popup follows the card on move, resize, DPI change and show.
    if let Some((field, rect, show)) = field {
        field.place_over_card(rect, show);
    }
    synced
}

/// Arms or disarms the 10ms drag timer strictly while a native widget is being dragged.
pub fn set_native_drag_timer_on_main_thread(id: WidgetId, active: bool, interval_ms: u32) {
    let found = NATIVE_WIDGETS.with(|slot| {
        let map = slot.borrow();
        let Some(handle) = map.get(&id) else {
            return false;
        };
        let hwnd = handle.window.hwnd();
        let mut st = handle.state.borrow_mut();
        if active {
            if unsafe { SetTimer(hwnd, NATIVE_DRAG_TIMER_ID, interval_ms, None) } != 0 {
                st.drag_timer_armed = true;
            }
        } else if st.drag_timer_armed {
            unsafe {
                let _ = KillTimer(hwnd, NATIVE_DRAG_TIMER_ID);
            }
            st.drag_timer_armed = false;
        }
        true
    });
    // Outside the borrows: the WM_CAPTURECHANGED this sends reads the widget state.
    if found && !active {
        unsafe {
            let _ = ReleaseCapture();
        }
    }
}

fn scaled_dpi(dpi: u32, scale: f64) -> u32 {
    (dpi as f64 * scale).round() as u32
}

/// The Notes card size in DIPs, including the default when it has not been resized.
fn notes_size_dip() -> Size {
    let (w, h) = widgets::notes_size().unwrap_or_else(|| WidgetId::Notes.default_logical_size());
    Size::new(w as f32, h as f32)
}

/// Reports a card's on-screen logical size (its 100% size times its scale step) to the widget
/// manager, which places and resizes the window.
fn report_layout(id: WidgetId, base_h: f32, visible: bool) {
    let s = widgets::card_scale(id);
    let base_w = if id == WidgetId::Notes {
        notes_size_dip().width
    } else {
        id.default_logical_size().0 as f32
    };
    widgets::update_widget_layout(
        id,
        base_w as f64 * s,
        base_h as f64 * s,
        CARD_RADIUS as f64 * s,
        visible,
    );
}

/// Re-reports every live card's size, after the saved sizes changed in config.toml.
fn report_all_layouts() {
    let sizes: Vec<(WidgetId, f32, bool)> = NATIVE_WIDGETS.with(|slot| {
        slot.borrow()
            .iter()
            .map(|(&id, handle)| {
                let mut st = handle.state.borrow_mut();
                if let NativeWidgetContent::Notes(ref mut notes) = st.content {
                    notes.set_size(Some(notes_size_dip()));
                }
                (id, st.content.logical_size().height, st.content.is_visible())
            })
            .collect()
    });
    for (id, h, visible) in sizes {
        report_layout(id, h, visible);
    }
}

/// Turns Edit Widgets mode on or off for every live card: dashed border, resize handle and a
/// card-wide drag region while editing; locked hit regions (controls only) otherwise.
pub fn set_edit_mode_on_main_thread(on: bool) {
    NATIVE_WIDGETS.with(|slot| {
        for handle in slot.borrow().values() {
            let redraw = {
                let mut st = handle.state.borrow_mut();
                st.locked = !on;
                if st.paused_for_fullscreen {
                    st.dirty_while_paused = true;
                    false
                } else {
                    st.content.is_visible()
                }
            };
            if redraw {
                handle.window.request_redraw();
            }
        }
    });
}

/// Edit Widgets mode decoration: a dashed accent border and a two-line grip in the bottom-right
/// corner (inside the card radius). `size` is the card's unscaled size.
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

/// Applies hot-reloaded configuration (Ink material/mode and card sizes) to every live native
/// desktop widget on the main UI thread.
pub fn apply_config(payload: &ConfigPayload) {
    let theme = Theme::from_config(&payload.config).warm();
    if widgets::store_card_sizes(&payload.config.widgets) {
        report_all_layouts();
    }

    NATIVE_WIDGETS.with(|slot| {
        let map = slot.borrow();
        for handle in map.values() {
            let needs_redraw = {
                let mut st = handle.state.borrow_mut();
                let changed = st.theme != theme;
                if changed {
                    if st.theme != theme {
                        if let NativeWidgetContent::Notes(ref notes) = st.content {
                            if let Some(field) = notes.field.as_ref() {
                                field.shared.set_theme(&theme);
                            }
                        }
                    }
                    st.theme = theme;
                    if !st.content.is_visible() {
                        false
                    } else if st.paused_for_fullscreen {
                        st.dirty_while_paused = true;
                        false
                    } else {
                        true
                    }
                } else {
                    false
                }
            };
            if needs_redraw {
                handle.window.request_redraw();
            }
        }
    });
}

/// Pauses Clock minute ticks and Now Playing progress ticks, and defers redraws on native widgets
/// whose monitor is covered by a fullscreen app, flushing any pending update when fullscreen ends.
pub fn sync_fullscreen_paused_on_main_thread(paused_states: &[(WidgetId, bool)]) {
    let now_ms = monotonic_now_ms();
    NATIVE_WIDGETS.with(|slot| {
        let map = slot.borrow();
        for &(id, paused) in paused_states {
            let Some(handle) = map.get(&id) else {
                continue;
            };
            let hwnd = handle.window.hwnd();
            let needs_redraw = {
                let mut st = handle.state.borrow_mut();
                if st.paused_for_fullscreen == paused {
                    false
                } else {
                    st.paused_for_fullscreen = paused;
                    if id == WidgetId::Clock {
                        let clock_changed = if !paused {
                            st.refresh_clock_now()
                        } else {
                            false
                        };
                        st.sync_clock_timer(hwnd);
                        if !paused && (clock_changed || st.dirty_while_paused) {
                            st.dirty_while_paused = false;
                            true
                        } else {
                            false
                        }
                    } else if id == WidgetId::NowPlaying {
                        st.sync_now_playing_timers(hwnd, now_ms);
                        let is_playing = matches!(
                            &st.content,
                            NativeWidgetContent::NowPlaying { controller, visible: true }
                                if controller.display_media.status == PlaybackState::Playing
                        );
                        if !paused && st.content.is_visible() && (is_playing || st.dirty_while_paused)
                        {
                            st.dirty_while_paused = false;
                            true
                        } else {
                            false
                        }
                    } else if !paused && st.content.is_visible() && st.dirty_while_paused {
                        st.dirty_while_paused = false;
                        true
                    } else {
                        false
                    }
                }
            };
            if needs_redraw {
                handle.window.request_redraw();
            }
        }
    });
}

/// Pushes an updated media snapshot to the live native Now Playing widget on the main UI thread.
pub fn notify_media_updated(app: &AppHandle, snapshot: NativeMediaSnapshot) {
    let _ = app.run_on_main_thread(move || {
        let now_ms = monotonic_now_ms();
        let visibility_change = NATIVE_WIDGETS.with(|slot| {
            let map = slot.borrow();
            let handle = map.get(&WidgetId::NowPlaying)?;
            let hwnd = handle.window.hwnd();
            let (vis_change, needs_redraw) = {
                let mut st = handle.state.borrow_mut();
                apply_now_playing_update(&mut st, Some(snapshot), hwnd, now_ms)
            };
            if vis_change == Some(false) {
                handle.window.cancel_hover();
                handle.window.set_visible(false);
            } else if needs_redraw {
                handle.window.request_redraw();
            }
            vis_change
        });

        if let Some(visible) = visibility_change {
            report_layout(
                WidgetId::NowPlaying,
                now_playing_card_height(),
                visible,
            );
        }
    });
}

/// Pushes updated Focus timer (Pomodoro) state to the live native Pomodoro widget on the main UI thread.
pub fn notify_pomodoro_updated(app: &AppHandle, payload: PomodoroPayload) {
    let _ = app.run_on_main_thread(move || {
        NATIVE_WIDGETS.with(|slot| {
            let map = slot.borrow();
            let Some(handle) = map.get(&WidgetId::Pomodoro) else {
                return;
            };
            let needs_redraw = {
                let mut st = handle.state.borrow_mut();
                let changed = match &st.content {
                    NativeWidgetContent::Pomodoro(prev) => *prev != payload,
                    _ => true,
                };
                if !changed {
                    false
                } else {
                    st.content = NativeWidgetContent::Pomodoro(payload);
                    if st.paused_for_fullscreen {
                        st.dirty_while_paused = true;
                        false
                    } else {
                        true
                    }
                }
            };
            if needs_redraw {
                handle.window.request_redraw();
            }
        });
    });
}

/// Pushes updated CPU/RAM stats to the live native System widget on the main UI thread.
pub fn notify_system_stats_updated(app: &AppHandle, payload: SystemStatsPayload) {
    let _ = app.run_on_main_thread(move || {
        crate::rail::on_data_changed();
        NATIVE_WIDGETS.with(|slot| {
            let map = slot.borrow();
            let Some(handle) = map.get(&WidgetId::System) else {
                return;
            };
            let needs_redraw = {
                let mut st = handle.state.borrow_mut();
                let changed = match &st.content {
                    NativeWidgetContent::System(prev) => *prev != payload,
                    _ => true,
                };
                if !changed {
                    false
                } else {
                    st.content = NativeWidgetContent::System(payload);
                    if st.paused_for_fullscreen {
                        st.dirty_while_paused = true;
                        false
                    } else {
                        true
                    }
                }
            };
            if needs_redraw {
                handle.window.request_redraw();
            }
        });
    });
}

/// Pushes updated battery list to the live native Batteries widget on the main UI thread,
/// updating window height whenever row count changes (e.g. crossing 4 devices).
pub fn notify_batteries_updated(app: &AppHandle, payload: BatteriesPayload) {
    let _ = app.run_on_main_thread(move || {
        crate::rail::on_data_changed();
        let new_height_opt = NATIVE_WIDGETS.with(|slot| {
            let map = slot.borrow();
            let handle = map.get(&WidgetId::Batteries)?;
            let (needs_redraw, height_changed) = {
                let mut st = handle.state.borrow_mut();
                let changed = match &st.content {
                    NativeWidgetContent::Batteries(prev) => *prev != payload,
                    _ => true,
                };
                if !changed {
                    (false, None)
                } else {
                    let prev_h = st.content.logical_size().height;
                    st.content = NativeWidgetContent::Batteries(payload);
                    let next_h = st.content.logical_size().height;
                    let h_opt = if (prev_h - next_h).abs() > 0.01 {
                        Some(next_h)
                    } else {
                        None
                    };
                    if st.paused_for_fullscreen {
                        st.dirty_while_paused = true;
                        (false, h_opt)
                    } else {
                        (true, h_opt)
                    }
                }
            };
            if needs_redraw && height_changed.is_none() {
                handle.window.request_redraw();
            }
            height_changed
        });

        if let Some(new_h) = new_height_opt {
            report_layout(
                WidgetId::Batteries,
                new_h,
                true,
            );
        }
    });
}

/// Pushes updated weather state to the live native Weather widget on the main UI thread,
/// retaining the card bounds while the reading changes.
pub fn notify_weather_updated(app: &AppHandle, payload: WeatherPayload) {
    let _ = app.run_on_main_thread(move || {
        crate::rail::on_data_changed();
        let new_height_opt = NATIVE_WIDGETS.with(|slot| {
            let map = slot.borrow();
            let handle = map.get(&WidgetId::Weather)?;
            let (needs_redraw, height_changed) = {
                let mut st = handle.state.borrow_mut();
                let changed = match &st.content {
                    NativeWidgetContent::Weather(prev) => *prev != payload,
                    _ => true,
                };
                if !changed {
                    (false, None)
                } else {
                    let prev_h = st.content.logical_size().height;
                    st.content = NativeWidgetContent::Weather(payload);
                    let next_h = st.content.logical_size().height;
                    let h_opt = if (prev_h - next_h).abs() > 0.01 {
                        Some(next_h)
                    } else {
                        None
                    };
                    if st.paused_for_fullscreen {
                        st.dirty_while_paused = true;
                        (false, h_opt)
                    } else {
                        (true, h_opt)
                    }
                }
            };
            if needs_redraw && height_changed.is_none() {
                handle.window.request_redraw();
            }
            height_changed
        });

        if let Some(new_h) = new_height_opt {
            report_layout(
                WidgetId::Weather,
                new_h,
                true,
            );
        }
    });
}

/// Pushes an updated notes list to the live native Notes card on the main UI thread, resizing
/// the card when its row count (up to 6 visible rows) changes.
pub fn notify_notes_updated(app: &AppHandle, payload: NotesPayload) {
    let _ = app.run_on_main_thread(move || {
        let (height_change, field) = NATIVE_WIDGETS
            .with(|slot| {
                let map = slot.borrow();
                let handle = map.get(&WidgetId::Notes)?;
                let (needs_redraw, height_change, field) = {
                    let mut st = handle.state.borrow_mut();
                    let prev_h = st.content.logical_size().height;
                    let NativeWidgetContent::Notes(ref mut notes) = st.content else {
                        return None;
                    };
                    notes.set_payload(payload);
                    let next_h = st.content.logical_size().height;
                    let h = ((prev_h - next_h).abs() > 0.01).then_some(next_h);
                    st.hovered_hit = None;
                    let redraw = if st.paused_for_fullscreen {
                        st.dirty_while_paused = true;
                        false
                    } else {
                        true
                    };
                    (redraw, h, st.notes_field())
                };
                if needs_redraw && height_change.is_none() {
                    handle.window.request_redraw();
                }
                Some((height_change, field))
            })
            .unwrap_or((None, None));

        if let Some(h) = height_change {
            report_layout(
                WidgetId::Notes,
                h,
                true,
            );
        } else if let Some((field, rect, show)) = field {
            field.place_over_card(rect, show);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(format_widget_clock_time(&sample), "09:05");
        assert_eq!(format_widget_date(&sample), "Friday, 11 December");
        assert_eq!(
            ms_until_next_widget_minute(&sample),
            (60 - 12) * 1000 - 250 + 50
        );

        let sunday = sys_time((2026, 1, 0, 4), (0, 0, 59, 999));
        assert_eq!(format_widget_clock_time(&sunday), "00:00");
        assert_eq!(format_widget_date(&sunday), "Sunday, 4 January");
        assert_eq!(ms_until_next_widget_minute(&sunday), 51);

        let layout = layout_clock_card(Point::default());
        assert_eq!(layout.card, Rect::new(0.0, 0.0, 320.0, 136.0));
        assert_eq!(layout.time_rect.height, 72.0);
        assert_eq!(layout.dot_radius, 4.0);
        assert_eq!(layout.date_rect.y - layout.time_rect.bottom(), 8.0);
        assert!(layout.date_rect.x > layout.dot_center.x + layout.dot_radius);
        assert!(layout.date_rect.right() <= layout.card.right() - CONTENT_LEFT + 0.01);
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
        assert_eq!(layout.card, Rect::new(0.0, 0.0, 248.0, 106.0));
        assert_eq!(layout.cpu.track_rect.height, 3.0);
        assert_eq!(layout.ram.track_rect.height, 3.0);
        assert!(layout.ram.name_rect.y > layout.cpu.track_rect.bottom());
        assert!(layout.ram.track_rect.bottom() < layout.card.bottom());
    }

    #[test]
    fn batteries_ring_geometry_tone_thresholds_captions_and_wrapping_match_design_frozen() {
        // Ported from tests/widgets.test.mjs
        assert_eq!(BATTERY_RING_SIZE, 46.0);
        assert_eq!(BATTERY_RING_STROKE, 3.0);
        assert_eq!(BATTERY_RING_RADIUS, 21.5);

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

        // The first four devices fit on one row and additional devices wrap.
        let one_row = layout_batteries_card(Point::default(), 4);
        assert_eq!(one_row.card, Rect::new(0.0, 0.0, 264.0, 130.0));
        assert_eq!(one_row.cells.len(), 4);
        assert!(one_row.cells.iter().all(|c| c.row == 0));
        // Columns must never overlap and must stay inside card padding.
        for pair in one_row.cells.windows(2) {
            assert!(
                (pair[1].cell_rect.x - pair[0].cell_rect.right() - BATTERY_COL_GAP).abs() < 1e-4
            );
        }
        assert!(
            (one_row.cells[3].cell_rect.right() - (one_row.card.width - CONTENT_LEFT)).abs() < 1e-4
        );

        let two_rows = layout_batteries_card(Point::default(), 6);
        assert_eq!(two_rows.card.width, 264.0);
        assert_eq!(two_rows.card.height, 222.0);
        assert_eq!(two_rows.cells[4].row, 1);
        assert_eq!(two_rows.cells[4].column, 0);
        assert_eq!(two_rows.cells[5].row, 1);
        assert_eq!(two_rows.cells[5].column, 1);
        assert!(
            (two_rows.cells[4].cell_rect.y - two_rows.cells[0].cell_rect.bottom() - BATTERY_ROW_GAP)
                .abs()
                < 1e-4
        );
    }

    #[test]
    fn weather_formatting_states_aria_labels_and_heights_match_spec() {
        // Ported from tests/widgets.test.mjs
        assert_eq!(WEATHER_ICON_SIZE, 40.0);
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
        let no_city_layout = layout_weather_card(Point::default(), &no_city);
        assert_eq!(no_city_layout.card.height, 142.0);
        assert!(matches!(
            no_city_layout.variant,
            WeatherCardVariant::NoCity { .. }
        ));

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
        let unavail_layout = layout_weather_card(Point::default(), &unavail);
        assert_eq!(unavail_layout.card.height, 142.0);
        assert!(matches!(
            unavail_layout.variant,
            WeatherCardVariant::Unavailable {
                city_rect: Some(_),
                ..
            }
        ));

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
        let loading_layout = layout_weather_card(Point::default(), &loading);
        assert_eq!(loading_layout.card.height, 142.0);
        assert!(matches!(
            loading_layout.variant,
            WeatherCardVariant::Loading {
                city_rect: Some(_),
                ..
            }
        ));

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
            }),
        };
        assert_eq!(
            format_weather_aria_label(&ready_offline),
            "Ho Chi Minh City: 31°C, Partly cloudy, H 34° · L 26°, Offline · 14:30"
        );
        let ready_layout = layout_weather_card(Point::default(), &ready_offline);
        assert_eq!(ready_layout.card.height, 142.0);
        assert!(matches!(
            ready_layout.variant,
            WeatherCardVariant::Ready {
                footer_rect: Some(_),
                ..
            }
        ));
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

        // Layout dimensions match DESIGN_FROZEN (320px wide, 64px art, 44x36 controls).
        let layout = layout_now_playing_card(Point::default());
        assert_eq!(layout.card, Rect::new(0.0, 0.0, 320.0, 180.0));
        assert_eq!(layout.art_rect.width, 64.0);
        assert_eq!(layout.art_rect.height, 64.0);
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
