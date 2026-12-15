//! Desktop Weather widget backend (Open-Meteo over WinHTTP HTTPS, with optional one-time city
//! detection via Windows Location + BigDataCloud reverse geocoding).
//!
//! Privacy & safety invariants:
//! - Weather network destinations: strictly HTTPS to `geocoding-api.open-meteo.com`,
//!   `api.open-meteo.com`, and (once, when city is unset) `api.bigdatacloud.net`, with HTTP
//!   redirects disabled (`WINHTTP_OPTION_REDIRECT_POLICY_NEVER`).
//! - Auto-detection runs at most once per app start, only when the Weather widget is active
//!   (master switch on and Weather enabled), config.toml is valid, and `[widgets.weather] city`
//!   is missing or blank. Only coordinates rounded to 2 decimal places are sent to BigDataCloud;
//!   the resolved city is verified against Open-Meteo geocoding before being written to
//!   `config.toml`. Once a city is configured, detection never runs again.
//! - Widget disabled or master widgets switch off -> zero location or network requests.
//! - City names, coordinates, query URLs, and raw response text are NEVER written to logs.
//! - Last good reading is kept in memory only (never written to disk).
//! - Bounded WinHTTP timeouts, 64 KiB response cap, and strict sanitization of all response text.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use crate::app::AppHandle;
use windows::core::{w, PCWSTR};
use windows::Devices::Geolocation::{GeolocationAccessStatus, Geolocator, PositionAccuracy};
use windows::Foundation::{AsyncOperationCompletedHandler, AsyncStatus, IAsyncOperation, TimeSpan};
use windows::Win32::Foundation::{GetLastError, WIN32_ERROR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts, INTERNET_DEFAULT_HTTPS_PORT,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
    WINHTTP_OPTION_IPV6_FAST_FALLBACK, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_OPTION_SECURE_PROTOCOLS,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WINHTTP_QUERY_LOCATION,
};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

use crate::config::{self, MarginConfig, SaveWeatherCityOutcome, WeatherUnits, WidgetsConfig};
use crate::logger;

pub const GEOCODING_HOST: &str = "geocoding-api.open-meteo.com";
pub const FORECAST_HOST: &str = "api.open-meteo.com";
pub const REVERSE_GEOCODE_HOST: &str = "api.bigdatacloud.net";

pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;
pub const MAX_DISPLAY_CITY_CHARS: usize = 64;

pub const REFRESH_INTERVAL_MS: u64 = 30 * 60 * 1000;
pub const RESUME_SETTLE_MS: u64 = 10 * 1000;
const SLEEP_JUMP_THRESHOLD_MS: u64 = 60 * 1000;

// Bounded timeouts for one-shot Windows Location lookup (100-ns WinRT ticks & wall-clock guards).
const LOCATION_MAX_AGE_TICKS: i64 = 15 * 60 * 10_000_000; // 15 min cached fix is plenty for city
const LOCATION_FIX_TIMEOUT_TICKS: i64 = 15 * 10_000_000; // 15 s WinRT position timeout
const LOCATION_ACCESS_WAIT: Duration = Duration::from_secs(30);
const LOCATION_FIX_WAIT: Duration = Duration::from_secs(20);

// Bounded timeouts tolerant of slow links and single-address TCP SYN fallback (~21 s on Windows
// when WINHTTP_OPTION_IPV6_FAST_FALLBACK is unavailable).
const HTTP_RESOLVE_TIMEOUT_MS: i32 = 10_000;
const HTTP_CONNECT_TIMEOUT_MS: i32 = 30_000;
const HTTP_SEND_TIMEOUT_MS: i32 = 15_000;
const HTTP_RECEIVE_TIMEOUT_MS: i32 = 20_000;

