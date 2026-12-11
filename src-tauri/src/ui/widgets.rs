//! Native Direct2D + DirectWrite desktop widget cards (Clock, Weather, System, Batteries).
//!
//! All live `LayeredWindow` instances live strictly on the main UI thread (`thread_local!`),
//! so no cross-thread mutex is ever held across Win32 calls or main-thread dispatches.
//! Positioning, multi-monitor clamping, snapping, drag physics, desktop-shell ownership, and
//! config persistence stay centralized in `crate::widgets`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use tauri::AppHandle;
use windows::core::Result;
use windows::Win32::Foundation::{HWND, POINT, RECT, SYSTEMTIME};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, SetTimer, SetWindowPos, ShowWindow, HWND_BOTTOM, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE,
};

use crate::bar::{current_local_time, ms_until_next_clock_tick};
use crate::batteries::{BatteriesPayload, BatteryDeviceKind, BatteryEntry};
use crate::config::{ConfigPayload, MarginConfig, WeatherUnits};
use crate::logger;
use crate::system_stats::SystemStatsPayload;
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::surface::shared_graphics;
use crate::ui::tokens::{radii, spacing, Theme, TypeStyle};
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
pub const BATTERY_RING_SIZE: f32 = spacing::BATTERY_RING_SIZE; // 56px
pub const BATTERY_RING_STROKE: f32 = spacing::BATTERY_RING_STROKE; // 5px
pub const BATTERY_RING_RADIUS: f32 = (BATTERY_RING_SIZE - BATTERY_RING_STROKE) * 0.5; // 25.5px
pub const BATTERY_WARN_THRESHOLD: u8 = 20;
pub const BATTERY_ICON_SIZE: f32 = 18.0;
pub const BATTERY_BOLT_SIZE: f32 = 10.0;
pub const BATTERY_CELL_HEIGHT: f32 = 92.0; // 56 ring + 6 gap + 14 name + 2 gap + 14 pct

pub const WEATHER_ICON_SIZE: f32 = spacing::WEATHER_ICON_SIZE; // 40px

const CLOCK_MINUTE_TIMER_ID: usize = 6301;
const NATIVE_DRAG_TIMER_ID: usize = 6302;
const HIT_WIDGET_CARD: u32 = 1;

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
        return "Weather: Set a city in config.toml".to_string();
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
    pub label_rect: Rect,
    pub cpu: SystemRowLayout,
    pub ram: SystemRowLayout,
}

pub const fn system_card_height() -> f32 {
    // 19 top + 16 label + 12 gap + (16 + 6 + 3) cpu + 12 gap + (16 + 6 + 3) ram + 19 bottom = 128
    128.0
}

