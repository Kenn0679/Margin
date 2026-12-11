//! Ink design tokens (from `.claude/DESIGN_FROZEN.md`) and Win32 local-time formatting.

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::System::SystemInformation::GetLocalTime;

/// Dark glass surface: `rgb(18 18 18 / 0.72)`.
pub const GLASS_FILL: D2D1_COLOR_F = rgba(18, 18, 18, 0.72);
/// Dark solid surface: `#121212`.
pub const SOLID_FILL: D2D1_COLOR_F = rgba(18, 18, 18, 1.0);
/// Subtle recessed surface for input controls on solid Ink.
pub const INPUT_FIELD_FILL: D2D1_COLOR_F = rgba(255, 255, 255, 0.045);
/// Primary text / icons: `#F1F1EC`.
pub const INK: D2D1_COLOR_F = rgba(241, 241, 236, 1.0);
/// Muted text on solid surfaces: `#A6A6A0`.
pub const MUTED: D2D1_COLOR_F = rgba(166, 166, 160, 1.0);
/// 1px module border & separators: `rgb(255 255 255 / 0.13)`.
pub const LINE: D2D1_COLOR_F = rgba(255, 255, 255, 0.13);
/// Red accent signal: `#E0402F`.
pub const ACCENT: D2D1_COLOR_F = rgba(224, 64, 47, 1.0);
/// Placeholder cover tile fill (neutral square per DESIGN_FROZEN.md).
pub const COVER_BG: D2D1_COLOR_F = rgba(255, 255, 255, 0.14);

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

// Desktop clock widget dimensions (logical DIPs, matching widgets.rs & DESIGN_FROZEN.md)
pub const CLOCK_WIDTH: f32 = 320.0;
pub const CLOCK_HEIGHT: f32 = 136.0;
pub const CLOCK_TOP_OFFSET: f32 = 120.0;
pub const CLOCK_RADIUS: f32 = 20.0;
pub const CLOCK_PAD_X: f32 = 20.0;
pub const CLOCK_PAD_Y: f32 = 18.0;
pub const DRAG_THRESHOLD_DIP: f64 = 5.0;

// Island pill dimensions (logical DIPs, matching island.rs & DESIGN_FROZEN.md)
pub const ISLAND_TOP_OFFSET: f32 = 5.0;
pub const ISLAND_HEIGHT: f32 = 28.0;
pub const ISLAND_RADIUS: f32 = 10.0;
pub const ISLAND_IDLE_WIDTH: f32 = 128.0;
pub const ISLAND_PLAYING_WIDTH: f32 = 190.0;

// Input probe window dimensions (logical DIPs)
pub const INPUT_WIN_WIDTH: f32 = 480.0;
pub const INPUT_WIN_HEIGHT: f32 = 176.0;

const SHORT_DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const FULL_DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const SHORT_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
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

pub fn local_time() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}

/// Formats `HH:mm` for the desktop clock card.
pub fn format_hh_mm(st: &SYSTEMTIME) -> String {
    format!("{:02}:{:02}", st.wHour, st.wMinute)
}

/// Formats `"Friday, 11 December"` for the desktop clock card (matching `clockFormat.ts`).
pub fn format_widget_date(st: &SYSTEMTIME) -> String {
    let dow = FULL_DAYS.get(st.wDayOfWeek as usize).copied().unwrap_or("");
    let month = FULL_MONTHS
        .get(st.wMonth.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("");
    format!("{dow}, {} {month}", st.wDay)
}

/// Formats `"Fri 11 Dec"` for the idle Island pill (matching `clockFormat.ts`).
pub fn format_island_date(st: &SYSTEMTIME) -> String {
    let dow = SHORT_DAYS.get(st.wDayOfWeek as usize).copied().unwrap_or("");
    let month = SHORT_MONTHS
        .get(st.wMonth.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("");
    format!("{dow} {} {month}", st.wDay)
}

/// Milliseconds until just past the next minute boundary (minimum 50ms).
pub fn ms_until_next_minute(st: &SYSTEMTIME) -> u32 {
    let remaining_secs = 60u32.saturating_sub(st.wSecond as u32);
    let raw = remaining_secs
        .saturating_mul(1000)
        .saturating_sub(st.wMilliseconds as u32)
        .saturating_add(50);
    raw.max(50)
}

/// Milliseconds until just past the next local midnight (at most ~24h).
pub fn ms_until_next_midnight(st: &SYSTEMTIME) -> u32 {
    let elapsed_secs = (st.wHour as u32) * 3600 + (st.wMinute as u32) * 60 + (st.wSecond as u32);
    let remaining_secs = 86_400u32.saturating_sub(elapsed_secs);
    let raw = remaining_secs
        .saturating_mul(1000)
        .saturating_sub(st.wMilliseconds as u32)
        .saturating_add(100);
    raw.max(100)
}