/// Exponential backoff steps for transient fetch failures (capped at the 30-minute refresh cadence).
pub const BACKOFF_SCHEDULE_MS: [u64; 7] = [
    30_000,    // 30 s
    60_000,    // 1 min
    120_000,   // 2 min
    300_000,   // 5 min
    600_000,   // 10 min
    900_000,   // 15 min
    1_800_000, // 30 min cap
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WeatherStatus {
    NoCity,
    Loading,
    Ready,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WeatherIcon {
    ClearDay,
    ClearNight,
    PartlyCloudyDay,
    PartlyCloudyNight,
    Cloudy,
    Fog,
    Drizzle,
    Rain,
    Snow,
    Thunderstorm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WeatherReading {
    pub city: String,
    pub temperature: i32,
    pub high: Option<i32>,
    pub low: Option<i32>,
    pub units: WeatherUnits,
    pub weather_code: u16,
    pub condition: String,
    pub icon: WeatherIcon,
    /// Local HH:MM timestamp when this reading was fetched (shown when offline).
    pub updated_at: String,
    pub forecast: [Option<HourlyForecast>; 3],
    pub feels_like: Option<i32>,
    /// The four days after today.
    pub days: [Option<DayForecast>; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DayForecast {
    /// 0 is Sunday.
    pub weekday: u8,
    pub high: i32,
    pub low: i32,
    pub icon: WeatherIcon,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DayPoint {
    weekday: u8,
    high: f64,
    low: f64,
    icon: WeatherIcon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct HourlyForecast {
    pub temperature: i32,
    pub icon: WeatherIcon,
}

pub const FORECAST_HOURS: [u32; 3] = [3, 6, 9];

#[derive(Debug, Clone, Copy, PartialEq)]
struct ForecastPoint {
    temperature: f64,
    icon: WeatherIcon,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WeatherPayload {
    pub status: WeatherStatus,
    pub configured_city: Option<String>,
    pub units: WeatherUnits,
    pub offline: bool,
    pub reading: Option<WeatherReading>,
}

impl Default for WeatherPayload {
    fn default() -> Self {
        Self {
            status: WeatherStatus::NoCity,
            configured_city: None,
            units: WeatherUnits::Celsius,
            offline: false,
            reading: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeocodedCity {
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedForecast {
    /// Raw temperature in the unit requested from Open-Meteo.
    pub temperature: f64,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub weather_code: u16,
    pub is_day: bool,
    forecast: [Option<ForecastPoint>; 3],
    feels_like: Option<f64>,
    days: [Option<DayPoint>; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinHttpStep {
    Open,
    Connect,
    OpenRequest,
    SendRequest,
    ReceiveResponse,
    QueryHeaders,
    QueryDataAvailable,
    ReadData,
}

impl WinHttpStep {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "WinHttpOpen",
            Self::Connect => "WinHttpConnect",
            Self::OpenRequest => "WinHttpOpenRequest",
            Self::SendRequest => "WinHttpSendRequest",
            Self::ReceiveResponse => "WinHttpReceiveResponse",
            Self::QueryHeaders => "WinHttpQueryHeaders",
            Self::QueryDataAvailable => "WinHttpQueryDataAvailable",
            Self::ReadData => "WinHttpReadData",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchError {
    DisallowedHost,
    Network { step: WinHttpStep, code: u32 },
    HttpStatus(u32),
    ResponseTooLarge,
    InvalidResponse,
    CityNotFound,
}

impl FetchError {
    /// Safe log tag that never includes city names, coordinates, URLs, or response content.
    pub fn log_label(self) -> String {
        match self {
            Self::DisallowedHost => "disallowed host".to_string(),
            Self::Network { step, code } => {
                format!("network error: {} failed (code {code})", step.as_str())
            }
            Self::HttpStatus(code) => format!("http status {code}"),
            Self::ResponseTooLarge => "response exceeded size limit".to_string(),
            Self::InvalidResponse => "invalid response payload".to_string(),
            Self::CityNotFound => "city not found".to_string(),
        }
    }
}

/// Maps an Open-Meteo WMO weather interpretation code (WW) and `is_day` flag to a concise
/// condition label and monochrome line icon kind.
pub const fn map_wmo_code(code: u16, is_day: bool) -> (&'static str, WeatherIcon) {
    match code {
        0 => (
            "Clear",
            if is_day {
                WeatherIcon::ClearDay
            } else {
                WeatherIcon::ClearNight
            },
        ),
        1 => (
            "Mostly clear",
            if is_day {
                WeatherIcon::PartlyCloudyDay
            } else {
                WeatherIcon::PartlyCloudyNight
            },
        ),
        2 => (
            "Partly cloudy",
            if is_day {
                WeatherIcon::PartlyCloudyDay
            } else {
                WeatherIcon::PartlyCloudyNight
            },
        ),
        3 => ("Overcast", WeatherIcon::Cloudy),
        45 | 48 => ("Fog", WeatherIcon::Fog),
        51 => ("Light drizzle", WeatherIcon::Drizzle),
        53 => ("Drizzle", WeatherIcon::Drizzle),
        55 => ("Dense drizzle", WeatherIcon::Drizzle),
        56 | 57 => ("Freezing drizzle", WeatherIcon::Drizzle),
        61 => ("Light rain", WeatherIcon::Rain),
        63 => ("Rain", WeatherIcon::Rain),
        65 => ("Heavy rain", WeatherIcon::Rain),
        66 | 67 => ("Freezing rain", WeatherIcon::Rain),
        71 => ("Light snow", WeatherIcon::Snow),
        73 => ("Snow", WeatherIcon::Snow),
        75 => ("Heavy snow", WeatherIcon::Snow),
        77 => ("Snow grains", WeatherIcon::Snow),
        80 => ("Light showers", WeatherIcon::Rain),
        81 => ("Rain showers", WeatherIcon::Rain),
        82 => ("Heavy showers", WeatherIcon::Rain),
        85 | 86 => ("Snow showers", WeatherIcon::Snow),
        95 => ("Thunderstorm", WeatherIcon::Thunderstorm),
        96 | 99 => ("Thunderstorm with hail", WeatherIcon::Thunderstorm),
        _ => ("Unknown", WeatherIcon::Cloudy),
    }
}

fn is_unsafe_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Strips control characters and Unicode bidi/zero-width overrides, collapses whitespace,
/// and caps length for untrusted strings coming from network responses or config.
pub fn sanitize_weather_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars.saturating_mul(4)));
    let mut prev_space = true;
    let mut count = 0usize;

    for ch in raw.chars() {
        if is_unsafe_format_char(ch) {
            continue;
        }
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped.is_whitespace() {
            if !prev_space && count < max_chars {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
        } else {
            if count >= max_chars {
                break;
            }
            out.push(mapped);
            count += 1;
            prev_space = false;
        }
    }

    out.trim_end().to_string()
}

/// RFC 3986 percent-encoding for a single query parameter value (UTF-8 safe).
pub fn percent_encode_query_value(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    out
}

pub fn is_allowed_host(host: &str) -> bool {
    matches!(host, GEOCODING_HOST | FORECAST_HOST | REVERSE_GEOCODE_HOST)
}

/// Rounds a coordinate to 2 decimal places (~1.1 km precision) and normalizes `-0.0` to `0.0`.
pub fn round_coord_2dp(value: f64) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    let rounded = (value * 100.0).round() / 100.0;
    Some(if rounded == 0.0 { 0.0 } else { rounded })
}

/// Validates and rounds `(latitude, longitude)` to 2 decimal places.
pub fn round_position_2dp(latitude: f64, longitude: f64) -> Option<(f64, f64)> {
    if !latitude.is_finite()
        || !longitude.is_finite()
        || !(-90.0..=90.0).contains(&latitude)
        || !(-180.0..=180.0).contains(&longitude)
    {
        return None;
    }
    let lat = round_coord_2dp(latitude)?.clamp(-90.0, 90.0);
    let lon = round_coord_2dp(longitude)?.clamp(-180.0, 180.0);
    Some((lat, lon))
}

/// Builds the BigDataCloud reverse-geocode query path containing only rounded 2-decimal
/// coordinates and `localityLanguage=en`.
pub fn build_reverse_geocode_path(latitude: f64, longitude: f64) -> Option<String> {
    let (lat, lon) = round_position_2dp(latitude, longitude)?;
    Some(format!(
        "/data/reverse-geocode-client?latitude={lat:.2}&longitude={lon:.2}&localityLanguage=en"
    ))
}

pub fn build_geocoding_path(city: &str) -> String {
    format!(
        "/v1/search?name={}&count=1&language=en&format=json",
        percent_encode_query_value(city)
    )
}

pub fn build_forecast_path(latitude: f64, longitude: f64, units: WeatherUnits) -> String {
    format!(
        "/v1/forecast?latitude={latitude:.4}&longitude={longitude:.4}&current=temperature_2m,apparent_temperature,weather_code,is_day&daily=temperature_2m_max,temperature_2m_min,weather_code&hourly=temperature_2m,weather_code,is_day&temperature_unit={}&timezone=auto&timeformat=unixtime&forecast_days=5",
        units.as_str()
    )
}

pub fn convert_temperature(value: f64, from: WeatherUnits, to: WeatherUnits) -> f64 {
    match (from, to) {
        (WeatherUnits::Celsius, WeatherUnits::Celsius)
        | (WeatherUnits::Fahrenheit, WeatherUnits::Fahrenheit) => value,
        (WeatherUnits::Celsius, WeatherUnits::Fahrenheit) => value * 9.0 / 5.0 + 32.0,
        (WeatherUnits::Fahrenheit, WeatherUnits::Celsius) => (value - 32.0) * 5.0 / 9.0,
    }
}

fn is_plausible_temperature(value: f64, units: WeatherUnits) -> bool {
    if !value.is_finite() {
        return false;
    }
    match units {
        WeatherUnits::Celsius => (-120.0..=100.0).contains(&value),
        WeatherUnits::Fahrenheit => (-184.0..=212.0).contains(&value),
    }
}

#[derive(Deserialize)]
struct ReverseGeocodeResponseDto {
    city: Option<String>,
    #[serde(rename = "principalSubdivision")]
    principal_subdivision: Option<String>,
    locality: Option<String>,
}

/// Parses an untrusted BigDataCloud reverse-geocode JSON response and returns sanitized,
/// length-capped, deduplicated candidate names in priority order:
/// `city`, then `principalSubdivision`, then `locality`.
pub fn parse_reverse_geocode_candidates(bytes: &[u8]) -> Result<Vec<String>, FetchError> {
    if bytes.is_empty() || bytes.len() > MAX_RESPONSE_BYTES {
        return Err(if bytes.len() > MAX_RESPONSE_BYTES {
            FetchError::ResponseTooLarge
        } else {
            FetchError::InvalidResponse
        });
    }

    let text = std::str::from_utf8(bytes).map_err(|_| FetchError::InvalidResponse)?;
    let parsed: ReverseGeocodeResponseDto =
        serde_json::from_str(text).map_err(|_| FetchError::InvalidResponse)?;

    let mut candidates: Vec<String> = Vec::with_capacity(3);
    let mut seen_lower: Vec<String> = Vec::with_capacity(3);

    for raw in [parsed.city, parsed.principal_subdivision, parsed.locality]
        .into_iter()
        .flatten()
    {
        let cleaned = sanitize_weather_text(&raw, MAX_DISPLAY_CITY_CHARS);
        if cleaned.is_empty() {
            continue;
        }
        let key = cleaned.to_lowercase();
        if !seen_lower.contains(&key) {
            seen_lower.push(key);
            candidates.push(cleaned);
        }
    }

    Ok(candidates)
}

/// Verifies reverse-geocoded candidate names against the geocoder in priority order, returning
/// the first candidate (and its resolved coordinates) that Open-Meteo recognizes.
/// Falls through only on `FetchError::CityNotFound`; transport/server errors abort immediately.
pub fn resolve_first_geocodable_candidate<F>(
    candidates: &[String],
    mut geocode: F,
) -> Result<(String, GeocodedCity), FetchError>
where
    F: FnMut(&str) -> Result<GeocodedCity, FetchError>,
{
    for candidate in candidates {
        let cleaned = sanitize_weather_text(candidate, MAX_DISPLAY_CITY_CHARS);
        if cleaned.is_empty() {
            continue;
        }
        match geocode(&cleaned) {
            Ok(location) => return Ok((cleaned, location)),
            Err(FetchError::CityNotFound) => continue,
            Err(err) => return Err(err),
        }
    }
    Err(FetchError::CityNotFound)
}

#[derive(Deserialize)]
struct GeocodingResponseDto {
    error: Option<bool>,
    results: Option<Vec<GeocodingResultDto>>,
}

#[derive(Deserialize)]
struct GeocodingResultDto {
    name: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
}

#[derive(Deserialize)]
struct ForecastHourlyDto {
    time: Vec<i64>,
    temperature_2m: Vec<Option<f64>>,
    weather_code: Vec<Option<u16>>,
    #[serde(default)]
    is_day: Vec<Option<u8>>,
}

impl ForecastHourlyDto {
    fn point(&self, timestamp: i64, units: WeatherUnits) -> Option<ForecastPoint> {
        // Some time zones put provider-local hourly samples at :30 or :45 UTC.
        let (index, &nearest) = self
            .time
            .iter()
            .enumerate()
            .min_by_key(|(_, time)| time.abs_diff(timestamp))?;
        if nearest.abs_diff(timestamp) > 1800 {
            return None;
        }
        let temperature = self.temperature_2m.get(index).copied().flatten()?;
        if !is_plausible_temperature(temperature, units) {
            return None;
        }
        let code = self.weather_code.get(index).copied().flatten()?;
        let is_day = self.is_day.get(index).copied().flatten() != Some(0);
        let (_, icon) = map_wmo_code(code, is_day);
        Some(ForecastPoint { temperature, icon })
    }
}

/// Parses and validates an untrusted Open-Meteo geocoding JSON payload.
pub fn parse_geocoding_response(
    bytes: &[u8],
    fallback_city: &str,
) -> Result<GeocodedCity, FetchError> {
    if bytes.is_empty() || bytes.len() > MAX_RESPONSE_BYTES {
        return Err(if bytes.len() > MAX_RESPONSE_BYTES {
            FetchError::ResponseTooLarge
        } else {
            FetchError::InvalidResponse
        });
    }

    let text = std::str::from_utf8(bytes).map_err(|_| FetchError::InvalidResponse)?;
    let parsed: GeocodingResponseDto =
        serde_json::from_str(text).map_err(|_| FetchError::InvalidResponse)?;

    if parsed.error == Some(true) {
        return Err(FetchError::InvalidResponse);
    }

    let Some(first) = parsed.results.and_then(|mut v| {
        if v.is_empty() {
            None
        } else {
            Some(v.remove(0))
        }
    }) else {
        return Err(FetchError::CityNotFound);
    };

    let (Some(latitude), Some(longitude)) = (first.latitude, first.longitude) else {
        return Err(FetchError::InvalidResponse);
    };
    if !latitude.is_finite()
        || !longitude.is_finite()
        || !(-90.0..=90.0).contains(&latitude)
        || !(-180.0..=180.0).contains(&longitude)
    {
        return Err(FetchError::InvalidResponse);
    }

    let resolved_name = first
        .name
        .as_deref()
        .map(|s| sanitize_weather_text(s, MAX_DISPLAY_CITY_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| sanitize_weather_text(fallback_city, MAX_DISPLAY_CITY_CHARS));

    Ok(GeocodedCity {
        name: resolved_name,
        latitude,
        longitude,
    })
}

#[derive(Deserialize)]
struct ForecastResponseDto {
    error: Option<bool>,
    utc_offset_seconds: Option<i64>,
    current: Option<ForecastCurrentDto>,
    daily: Option<ForecastDailyDto>,
    hourly: Option<ForecastHourlyDto>,
}

#[derive(Deserialize)]
struct ForecastCurrentDto {
    time: Option<i64>,
    temperature_2m: Option<f64>,
    weather_code: Option<i64>,
    is_day: Option<i64>,
    apparent_temperature: Option<f64>,
}

#[derive(Deserialize)]
struct ForecastDailyDto {
    temperature_2m_max: Option<Vec<Option<f64>>>,
    temperature_2m_min: Option<Vec<Option<f64>>>,
    time: Option<Vec<Option<i64>>>,
    weather_code: Option<Vec<Option<i64>>>,
}

/// Parses and validates an untrusted Open-Meteo forecast JSON payload.
pub fn parse_forecast_response(
    bytes: &[u8],
    units: WeatherUnits,
) -> Result<ParsedForecast, FetchError> {
    if bytes.is_empty() || bytes.len() > MAX_RESPONSE_BYTES {
        return Err(if bytes.len() > MAX_RESPONSE_BYTES {
            FetchError::ResponseTooLarge
        } else {
            FetchError::InvalidResponse
        });
    }

    let text = std::str::from_utf8(bytes).map_err(|_| FetchError::InvalidResponse)?;
    let parsed: ForecastResponseDto =
        serde_json::from_str(text).map_err(|_| FetchError::InvalidResponse)?;

    if parsed.error == Some(true) {
        return Err(FetchError::InvalidResponse);
    }

    let current = parsed.current.ok_or(FetchError::InvalidResponse)?;
    let temperature = current.temperature_2m.ok_or(FetchError::InvalidResponse)?;
    if !is_plausible_temperature(temperature, units) {
        return Err(FetchError::InvalidResponse);
    }

    let raw_code = current.weather_code.ok_or(FetchError::InvalidResponse)?;
    let weather_code = u16::try_from(raw_code).map_err(|_| FetchError::InvalidResponse)?;

    let is_day = match current.is_day {
        Some(0) => false,
        Some(1) | None => true,
        Some(_) => return Err(FetchError::InvalidResponse),
    };

    let high = parsed
        .daily
        .as_ref()
        .and_then(|d| d.temperature_2m_max.as_ref())
        .and_then(|v| v.first().copied().flatten())
        .filter(|&v| is_plausible_temperature(v, units));

    let low = parsed
        .daily
        .as_ref()
        .and_then(|d| d.temperature_2m_min.as_ref())
        .and_then(|v| v.first().copied().flatten())
        .filter(|&v| is_plausible_temperature(v, units));

    let forecast = FORECAST_HOURS.map(|hours| {
        let target = current.time?.checked_add(i64::from(hours) * 3600)?;
        parsed.hourly.as_ref()?.point(target, units)
    });

    let feels_like = current.apparent_temperature.filter(|&v| is_plausible_temperature(v, units));
    let offset = parsed.utc_offset_seconds.filter(|o| o.abs() <= 86_400).unwrap_or(0);
    let days = std::array::from_fn(|i| {
        let daily = parsed.daily.as_ref()?;
        let index = i + 1;
        let time = daily.time.as_ref()?.get(index).copied().flatten()?;
        let high = daily.temperature_2m_max.as_ref()?.get(index).copied().flatten()?;
        let low = daily.temperature_2m_min.as_ref()?.get(index).copied().flatten()?;
        let code = u16::try_from(daily.weather_code.as_ref()?.get(index).copied().flatten()?).ok()?;
        if !is_plausible_temperature(high, units) || !is_plausible_temperature(low, units) {
            return None;
        }
        // 1 January 1970 was a Thursday.
        let weekday = (time.checked_add(offset)?.div_euclid(86_400) + 4).rem_euclid(7) as u8;
        Some(DayPoint { weekday, high, low, icon: map_wmo_code(code, true).1 })
    });

    Ok(ParsedForecast {
        forecast,
        feels_like,
        days,
        temperature,
        high,
        low,
        weather_code,
        is_day,
    })
}

/// Pure, clock-injected scheduler enforcing the 30-minute refresh cadence, exponential failure
/// backoff, and safe sleep/resume handling without tight loops.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WeatherScheduler {
    consecutive_failures: u32,
    next_due_ms: Option<u64>,
    last_attempt_ms: Option<u64>,
    last_success_ms: Option<u64>,
}

impl WeatherScheduler {
    pub const fn new() -> Self {
        Self {
            consecutive_failures: 0,
            next_due_ms: None,
            last_attempt_ms: None,
            last_success_ms: None,
        }
    }

    pub const fn backoff_delay_ms(consecutive_failures: u32) -> u64 {
        if consecutive_failures == 0 {
            return REFRESH_INTERVAL_MS;
        }
        let idx = (consecutive_failures as usize).saturating_sub(1);
        if idx >= BACKOFF_SCHEDULE_MS.len() {
            BACKOFF_SCHEDULE_MS[BACKOFF_SCHEDULE_MS.len() - 1]
        } else {
            BACKOFF_SCHEDULE_MS[idx]
        }
    }

    #[cfg(test)]
    pub const fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    #[cfg(test)]
    pub const fn next_due_ms(&self) -> Option<u64> {
        self.next_due_ms
    }

    pub fn is_due(&self, now_ms: u64) -> bool {
        self.next_due_ms.is_some_and(|due| now_ms >= due)
    }

    pub fn wait_duration(&self, now_ms: u64) -> Option<Duration> {
        self.next_due_ms
            .map(|due| Duration::from_millis(due.saturating_sub(now_ms)))
    }

    pub fn on_become_active(&mut self, now_ms: u64, has_city: bool, has_reading: bool) {
        if !has_city {
            self.next_due_ms = None;
            return;
        }

        // If we already have a fresh reading in memory (< 30 min old) and are not failing,
        // wait out the remainder of the 30-minute window instead of refetching immediately.
        if has_reading && self.consecutive_failures == 0 {
            if let Some(last_ok) = self.last_success_ms {
                let due = last_ok.saturating_add(REFRESH_INTERVAL_MS);
                if due > now_ms {
                    self.next_due_ms = Some(due);
                    return;
                }
            }
        }

        // If a recent failure backoff hasn't expired yet (e.g. rapid toggle while offline),
        // respect the backoff floor so toggling cannot trigger a tight loop.
        if self.consecutive_failures > 0 {
            if let Some(last_try) = self.last_attempt_ms {
                let floor = last_try.saturating_add(Self::backoff_delay_ms(self.consecutive_failures));
                if floor > now_ms {
                    self.next_due_ms = Some(floor);
                    return;
                }
            }
        }

        self.next_due_ms = Some(now_ms);
    }

    pub fn on_become_inactive(&mut self) {
        self.next_due_ms = None;
    }

    pub fn on_config_changed(&mut self, now_ms: u64, active: bool, has_city: bool) {
        self.consecutive_failures = 0;
        self.last_attempt_ms = None;
        self.last_success_ms = None;
        self.next_due_ms = if active && has_city {
            Some(now_ms)
        } else {
            None
        };
    }

    pub fn on_success(&mut self, now_ms: u64) {
        self.consecutive_failures = 0;
        self.last_attempt_ms = Some(now_ms);
        self.last_success_ms = Some(now_ms);
        self.next_due_ms = Some(now_ms.saturating_add(REFRESH_INTERVAL_MS));
    }

    pub fn on_failure(&mut self, now_ms: u64, city_not_found: bool) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.last_attempt_ms = Some(now_ms);
        let delay = if city_not_found {
            REFRESH_INTERVAL_MS
        } else {
            Self::backoff_delay_ms(self.consecutive_failures)
        };
        self.next_due_ms = Some(now_ms.saturating_add(delay));
    }

    /// Handles PC wake from sleep/hibernation without causing a tight loop:
    /// - If inactive or no city (`next_due_ms` is `None`), remains idle.
    /// - If a refresh became overdue across sleep, delays by `RESUME_SETTLE_MS` (10 s) so
    ///   network interfaces can reconnect, coalescing duplicate wake notifications.
    /// - If offline and waiting on a long backoff whose remaining time exceeds `RESUME_SETTLE_MS`,
    ///   and at least `RESUME_SETTLE_MS` has passed since the last attempt, pulls the retry in to
    ///   `now_ms + RESUME_SETTLE_MS` (still never sooner than 10 s after wake or last attempt).
    /// - If online and the current reading is still fresh, leaves the schedule untouched.
    pub fn on_resume(&mut self, now_ms: u64) {
        let Some(due) = self.next_due_ms else {
            return;
        };

        let settle_at = now_ms.saturating_add(RESUME_SETTLE_MS);
        let min_after_attempt = self
            .last_attempt_ms
            .map_or(now_ms, |t| t.saturating_add(RESUME_SETTLE_MS));
        let target = settle_at.max(min_after_attempt);

        if due <= now_ms {
            // Overdue across sleep: defer once by RESUME_SETTLE_MS rather than hammering at t=0.
            self.next_due_ms = Some(target);
        } else if self.consecutive_failures > 0 && due > target {
            // Was offline on a long backoff before sleep; try once after the wake settle window,
            // while keeping consecutive_failures intact so a still-offline machine continues backoff.
            self.next_due_ms = Some(target);
        }
    }
}

/// Internal in-memory state holding the last good reading (with exact Celsius figures so
/// offline unit switches remain accurate without re-fetching).
#[derive(Debug, Clone)]
struct CachedReading {
    city: String,
    temp_c: f64,
    high_c: Option<f64>,
    low_c: Option<f64>,
    weather_code: u16,
    is_day: bool,
    updated_at: String,
    forecast_c: [Option<ForecastPoint>; 3],
    feels_c: Option<f64>,
    days_c: [Option<DayPoint>; 4],
}

impl CachedReading {
    fn from_forecast(
        city: String,
        forecast: &ParsedForecast,
        units: WeatherUnits,
        updated_at: String,
    ) -> Self {
        Self {
            city,
            temp_c: convert_temperature(forecast.temperature, units, WeatherUnits::Celsius),
            high_c: forecast
                .high
                .map(|v| convert_temperature(v, units, WeatherUnits::Celsius)),
            low_c: forecast
                .low
                .map(|v| convert_temperature(v, units, WeatherUnits::Celsius)),
            weather_code: forecast.weather_code,
            is_day: forecast.is_day,
            updated_at,
            feels_c: forecast.feels_like.map(|v| convert_temperature(v, units, WeatherUnits::Celsius)),
            days_c: forecast.days.map(|day| day.map(|day| DayPoint {
                high: convert_temperature(day.high, units, WeatherUnits::Celsius),
                low: convert_temperature(day.low, units, WeatherUnits::Celsius),
                ..day
            })),
            forecast_c: forecast.forecast.map(|point| {
                point.map(|point| ForecastPoint {
                    temperature: convert_temperature(
                        point.temperature,
                        units,
                        WeatherUnits::Celsius,
                    ),
                    ..point
                })
            }),
        }
    }

    fn to_reading(&self, units: WeatherUnits) -> WeatherReading {
        let (condition, icon) = map_wmo_code(self.weather_code, self.is_day);
        WeatherReading {
            city: self.city.clone(),
            temperature: convert_temperature(self.temp_c, WeatherUnits::Celsius, units).round()
                as i32,
            high: self
                .high_c
                .map(|v| convert_temperature(v, WeatherUnits::Celsius, units).round() as i32),
            low: self
                .low_c
                .map(|v| convert_temperature(v, WeatherUnits::Celsius, units).round() as i32),
            units,
            weather_code: self.weather_code,
            condition: condition.to_string(),
            icon,
            updated_at: self.updated_at.clone(),
            feels_like: self.feels_c.map(|v| convert_temperature(v, WeatherUnits::Celsius, units).round() as i32),
            days: self.days_c.map(|day| day.map(|day| DayForecast {
                weekday: day.weekday,
                high: convert_temperature(day.high, WeatherUnits::Celsius, units).round() as i32,
                low: convert_temperature(day.low, WeatherUnits::Celsius, units).round() as i32,
                icon: day.icon,
            })),
            forecast: self.forecast_c.map(|point| {
                point.map(|point| HourlyForecast {
                    temperature: convert_temperature(
                        point.temperature,
                        WeatherUnits::Celsius,
                        units,
                    )
                    .round() as i32,
                    icon: point.icon,
                })
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct WeatherConfigSnapshot {
    /// The saved `[widgets.weather] city`.
    city: Option<String>,
    units: WeatherUnits,
    config_active: bool,
    config_valid: bool,
    /// `[weather] auto_location`: the detected city drives the card; the saved one is kept.
    auto_location: bool,
}

impl WeatherConfigSnapshot {
    fn from_config(cfg: &MarginConfig, config_valid: bool) -> Self {
        Self {
            auto_location: cfg.weather.auto_location,
            ..Self::from_widgets_config(&cfg.widgets, config_valid)
        }
    }

    fn from_widgets_config(cfg: &WidgetsConfig, config_valid: bool) -> Self {
        let city = cfg
            .weather
            .configured_city()
            .map(|c| sanitize_weather_text(c, MAX_DISPLAY_CITY_CHARS))
            .filter(|c| !c.is_empty());
        Self {
            city,
            units: cfg.weather.units,
            config_active: cfg.is_widget_active("weather"),
            config_valid,
            auto_location: false,
        }
    }
}

/// Pure worker state machine so payload transitions and cache invalidation are unit-testable
/// without WinHTTP.
#[derive(Debug, Clone)]
struct WeatherEngine {
    active: bool,
    config_active: bool,
    config_valid: bool,
    configured_city: Option<String>,
    units: WeatherUnits,
    resolved_location: Option<(String, GeocodedCity)>,
    last_good: Option<CachedReading>,
    offline: bool,
    scheduler: WeatherScheduler,
    generation: u64,
    auto_detect_attempted: bool,
    auto_detect_in_flight: bool,
    auto_location: bool,
    /// `configured_city` came from Auto (detection or the region fallback), not from config.
    auto_city: bool,
}

impl WeatherEngine {
    fn new(initial: WeatherConfigSnapshot) -> Self {
        let already_configured =
            initial.config_valid && initial.city.is_some() && !initial.auto_location;
        Self {
            active: false,
            config_active: initial.config_active,
            config_valid: initial.config_valid,
            configured_city: initial.city,
            units: initial.units,
            resolved_location: None,
            last_good: None,
            offline: false,
            scheduler: WeatherScheduler::new(),
            generation: 0,
            auto_detect_attempted: already_configured,
            auto_detect_in_flight: false,
            auto_location: initial.auto_location,
            auto_city: false,
        }
    }

    fn should_start_auto_detect(&self) -> bool {
        self.active
            && self.config_active
            && self.config_valid
            && (self.auto_location || self.configured_city.is_none())
            && !self.auto_detect_attempted
    }

    fn begin_auto_detect(&mut self) -> bool {
        if !self.should_start_auto_detect() {
            return false;
        }
        self.auto_detect_attempted = true;
        self.auto_detect_in_flight = true;
        true
    }

    fn can_commit_auto_detect(&self) -> bool {
        self.auto_detect_in_flight
            && self.active
            && self.config_active
            && self.config_valid
            && (self.auto_location || self.configured_city.is_none())
    }

    fn on_auto_detect_committed(
        &mut self,
        city: String,
        location: GeocodedCity,
        now_ms: u64,
    ) -> bool {
        self.on_auto_city(city, Some(location), now_ms)
    }

    /// A detected city (or, for Auto, the region fallback without coordinates) takes over.
    fn on_auto_city(&mut self, city: String, location: Option<GeocodedCity>, now_ms: u64) -> bool {
        if !self.can_commit_auto_detect() {
            self.auto_detect_in_flight = false;
            return false;
        }
        let cleaned = sanitize_weather_text(&city, MAX_DISPLAY_CITY_CHARS);
        if cleaned.is_empty() {
            self.auto_detect_in_flight = false;
            return false;
        }
        self.auto_detect_in_flight = false;
        self.generation = self.generation.wrapping_add(1);
        self.configured_city = Some(cleaned.clone());
        self.auto_city = self.auto_location;
        self.resolved_location = location.map(|loc| (cleaned, loc));
        self.last_good = None;
        self.offline = false;
        self.scheduler.on_config_changed(now_ms, self.active, true);
        true
    }

    fn on_auto_detect_failed(&mut self) {
        self.auto_detect_in_flight = false;
    }

    fn payload(&self) -> WeatherPayload {
        let Some(ref city) = self.configured_city else {
            return WeatherPayload {
                status: WeatherStatus::NoCity,
                configured_city: None,
                units: self.units,
                offline: false,
                reading: None,
            };
        };

        if let Some(ref cached) = self.last_good {
            return WeatherPayload {
                status: WeatherStatus::Ready,
                configured_city: Some(city.clone()),
                units: self.units,
                offline: self.offline,
                reading: Some(cached.to_reading(self.units)),
            };
        }

        WeatherPayload {
            status: if self.offline {
                WeatherStatus::Unavailable
            } else {
                WeatherStatus::Loading
            },
            configured_city: Some(city.clone()),
            units: self.units,
            offline: self.offline,
            reading: None,
        }
    }

    fn set_active(&mut self, active: bool, now_ms: u64) -> bool {
        if self.active == active {
            return false;
        }
        self.active = active;
        self.generation = self.generation.wrapping_add(1);
        if active {
            self.scheduler
                .on_become_active(now_ms, self.configured_city.is_some(), self.last_good.is_some());
        } else {
            self.auto_detect_in_flight = false;
            self.scheduler.on_become_inactive();
        }
        false
    }

    fn apply_config(&mut self, next: WeatherConfigSnapshot, now_ms: u64) -> bool {
        if next.auto_location && !self.auto_location {
            // Turning Auto on detects again, right away.
            self.auto_detect_attempted = false;
        }
        self.auto_location = next.auto_location;
        if !self.auto_location {
            self.auto_city = false;
        }
        // Auto keeps its detected city; the saved city returns when Auto is turned off.
        let next_city = if self.auto_city {
            self.configured_city.clone()
        } else {
            next.city
        };
        let city_changed = self.configured_city != next_city;
        let units_changed = self.units != next.units;
        let manual_city = next_city.is_some() && !self.auto_location;

        self.config_active = next.config_active;
        self.config_valid = next.config_valid;
        if next.config_valid && manual_city {
            self.auto_detect_attempted = true;
        }
        if !next.config_active || !next.config_valid || manual_city {
            self.auto_detect_in_flight = false;
        }

        // If config disabled the widget (or master switch turned off), stop fetching immediately
        // without waiting for window teardown.
        if !next.config_active && self.active {
            self.active = false;
            self.generation = self.generation.wrapping_add(1);
            self.scheduler.on_become_inactive();
        }

        if !city_changed && !units_changed {
            return false;
        }

        self.generation = self.generation.wrapping_add(1);

        if city_changed {
            self.configured_city = next_city;
            self.units = next.units;
            self.resolved_location = None;
            self.last_good = None;
            self.offline = false;
            self.scheduler
                .on_config_changed(now_ms, self.active, self.configured_city.is_some());
            return true;
        }

        // Units changed for the same city: keep resolved coordinates and last good reading
        // (converted on the fly in `payload()`), and trigger a fresh forecast fetch when active.
        self.units = next.units;
        self.scheduler
            .on_config_changed(now_ms, self.active, self.configured_city.is_some());
        true
    }

    fn on_resume(&mut self, now_ms: u64) {
        if self.active && self.configured_city.is_some() {
            self.scheduler.on_resume(now_ms);
        }
    }

    fn on_fetch_success(
        &mut self,
        fetch_generation: u64,
        location: GeocodedCity,
        forecast: ParsedForecast,
        fetched_units: WeatherUnits,
        updated_at: String,
        now_ms: u64,
    ) -> bool {
        if fetch_generation != self.generation || !self.active {
            return false;
        }
        let Some(ref query_city) = self.configured_city else {
            return false;
        };
        let display_city = if location.name.is_empty() {
            query_city.clone()
        } else {
            location.name.clone()
        };
        self.resolved_location = Some((query_city.clone(), location));
        self.last_good = Some(CachedReading::from_forecast(
            display_city,
            &forecast,
            fetched_units,
            updated_at,
        ));
        self.offline = false;
        self.scheduler.on_success(now_ms);
        true
    }

    fn on_fetch_failure(&mut self, fetch_generation: u64, err: FetchError, now_ms: u64) -> bool {
        if fetch_generation != self.generation || !self.active || self.configured_city.is_none() {
            return false;
        }
        let prev_offline = self.offline;
        self.offline = true;
        self.scheduler
            .on_failure(now_ms, matches!(err, FetchError::CityNotFound));
        !prev_offline || self.last_good.is_none()
    }

    fn cached_location_for_current_city(&self) -> Option<GeocodedCity> {
        let city = self.configured_city.as_deref()?;
        self.resolved_location
            .as_ref()
            .filter(|(q, _)| q == city)
            .map(|(_, loc)| loc.clone())
    }
}

struct WinHttpHandle(*mut c_void);

impl WinHttpHandle {
    fn new(ptr: *mut c_void) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr))
        }
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_win32_error() -> u32 {
    unsafe { GetLastError() }.0
}

fn win32_code_from_error(err: &windows::core::Error) -> u32 {
    WIN32_ERROR::from_error(err)
        .map(|e| e.0)
        .unwrap_or(err.code().0 as u32)
}

fn winhttp_https_get(host: &str, path_and_query: &str) -> Result<Vec<u8>, FetchError> {
    if !is_allowed_host(host) {
        return Err(FetchError::DisallowedHost);
    }

    https_get(host, path_and_query, MAX_RESPONSE_BYTES, false)
}

pub(crate) fn https_get(host: &str, path_and_query: &str, max_bytes: usize, short: bool) -> Result<Vec<u8>, FetchError> {
    https_response(host, path_and_query, max_bytes, short, false).map(|(body, _)| body)
}

pub(crate) fn https_get_image(host: &str, path: &str, hosts: &[&str], cap: usize) -> Result<Vec<u8>, FetchError> {
    if !hosts.contains(&host) { return Err(FetchError::DisallowedHost); }
    let (body, location) = https_response(host, path, cap, true, true)?;
    let Some(location) = location else { return Ok(body) };
    let (target, path) = location.strip_prefix("https://").and_then(|rest| rest.split_once('/'))
        .ok_or(FetchError::DisallowedHost)?;
    if !hosts.contains(&target) { return Err(FetchError::DisallowedHost); }
    https_get(target, &format!("/{path}"), cap, true)
}

fn https_response(host: &str, path_and_query: &str, max_bytes: usize, short: bool, redirect: bool)
    -> Result<(Vec<u8>, Option<String>), FetchError>
{
    if host.is_empty() || !host.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
        || !path_and_query.starts_with('/') || path_and_query.chars().any(char::is_control) {
        return Err(FetchError::DisallowedHost);
    }
    let session_raw = unsafe {
        WinHttpOpen(
            w!("Margin/0.1"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    let session = match WinHttpHandle::new(session_raw) {
        Some(handle) => handle,
        None => {
            let fallback = unsafe {
                WinHttpOpen(
                    w!("Margin/0.1"),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                )
            };
            WinHttpHandle::new(fallback).ok_or_else(|| FetchError::Network {
                step: WinHttpStep::Open,
                code: last_win32_error(),
            })?
        }
    };

    let _ = unsafe {
        WinHttpSetTimeouts(
            session.as_ptr(),
            if short { 1800 } else { HTTP_RESOLVE_TIMEOUT_MS },
            if short { 1800 } else { HTTP_CONNECT_TIMEOUT_MS },
            if short { 1800 } else { HTTP_SEND_TIMEOUT_MS },
            if short { 1800 } else { HTTP_RECEIVE_TIMEOUT_MS },
        )
    };

    // Enable Happy Eyeballs IPv6-to-IPv4 fast fallback (Windows 10 1903+); ignore failure on older builds.
    let ipv6_fast_fallback: i32 = 1; // Win32 BOOL TRUE
    let _ = unsafe {
        WinHttpSetOption(
            Some(session.as_ptr()),
            WINHTTP_OPTION_IPV6_FAST_FALLBACK,
            Some(&ipv6_fast_fallback.to_ne_bytes()),
        )
    };

    // Prefer TLS 1.2 + TLS 1.3; fall back to TLS 1.2 on older Windows builds that reject TLS1_3.
    let tls_12_13: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
    if unsafe {
        WinHttpSetOption(
            Some(session.as_ptr()),
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            Some(&tls_12_13.to_ne_bytes()),
        )
    }
    .is_err()
    {
        let tls_12: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
        let _ = unsafe {
            WinHttpSetOption(
                Some(session.as_ptr()),
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                Some(&tls_12.to_ne_bytes()),
            )
        };
    }

    let host_wide = to_wide_null(host);
    let connect = WinHttpHandle::new(unsafe {
        WinHttpConnect(
            session.as_ptr(),
            PCWSTR(host_wide.as_ptr()),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        )
    })
    .ok_or_else(|| FetchError::Network {
        step: WinHttpStep::Connect,
        code: last_win32_error(),
    })?;

    let path_wide = to_wide_null(path_and_query);
    let request = WinHttpHandle::new(unsafe {
        WinHttpOpenRequest(
            connect.as_ptr(),
            w!("GET"),
            PCWSTR(path_wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    })
    .ok_or_else(|| FetchError::Network {
        step: WinHttpStep::OpenRequest,
        code: last_win32_error(),
    })?;

    // Never follow redirects to third-party hosts or plain HTTP.
    let no_redirects: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
    let _ = unsafe {
        WinHttpSetOption(
            Some(request.as_ptr()),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&no_redirects.to_ne_bytes()),
        )
    };

    let headers: Vec<u16> = "Accept: application/json\r\nAccept-Encoding: identity\r\n"
        .encode_utf16()
        .collect();
    unsafe { WinHttpSendRequest(request.as_ptr(), Some(&headers), None, 0, 0, 0) }.map_err(
        |err| FetchError::Network {
            step: WinHttpStep::SendRequest,
            code: win32_code_from_error(&err),
        },
    )?;

    unsafe { WinHttpReceiveResponse(request.as_ptr(), std::ptr::null_mut()) }.map_err(|err| {
        FetchError::Network {
            step: WinHttpStep::ReceiveResponse,
            code: win32_code_from_error(&err),
        }
    })?;

    let mut status_code: u32 = 0;
    let mut status_len: u32 = size_of::<u32>() as u32;
    let mut header_index: u32 = 0;
    unsafe {
        WinHttpQueryHeaders(
            request.as_ptr(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_len,
            &mut header_index,
        )
    }
    .map_err(|err| FetchError::Network {
        step: WinHttpStep::QueryHeaders,
        code: win32_code_from_error(&err),
    })?;

    if redirect && matches!(status_code, 301 | 302 | 303 | 307 | 308) {
        let mut location = [0u16; 2048];
        let mut len = size_of_val(&location) as u32;
        let mut index = 0;
        unsafe {
            WinHttpQueryHeaders(request.as_ptr(), WINHTTP_QUERY_LOCATION, PCWSTR::null(),
                Some(location.as_mut_ptr().cast()), &mut len, &mut index)
        }.map_err(|_| FetchError::DisallowedHost)?;
        let end = location.iter().position(|&word| word == 0).unwrap_or(location.len());
        let location = String::from_utf16(&location[..end]).map_err(|_| FetchError::DisallowedHost)?;
        return Ok((Vec::new(), Some(location)));
    }
    if status_code != 200 {
        return Err(FetchError::HttpStatus(status_code));
    }

    let mut body = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let mut available: u32 = 0;
        unsafe { WinHttpQueryDataAvailable(request.as_ptr(), &mut available) }.map_err(|err| {
            FetchError::Network {
                step: WinHttpStep::QueryDataAvailable,
                code: win32_code_from_error(&err),
            }
        })?;
        if available == 0 {
            break;
        }

        let to_read = (available as usize).min(buf.len());
        let mut bytes_read: u32 = 0;
        unsafe {
            WinHttpReadData(
                request.as_ptr(),
                buf.as_mut_ptr() as *mut c_void,
                to_read as u32,
                &mut bytes_read,
            )
        }
        .map_err(|err| FetchError::Network {
            step: WinHttpStep::ReadData,
            code: win32_code_from_error(&err),
        })?;
        if bytes_read == 0 {
            break;
        }

        let n = bytes_read as usize;
        if body.len().saturating_add(n) > max_bytes {
            return Err(FetchError::ResponseTooLarge);
        }
        body.extend_from_slice(&buf[..n]);
    }

    Ok((body, None))
}

fn fetch_open_meteo(
    city: &str,
    cached_location: Option<GeocodedCity>,
    units: WeatherUnits,
) -> Result<(GeocodedCity, ParsedForecast), FetchError> {
    let location = match cached_location {
        Some(loc) => loc,
        None => {
            let path = build_geocoding_path(city);
            let body = winhttp_https_get(GEOCODING_HOST, &path)?;
            parse_geocoding_response(&body, city)?
        }
    };

    let forecast_path = build_forecast_path(location.latitude, location.longitude, units);
    let forecast_body = winhttp_https_get(FORECAST_HOST, &forecast_path)?;
    let forecast = parse_forecast_response(&forecast_body, units)?;
    Ok((location, forecast))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutoDetectError {
    PermissionDenied,
    PermissionUnspecified,
    LocationTimedOut,
    LocationCancelled,
    LocationApi(u32),
    InvalidCoordinates,
    ReverseGeocode(FetchError),
    GeocodeVerify(FetchError),
}

impl AutoDetectError {
    /// Safe log tag that never includes coordinates, city names, URLs, or response content.
    fn log_label(self) -> String {
        match self {
            Self::PermissionDenied => "location permission denied".to_string(),
            Self::PermissionUnspecified => "location permission unspecified".to_string(),
            Self::LocationTimedOut => "location lookup timed out".to_string(),
            Self::LocationCancelled => "location lookup cancelled".to_string(),
            Self::LocationApi(code) => format!("windows location API error (0x{code:08x})"),
            Self::InvalidCoordinates => "invalid coordinates from location API".to_string(),
            Self::ReverseGeocode(err) => format!("reverse geocode: {}", err.log_label()),
            Self::GeocodeVerify(err) => format!("open-meteo verify: {}", err.log_label()),
        }
    }
}

struct RoMtaGuard {
    initialized: bool,
}

impl RoMtaGuard {
    fn init() -> Self {
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Self { initialized: true },
            Err(_) => Self { initialized: false },
        }
    }
}

impl Drop for RoMtaGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                RoUninitialize();
            }
        }
    }
}

fn is_detect_cancelled(cancel: &AtomicBool) -> bool {
    SHUTTING_DOWN.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst)
}

fn await_winrt_op<T>(
    op: &IAsyncOperation<T>,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<T, AutoDetectError>
where
    T: windows::core::RuntimeType + 'static,
{
    let (tx, rx) = mpsc::channel::<AsyncStatus>();
    let handler = AsyncOperationCompletedHandler::new(move |_op, status| {
        let _ = tx.send(status);
        Ok(())
    });
    op.SetCompleted(&handler)
        .map_err(|e| AutoDetectError::LocationApi(e.code().0 as u32))?;

    let deadline = Instant::now() + timeout;
    loop {
        if is_detect_cancelled(cancel) {
            let _ = op.Cancel();
            return Err(AutoDetectError::LocationCancelled);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = op.Cancel();
            return Err(AutoDetectError::LocationTimedOut);
        }
        let slice = remaining.min(Duration::from_millis(200));
        match rx.recv_timeout(slice) {
            Ok(AsyncStatus::Completed) => {
                return op
                    .GetResults()
                    .map_err(|e| AutoDetectError::LocationApi(e.code().0 as u32));
            }
            Ok(AsyncStatus::Canceled) => return Err(AutoDetectError::LocationCancelled),
            Ok(AsyncStatus::Error) => {
                let code = op.ErrorCode().map(|hr| hr.0 as u32).unwrap_or(0);
                return Err(AutoDetectError::LocationApi(code));
            }
            Ok(_) => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(AutoDetectError::LocationCancelled);
            }
        }
    }
}

/// Queries Windows Location once via WinRT `Windows.Devices.Geolocation`, respecting the
/// permission result and returning coordinates already rounded to 2 decimal places.
fn detect_windows_position(cancel: &AtomicBool) -> Result<(f64, f64), AutoDetectError> {
    let _ro = RoMtaGuard::init();

    let access_op = Geolocator::RequestAccessAsync()
        .map_err(|e| AutoDetectError::LocationApi(e.code().0 as u32))?;
    let status = await_winrt_op(&access_op, LOCATION_ACCESS_WAIT, cancel)?;

    match status {
        GeolocationAccessStatus::Allowed => {}
        GeolocationAccessStatus::Denied => return Err(AutoDetectError::PermissionDenied),
        _ => return Err(AutoDetectError::PermissionUnspecified),
    }

    if is_detect_cancelled(cancel) {
        return Err(AutoDetectError::LocationCancelled);
    }

    let locator = Geolocator::new().map_err(|e| AutoDetectError::LocationApi(e.code().0 as u32))?;
    let _ = locator.SetDesiredAccuracy(PositionAccuracy::Default);

    let pos_op = locator
        .GetGeopositionAsyncWithAgeAndTimeout(
            TimeSpan {
                Duration: LOCATION_MAX_AGE_TICKS,
            },
            TimeSpan {
                Duration: LOCATION_FIX_TIMEOUT_TICKS,
            },
        )
        .map_err(|e| AutoDetectError::LocationApi(e.code().0 as u32))?;
    let geoposition = await_winrt_op(&pos_op, LOCATION_FIX_WAIT, cancel)?;

    let point = geoposition
        .Coordinate()
        .and_then(|c| c.Point())
        .and_then(|p| p.Position())
        .map_err(|e| AutoDetectError::LocationApi(e.code().0 as u32))?;

    round_position_2dp(point.Latitude, point.Longitude).ok_or(AutoDetectError::InvalidCoordinates)
}

fn run_auto_detect_once(cancel: &AtomicBool) -> Result<(String, GeocodedCity), AutoDetectError> {
    if is_detect_cancelled(cancel) {
        return Err(AutoDetectError::LocationCancelled);
    }

    let (lat, lon) = detect_windows_position(cancel)?;
    if is_detect_cancelled(cancel) {
        return Err(AutoDetectError::LocationCancelled);
    }

    let path = build_reverse_geocode_path(lat, lon).ok_or(AutoDetectError::InvalidCoordinates)?;
    let body = winhttp_https_get(REVERSE_GEOCODE_HOST, &path)
        .map_err(AutoDetectError::ReverseGeocode)?;
    if is_detect_cancelled(cancel) {
        return Err(AutoDetectError::LocationCancelled);
    }

    let candidates =
        parse_reverse_geocode_candidates(&body).map_err(AutoDetectError::ReverseGeocode)?;

    resolve_first_geocodable_candidate(&candidates, |candidate| {
        if is_detect_cancelled(cancel) {
            return Err(FetchError::DisallowedHost);
        }
        let geocode_path = build_geocoding_path(candidate);
        let geocode_body = winhttp_https_get(GEOCODING_HOST, &geocode_path)?;
        parse_geocoding_response(&geocode_body, candidate)
    })
    .map_err(|err| {
        if is_detect_cancelled(cancel) {
            AutoDetectError::LocationCancelled
        } else {
            AutoDetectError::GeocodeVerify(err)
        }
    })
}

fn now_tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

fn local_hhmm() -> String {
    let st = unsafe { GetLocalTime() };
    format!("{:02}:{:02}", st.wHour, st.wMinute)
}

enum WeatherCmd {
    SetActive(bool),
    ApplyConfig(WeatherConfigSnapshot),
    AutoDetectFinished(Result<(String, GeocodedCity), AutoDetectError>),
    SystemResumed,
    Shutdown,
}

static LATEST: OnceLock<Mutex<WeatherPayload>> = OnceLock::new();
static CMD_TX: OnceLock<mpsc::Sender<WeatherCmd>> = OnceLock::new();
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn latest_lock() -> &'static Mutex<WeatherPayload> {
    LATEST.get_or_init(|| Mutex::new(WeatherPayload::default()))
}

pub fn init(app: AppHandle, initial_cfg: &MarginConfig, config_valid: bool) {
    let snapshot = WeatherConfigSnapshot::from_config(initial_cfg, config_valid);
    let initial_engine = WeatherEngine::new(snapshot);
    {
        let mut guard = latest_lock().lock().unwrap_or_else(|p| p.into_inner());
        *guard = initial_engine.payload();
    }

    let (tx, rx) = mpsc::channel::<WeatherCmd>();
    let worker_tx = tx.clone();
    if CMD_TX.set(tx).is_err() {
        return;
    }

    if let Err(e) = thread::Builder::new()
        .name("margin-weather".to_string())
        .spawn(move || run_worker(app, worker_tx, rx, initial_engine))
    {
        logger::error(format!("weather: failed to spawn worker thread: {e}"));
    }
}

pub fn set_active(active: bool) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(WeatherCmd::SetActive(active));
    }
}

pub fn apply_config(cfg: &MarginConfig) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(WeatherCmd::ApplyConfig(WeatherConfigSnapshot::from_config(cfg, true)));
    }
}

/// Major cities and regions for the Settings city list, keyed by ISO 3166 region code. The first
/// city of each region is its fallback when Auto has no location fix.
pub const MAJOR_CITIES: &[(&str, &str)] = &[
    ("VN", "Hanoi"), ("VN", "Ho Chi Minh City"), ("VN", "Da Nang"), ("VN", "Hai Phong"), ("VN", "Can Tho"),
    ("US", "New York"), ("US", "Los Angeles"), ("US", "Chicago"), ("US", "San Francisco"),
    ("US", "Seattle"), ("US", "Washington"), ("US", "Houston"), ("US", "Miami"),
    ("CA", "Toronto"), ("CA", "Vancouver"), ("CA", "Montreal"), ("MX", "Mexico City"),
    ("BR", "São Paulo"), ("BR", "Rio de Janeiro"), ("AR", "Buenos Aires"), ("CL", "Santiago"),
    ("CO", "Bogotá"), ("PE", "Lima"),
    ("GB", "London"), ("GB", "Manchester"), ("IE", "Dublin"), ("FR", "Paris"), ("DE", "Berlin"),
    ("DE", "Munich"), ("NL", "Amsterdam"), ("BE", "Brussels"), ("ES", "Madrid"), ("ES", "Barcelona"),
    ("PT", "Lisbon"), ("IT", "Rome"), ("IT", "Milan"), ("CH", "Zurich"), ("AT", "Vienna"),
    ("SE", "Stockholm"), ("NO", "Oslo"), ("DK", "Copenhagen"), ("FI", "Helsinki"), ("PL", "Warsaw"),
    ("CZ", "Prague"), ("HU", "Budapest"), ("RO", "Bucharest"), ("GR", "Athens"), ("UA", "Kyiv"),
    ("RU", "Moscow"), ("TR", "Istanbul"),
    ("EG", "Cairo"), ("MA", "Casablanca"), ("NG", "Lagos"), ("KE", "Nairobi"), ("ZA", "Johannesburg"),
    ("ZA", "Cape Town"), ("AE", "Dubai"), ("SA", "Riyadh"), ("IL", "Tel Aviv"), ("QA", "Doha"),
    ("IN", "New Delhi"), ("IN", "Mumbai"), ("IN", "Bengaluru"), ("PK", "Karachi"), ("BD", "Dhaka"),
    ("CN", "Beijing"), ("CN", "Shanghai"), ("CN", "Shenzhen"), ("HK", "Hong Kong"), ("TW", "Taipei"),
    ("JP", "Tokyo"), ("JP", "Osaka"), ("KR", "Seoul"), ("KR", "Busan"), ("TH", "Bangkok"),
    ("MY", "Kuala Lumpur"), ("SG", "Singapore"), ("ID", "Jakarta"), ("PH", "Manila"),
    ("KH", "Phnom Penh"), ("LA", "Vientiane"), ("MM", "Yangon"),
    ("AU", "Sydney"), ("AU", "Melbourne"), ("NZ", "Auckland"),
];

/// The fallback city for a Windows region code (`GetUserDefaultGeoName`), if listed.
pub fn city_for_region(code: &str) -> Option<&'static str> {
    MAJOR_CITIES
        .iter()
        .find(|(region, _)| region.eq_ignore_ascii_case(code.trim()))
        .map(|(_, city)| *city)
}

#[link(name = "kernel32")]
extern "system" {
    fn GetUserDefaultGeoName(geo_name: *mut u16, geo_name_count: i32) -> i32;
}

fn region_fallback_city() -> Option<&'static str> {
    let mut buf = [0u16; 16];
    let len = unsafe { GetUserDefaultGeoName(buf.as_mut_ptr(), buf.len() as i32) };
    let code = String::from_utf16_lossy(&buf[..(len.max(1) as usize - 1).min(buf.len())]);
    city_for_region(&code)
}

static FALLBACK_CITY: Mutex<Option<&'static str>> = Mutex::new(None);

fn set_fallback_city(city: Option<&'static str>) {
    *FALLBACK_CITY.lock().unwrap_or_else(|p| p.into_inner()) = city;
}

/// The region city Auto fell back to because Windows location gave no fix, if it did.
pub fn fallback_city() -> Option<&'static str> {
    *FALLBACK_CITY.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn on_system_resume() {
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return;
    }
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(WeatherCmd::SystemResumed);
    }
}

pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(WeatherCmd::Shutdown);
    }
}

pub fn current_payload() -> WeatherPayload {
    latest_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

fn publish_and_emit(app: &AppHandle, payload: WeatherPayload) {
    let changed = {
        let mut guard = latest_lock().lock().unwrap_or_else(|p| p.into_inner());
        let changed = *guard != payload;
        *guard = payload.clone();
        changed
    };

    if !changed {
        return;
    }

    crate::ui::widgets::notify_weather_updated(app, payload);
    // Settings notes a region fallback under the city field.
    let _ = app.run_on_main_thread(crate::settings::weather_changed);
}

fn apply_cmd(
    engine: &mut WeatherEngine,
    cmd: WeatherCmd,
    now_ms: u64,
    pending_detect: &mut Option<Result<(String, GeocodedCity), AutoDetectError>>,
) -> (bool, bool) {
    match cmd {
        WeatherCmd::SetActive(active) => (engine.set_active(active, now_ms), false),
        WeatherCmd::ApplyConfig(snapshot) => (engine.apply_config(snapshot, now_ms), false),
        WeatherCmd::AutoDetectFinished(res) => {
            *pending_detect = Some(res);
            (false, false)
        }
        WeatherCmd::SystemResumed => {
            engine.on_resume(now_ms);
            (false, false)
        }
        WeatherCmd::Shutdown => (false, true),
    }
}

fn sync_auto_detect_cancel(engine: &WeatherEngine, cancel_slot: &mut Option<Arc<AtomicBool>>) {
    if !engine.auto_detect_in_flight {
        if let Some(flag) = cancel_slot.take() {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

fn handle_auto_detect_result(
    engine: &mut WeatherEngine,
    result: Result<(String, GeocodedCity), AutoDetectError>,
    now_ms: u64,
) -> bool {
    if !engine.can_commit_auto_detect() {
        engine.on_auto_detect_failed();
        return false;
    }

    // Auto: the detected city drives the card without touching the saved one.
    if engine.auto_location {
        return match result {
            Ok((city, location)) => {
                set_fallback_city(None);
                logger::info("weather: using the detected city (Auto)");
                engine.on_auto_city(city, Some(location), now_ms)
            }
            Err(AutoDetectError::LocationCancelled) => {
                engine.on_auto_detect_failed();
                false
            }
            Err(err) => match region_fallback_city() {
                Some(city) => {
                    logger::info(format!(
                        "weather: location unavailable ({}); using the region's main city",
                        err.log_label()
                    ));
                    set_fallback_city(Some(city));
                    engine.on_auto_city(city.to_string(), None, now_ms)
                }
                None => {
                    logger::warn(format!(
                        "weather: location unavailable ({}) and no city for this region",
                        err.log_label()
                    ));
                    engine.on_auto_detect_failed();
                    false
                }
            },
        };
    }

    match result {
        Ok((city, location)) => match config::save_weather_city_if_unset(&city) {
            Ok(SaveWeatherCityOutcome::Written { persisted }) => {
                if persisted {
                    logger::info("weather: auto-detected city saved to config.toml");
                }
                engine.on_auto_detect_committed(city, location, now_ms)
            }
            Ok(SaveWeatherCityOutcome::AlreadyConfigured) => {
                logger::info("weather: skipped auto-detected city (city already configured)");
                engine.on_auto_detect_failed();
                false
            }
            Ok(SaveWeatherCityOutcome::WidgetInactive) => {
                engine.on_auto_detect_failed();
                false
            }
            Ok(SaveWeatherCityOutcome::ConfigBroken) => {
                logger::warn("weather: skipped saving auto-detected city (config.toml is invalid)");
                engine.on_auto_detect_failed();
                false
            }
            Err(err) => {
                logger::warn(format!(
                    "weather: failed to save auto-detected city ({err})"
                ));
                engine.on_auto_detect_failed();
                false
            }
        },
        Err(AutoDetectError::LocationCancelled) => {
            engine.on_auto_detect_failed();
            false
        }
        Err(err @ (AutoDetectError::PermissionDenied | AutoDetectError::PermissionUnspecified)) => {
            logger::info(format!(
                "weather: city auto-detection skipped ({})",
                err.log_label()
            ));
            engine.on_auto_detect_failed();
            false
        }
        Err(err) => {
            logger::warn(format!(
                "weather: city auto-detection failed ({})",
                err.log_label()
            ));
            engine.on_auto_detect_failed();
            false
        }
    }
}

fn run_worker(
    app: AppHandle,
    worker_tx: mpsc::Sender<WeatherCmd>,
    rx: mpsc::Receiver<WeatherCmd>,
    mut engine: WeatherEngine,
) {
    logger::info("weather: worker started");

    let mut auto_detect_cancel: Option<Arc<AtomicBool>> = None;
    let mut pending_detect: Option<Result<(String, GeocodedCity), AutoDetectError>> = None;

    loop {
        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            break;
        }

        // Drain any already-queued commands before deciding whether to detect, fetch, or sleep.
        let mut payload_dirty = false;
        let mut stop = false;
        while let Ok(cmd) = rx.try_recv() {
            let (dirty, should_stop) =
                apply_cmd(&mut engine, cmd, now_tick_ms(), &mut pending_detect);
            payload_dirty |= dirty;
            if should_stop {
                stop = true;
                break;
            }
        }
        sync_auto_detect_cancel(&engine, &mut auto_detect_cancel);
        if stop || SHUTTING_DOWN.load(Ordering::SeqCst) {
            break;
        }

        // Process any completed auto-detection AFTER applying all queued config/active updates
        // so user edits or widget disables always supersede an in-flight detection.
        if let Some(detect_res) = pending_detect.take() {
            auto_detect_cancel = None;
            if handle_auto_detect_result(&mut engine, detect_res, now_tick_ms()) {
                payload_dirty = true;
            }
        }

        if payload_dirty {
            publish_and_emit(&app, engine.payload());
        }

        if engine.begin_auto_detect() {
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_for_thread = Arc::clone(&cancel);
            let tx_for_thread = worker_tx.clone();
            match thread::Builder::new()
                .name("margin-weather-locate".to_string())
                .spawn(move || {
                    let result = run_auto_detect_once(&cancel_for_thread);
                    let _ = tx_for_thread.send(WeatherCmd::AutoDetectFinished(result));
                }) {
                Ok(_) => {
                    auto_detect_cancel = Some(cancel);
                }
                Err(e) => {
                    engine.on_auto_detect_failed();
                    logger::warn(format!("weather: failed to spawn city detection thread: {e}"));
                }
            }
        }

        let now = now_tick_ms();
        if engine.active && engine.configured_city.is_some() && engine.scheduler.is_due(now) {
            let fetch_gen = engine.generation;
            let city = engine.configured_city.clone().expect("checked above");
            let cached_loc = engine.cached_location_for_current_city();
            let units = engine.units;

            let result = fetch_open_meteo(&city, cached_loc, units);
            if SHUTTING_DOWN.load(Ordering::SeqCst) {
                break;
            }

            // Apply any commands that arrived during the network call BEFORE committing results
            // so a disable or city/units change supersedes the in-flight response cleanly.
            let mut post_dirty = false;
            while let Ok(cmd) = rx.try_recv() {
                let (dirty, should_stop) =
                    apply_cmd(&mut engine, cmd, now_tick_ms(), &mut pending_detect);
                post_dirty |= dirty;
                if should_stop {
                    stop = true;
                    break;
                }
            }
            sync_auto_detect_cancel(&engine, &mut auto_detect_cancel);
            if stop || SHUTTING_DOWN.load(Ordering::SeqCst) {
                break;
            }

            let finished_at = now_tick_ms();
            match result {
                Ok((location, forecast)) => {
                    let updated_at = local_hhmm();
                    if engine.on_fetch_success(
                        fetch_gen,
                        location,
                        forecast,
                        units,
                        updated_at,
                        finished_at,
                    ) {
                        logger::info("weather: reading updated");
                        post_dirty = true;
                    }
                }
                Err(err) => {
                    if engine.on_fetch_failure(fetch_gen, err, finished_at) {
                        post_dirty = true;
                    }
                    let next_delay_s = engine
                        .scheduler
                        .wait_duration(finished_at)
                        .map_or(0, |d| d.as_secs());
                    logger::warn(format!(
                        "weather: fetch failed ({}); next retry in {}s",
                        err.log_label(),
                        next_delay_s
                    ));
                }
            }

            if post_dirty {
                publish_and_emit(&app, engine.payload());
            }
            continue;
        }

        // Wait until either a command arrives or the next scheduled fetch deadline.
        let wait_opt = if engine.active && engine.configured_city.is_some() {
            engine.scheduler.wait_duration(now_tick_ms())
        } else {
            None
        };

        match wait_opt {
            None => match rx.recv() {
                Ok(cmd) => {
                    let (dirty, should_stop) =
                        apply_cmd(&mut engine, cmd, now_tick_ms(), &mut pending_detect);
                    sync_auto_detect_cancel(&engine, &mut auto_detect_cancel);
                    if dirty {
                        publish_and_emit(&app, engine.payload());
                    }
                    if should_stop {
                        break;
                    }
                }
                Err(_) => break,
            },
            Some(wait) => {
                let before_tick = now_tick_ms();
                let before_inst = Instant::now();
                match rx.recv_timeout(wait) {
                    Ok(cmd) => {
                        let (dirty, should_stop) =
                            apply_cmd(&mut engine, cmd, now_tick_ms(), &mut pending_detect);
                        sync_auto_detect_cancel(&engine, &mut auto_detect_cancel);
                        if dirty {
                            publish_and_emit(&app, engine.payload());
                        }
                        if should_stop {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let after_tick = now_tick_ms();
                        let tick_elapsed = after_tick.saturating_sub(before_tick);
                        let inst_elapsed = before_inst.elapsed().as_millis() as u64;
                        let wait_ms = wait.as_millis() as u64;
                        // Detect sleep/hibernation jump even if WM_POWERBROADCAST has not arrived yet.
                        if tick_elapsed > wait_ms.saturating_add(SLEEP_JUMP_THRESHOLD_MS)
                            || tick_elapsed > inst_elapsed.saturating_add(SLEEP_JUMP_THRESHOLD_MS)
                        {
                            engine.on_resume(after_tick);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
    }

    if let Some(flag) = auto_detect_cancel.take() {
        flag.store(true, Ordering::SeqCst);
    }
    logger::info("weather: worker stopped");
}

#[cfg(test)]
mod tests {

    #[test]
    fn auto_location_drives_the_card_keeps_the_saved_city_and_falls_back_by_region() {
        let snap = |city: Option<&str>, auto: bool| WeatherConfigSnapshot {
            city: city.map(str::to_string),
            units: WeatherUnits::Celsius,
            config_active: true,
            config_valid: true,
            auto_location: auto,
        };
        let hanoi = GeocodedCity { name: "Hanoi".into(), latitude: 21.03, longitude: 105.85 };

        // Off: a saved city never triggers detection (unchanged behaviour).
        let mut off = WeatherEngine::new(snap(Some("London"), false));
        off.set_active(true, 1_000);
        assert!(!off.should_start_auto_detect());

        // On: detects even with a saved city, and the detected city takes over at once.
        let mut auto = WeatherEngine::new(snap(Some("London"), true));
        auto.set_active(true, 1_000);
        assert!(auto.begin_auto_detect());
        assert!(auto.on_auto_city("Hanoi".into(), Some(hanoi.clone()), 2_000));
        assert_eq!(auto.payload().configured_city.as_deref(), Some("Hanoi"));
        assert_eq!(auto.cached_location_for_current_city(), Some(hanoi));
        // A config reload with the saved city does not replace the detected one...
        assert!(!auto.apply_config(snap(Some("London"), true), 3_000));
        assert_eq!(auto.payload().configured_city.as_deref(), Some("Hanoi"));
        // ...and turning Auto off returns to the saved city.
        assert!(auto.apply_config(snap(Some("London"), false), 4_000));
        assert_eq!(auto.payload().configured_city.as_deref(), Some("London"));
        // Turning it back on detects again.
        auto.apply_config(snap(Some("London"), true), 5_000);
        assert!(auto.begin_auto_detect());

        // Denied location: the region's main city, geocoded later by name.
        let mut denied = WeatherEngine::new(snap(None, true));
        denied.set_active(true, 1_000);
        assert!(denied.begin_auto_detect());
        assert!(denied.on_auto_city(city_for_region("vn").unwrap().into(), None, 2_000));
        assert_eq!(denied.payload().configured_city.as_deref(), Some("Hanoi"));
        assert_eq!(denied.cached_location_for_current_city(), None);
        assert_eq!(city_for_region("US"), Some("New York"));
        assert_eq!(city_for_region("XX"), None);
    }

    use super::*;

    #[test]
    fn percent_encoding_and_url_builders_handle_utf8_and_block_query_injection() {
        assert_eq!(
            percent_encode_query_value("Ho Chi Minh City"),
            "Ho%20Chi%20Minh%20City"
        );
        assert_eq!(
            percent_encode_query_value("Hồ Chí Minh"),
            "H%E1%BB%93%20Ch%C3%AD%20Minh"
        );
        assert_eq!(
            percent_encode_query_value("Tokyo&count=99#frag?x=1"),
            "Tokyo%26count%3D99%23frag%3Fx%3D1"
        );
        assert_eq!(
            build_geocoding_path("Ho Chi Minh City"),
            "/v1/search?name=Ho%20Chi%20Minh%20City&count=1&language=en&format=json"
        );
        assert_eq!(
            build_forecast_path(10.82302, 106.62965, WeatherUnits::Celsius),
            "/v1/forecast?latitude=10.8230&longitude=106.6296&current=temperature_2m,apparent_temperature,weather_code,is_day&daily=temperature_2m_max,temperature_2m_min,weather_code&hourly=temperature_2m,weather_code,is_day&temperature_unit=celsius&timezone=auto&timeformat=unixtime&forecast_days=5"
        );
        assert_eq!(
            build_forecast_path(35.6895, 139.6917, WeatherUnits::Fahrenheit),
            "/v1/forecast?latitude=35.6895&longitude=139.6917&current=temperature_2m,apparent_temperature,weather_code,is_day&daily=temperature_2m_max,temperature_2m_min,weather_code&hourly=temperature_2m,weather_code,is_day&temperature_unit=fahrenheit&timezone=auto&timeformat=unixtime&forecast_days=5"
        );
    }

    #[test]
    fn geocoding_parser_handles_valid_not_found_untrusted_text_and_malformed() {
        let valid = br#"{
            "results": [
                {
                    "id": 1566083,
                    "name": "Ho Chi Minh City",
                    "latitude": 10.82302,
                    "longitude": 106.62965
                }
            ]
        }"#;
        let loc = parse_geocoding_response(valid, "hcmc").expect("valid geocoding");
        assert_eq!(loc.name, "Ho Chi Minh City");
        assert!((loc.latitude - 10.82302).abs() < 1e-6);
        assert!((loc.longitude - 106.62965).abs() < 1e-6);

        // Untrusted city name with control chars, bidi override, and excessive length is sanitized.
        let untrusted = format!(
            r#"{{"results":[{{"name":"  \u202EHo\tChi\n\u200BMinh {} ","latitude":10.8,"longitude":106.6}}]}}"#,
            "X".repeat(120)
        );
        let cleaned = parse_geocoding_response(untrusted.as_bytes(), "fallback")
            .expect("untrusted name sanitized");
        assert!(cleaned.name.starts_with("Ho Chi Minh "));
        assert!(!cleaned.name.contains('\u{202E}'));
        assert!(!cleaned.name.contains('\u{200B}'));
        assert!(!cleaned.name.contains('\n'));
        assert!(cleaned.name.chars().count() <= MAX_DISPLAY_CITY_CHARS);

        // Missing or empty results -> CityNotFound.
        assert_eq!(
            parse_geocoding_response(br#"{"generationtime_ms":0.2}"#, "Nowhere"),
            Err(FetchError::CityNotFound)
        );
        assert_eq!(
            parse_geocoding_response(br#"{"results":[]}"#, "Nowhere"),
            Err(FetchError::CityNotFound)
        );

        // Open-Meteo error JSON, out-of-range coords, broken JSON, empty, and oversized.
        assert_eq!(
            parse_geocoding_response(br#"{"error":true,"reason":"bad"}"#, "x"),
            Err(FetchError::InvalidResponse)
        );
        assert_eq!(
            parse_geocoding_response(
                br#"{"results":[{"name":"Bad","latitude":95.0,"longitude":0.0}]}"#,
                "x"
            ),
            Err(FetchError::InvalidResponse)
        );
        assert_eq!(
            parse_geocoding_response(
                br#"{"results":[{"name":"Bad","latitude":0.0,"longitude":-181.0}]}"#,
                "x"
            ),
            Err(FetchError::InvalidResponse)
        );
        assert_eq!(
            parse_geocoding_response(b"{not json", "x"),
            Err(FetchError::InvalidResponse)
        );
        assert_eq!(
            parse_geocoding_response(b"", "x"),
            Err(FetchError::InvalidResponse)
        );
        let huge = vec![b' '; MAX_RESPONSE_BYTES + 1];
        assert_eq!(
            parse_geocoding_response(&huge, "x"),
            Err(FetchError::ResponseTooLarge)
        );
    }

    #[test]
    fn forecast_parser_handles_valid_units_missing_daily_and_rejects_bad_data() {
        let valid_c = br#"{
            "current": {
                "temperature_2m": 31.4,
                "weather_code": 2,
                "is_day": 1
            },
            "daily": {
                "temperature_2m_max": [33.6],
                "temperature_2m_min": [25.2]
            }
        }"#;
        let parsed =
            parse_forecast_response(valid_c, WeatherUnits::Celsius).expect("valid forecast");
        assert!((parsed.temperature - 31.4).abs() < 1e-6);
        assert_eq!(parsed.high, Some(33.6));
        assert_eq!(parsed.low, Some(25.2));
        assert_eq!(parsed.weather_code, 2);
        assert!(parsed.is_day);

        // Night + Fahrenheit + missing daily arrays still yields a valid current reading.
        let valid_f_night = br#"{
            "current": {
                "temperature_2m": 88.7,
                "weather_code": 0,
                "is_day": 0
            },
            "daily": {
                "temperature_2m_max": [null],
                "temperature_2m_min": []
            }
        }"#;
        let parsed_f = parse_forecast_response(valid_f_night, WeatherUnits::Fahrenheit)
            .expect("valid fahrenheit night forecast");
        assert!((parsed_f.temperature - 88.7).abs() < 1e-6);
        assert_eq!(parsed_f.high, None);
        assert_eq!(parsed_f.low, None);
        assert!(!parsed_f.is_day);

        // Out-of-range temperature, negative weather_code, bad is_day, error flag, malformed JSON.
        for bad in [
            br#"{"error":true,"reason":"oops"}"#.as_slice(),
            br#"{"current":{"temperature_2m":999.0,"weather_code":0,"is_day":1}}"#,
            br#"{"current":{"temperature_2m":-500.0,"weather_code":0,"is_day":1}}"#,
            br#"{"current":{"temperature_2m":20.0,"weather_code":-1,"is_day":1}}"#,
            br#"{"current":{"temperature_2m":20.0,"weather_code":0,"is_day":2}}"#,
            br#"{"current":{"weather_code":0}}"#,
            br#"{}"#,
            b"not json",
        ] {
            assert_eq!(
                parse_forecast_response(bad, WeatherUnits::Celsius),
                Err(FetchError::InvalidResponse),
                "expected invalid forecast payload to be rejected"
            );
        }

        let huge = vec![b' '; MAX_RESPONSE_BYTES + 1];
        assert_eq!(
            parse_forecast_response(&huge, WeatherUnits::Celsius),
            Err(FetchError::ResponseTooLarge)
        );
    }

    #[test]
    fn hourly_forecast_uses_requested_horizons_and_keeps_missing_slots() {
        let payload = br#"{
            "current": {"time": 1704068100, "temperature_2m": 21.5, "weather_code": 0},
            "hourly": {
                "time": [1704079800, 1704090600, 1704101400],
                "temperature_2m": [23.0, null, 19.0],
                "weather_code": [1, 3, 0],
                "is_day": [1, 1, 0]
            }
        }"#;
        let forecast = parse_forecast_response(payload, WeatherUnits::Celsius).unwrap();
        let cache = CachedReading::from_forecast(
            "City".into(),
            &forecast,
            WeatherUnits::Celsius,
            "00:15".into(),
        );
        let reading = cache.to_reading(WeatherUnits::Fahrenheit);
        assert_eq!(reading.forecast[0].map(|point| point.temperature), Some(73));
        assert!(reading.forecast[1].is_none());
        assert_eq!(
            reading.forecast[2],
            Some(HourlyForecast {
                temperature: 66,
                icon: WeatherIcon::ClearNight
            })
        );
    }

    #[test]
    fn wmo_weather_code_mapping_covers_all_standard_codes_day_night_and_fallback() {
        assert_eq!(map_wmo_code(0, true), ("Clear", WeatherIcon::ClearDay));
        assert_eq!(map_wmo_code(0, false), ("Clear", WeatherIcon::ClearNight));
        assert_eq!(
            map_wmo_code(1, true),
            ("Mostly clear", WeatherIcon::PartlyCloudyDay)
        );
        assert_eq!(
            map_wmo_code(1, false),
            ("Mostly clear", WeatherIcon::PartlyCloudyNight)
        );
        assert_eq!(
            map_wmo_code(2, true),
            ("Partly cloudy", WeatherIcon::PartlyCloudyDay)
        );
        assert_eq!(
            map_wmo_code(2, false),
            ("Partly cloudy", WeatherIcon::PartlyCloudyNight)
        );
        assert_eq!(map_wmo_code(3, true), ("Overcast", WeatherIcon::Cloudy));

        for fog in [45, 48] {
            assert_eq!(map_wmo_code(fog, true), ("Fog", WeatherIcon::Fog));
        }
        for drizzle in [51, 53, 55, 56, 57] {
            let (label, icon) = map_wmo_code(drizzle, true);
            assert!(!label.is_empty());
            assert_eq!(icon, WeatherIcon::Drizzle);
        }
        for rain in [61, 63, 65, 66, 67, 80, 81, 82] {
            let (label, icon) = map_wmo_code(rain, false);
            assert!(!label.is_empty());
            assert_eq!(icon, WeatherIcon::Rain);
        }
        for snow in [71, 73, 75, 77, 85, 86] {
            let (label, icon) = map_wmo_code(snow, true);
            assert!(!label.is_empty());
            assert_eq!(icon, WeatherIcon::Snow);
        }
        assert_eq!(
            map_wmo_code(95, true),
            ("Thunderstorm", WeatherIcon::Thunderstorm)
        );
        for hail in [96, 99] {
            assert_eq!(
                map_wmo_code(hail, false),
                ("Thunderstorm with hail", WeatherIcon::Thunderstorm)
            );
        }
        // Unrecognized WMO code falls back safely.
        assert_eq!(map_wmo_code(42, true), ("Unknown", WeatherIcon::Cloudy));
        assert_eq!(map_wmo_code(999, false), ("Unknown", WeatherIcon::Cloudy));
    }

    #[test]
    fn scheduler_enforces_30min_cadence_exponential_backoff_cap_and_sleep_resume_without_tight_loop() {
        let mut s = WeatherScheduler::new();

        // Inactive or no city -> never due.
        s.on_become_active(1_000, false, false);
        assert_eq!(s.next_due_ms(), None);
        assert!(!s.is_due(1_000));

        // Active with city -> due immediately.
        s.on_become_active(1_000, true, false);
        assert!(s.is_due(1_000));

        // Success -> scheduled 30 minutes from completion.
        s.on_success(1_200);
        assert_eq!(s.consecutive_failures(), 0);
        assert_eq!(s.next_due_ms(), Some(1_200 + REFRESH_INTERVAL_MS));
        assert!(!s.is_due(1_200 + REFRESH_INTERVAL_MS - 1));
        assert!(s.is_due(1_200 + REFRESH_INTERVAL_MS));

        // Transient failures back off monotonically up to the 30-minute cap.
        let mut now = 10_000_000;
        for &expected_delay in &BACKOFF_SCHEDULE_MS {
            s.on_failure(now, false);
            assert_eq!(s.next_due_ms(), Some(now + expected_delay));
            assert!(!s.is_due(now + expected_delay - 1));
            assert!(s.is_due(now + expected_delay));
            now += expected_delay;
        }
        // Further failures stay capped at 30 minutes (no overflow, no reset to tight loop).
        s.on_failure(now, false);
        assert_eq!(s.next_due_ms(), Some(now + REFRESH_INTERVAL_MS));

        // Sleep/resume while on long backoff: retries once after RESUME_SETTLE_MS (never at t=0),
        // and duplicate resume notifications coalesce without looping.
        let wake_t = now + 500_000; // slept ~8 min
        s.on_resume(wake_t);
        assert_eq!(s.next_due_ms(), Some(wake_t + RESUME_SETTLE_MS));
        assert!(!s.is_due(wake_t));
        // Duplicate wake notification 100ms later does not fire immediately.
        s.on_resume(wake_t + 100);
        assert!(!s.is_due(wake_t + 100));
        assert!(s.is_due(wake_t + RESUME_SETTLE_MS));

        // Sleep/resume across a 4-hour gap after a successful fetch: schedules ONE fetch after
        // RESUME_SETTLE_MS (never multiple catch-up bursts).
        s.on_success(wake_t + RESUME_SETTLE_MS);
        let after_long_sleep = wake_t + RESUME_SETTLE_MS + 4 * 3_600_000;
        s.on_resume(after_long_sleep);
        assert_eq!(s.next_due_ms(), Some(after_long_sleep + RESUME_SETTLE_MS));
        assert!(!s.is_due(after_long_sleep));

        // Short sleep while reading is still fresh: leaves 30-minute deadline unchanged.
        let ok_t = after_long_sleep + 20_000;
        s.on_success(ok_t);
        let expected_due = ok_t + REFRESH_INTERVAL_MS;
        s.on_resume(ok_t + 120_000);
        assert_eq!(s.next_due_ms(), Some(expected_due));

        // CityNotFound backs off straight to 30 minutes (no tight loop for typos).
        let mut s2 = WeatherScheduler::new();
        s2.on_become_active(100, true, false);
        s2.on_failure(200, true);
        assert_eq!(s2.next_due_ms(), Some(200 + REFRESH_INTERVAL_MS));

        // Rapid disable/re-enable while offline respects backoff floor (no tight loop).
        s2.on_become_inactive();
        assert_eq!(s2.next_due_ms(), None);
        s2.on_become_active(500, true, false);
        assert_eq!(s2.next_due_ms(), Some(200 + BACKOFF_SCHEDULE_MS[0]));
        assert!(!s2.is_due(500));
    }

    #[test]
    fn engine_keeps_last_good_reading_offline_converts_units_and_clears_on_city_change() {
        let mut engine = WeatherEngine::new(WeatherConfigSnapshot {
            city: None,
            units: WeatherUnits::Celsius,
            config_active: true,
            config_valid: true,
            auto_location: false,
        });
        assert_eq!(engine.payload().status, WeatherStatus::NoCity);

        // Activating with no city never schedules a request.
        engine.set_active(true, 1_000);
        assert_eq!(engine.scheduler.next_due_ms(), None);

        // Configuring a city schedules immediate fetch and switches to Loading.
        assert!(engine.apply_config(
            WeatherConfigSnapshot {
                city: Some("Ho Chi Minh City".to_string()),
                units: WeatherUnits::Celsius,
                config_active: true,
                config_valid: true,
                auto_location: false,
            },
            2_000
        ));
        assert_eq!(engine.payload().status, WeatherStatus::Loading);
        assert!(engine.scheduler.is_due(2_000));

        // Failure with no reading yet -> Unavailable.
        let gen1 = engine.generation;
        assert!(engine.on_fetch_failure(
            gen1,
            FetchError::Network {
                step: WinHttpStep::SendRequest,
                code: 12002,
            },
            2_500
        ));
        let p_unavail = engine.payload();
        assert_eq!(p_unavail.status, WeatherStatus::Unavailable);
        assert!(p_unavail.offline);
        assert!(p_unavail.reading.is_none());

        // Successful fetch stores reading in memory and clears offline.
        let loc = GeocodedCity {
            name: "Ho Chi Minh City".to_string(),
            latitude: 10.823,
            longitude: 106.630,
        };
        let fc = ParsedForecast {
            forecast: [None; 3],
            feels_like: None,
            days: [None; 4],
            temperature: 30.0,
            high: Some(34.0),
            low: Some(25.0),
            weather_code: 2,
            is_day: true,
        };
        assert!(engine.on_fetch_success(
            gen1,
            loc.clone(),
            fc,
            WeatherUnits::Celsius,
            "14:30".to_string(),
            35_000
        ));
        let p_ready = engine.payload();
        assert_eq!(p_ready.status, WeatherStatus::Ready);
        assert!(!p_ready.offline);
        let r = p_ready.reading.expect("reading present");
        assert_eq!(r.city, "Ho Chi Minh City");
        assert_eq!(r.temperature, 30);
        assert_eq!(r.high, Some(34));
        assert_eq!(r.low, Some(25));
        assert_eq!(r.condition, "Partly cloudy");
        assert_eq!(r.icon, WeatherIcon::PartlyCloudyDay);
        assert_eq!(r.updated_at, "14:30");

        // Subsequent failure keeps last good reading and marks offline with its timestamp.
        assert!(engine.on_fetch_failure(
            gen1,
            FetchError::Network {
                step: WinHttpStep::ReceiveResponse,
                code: 12002,
            },
            35_000 + REFRESH_INTERVAL_MS
        ));
        let p_offline = engine.payload();
        assert_eq!(p_offline.status, WeatherStatus::Ready);
        assert!(p_offline.offline);
        assert_eq!(p_offline.reading.as_ref().unwrap().updated_at, "14:30");

        // Switching units keeps cached coordinates & reading (converted) and schedules a fetch.
        assert!(engine.apply_config(
            WeatherConfigSnapshot {
                city: Some("Ho Chi Minh City".to_string()),
                units: WeatherUnits::Fahrenheit,
                config_active: true,
                config_valid: true,
                auto_location: false,
            },
            40_000 + REFRESH_INTERVAL_MS
        ));
        assert!(engine.cached_location_for_current_city().is_some());
        assert!(engine.scheduler.is_due(40_000 + REFRESH_INTERVAL_MS));
        let p_f = engine.payload();
        assert_eq!(p_f.reading.as_ref().unwrap().temperature, 86); // 30°C -> 86°F
        assert_eq!(p_f.reading.as_ref().unwrap().high, Some(93)); // 34°C -> 93.2°F -> 93
        assert_eq!(p_f.reading.as_ref().unwrap().low, Some(77)); // 25°C -> 77°F

        // Stale in-flight fetch from previous generation is discarded.
        assert!(!engine.on_fetch_success(
            gen1,
            loc,
            ParsedForecast {
                forecast: [None; 3],
                feels_like: None,
                days: [None; 4],
                temperature: 10.0,
                high: None,
                low: None,
                weather_code: 0,
                is_day: true,
            },
            WeatherUnits::Celsius,
            "15:00".to_string(),
            41_000 + REFRESH_INTERVAL_MS
        ));
        assert_eq!(engine.payload().reading.as_ref().unwrap().temperature, 86);

        // Changing city clears old reading & coordinates and triggers immediate fetch.
        assert!(engine.apply_config(
            WeatherConfigSnapshot {
                city: Some("Tokyo".to_string()),
                units: WeatherUnits::Fahrenheit,
                config_active: true,
                config_valid: true,
                auto_location: false,
            },
            50_000 + REFRESH_INTERVAL_MS
        ));
        assert!(engine.cached_location_for_current_city().is_none());
        assert_eq!(engine.payload().status, WeatherStatus::Loading);
        assert!(engine.payload().reading.is_none());

        // Disabling via config stops all scheduled fetches immediately.
        engine.apply_config(
            WeatherConfigSnapshot {
                city: Some("Tokyo".to_string()),
                units: WeatherUnits::Fahrenheit,
                config_active: false,
                config_valid: true,
                auto_location: false,
            },
            51_000 + REFRESH_INTERVAL_MS,
        );
        assert!(!engine.active);
        assert_eq!(engine.scheduler.next_due_ms(), None);

        // Clearing city resets to NoCity and schedules nothing even when active.
        engine.set_active(true, 52_000 + REFRESH_INTERVAL_MS);
        assert!(engine.apply_config(
            WeatherConfigSnapshot {
                city: None,
                units: WeatherUnits::Fahrenheit,
                config_active: true,
                config_valid: true,
                auto_location: false,
            },
            53_000 + REFRESH_INTERVAL_MS
        ));
        assert_eq!(engine.payload().status, WeatherStatus::NoCity);
        assert_eq!(engine.scheduler.next_due_ms(), None);
    }

    #[test]
    fn host_allowlist_coordinate_rounding_and_reverse_geocode_url_are_strict() {
        assert!(is_allowed_host(GEOCODING_HOST));
        assert!(is_allowed_host(FORECAST_HOST));
        assert!(is_allowed_host(REVERSE_GEOCODE_HOST));
        for disallowed in [
            "example.com",
            "bigdatacloud.net",
            "https://api.bigdatacloud.net",
            "api.bigdatacloud.net:443",
            "",
        ] {
            assert!(
                !is_allowed_host(disallowed),
                "disallowed host must be rejected: {disallowed}"
            );
        }

        assert_eq!(round_position_2dp(10.82302, 106.62965), Some((10.82, 106.63)));
        assert_eq!(round_position_2dp(37.7749, -122.4194), Some((37.77, -122.42)));
        assert_eq!(round_position_2dp(-90.0, 180.0), Some((-90.0, 180.0)));
        // Negative tiny values round to +0.0 so query strings never emit "-0.00".
        let (zero_lat, zero_lon) = round_position_2dp(-0.001, -0.004).expect("near-zero valid");
        assert!(zero_lat == 0.0 && !zero_lat.is_sign_negative());
        assert!(zero_lon == 0.0 && !zero_lon.is_sign_negative());
        assert_eq!(
            build_reverse_geocode_path(-0.001, -0.004).as_deref(),
            Some("/data/reverse-geocode-client?latitude=0.00&longitude=0.00&localityLanguage=en")
        );
        assert_eq!(
            build_reverse_geocode_path(10.82302, 106.62965).as_deref(),
            Some("/data/reverse-geocode-client?latitude=10.82&longitude=106.63&localityLanguage=en")
        );

        for (lat, lon) in [
            (f64::NAN, 0.0),
            (0.0, f64::INFINITY),
            (90.01, 0.0),
            (-90.01, 0.0),
            (0.0, 180.01),
            (0.0, -180.01),
        ] {
            assert_eq!(round_position_2dp(lat, lon), None);
            assert_eq!(build_reverse_geocode_path(lat, lon), None);
        }
    }

    #[test]
    fn reverse_geocode_parser_orders_sanitizes_deduplicates_and_bounds_untrusted_text() {
        let full = br#"{
            "latitude": 37.42,
            "longitude": -122.08,
            "countryName": "United States",
            "principalSubdivision": "California",
            "city": "Mountain View",
            "locality": "Googleplex"
        }"#;
        assert_eq!(
            parse_reverse_geocode_candidates(full).expect("valid full response"),
            vec!["Mountain View", "California", "Googleplex"]
        );

        // Missing/blank city falls back to principalSubdivision then locality.
        let no_city = br#"{
            "city": "   ",
            "principalSubdivision": "Hanoi",
            "locality": "Ba Dinh"
        }"#;
        assert_eq!(
            parse_reverse_geocode_candidates(no_city).expect("blank city fallback"),
            vec!["Hanoi", "Ba Dinh"]
        );

        // Only locality present.
        let only_locality = br#"{
            "city": "",
            "principalSubdivision": null,
            "locality": "Da Nang"
        }"#;
        assert_eq!(
            parse_reverse_geocode_candidates(only_locality).expect("locality fallback"),
            vec!["Da Nang"]
        );

        // Case-insensitive deduplication preserves priority order and first casing.
        let dupes = br#"{
            "city": "Ho Chi Minh City",
            "principalSubdivision": "ho chi minh city",
            "locality": "HO CHI MINH CITY"
        }"#;
        assert_eq!(
            parse_reverse_geocode_candidates(dupes).expect("dedup"),
            vec!["Ho Chi Minh City"]
        );

        // Untrusted response text: control chars, bidi overrides, zero-width chars, excessive length.
        let hostile = format!(
            r#"{{"city":" \u202EBad\n\t\u200BCity {} ","principalSubdivision":"\u0007\u200F","locality":"Safe\r\nTown"}}"#,
            "Z".repeat(120)
        );
        let cleaned =
            parse_reverse_geocode_candidates(hostile.as_bytes()).expect("hostile sanitized");
        assert_eq!(cleaned.len(), 2);
        assert!(cleaned[0].starts_with("Bad City "));
        assert!(!cleaned[0].contains('\u{202E}'));
        assert!(!cleaned[0].contains('\u{200B}'));
        assert!(!cleaned[0].contains('\n'));
        assert!(cleaned[0].chars().count() <= MAX_DISPLAY_CITY_CHARS);
        assert_eq!(cleaned[1], "Safe Town");

        // All empty fields -> empty list.
        assert_eq!(
            parse_reverse_geocode_candidates(br#"{"city":"","locality":""}"#)
                .expect("empty fields"),
            Vec::<String>::new()
        );

        // Invalid UTF-8, empty body, malformed JSON, wrong field type, oversized body.
        assert_eq!(
            parse_reverse_geocode_candidates(b""),
            Err(FetchError::InvalidResponse)
        );
        assert_eq!(
            parse_reverse_geocode_candidates(&[0xFF, 0xFE]),
            Err(FetchError::InvalidResponse)
        );
        assert_eq!(
            parse_reverse_geocode_candidates(b"{not json"),
            Err(FetchError::InvalidResponse)
        );
        assert_eq!(
            parse_reverse_geocode_candidates(br#"{"city":12345}"#),
            Err(FetchError::InvalidResponse)
        );
        let huge = vec![b' '; MAX_RESPONSE_BYTES + 1];
        assert_eq!(
            parse_reverse_geocode_candidates(&huge),
            Err(FetchError::ResponseTooLarge)
        );
    }

    #[test]
    fn resolve_first_geocodable_candidate_falls_back_on_not_found_and_stops_on_network_error() {
        let candidates = vec![
            "Obscure Ward".to_string(),
            "Ho Chi Minh City".to_string(),
            "District 1".to_string(),
        ];

        // First choice fails with CityNotFound -> falls back to second choice and stops before third.
        let mut queried = Vec::new();
        let (chosen, loc) = resolve_first_geocodable_candidate(&candidates, |name| {
            queried.push(name.to_string());
            if name == "Ho Chi Minh City" {
                Ok(GeocodedCity {
                    name: "Ho Chi Minh City".to_string(),
                    latitude: 10.823,
                    longitude: 106.630,
                })
            } else {
                Err(FetchError::CityNotFound)
            }
        })
        .expect("second candidate should resolve");
        assert_eq!(chosen, "Ho Chi Minh City");
        assert_eq!(loc.name, "Ho Chi Minh City");
        assert_eq!(queried, vec!["Obscure Ward", "Ho Chi Minh City"]);

        // First and second fail -> third resolves.
        let mut queried_all = Vec::new();
        let (chosen3, _) = resolve_first_geocodable_candidate(&candidates, |name| {
            queried_all.push(name.to_string());
            if name == "District 1" {
                Ok(GeocodedCity {
                    name: "District 1".to_string(),
                    latitude: 10.77,
                    longitude: 106.70,
                })
            } else {
                Err(FetchError::CityNotFound)
            }
        })
        .expect("third candidate should resolve");
        assert_eq!(chosen3, "District 1");
        assert_eq!(
            queried_all,
            vec!["Obscure Ward", "Ho Chi Minh City", "District 1"]
        );

        // None resolve -> CityNotFound.
        assert_eq!(
            resolve_first_geocodable_candidate(&candidates, |_| Err(FetchError::CityNotFound)),
            Err(FetchError::CityNotFound)
        );
        assert_eq!(
            resolve_first_geocodable_candidate(&[], |_| unreachable!()),
            Err(FetchError::CityNotFound)
        );

        // Transport/HTTP failure aborts immediately instead of retrying remaining candidates.
        let mut attempts = 0usize;
        let net_err = FetchError::Network {
            step: WinHttpStep::SendRequest,
            code: 12002,
        };
        assert_eq!(
            resolve_first_geocodable_candidate(&candidates, |_| {
                attempts += 1;
                Err(net_err)
            }),
            Err(net_err)
        );
        assert_eq!(attempts, 1);
    }

    #[test]
    fn auto_detect_state_machine_enforces_once_per_start_typed_city_priority_and_gates() {
        let sample_loc = GeocodedCity {
            name: "Ho Chi Minh City".to_string(),
            latitude: 10.823,
            longitude: 106.630,
        };

        // 1. City already configured at startup -> never detects, even if cleared later in same run.
        let mut preconfigured = WeatherEngine::new(WeatherConfigSnapshot {
            city: Some("Tokyo".to_string()),
            units: WeatherUnits::Celsius,
            config_active: true,
            config_valid: true,
            auto_location: false,
        });
        preconfigured.set_active(true, 1_000);
        assert!(!preconfigured.should_start_auto_detect());
        assert!(!preconfigured.begin_auto_detect());
        preconfigured.apply_config(
            WeatherConfigSnapshot {
                city: None,
                units: WeatherUnits::Celsius,
                config_active: true,
                config_valid: true,
                auto_location: false,
            },
            2_000,
        );
        assert!(!preconfigured.should_start_auto_detect());

        // 2. Broken config at startup -> never detects until a valid config without city loads.
        let mut broken = WeatherEngine::new(WeatherConfigSnapshot {
            city: None,
            units: WeatherUnits::Celsius,
            config_active: true,
            config_valid: false,
            auto_location: false,
        });
        broken.set_active(true, 1_000);
        assert!(!broken.should_start_auto_detect());
        // Fixing config with a city disables detection permanently.
        broken.apply_config(
            WeatherConfigSnapshot {
                city: Some("Paris".to_string()),
                units: WeatherUnits::Celsius,
                config_active: true,
                config_valid: true,
                auto_location: false,
            },
            2_000,
        );
        assert!(!broken.should_start_auto_detect());

        // Fixing broken startup config without city allows one-time detection.
        let mut broken_then_empty = WeatherEngine::new(WeatherConfigSnapshot {
            city: None,
            units: WeatherUnits::Celsius,
            config_active: true,
            config_valid: false,
            auto_location: false,
        });
        broken_then_empty.set_active(true, 1_000);
        assert!(!broken_then_empty.should_start_auto_detect());
        broken_then_empty.apply_config(
            WeatherConfigSnapshot {
                city: None,
                units: WeatherUnits::Celsius,
                config_active: true,
                config_valid: true,
                auto_location: false,
            },
            2_000,
        );
        assert!(broken_then_empty.should_start_auto_detect());

        // 3. Disabled at startup -> no detection until enabled; failure does not retry on toggle.
        let mut deferred = WeatherEngine::new(WeatherConfigSnapshot {
            city: None,
            units: WeatherUnits::Celsius,
            config_active: false,
            config_valid: true,
            auto_location: false,
        });
        assert!(!deferred.should_start_auto_detect());
        deferred.apply_config(
            WeatherConfigSnapshot {
                city: None,
                units: WeatherUnits::Celsius,
                config_active: true,
                config_valid: true,
                auto_location: false,
            },
            1_000,
        );
        assert!(!deferred.should_start_auto_detect()); // window not active yet
        deferred.set_active(true, 1_500);
        assert!(deferred.should_start_auto_detect());
        assert!(deferred.begin_auto_detect());
        assert!(!deferred.begin_auto_detect()); // already in flight / attempted
        deferred.on_auto_detect_failed();
        assert_eq!(deferred.payload().status, WeatherStatus::NoCity);
        assert_eq!(deferred.scheduler.next_due_ms(), None);
        // Toggling off and back on must NOT retry detection until next app start.
        deferred.set_active(false, 2_000);
        deferred.set_active(true, 3_000);
        assert!(!deferred.should_start_auto_detect());
        assert!(!deferred.begin_auto_detect());

        // 4. Successful auto-detect transitions NoCity -> Loading, caches geocoded coords, schedules fetch.
        let mut success = WeatherEngine::new(WeatherConfigSnapshot {
            city: None,
            units: WeatherUnits::Celsius,
            config_active: true,
            config_valid: true,
            auto_location: false,
        });
        success.set_active(true, 1_000);
        assert!(success.begin_auto_detect());
        // Units change while detection is in flight does not cancel detection.
        success.apply_config(
            WeatherConfigSnapshot {
                city: None,
                units: WeatherUnits::Fahrenheit,
                config_active: true,
                config_valid: true,
                auto_location: false,
            },
            1_500,
        );
        assert!(success.can_commit_auto_detect());
        assert!(success.on_auto_detect_committed(
            "Ho Chi Minh City".to_string(),
            sample_loc.clone(),
            2_000
        ));
        let p = success.payload();
        assert_eq!(p.status, WeatherStatus::Loading);
        assert_eq!(p.configured_city.as_deref(), Some("Ho Chi Minh City"));
        assert_eq!(p.units, WeatherUnits::Fahrenheit);
        assert_eq!(success.cached_location_for_current_city(), Some(sample_loc.clone()));
        assert!(success.scheduler.is_due(2_000));

        // 5. User types a city while detection is in flight -> typed city always wins.
        let mut race = WeatherEngine::new(WeatherConfigSnapshot {
            city: None,
            units: WeatherUnits::Celsius,
            config_active: true,
            config_valid: true,
            auto_location: false,
        });
        race.set_active(true, 1_000);
        assert!(race.begin_auto_detect());
        race.apply_config(
            WeatherConfigSnapshot {
                city: Some("London".to_string()),
                units: WeatherUnits::Celsius,
                config_active: true,
                config_valid: true,
                auto_location: false,
            },
            1_500,
        );
        assert!(!race.can_commit_auto_detect());
        assert!(!race.on_auto_detect_committed(
            "Ho Chi Minh City".to_string(),
            sample_loc,
            2_000
        ));
        assert_eq!(race.payload().configured_city.as_deref(), Some("London"));
    }

    #[test]
    fn auto_detect_error_log_labels_omit_sensitive_data() {
        for err in [
            AutoDetectError::PermissionDenied,
            AutoDetectError::PermissionUnspecified,
            AutoDetectError::LocationTimedOut,
            AutoDetectError::LocationCancelled,
            AutoDetectError::LocationApi(0x8007_0490),
            AutoDetectError::InvalidCoordinates,
            AutoDetectError::ReverseGeocode(FetchError::HttpStatus(402)),
            AutoDetectError::GeocodeVerify(FetchError::CityNotFound),
        ] {
            let label = err.log_label();
            assert!(!label.is_empty());
            assert!(!label.contains("http://") && !label.contains("https://"));
            assert!(!label.contains("bigdatacloud"));
        }
    }

    #[test]
    fn fetch_error_log_labels_include_step_and_code_without_sensitive_data() {
        for err in [
            FetchError::DisallowedHost,
            FetchError::Network {
                step: WinHttpStep::SendRequest,
                code: 12002,
            },
            FetchError::HttpStatus(503),
            FetchError::ResponseTooLarge,
            FetchError::InvalidResponse,
            FetchError::CityNotFound,
        ] {
            let label = err.log_label();
            assert!(!label.is_empty());
            assert!(!label.contains("http://") && !label.contains("https://"));
        }

        let net_label = FetchError::Network {
            step: WinHttpStep::SendRequest,
            code: 12002,
        }
        .log_label();
        assert!(net_label.contains("WinHttpSendRequest"));
        assert!(net_label.contains("12002"));

        assert_eq!(WINHTTP_OPTION_IPV6_FAST_FALLBACK, 140);
        let hr_timeout = windows::core::Error::from(windows::core::HRESULT::from_win32(12002));
        assert_eq!(win32_code_from_error(&hr_timeout), 12002);
    }
}