pub fn layout_system_card(origin: Point) -> SystemCardLayout {
    let x = origin.x + CONTENT_LEFT;
    let y = origin.y + CONTENT_TOP;
    let label_rect = Rect::new(x, y, CONTENT_WIDTH, 16.0);

    let make_row = |row_y: f32| SystemRowLayout {
        name_rect: Rect::new(x, row_y, 64.0, 16.0),
        val_rect: Rect::new(x + 64.0, row_y, CONTENT_WIDTH - 64.0, 16.0),
        track_rect: Rect::new(x, row_y + 16.0 + 6.0, CONTENT_WIDTH, spacing::PROGRESS_HEIGHT),
    };

    let cpu_y = label_rect.bottom() + 12.0;
    let cpu = make_row(cpu_y);
    let ram_y = cpu.track_rect.bottom() + 12.0;
    let ram = make_row(ram_y);

    SystemCardLayout {
        card: Rect::new(origin.x, origin.y, CARD_WIDTH, system_card_height()),
        label_rect,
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
    CONTENT_TOP
        + 16.0
        + 12.0
        + (rows as f32) * BATTERY_CELL_HEIGHT
        + (rows.saturating_sub(1) as f32) * BATTERY_ROW_GAP
        + CONTENT_TOP
}

pub fn layout_batteries_card(origin: Point, device_count: usize) -> BatteriesCardLayout {
    let count = device_count.max(1);
    let x0 = origin.x + CONTENT_LEFT;
    let y0 = origin.y + CONTENT_TOP;
    let label_rect = Rect::new(x0, y0, CONTENT_WIDTH, 16.0);
    let grid_y = label_rect.bottom() + 12.0;
    let col_w = (CONTENT_WIDTH - BATTERY_COL_GAP * (BATTERY_COLUMNS as f32 - 1.0))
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
        card: Rect::new(origin.x, origin.y, CARD_WIDTH, batteries_card_height(count)),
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

pub fn weather_card_height(payload: &WeatherPayload) -> f32 {
    layout_weather_card(Point::default(), payload).card.height
}

pub fn layout_weather_card(origin: Point, payload: &WeatherPayload) -> WeatherCardLayout {
    let x = origin.x + CONTENT_LEFT;
    let y = origin.y + CONTENT_TOP;

    if payload.status == WeatherStatus::NoCity {
        let message_rect = Rect::new(x, y, CONTENT_WIDTH, 17.0);
        let height = (message_rect.bottom() - origin.y) + CONTENT_TOP;
        return WeatherCardLayout {
            card: Rect::new(origin.x, origin.y, CARD_WIDTH, height),
            variant: WeatherCardVariant::NoCity { message_rect },
        };
    }

    if let Some(ref reading) = payload.reading {
        let city_rect = Rect::new(x, y, CONTENT_WIDTH, 16.0);
        let main_rect = Rect::new(x, city_rect.bottom() + 6.0, CONTENT_WIDTH, 48.0);
        let condition_rect = Rect::new(x, main_rect.bottom() + 6.0, CONTENT_WIDTH, 19.0);
        let has_hilo = format_high_low(reading.high, reading.low).is_some();
        let has_offline = payload.offline && format_offline_time(Some(&reading.updated_at)).is_some();
        let footer_rect = if has_hilo || has_offline {
            Some(Rect::new(x, condition_rect.bottom() + 6.0, CONTENT_WIDTH, 15.0))
        } else {
            None
        };
        let content_bottom = footer_rect.map_or(condition_rect.bottom(), |r| r.bottom());
        let height = (content_bottom - origin.y) + CONTENT_TOP;
        return WeatherCardLayout {
            card: Rect::new(origin.x, origin.y, CARD_WIDTH, height),
            variant: WeatherCardVariant::Ready {
                city_rect,
                main_rect,
                condition_rect,
                footer_rect,
            },
        };
    }

    let has_city = payload
        .configured_city
        .as_deref()
        .is_some_and(|s| !s.is_empty());

    if payload.status == WeatherStatus::Unavailable {
        let (city_rect, msg_y) = if has_city {
            let cr = Rect::new(x, y, CONTENT_WIDTH, 16.0);
            (Some(cr), cr.bottom() + 8.0)
        } else {
            (None, y)
        };
        let message_rect = Rect::new(x, msg_y, CONTENT_WIDTH, 17.0);
        let height = (message_rect.bottom() - origin.y) + CONTENT_TOP;
        return WeatherCardLayout {
            card: Rect::new(origin.x, origin.y, CARD_WIDTH, height),
            variant: WeatherCardVariant::Unavailable {
                city_rect,
                message_rect,
            },
        };
    }

    // Loading state (default fallback matching WeatherWidgetView)
    let (city_rect, temp_y) = if has_city {
        let cr = Rect::new(x, y, CONTENT_WIDTH, 16.0);
        (Some(cr), cr.bottom() + 6.0)
    } else {
        (None, y)
    };
    let temp_rect = Rect::new(x, temp_y, CONTENT_WIDTH, 48.0);
    let height = (temp_rect.bottom() - origin.y) + CONTENT_TOP;
    WeatherCardLayout {
        card: Rect::new(origin.x, origin.y, CARD_WIDTH, height),
        variant: WeatherCardVariant::Loading {
            city_rect,
            temp_rect,
        },
    }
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
    painter.draw_text(
        "System",
        layout.label_rect,
        theme.text.widget_label,
        pal.text_muted,
        TextOptions::single_line(),
    )?;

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
            painter.draw_text(
                "Set a city in config.toml",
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
                let temp_opts = TextOptions {
                    exact_line_height: true,
                    ..TextOptions::default()
                };
                let max_temp_w = (main_rect.width - 14.0 - WEATHER_ICON_SIZE).max(40.0);
                let (measured_w, _) = painter
                    .measure_text(
                        &temp_text,
                        theme.text.widget_display_num,
                        temp_opts,
                        max_temp_w,
                        main_rect.height,
                    )
                    .unwrap_or((80.0, 48.0));
                let temp_w = measured_w.ceil().min(max_temp_w);
                painter.draw_text(
                    &temp_text,
                    Rect::new(main_rect.x, main_rect.y, temp_w + 2.0, main_rect.height),
                    theme.text.widget_display_num,
                    pal.ink,
                    temp_opts,
                )?;

                let icon_rect = Rect::new(
                    main_rect.x + temp_w + 14.0,
                    main_rect.y + (main_rect.height - WEATHER_ICON_SIZE) * 0.5,
                    WEATHER_ICON_SIZE,
                    WEATHER_ICON_SIZE,
                );
                painter.draw_icon(weather_icon_glyph(reading.icon), icon_rect, pal.ink)?;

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

// ---------------------------------------------------------------------------
// Live native widget window host (main thread only; zero idle CPU)
// ---------------------------------------------------------------------------

enum NativeWidgetContent {
    Clock { time: String, date: String },
    System(SystemStatsPayload),
    Batteries(BatteriesPayload),
    Weather(WeatherPayload),
}

impl NativeWidgetContent {
    fn logical_size(&self) -> Size {
        let h = match self {
            Self::Clock { .. } => clock_card_height(),
            Self::System(_) => system_card_height(),
            Self::Batteries(p) => batteries_card_height(p.devices.len()),
            Self::Weather(p) => weather_card_height(p),
        };
        Size::new(CARD_WIDTH, h)
    }
}

struct NativeWidgetState {
    id: WidgetId,
    theme: Theme,
    locked: bool,
    paused_for_fullscreen: bool,
    dirty_while_paused: bool,
    clock_timer_armed: bool,
    drag_timer_armed: bool,
    content: NativeWidgetContent,
}

impl NativeWidgetState {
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

impl WindowHandler for NativeWidgetHandler {
    fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        hits: &mut HitMap,
        _ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        let st = self.state.borrow();
        let size = match &st.content {
            NativeWidgetContent::Clock { time, date } => {
                paint_clock_card(painter, &st.theme, Point::default(), time, date)?
            }
            NativeWidgetContent::System(stats) => {
                paint_system_card(painter, &st.theme, Point::default(), stats)?
            }
            NativeWidgetContent::Batteries(payload) => {
                paint_batteries_card(painter, &st.theme, Point::default(), payload)?
            }
            NativeWidgetContent::Weather(payload) => {
                paint_weather_card(painter, &st.theme, Point::default(), payload)?
            }
        };

        // Unlocked read-only cards accept drag strictly inside the rounded card shape
        // (transparent corners pass through). Locked cards leave `hits` empty so all clicks
        // pass straight through to the desktop.
        if !st.locked {
            hits.push_rounded(
                HIT_WIDGET_CARD,
                Rect::from_size(size.width, size.height),
                CARD_RADIUS,
                CursorKind::Move,
            );
        }
        Ok(())
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        let (id, locked) = {
            let st = self.state.borrow();
            (st.id, st.locked)
        };
        match event {
            PointerEvent::MouseDown {
                id: HIT_WIDGET_CARD,
                pos,
            } if !locked => {
                widgets::start_native_drag_on_main_thread(id, pos.x as f64, pos.y as f64);
            }
            PointerEvent::MouseUp { .. } => {
                widgets::step_native_drag_on_main_thread(ctx.hwnd, id);
            }
            _ => {}
        }
    }

    fn on_capture_changed(&mut self, ctx: &mut WindowCtx<'_>) {
        let id = self.state.borrow().id;
        widgets::step_native_drag_on_main_thread(ctx.hwnd, id);
    }

    fn on_dpi_changed(&mut self, _dpi: DpiScale, _ctx: &mut WindowCtx<'_>) {
        let id = self.state.borrow().id;
        widgets::on_native_dpi_changed(id);
    }

    fn on_timer(&mut self, timer_id: usize, ctx: &mut WindowCtx<'_>) {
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
        }
        let id = {
            let mut st = self.state.borrow_mut();
            st.clock_timer_armed = false;
            st.drag_timer_armed = false;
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
        WidgetId::System => NativeWidgetContent::System(crate::system_stats::current_payload()),
        WidgetId::Batteries => NativeWidgetContent::Batteries(crate::batteries::current_payload()),
        WidgetId::Weather => NativeWidgetContent::Weather(crate::weather::current_payload()),
        _ => unreachable!("non-native widget id passed to native widget host"),
    }
}

/// Computes the current logical `(width, height)` for a native widget from its live backend state.
pub fn current_logical_size_for(id: WidgetId) -> (f64, f64) {
    let sz = initial_content_for(id).logical_size();
    (sz.width as f64, sz.height as f64)
}

/// Creates and pins a native layered desktop widget window on the main UI thread.
/// Returns `(hwnd, effective_owner, logical_w, logical_h)` on success.
pub fn create_native_widget_on_main_thread(
    id: WidgetId,
    host_hwnd: HWND,
    rect: RECT,
    dpi: u32,
    cfg: &MarginConfig,
    paused_for_fullscreen: bool,
) -> Option<(HWND, isize, f64, f64)> {
    debug_assert!(id.is_native());
    let gfx = shared_graphics()?;

    // Destroy any stale native instance for this widget outside the borrow.
    destroy_native_widget_on_main_thread(id);

    let content = initial_content_for(id);
    let logical_size = content.logical_size();
    let theme = Theme::from_config(cfg);

    let state = Rc::new(RefCell::new(NativeWidgetState {
        id,
        theme,
        locked: cfg.widgets.locked,
        paused_for_fullscreen,
        dirty_while_paused: false,
        clock_timer_armed: false,
        drag_timer_armed: false,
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
        dpi,
        visible: true,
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

    if id == WidgetId::Clock {
        state.borrow_mut().sync_clock_timer(hwnd);
    }

    NATIVE_WIDGETS.with(|slot| {
        slot.borrow_mut()
            .insert(id, NativeWidgetHandle { window, state });
    });

    Some((
        hwnd,
        effective_owner,
        logical_size.width as f64,
        logical_size.height as f64,
    ))
}

/// Destroys a single native widget window on the main UI thread (outside any `RefCell` borrow).
pub fn destroy_native_widget_on_main_thread(id: WidgetId) {
    let removed = NATIVE_WIDGETS.with(|slot| slot.borrow_mut().remove(&id));
    if let Some(handle) = removed {
        let hwnd = handle.window.hwnd();
        unsafe {
            let _ = KillTimer(hwnd, CLOCK_MINUTE_TIMER_ID);
            let _ = KillTimer(hwnd, NATIVE_DRAG_TIMER_ID);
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
    NATIVE_WIDGETS.with(|slot| {
        let map = slot.borrow();
        let Some(handle) = map.get(&id) else {
            return false;
        };
        let pos = POINT {
            x: rect.left,
            y: rect.top,
        };
        let size = Size::new(logical_w as f32, logical_h as f32);
        handle.window.sync_bounds_dip(pos, size, dpi, force_redraw);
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
        true
    })
}

/// Arms or disarms the 10ms drag timer strictly while a native widget is being dragged.
pub fn set_native_drag_timer_on_main_thread(id: WidgetId, active: bool, interval_ms: u32) {
    NATIVE_WIDGETS.with(|slot| {
        let map = slot.borrow();
        let Some(handle) = map.get(&id) else {
            return;
        };
        let hwnd = handle.window.hwnd();
        let mut st = handle.state.borrow_mut();
        if active {
            if unsafe { SetTimer(hwnd, NATIVE_DRAG_TIMER_ID, interval_ms, None) } != 0 {
                st.drag_timer_armed = true;
            }
        } else {
            if st.drag_timer_armed {
                unsafe {
                    let _ = KillTimer(hwnd, NATIVE_DRAG_TIMER_ID);
                }
                st.drag_timer_armed = false;
            }
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    });
}

/// Applies hot-reloaded configuration (Ink material/mode and widget lock state) to every live
/// native desktop widget on the main UI thread.
pub fn apply_config(payload: &ConfigPayload) {
    let theme = Theme::from_config(&payload.config);
    let locked = payload.config.widgets.locked;

    NATIVE_WIDGETS.with(|slot| {
        let map = slot.borrow();
        for handle in map.values() {
            let needs_redraw = {
                let mut st = handle.state.borrow_mut();
                let changed = st.theme != theme || st.locked != locked;
                if changed {
                    st.theme = theme;
                    st.locked = locked;
                    if st.paused_for_fullscreen {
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

/// Pauses Clock minute ticks and defers redraws on native widgets whose monitor is covered by a
/// fullscreen app, flushing any pending update immediately when fullscreen ends.
pub fn sync_fullscreen_paused_on_main_thread(paused_states: &[(WidgetId, bool)]) {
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
                    } else if !paused && st.dirty_while_paused {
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

/// Pushes updated CPU/RAM stats to the live native System widget on the main UI thread.
pub fn notify_system_stats_updated(app: &AppHandle, payload: SystemStatsPayload) {
    let _ = app.run_on_main_thread(move || {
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
            widgets::update_widget_layout(
                WidgetId::Batteries,
                CARD_WIDTH as f64,
                new_h as f64,
                CARD_RADIUS as f64,
                true,
            );
        }
    });
}

/// Pushes updated weather state to the live native Weather widget on the main UI thread,
/// updating window height whenever state transitions change card height.
pub fn notify_weather_updated(app: &AppHandle, payload: WeatherPayload) {
    let _ = app.run_on_main_thread(move || {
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
            widgets::update_widget_layout(
                WidgetId::Weather,
                CARD_WIDTH as f64,
                new_h as f64,
                CARD_RADIUS as f64,
                true,
            );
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
        assert_eq!(layout.card, Rect::new(0.0, 0.0, 320.0, 128.0));
        assert_eq!(layout.cpu.track_rect.height, 3.0);
        assert_eq!(layout.ram.track_rect.height, 3.0);
        assert!(layout.ram.name_rect.y > layout.cpu.track_rect.bottom());
        assert!(layout.ram.track_rect.bottom() < layout.card.bottom());
    }

    #[test]
    fn batteries_ring_geometry_tone_thresholds_captions_and_wrapping_match_design_frozen() {
        // Ported from tests/widgets.test.mjs
        assert_eq!(BATTERY_RING_SIZE, 56.0);
        assert_eq!(BATTERY_RING_STROKE, 5.0);
        assert_eq!(BATTERY_RING_RADIUS, 25.5);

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

        // 1..=4 devices fit on 1 row (158px); 5..=8 devices wrap cleanly to 2 rows (264px).
        let one_row = layout_batteries_card(Point::default(), 4);
        assert_eq!(one_row.card, Rect::new(0.0, 0.0, 320.0, 158.0));
        assert_eq!(one_row.cells.len(), 4);
        assert!(one_row.cells.iter().all(|c| c.row == 0));
        // Columns must never overlap and must stay inside card padding.
        for pair in one_row.cells.windows(2) {
            assert!(
                (pair[1].cell_rect.x - pair[0].cell_rect.right() - BATTERY_COL_GAP).abs() < 1e-4
            );
        }
        assert!((one_row.cells[3].cell_rect.right() - (CARD_WIDTH - CONTENT_LEFT)).abs() < 1e-4);

        let two_rows = layout_batteries_card(Point::default(), 6);
        assert_eq!(two_rows.card.width, 320.0);
        assert_eq!(two_rows.card.height, 264.0);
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
            "Weather: Set a city in config.toml"
        );
        let no_city_layout = layout_weather_card(Point::default(), &no_city);
        assert_eq!(no_city_layout.card.height, 55.0);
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
        assert_eq!(unavail_layout.card.height, 79.0);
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
        assert_eq!(loading_layout.card.height, 108.0);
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
        assert_eq!(ready_layout.card.height, 154.0);
        assert!(matches!(
            ready_layout.variant,
            WeatherCardVariant::Ready {
                footer_rect: Some(_),
                ..
            }
        ));
    }
}
