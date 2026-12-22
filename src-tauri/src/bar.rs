//! Native Direct2D + DirectWrite bar windows, active-app pill, clock module, and floating tooltip.
//!
//! All `LayeredWindow` instances and the shared `Graphics` context live strictly on the main UI
//! thread (in `thread_local!` storage), so no cross-thread lock is ever held across Win32 calls.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, Result};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Globalization::{
    GetLocaleInfoEx, GetTimeFormatEx, LOCALE_SSHORTTIME, TIME_FORMAT_FLAGS,
};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::{
    KillTimer, PostMessageW, SetTimer, ShowWindow, SW_HIDE, WM_TIMECHANGE,
};

use crate::config::BarHover;
use crate::active_window::{self, format_app_tooltip, ActiveAppSnapshot};
use crate::config::{
    BarEdge, ClockDigits, ColorMode, ConfigPayload, MarginConfig, WINDOWS_CLOCK_FORMAT,
};
use crate::logger;
use crate::monitor::MonitorInfo;
use crate::rail::{self, ChipAnchor, ChipContent, RailChip};
use crate::ui::draw::{is_dot_digits_compatible, measure_dot_digits, Icon, Painter};
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::surface::{Graphics, ImageData};
use crate::ui::tokens::{radii, spacing, with_alpha, BarMetrics, Theme};
use crate::ui::window::{
    AnimationClock, CursorKind, HitMap, PointerEvent, SurfaceWindow, WindowConfig, WindowCtx,
    WindowHandler, WindowMode,
};
use crate::ui::{DpiScale, Point, Rect, Size};

pub const APP_SWITCH_ANIM_ID: u32 = 1;
pub const BAR_SLIDE_ANIM_ID: u32 = 2;
const HOVER_ANIM_ID: u32 = 3;
const HOVER_FADE: Duration = Duration::from_millis(120);
/// Ink alpha of the `[bar] hover_effect = "fade"` button background.
const HOVER_TINT: f32 = 0.08;
pub const APP_SWITCH_DURATION: Duration = Duration::from_millis(120);
pub const APP_SCALE_IN_START: f32 = 0.85;
pub const TOOLTIP_HOVER_DELAY_MS: u32 = 250;

const CLOCK_TIMER_ID: usize = 6201;
const TOOLTIP_DELAY_TIMER_ID: usize = 6202;
const HIT_ACTIVE_APP: u32 = 1;
const HIT_CONFIG_ERROR: u32 = 2;
/// Clock pill: opens Windows Quick Settings on left-click.
const HIT_CLOCK: u32 = 3;
/// Search button: opens the App Launcher.
const HIT_LAUNCHER: u32 = 4;
const HIT_TRAY: u32 = 5;
const HIT_AUDIO: u32 = 6;
/// Keyboard-layout chip: switches to the next installed layout.
const HIT_KEYBOARD: u32 = 7;
const KEYBOARD_TIMER_ID: usize = 6203;
const KEYBOARD_POLL_MS: u32 = 400;
const TRAY_BUTTON_SIZE: f32 = 24.0;

const SHORT_DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const SHORT_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

static TOOLTIP_HWND: AtomicIsize = AtomicIsize::new(0);

/// Returns the live floating tooltip HWND (0 when not created), so fullscreen detection treats it
/// as an own window.
pub fn tooltip_hwnd() -> isize {
    TOOLTIP_HWND.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------------------
// Clock formatting & minute-aligned timer math (pure, unit-tested)
// ---------------------------------------------------------------------------

pub fn current_local_time() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}

/// Formats local time with the current Windows user's Short time pattern.
pub(crate) fn format_windows_clock_time(st: &SYSTEMTIME) -> String {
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

/// Formats `st` using Windows Short time or Margin's explicit clock tokens.
pub fn format_clock_time(st: &SYSTEMTIME, format: &str) -> String {
    if format == WINDOWS_CLOCK_FORMAT {
        return format_windows_clock_time(st);
    }
    let mut out = String::with_capacity(format.len() + 8);
    let mut chars = format.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('H') => out.push_str(&format!("{:02}", st.wHour)),
            Some('I') => out.push_str(&format!("{:02}", (st.wHour + 11) % 12 + 1)),
            Some('p') => out.push_str(if st.wHour < 12 { "AM" } else { "PM" }),
            Some('M') => out.push_str(&format!("{:02}", st.wMinute)),
            Some('S') => out.push_str(&format!("{:02}", st.wSecond)),
            Some('d') => out.push_str(&format!("{:02}", st.wDay)),
            Some('m') => out.push_str(&format!("{:02}", st.wMonth)),
            Some('Y') => out.push_str(&format!("{:04}", st.wYear)),
            Some('a') => {
                let idx = (st.wDayOfWeek as usize).min(6);
                out.push_str(SHORT_DAYS[idx]);
            }
            Some('b') => {
                let idx = (st.wMonth.saturating_sub(1) as usize).min(11);
                out.push_str(SHORT_MONTHS[idx]);
            }
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// Returns `true` when `format` contains an unescaped `%S` token.
pub fn format_includes_seconds(format: &str) -> bool {
    let mut chars = format.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            match chars.next() {
                Some('S') => return true,
                Some(_) => {}
                None => break,
            }
        }
    }
    false
}

/// Splits a formatted clock string on `:` and whitespace for vertical side-bar stacking
/// (e.g. `"14:28"` -> `["14", "28"]`, HH over MM).
pub fn split_stacked_clock(formatted: &str) -> Vec<&str> {
    let parts: Vec<&str> = formatted
        .split(|c: char| c == ':' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        vec![formatted]
    } else {
        parts
    }
}

/// Milliseconds until just past the next minute (or second when `includes_seconds` is true).
pub fn ms_until_next_clock_tick(st: &SYSTEMTIME, includes_seconds: bool) -> u32 {
    if includes_seconds {
        let raw = 1000u32.saturating_sub(st.wMilliseconds as u32) + 20;
        raw.max(20)
    } else {
        let sec = (st.wSecond as u32).min(59);
        let raw = (60 - sec) * 1000;
        raw.saturating_sub(st.wMilliseconds as u32).saturating_add(50).max(50)
    }
}

// ---------------------------------------------------------------------------
// Active-app 120ms crossfade + scale-in animation state (pure, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct AppPillVisual {
    pub app_key: String,
    pub icon: Option<Arc<ImageData>>,
    pub glow_color: D2D1_COLOR_F,
}

impl AppPillVisual {
    pub fn from_snapshot(snap: &ActiveAppSnapshot) -> Self {
        Self {
            app_key: snap.app_key.clone(),
            icon: snap.icon.clone(),
            glow_color: snap.dominant_color,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppCrossfadeFrame<'a> {
    pub outgoing: Option<(&'a AppPillVisual, f32)>,
    pub incoming: Option<(&'a AppPillVisual, f32, f32)>,
}

/// Tracks the active-app pill crossfade (120ms icon + glow crossfade with slight scale-in;
/// snaps immediately when Windows animations are disabled).
#[derive(Debug, Default)]
pub struct AppCrossfadeState {
    previous: Option<AppPillVisual>,
    current: Option<AppPillVisual>,
    transitioning: bool,
}

impl AppCrossfadeState {
    pub fn is_visible(&self) -> bool {
        self.current.is_some()
    }

    #[cfg(test)]
    pub fn is_transitioning(&self) -> bool {
        self.transitioning
    }

    /// Updates the visual target. Starts the 120ms crossfade ONLY when switching to a different
    /// `app_key` (never on title-only changes or DPI icon refreshes for the same app).
    /// Returns `(visual_changed, started_transition)`.
    pub fn set_app(
        &mut self,
        next: Option<AppPillVisual>,
        animations_enabled: bool,
        clock: Option<&mut AnimationClock>,
        now: Instant,
    ) -> (bool, bool) {
        match (&self.current, next) {
            (None, None) => (false, false),
            (Some(_), None) => {
                self.previous = None;
                self.current = None;
                self.transitioning = false;
                (true, false)
            }
            (Some(curr), Some(next_v)) if curr.app_key == next_v.app_key => {
                let icon_changed = match (&curr.icon, &next_v.icon) {
                    (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                    (None, None) => false,
                    _ => true,
                };
                let color_changed = curr.glow_color != next_v.glow_color;
                if icon_changed || color_changed {
                    self.current = Some(next_v);
                    (true, false)
                } else {
                    (false, false)
                }
            }
            (_, Some(next_v)) => {
                if animations_enabled {
                    self.previous = self.current.take();
                    self.current = Some(next_v);
                    self.transitioning = true;
                    if let Some(clk) = clock {
                        clk.start_transition(APP_SWITCH_ANIM_ID, APP_SWITCH_DURATION, now);
                    }
                    (true, true)
                } else {
                    self.previous = None;
                    self.current = Some(next_v);
                    self.transitioning = false;
                    (true, false)
                }
            }
        }
    }

    /// Evaluates the current crossfade frame at `now` given `clock`.
    pub fn frame(&self, clock: &AnimationClock, now: Instant) -> AppCrossfadeFrame<'_> {
        if !self.transitioning || !clock.animations_enabled() {
            return AppCrossfadeFrame {
                outgoing: None,
                incoming: self.current.as_ref().map(|v| (v, 1.0, 1.0)),
            };
        }
        let raw = clock.progress(APP_SWITCH_ANIM_ID, now);
        if raw >= 1.0 {
            return AppCrossfadeFrame {
                outgoing: None,
                incoming: self.current.as_ref().map(|v| (v, 1.0, 1.0)),
            };
        }
        let eased = clock.eased_progress(APP_SWITCH_ANIM_ID, now);
        let scale = APP_SCALE_IN_START + (1.0 - APP_SCALE_IN_START) * eased;
        AppCrossfadeFrame {
            outgoing: self.previous.as_ref().map(|v| (v, (1.0 - eased).clamp(0.0, 1.0))),
            incoming: self.current.as_ref().map(|v| (v, eased.clamp(0.0, 1.0), scale)),
        }
    }

    /// Evaluates a synthetic crossfade frame at normalized progress `t in 0.0..=1.0`
    /// (used by offscreen gallery rendering and tests).
    #[cfg(test)]
    pub fn frame_at_progress(&self, t: f32) -> AppCrossfadeFrame<'_> {
        let clamped = t.clamp(0.0, 1.0);
        let inv = 1.0 - clamped;
        let eased = 1.0 - inv * inv * inv;
        let scale = APP_SCALE_IN_START + (1.0 - APP_SCALE_IN_START) * eased;
        if clamped >= 1.0 {
            AppCrossfadeFrame {
                outgoing: None,
                incoming: self.current.as_ref().map(|v| (v, 1.0, 1.0)),
            }
        } else {
            AppCrossfadeFrame {
                outgoing: self.previous.as_ref().map(|v| (v, (1.0 - eased).clamp(0.0, 1.0))),
                incoming: self.current.as_ref().map(|v| (v, eased.clamp(0.0, 1.0), scale)),
            }
        }
    }

    /// Retires the outgoing snapshot once the 120ms transition finishes.
    pub fn finish_if_done(&mut self, clock: &AnimationClock, now: Instant) {
        if self.transitioning
            && (!clock.animations_enabled() || clock.progress(APP_SWITCH_ANIM_ID, now) >= 1.0)
        {
            self.previous = None;
            self.transitioning = false;
        }
    }
}

// ---------------------------------------------------------------------------
// Pure bar layout & tooltip positioning (all four edges, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleKind {
    /// The App Launcher's search button (28px square).
    Launcher,
    ActiveApp,
    Clock,
    Tray,
    Audio,
    Keyboard,
    ConfigError,
    /// A Zen Rail chip in the end zone, before the clock.
    Chip(RailChip),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedModule {
    pub kind: ModuleKind,
    pub rect: Rect,
    pub radius: f32,
}

#[derive(Debug, Clone)]
pub struct BarLayoutInput<'a> {
    pub edge: BarEdge,
    pub bar_size: Size,
    pub metrics: BarMetrics,
    pub modules_left: &'a [String],
    pub modules_center: &'a [String],
    pub modules_right: &'a [String],
    pub has_active_app: bool,
    pub has_config_error: bool,
    pub has_keyboard: bool,
    pub clock_content_size: Size,
    /// Zen Rail chips with their main-axis lengths (empty in Canvas).
    pub chips: &'a [(RailChip, f32)],
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BarLayout {
    pub items: Vec<PlacedModule>,
}

impl BarLayout {
    pub fn find(&self, kind: ModuleKind) -> Option<PlacedModule> {
        self.items.iter().copied().find(|m| m.kind == kind)
    }
}

pub fn is_side_edge(edge: BarEdge) -> bool {
    matches!(edge, BarEdge::Left | BarEdge::Right)
}

fn bar_has_clock(cfg: &MarginConfig) -> bool {
    cfg.bar
        .modules_left
        .iter()
        .chain(cfg.bar.modules_center.iter())
        .chain(cfg.bar.modules_right.iter())
        .any(|m| m == "clock")
}

/// Computes exact logical DIP rectangles for every visible module across start, center, and end
/// zones on all four bar edges (`Top`, `Bottom`, `Left`, `Right`).
/// Unknown module names are ignored harmlessly.
pub fn layout_bar(input: &BarLayoutInput<'_>) -> BarLayout {
    let m = input.metrics;
    let is_side = is_side_edge(input.edge);

    let module_main_len = |kind: ModuleKind| -> f32 {
        match kind {
            ModuleKind::ActiveApp => spacing::APP_PILL_MAIN,
            ModuleKind::ConfigError | ModuleKind::Launcher => m.module_thickness,
            ModuleKind::Tray => TRAY_BUTTON_SIZE,
            ModuleKind::Audio => if is_side { 57.0 } else { 67.0 },
            ModuleKind::Keyboard => if is_side { 40.0 } else { 44.0 },
            ModuleKind::Chip(chip) => input
                .chips
                .iter()
                .find(|(c, _)| *c == chip)
                .map_or(m.module_thickness, |(_, len)| *len),
            ModuleKind::Clock => {
                if is_side {
                    (input.clock_content_size.height + m.module_pad_y * 2.0)
                        .ceil()
                        .max(m.module_thickness)
                } else {
                    (input.clock_content_size.width + m.module_pad_x * 2.0)
                        .ceil()
                        .max(m.module_thickness)
                }
            }
        }
    };

    let mut tray_placed = false;
    let mut collect_zone = |names: &[String], include_error: bool| -> Vec<(ModuleKind, f32)> {
        let mut out = Vec::new();
        if include_error && input.has_config_error {
            out.push((ModuleKind::ConfigError, module_main_len(ModuleKind::ConfigError)));
        }
        if include_error {
            for &(chip, len) in input.chips {
                out.push((ModuleKind::Chip(chip), len));
            }
        }
        for name in names {
            match name.as_str() {
                "active_window" if input.has_active_app => {
                    out.push((ModuleKind::ActiveApp, module_main_len(ModuleKind::ActiveApp)));
                }
                "clock" => {
                    if !tray_placed {
                        if input.has_keyboard {
                            out.push((ModuleKind::Keyboard, module_main_len(ModuleKind::Keyboard)));
                        }
                        out.push((ModuleKind::Audio, module_main_len(ModuleKind::Audio)));
                        out.push((ModuleKind::Tray, TRAY_BUTTON_SIZE));
                        tray_placed = true;
                    }
                    out.push((ModuleKind::Clock, module_main_len(ModuleKind::Clock)));
                }
                "launcher" => {
                    out.push((ModuleKind::Launcher, module_main_len(ModuleKind::Launcher)));
                }
                // Unknown modules or hidden active_window are harmlessly omitted.
                _ => {}
            }
        }
        out
    };

    let zone_span = |items: &[(ModuleKind, f32)]| -> f32 {
        if items.is_empty() {
            return 0.0;
        }
        let sum: f32 = items.iter().map(|(_, len)| *len).sum();
        sum + m.gap * (items.len().saturating_sub(1) as f32)
    };

    let start_items = collect_zone(input.modules_left, false);
    let center_items = collect_zone(input.modules_center, false);
    let mut end_items = collect_zone(input.modules_right, true);
    if !tray_placed {
        if input.has_keyboard {
            end_items.push((ModuleKind::Keyboard, module_main_len(ModuleKind::Keyboard)));
        }
        end_items.push((ModuleKind::Audio, module_main_len(ModuleKind::Audio)));
        end_items.push((ModuleKind::Tray, TRAY_BUTTON_SIZE));
    }

    let main_axis_len = if is_side {
        input.bar_size.height
    } else {
        input.bar_size.width
    };

    let mut placed = Vec::with_capacity(start_items.len() + center_items.len() + end_items.len());
    let mut push_zone = |items: &[(ModuleKind, f32)], mut cursor: f32| {
        for &(kind, len) in items {
            let cross_size = if kind == ModuleKind::Tray { TRAY_BUTTON_SIZE } else { m.module_thickness };
            let cross_origin = m.inset + (m.module_thickness - cross_size) * 0.5;
            let rect = if is_side {
                Rect::new(cross_origin, cursor, cross_size, len)
            } else {
                Rect::new(cursor, cross_origin, len, cross_size)
            };
            placed.push(PlacedModule {
                kind,
                rect,
                radius: if kind == ModuleKind::Tray { 10.0 } else { m.module_radius },
            });
            cursor += len + m.gap;
        }
    };

    // Start zone: anchored at `inset`
    push_zone(&start_items, m.inset);

    // Center zone: centered along the main axis
    if !center_items.is_empty() {
        let span = zone_span(&center_items);
        let origin = ((main_axis_len - span) * 0.5).max(m.inset);
        push_zone(&center_items, origin);
    }

    // End zone: anchored at `main_axis_len - inset - span`
    if !end_items.is_empty() {
        let span = zone_span(&end_items);
        let origin = (main_axis_len - m.inset - span).max(m.inset);
        push_zone(&end_items, origin);
    }

    BarLayout { items: placed }
}

/// Interior geometry of the icon-only active-app pill (`46x28` horizontal, `28x46` vertical).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppPillGeometry {
    pub icon_rect: Rect,
    pub glow_center: Point,
    pub glow_radius: f32,
    pub dot_center: Point,
    pub dot_radius: f32,
}

/// Computes exact icon, glow, and 4px accent dot positions inside `pill` for `edge`.
/// Horizontal edges: 16px icon with 4px dot beside it.
/// Vertical side edges: 16px icon with 4px dot below it.
pub fn active_app_pill_geometry(pill: Rect, edge: BarEdge) -> AppPillGeometry {
    let is_side = is_side_edge(edge);
    let cross = if is_side { pill.width } else { pill.height };
    let icon_size = spacing::APP_ICON_SIZE.min((cross - 4.0).max(8.0));
    let dot_d = spacing::APP_DOT_SIZE;
    let dot_r = dot_d * 0.5;
    let gap = spacing::APP_ICON_DOT_GAP;
    let content_span = icon_size + gap + dot_d;

    if is_side {
        let start_y = pill.y + (pill.height - content_span) * 0.5;
        let icon_x = pill.x + (pill.width - icon_size) * 0.5;
        let icon_rect = Rect::new(icon_x, start_y, icon_size, icon_size);
        let glow_center = Point::new(icon_rect.x + icon_size * 0.5, icon_rect.y + icon_size * 0.5);
        let dot_center = Point::new(pill.x + pill.width * 0.5, icon_rect.bottom() + gap + dot_r);
        AppPillGeometry {
            icon_rect,
            glow_center,
            glow_radius: (icon_size * 1.1).max(14.0),
            dot_center,
            dot_radius: dot_r,
        }
    } else {
        let start_x = pill.x + (pill.width - content_span) * 0.5;
        let icon_y = pill.y + (pill.height - icon_size) * 0.5;
        let icon_rect = Rect::new(start_x, icon_y, icon_size, icon_size);
        let glow_center = Point::new(icon_rect.x + icon_size * 0.5, icon_rect.y + icon_size * 0.5);
        let dot_center = Point::new(icon_rect.right() + gap + dot_r, pill.y + pill.height * 0.5);
        AppPillGeometry {
            icon_rect,
            glow_center,
            glow_radius: (icon_size * 1.1).max(14.0),
            dot_center,
            dot_radius: dot_r,
        }
    }
}

/// Computes the floating tooltip's physical screen `RECT` next to `pill_screen_rect` on the screen
/// side (`below` on top bar, `above` on bottom bar, `right` on left bar, `left` on right bar),
/// clamped strictly inside `monitor_bounds`.
pub fn compute_tooltip_rect(
    pill_screen_rect: RECT,
    edge: BarEdge,
    tooltip_size_px: (i32, i32),
    monitor_bounds: RECT,
    scale: DpiScale,
) -> RECT {
    let w = tooltip_size_px.0.max(1);
    let h = tooltip_size_px.1.max(1);
    let gap = scale.dip_to_px(spacing::TOOLTIP_GAP);
    let margin = scale.dip_to_px(5.0);

    let pill_h = pill_screen_rect.bottom - pill_screen_rect.top;

    let (raw_x, raw_y) = match edge {
        BarEdge::Top => (pill_screen_rect.left, pill_screen_rect.bottom + gap),
        BarEdge::Bottom => (pill_screen_rect.left, pill_screen_rect.top - gap - h),
        BarEdge::Left => (
            pill_screen_rect.right + gap,
            pill_screen_rect.top + (pill_h - h) / 2,
        ),
        BarEdge::Right => (
            pill_screen_rect.left - gap - w,
            pill_screen_rect.top + (pill_h - h) / 2,
        ),
    };

    let min_x = monitor_bounds.left + margin;
    let max_x = (monitor_bounds.right - margin - w).max(min_x);
    let min_y = monitor_bounds.top + margin;
    let max_y = (monitor_bounds.bottom - margin - h).max(min_y);

    let x = raw_x.clamp(min_x, max_x);
    let y = raw_y.clamp(min_y, max_y);

    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

// ---------------------------------------------------------------------------
// Shared Direct2D rendering (used by live native bar AND offscreen gallery)
// ---------------------------------------------------------------------------

pub fn measure_clock_content(
    painter: &Painter<'_>,
    theme: &Theme,
    edge: BarEdge,
    clock_text: &str,
) -> Size {
    let is_side = is_side_edge(edge);
    if is_side {
        let parts = split_stacked_clock(clock_text);
        let use_dot = theme.clock_digits == ClockDigits::Dot
            && parts.iter().all(|p| is_dot_digits_compatible(p));
        let gap = (theme.bar.module_thickness * 0.18).clamp(3.0, 5.0);
        let mut max_w = 0.0f32;
        let mut total_h = 0.0f32;
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                total_h += gap;
            }
            if use_dot {
                let h = theme.bar.dot_side_height;
                let w = measure_dot_digits(part, h).unwrap_or(10.0);
                max_w = max_w.max(w);
                total_h += h;
            } else {
                let (w, h) = painter
                    .measure_text(
                        part,
                        theme.text.bar_clock_side,
                        TextOptions::default(),
                        theme.bar.module_thickness,
                        40.0,
                    )
                    .unwrap_or((14.0, theme.bar.clock_side_font_size));
                max_w = max_w.max(w);
                total_h += h.min(theme.bar.clock_side_font_size * 1.15);
            }
        }
        Size::new(max_w, total_h)
    } else {
        let use_dot =
            theme.clock_digits == ClockDigits::Dot && is_dot_digits_compatible(clock_text);
        if use_dot {
            let h = theme.bar.dot_height;
            let w = measure_dot_digits(clock_text, h).unwrap_or(36.0);
            Size::new(w, h)
        } else {
            let (w, h) = painter
                .measure_text(
                    clock_text,
                    theme.text.bar_clock,
                    TextOptions::default(),
                    400.0,
                    theme.bar.module_thickness,
                )
                .unwrap_or((36.0, theme.bar.clock_font_size));
            Size::new(w, h)
        }
    }
}

/// Peak opacity of the icon-tinted glow behind an active app icon (bar pill and dock).
pub fn app_glow_peak(pal: &crate::ui::tokens::Palette) -> f32 {
    match pal.mode {
        ColorMode::Dark => 0.30,
        ColorMode::Light => 0.24,
    }
}

/// Paints the active-app pill (`46x28` or `28x46`) with soft dominant-colour radial glow,
/// crisp monitor-DPI app icon, optional 120ms crossfade + scale-in, 4px accent dot, and 1px border.
pub fn paint_app_pill(
    painter: &Painter<'_>,
    theme: &Theme,
    pill: Rect,
    radius: f32,
    edge: BarEdge,
    frame: &AppCrossfadeFrame<'_>,
) -> Result<()> {
    let pal = &theme.palette;
    let geom = active_app_pill_geometry(pill, edge);
    let glow_peak = app_glow_peak(pal);

    // 1. Pill surface fill
    painter.fill_rounded_rect(pill, radius, pal.surface())?;

    // 2. Radial glow(s) clipped strictly inside the pill
    if let Some((out_v, out_alpha)) = frame.outgoing {
        painter.draw_radial_glow(
            pill,
            radius,
            geom.glow_center,
            geom.glow_radius,
            out_v.glow_color,
            glow_peak * out_alpha,
        )?;
    }
    if let Some((in_v, in_alpha, _)) = frame.incoming {
        painter.draw_radial_glow(
            pill,
            radius,
            geom.glow_center,
            geom.glow_radius,
            in_v.glow_color,
            glow_peak * in_alpha,
        )?;
    }

    // 3. App icon(s): outgoing fades out, incoming crossfades + scales in over 120ms
    if let Some((out_v, out_alpha)) = frame.outgoing {
        paint_pill_icon(painter, theme, geom.icon_rect, out_v.icon.as_deref(), out_alpha, 1.0)?;
    }
    if let Some((in_v, in_alpha, in_scale)) = frame.incoming {
        paint_pill_icon(painter, theme, geom.icon_rect, in_v.icon.as_deref(), in_alpha, in_scale)?;
    }

    // 4. 4px red accent dot beside (or below on side edges) the icon
    painter.fill_circle(geom.dot_center, geom.dot_radius, pal.accent)?;

    // 5. Crisp 1px inside border painted over the glow
    painter.stroke_rounded_rect(pill, radius, 1.0, pal.line)?;
    Ok(())
}

fn paint_pill_icon(
    painter: &Painter<'_>,
    theme: &Theme,
    icon_rect: Rect,
    icon: Option<&ImageData>,
    opacity: f32,
    scale: f32,
) -> Result<()> {
    if opacity <= 0.001 {
        return Ok(());
    }
    if let Some(img) = icon {
        painter.draw_image_ex(img, icon_rect, 0.0, opacity, scale)
    } else {
        // Subtle neutral rounded glyph when an app exposes no icon resource.
        let cx = icon_rect.x + icon_rect.width * 0.5;
        let cy = icon_rect.y + icon_rect.height * 0.5;
        let sz = (icon_rect.width - 2.0).max(6.0) * scale;
        let r = Rect::new(cx - sz * 0.5, cy - sz * 0.5, sz, sz);
        painter.fill_rounded_rect(r, 3.0 * scale, with_alpha(theme.palette.ink, 0.24 * opacity))
    }
}

/// Paints the bar clock module (inline on top/bottom, stacked `HH` over `MM` on left/right,
/// supporting both Inter and 3x5 Dot Matrix digits).
pub fn paint_clock_pill(
    painter: &Painter<'_>,
    theme: &Theme,
    pill: Rect,
    radius: f32,
    edge: BarEdge,
    clock_text: &str,
) -> Result<()> {
    let pal = &theme.palette;
    painter.fill_and_stroke_rounded_rect(pill, radius, pal.surface(), pal.line)?;

    let is_side = is_side_edge(edge);
    if is_side {
        let parts = split_stacked_clock(clock_text);
        let use_dot = theme.clock_digits == ClockDigits::Dot
            && parts.iter().all(|p| is_dot_digits_compatible(p));
        let gap = (theme.bar.module_thickness * 0.18).clamp(3.0, 5.0);

        if use_dot {
            let line_h = theme.bar.dot_side_height;
            let total_h =
                line_h * (parts.len() as f32) + gap * (parts.len().saturating_sub(1) as f32);
            let mut y = pill.y + (pill.height - total_h) * 0.5;
            for part in &parts {
                let w = measure_dot_digits(part, line_h).unwrap_or(10.0);
                let x = pill.x + (pill.width - w) * 0.5;
                painter.draw_dot_digits(part, Point::new(x, y), line_h, pal.ink)?;
                y += line_h + gap;
            }
        } else {
            let line_h = theme.bar.clock_side_font_size * 1.1;
            let total_h =
                line_h * (parts.len() as f32) + gap * (parts.len().saturating_sub(1) as f32);
            let mut y = pill.y + (pill.height - total_h) * 0.5;
            let opts = TextOptions {
                align: TextAlign::Center,
                valign: VertAlign::Center,
                ..TextOptions::default()
            };
            for part in &parts {
                painter.draw_text(
                    part,
                    Rect::new(pill.x, y, pill.width, line_h),
                    theme.text.bar_clock_side,
                    pal.ink,
                    opts,
                )?;
                y += line_h + gap;
            }
        }
    } else {
        let use_dot =
            theme.clock_digits == ClockDigits::Dot && is_dot_digits_compatible(clock_text);
        if use_dot {
            let h = theme.bar.dot_height;
            let w = measure_dot_digits(clock_text, h).unwrap_or(36.0);
            let x = pill.x + (pill.width - w) * 0.5;
            let y = pill.y + (pill.height - h) * 0.5;
            painter.draw_dot_digits(clock_text, Point::new(x, y), h, pal.ink)?;
        } else {
            painter.draw_text(
                clock_text,
                pill,
                theme.text.bar_clock,
                pal.ink,
                TextOptions {
                    align: TextAlign::Center,
                    valign: VertAlign::Center,
                    ..TextOptions::default()
                },
            )?;
        }
    }
    Ok(())
}

/// Paints the bar's App Launcher button: a square module with a 16px search icon.
pub fn paint_launcher_button(painter: &Painter<'_>, theme: &Theme, rect: Rect, radius: f32) -> Result<()> {
    let pal = &theme.palette;
    painter.fill_and_stroke_rounded_rect(rect, radius, pal.surface(), pal.line)?;
    let s = 16.0f32.min(rect.width - 8.0).min(rect.height - 8.0).max(8.0);
    let icon = Rect::new(rect.x + (rect.width - s) * 0.5, rect.y + (rect.height - s) * 0.5, s, s);
    painter.draw_icon(Icon::Search, icon, pal.ink)
}

/// Paints the compact config-error indicator dot pill when `config.toml` has a validation error.
pub fn paint_config_error_pill(
    painter: &Painter<'_>,
    theme: &Theme,
    pill: Rect,
    radius: f32,
) -> Result<()> {
    let pal = &theme.palette;
    painter.fill_and_stroke_rounded_rect(pill, radius, pal.surface(), pal.line)?;
    let dot_r = ((theme.bar.module_thickness * 0.28).clamp(5.0, 7.0)) * 0.5;
    painter.fill_circle(
        Point::new(pill.x + pill.width * 0.5, pill.y + pill.height * 0.5),
        dot_r,
        pal.accent,
    )
}

/// Paints the floating single-line tooltip (`12px`, ellipsis, same fill and border, `radius 8`).
pub fn paint_tooltip(painter: &Painter<'_>, theme: &Theme, rect: Rect, text: &str) -> Result<()> {
    let pal = &theme.palette;
    painter.fill_and_stroke_rounded_rect(rect, radii::TOOLTIP, pal.surface(), pal.line)?;
    let text_rect = Rect::new(
        rect.x + spacing::TOOLTIP_PAD_X,
        rect.y,
        (rect.width - spacing::TOOLTIP_PAD_X * 2.0).max(0.0),
        rect.height,
    );
    painter.draw_text(
        text,
        text_rect,
        theme.text.tooltip,
        pal.ink,
        TextOptions::single_line(),
    )
}

/// Computes the logical DIP size of a floating tooltip for `text` clamped to `max_width_dip`.
pub fn measure_tooltip_size(gfx: &Graphics, theme: &Theme, text: &str, max_width_dip: f32) -> Size {
    let cap_w = max_width_dip.clamp(48.0, spacing::TOOLTIP_MAX_W);
    let inner_max = (cap_w - spacing::TOOLTIP_PAD_X * 2.0).max(16.0);
    let (tw, th) = gfx
        .fonts
        .measure(
            text,
            theme.text.tooltip,
            TextOptions::single_line(),
            inner_max,
            32.0,
        )
        .unwrap_or((120.0, 15.0));
    let w = (tw.ceil() + spacing::TOOLTIP_PAD_X * 2.0)
        .min(cap_w)
        .max(36.0);
    let h = (th.ceil() + spacing::TOOLTIP_PAD_Y * 2.0).clamp(24.0, 32.0);
    Size::new(w, h)
}

/// Paints an entire bar frame (used by both the live bar `WindowHandler` and the offscreen gallery).
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(test), allow(dead_code))]
pub fn paint_bar_scene(
    painter: &Painter<'_>,
    theme: &Theme,
    cfg: &MarginConfig,
    edge: BarEdge,
    bar_size: Size,
    clock_text: &str,
    app_frame: Option<&AppCrossfadeFrame<'_>>,
    has_config_error: bool,
    hits: Option<&mut HitMap>,
) -> Result<BarLayout> {
    paint_bar_scene_with_chips(
        painter, theme, cfg, edge, bar_size, clock_text, app_frame, has_config_error, &[], false,
        hits,
    )
}

/// [`paint_bar_scene`] with Zen Rail chips in the end zone, before the clock.
#[allow(clippy::too_many_arguments)]
pub fn paint_bar_scene_with_chips(
    painter: &Painter<'_>,
    theme: &Theme,
    cfg: &MarginConfig,
    edge: BarEdge,
    bar_size: Size,
    clock_text: &str,
    app_frame: Option<&AppCrossfadeFrame<'_>>,
    has_config_error: bool,
    chips: &[(RailChip, ChipContent)],
    tray_open: bool,
    mut hits: Option<&mut HitMap>,
) -> Result<BarLayout> {
    let clock_content_size = measure_clock_content(painter, theme, edge, clock_text);
    let chip_lens = rail::measure_chips(painter, theme, is_side_edge(edge), chips);
    #[cfg(not(test))]
    let keyboard = if cfg.bar.keyboard_indicator { crate::keyboard_layout::snapshot() } else { None };
    #[cfg(test)]
    let keyboard: Option<crate::keyboard_layout::Snapshot> = None;
    let layout = layout_bar(&BarLayoutInput {
        edge,
        bar_size,
        metrics: theme.bar,
        modules_left: &cfg.bar.modules_left,
        modules_center: &cfg.bar.modules_center,
        modules_right: &cfg.bar.modules_right,
        has_active_app: app_frame.is_some_and(|f| f.incoming.is_some()),
        has_config_error,
        has_keyboard: keyboard.is_some(),
        clock_content_size,
        chips: &chip_lens,
    });

    for item in &layout.items {
        match item.kind {
            ModuleKind::ActiveApp => {
                if let Some(frame) = app_frame {
                    paint_app_pill(painter, theme, item.rect, item.radius, edge, frame)?;
                    if let Some(hit_map) = hits.as_deref_mut() {
                        hit_map.push_rounded(
                            HIT_ACTIVE_APP,
                            item.rect,
                            item.radius,
                            CursorKind::Arrow,
                        );
                    }
                }
            }
            ModuleKind::Clock => {
                paint_clock_pill(painter, theme, item.rect, item.radius, edge, clock_text)?;
                if let Some(hit_map) = hits.as_deref_mut() {
                    hit_map.push_rounded(HIT_CLOCK, item.rect, item.radius, CursorKind::Hand);
                }
            }
            ModuleKind::Audio => {
                #[cfg(not(test))]
                let audio = crate::audio_devices::snapshot();
                #[cfg(test)]
                let audio = crate::audio_popup::preview();
                crate::audio_popup::pill(painter, theme, item.rect, is_side_edge(edge), &audio)?;
                if let Some(hit_map) = hits.as_deref_mut() {
                    hit_map.push_rounded(HIT_AUDIO, item.rect, item.radius, CursorKind::Hand);
                }
            }
            ModuleKind::Keyboard => {
                if let Some(kbd) = &keyboard {
                    let pal = &theme.palette;
                    painter.fill_rounded_rect(item.rect, 10.0, pal.surface())?;
                    painter.stroke_rounded_rect(item.rect, 10.0, 1.0, pal.line)?;
                    let opts = TextOptions { align: TextAlign::Center, ..TextOptions::single_line() };
                    painter.draw_text(&kbd.label, item.rect, theme.text.widget_mono_stat, pal.ink, opts)?;
                    if let Some(hit_map) = hits.as_deref_mut() {
                        hit_map.push_rounded(HIT_KEYBOARD, item.rect, item.radius, CursorKind::Hand);
                    }
                }
            }
            ModuleKind::Tray => {
                crate::systray::paint_toggle(painter, theme, item.rect, edge, tray_open)?;
                if let Some(hit_map) = hits.as_deref_mut() {
                    hit_map.push_rounded(HIT_TRAY, item.rect, item.radius, CursorKind::Hand);
                }
            }
            ModuleKind::Chip(chip) => {
                if let Some((_, content)) = chips.iter().find(|(c, _)| *c == chip) {
                    rail::paint_chip(painter, theme, item.rect, item.radius, is_side_edge(edge), content)?;
                    if let Some(hit_map) = hits.as_deref_mut() {
                        hit_map.push_rounded(chip.hit_id(), item.rect, item.radius, CursorKind::Hand);
                    }
                }
            }
            ModuleKind::Launcher => {
                paint_launcher_button(painter, theme, item.rect, item.radius)?;
                if let Some(hit_map) = hits.as_deref_mut() {
                    hit_map.push_rounded(HIT_LAUNCHER, item.rect, item.radius, CursorKind::Hand);
                }
            }
            ModuleKind::ConfigError => {
                paint_config_error_pill(painter, theme, item.rect, item.radius)?;
                if let Some(hit_map) = hits.as_deref_mut() {
                    hit_map.push_rounded(
                        HIT_CONFIG_ERROR,
                        item.rect,
                        item.radius,
                        CursorKind::Arrow,
                    );
                }
            }
        }
    }

    Ok(layout)
}

// ---------------------------------------------------------------------------
// Live floating tooltip window (main thread only; never activates, click-through)
// ---------------------------------------------------------------------------

struct TooltipState {
    theme: Theme,
    text: String,
}

struct TooltipHandler {
    state: Rc<RefCell<TooltipState>>,
}

impl WindowHandler for TooltipHandler {
    fn supports_liquid_glass(&self) -> bool {
        true
    }

    fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        _hits: &mut HitMap,
        ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        // Leave `hits` empty so WM_NCHITTEST returns HTTRANSPARENT (and CompositionWindow sets
        // WS_EX_TRANSPARENT) for always click-through behavior.
        let st = self.state.borrow();
        let rect = Rect::from_size(ctx.logical_size.width, ctx.logical_size.height);
        if ctx.has_composition_backdrop() {
            if st.theme.palette.material == crate::config::Material::Glass {
                ctx.set_backdrop_shape(rect, radii::TOOLTIP);
            }
            ctx.set_region_spec(rect, radii::TOOLTIP, None);
        }
        paint_tooltip(painter, &st.theme, rect, &st.text)
    }
}

struct TooltipHost {
    window: SurfaceWindow,
    state: Rc<RefCell<TooltipState>>,
    owner_bar_hwnd: isize,
    visible: bool,
}

impl Drop for TooltipHost {
    fn drop(&mut self) {
        TOOLTIP_HWND.store(0, Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// 250ms hover-delay tooltip state machine (pure, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TooltipAction {
    None,
    ArmDelay(u32),
    CancelAndHide,
    ShowNow,
    HideNow,
}

/// Tracks pointer hover delay (`TOOLTIP_HOVER_DELAY_MS = 250ms`) before revealing the bar's
/// floating tooltip window, ensuring immediate dismissal on leave or when the pill hides.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TooltipHoverState {
    hovered_hit: Option<u32>,
    delay_pending: bool,
    revealed: bool,
}

impl TooltipHoverState {
    pub const fn hovered_hit(&self) -> Option<u32> {
        self.hovered_hit
    }

    #[cfg(test)]
    pub const fn is_delay_pending(&self) -> bool {
        self.delay_pending
    }

    #[cfg(test)]
    pub const fn is_revealed(&self) -> bool {
        self.revealed
    }

    pub fn on_hover_enter(&mut self, id: u32, has_target: bool) -> TooltipAction {
        if self.hovered_hit == Some(id) {
            return TooltipAction::None;
        }
        self.hovered_hit = Some(id);
        self.revealed = false;
        if has_target {
            self.delay_pending = true;
            TooltipAction::ArmDelay(TOOLTIP_HOVER_DELAY_MS)
        } else {
            self.delay_pending = false;
            TooltipAction::CancelAndHide
        }
    }

    pub fn on_hover_leave(&mut self, id: u32) -> TooltipAction {
        if self.hovered_hit != Some(id) {
            return TooltipAction::None;
        }
        let had_active = self.delay_pending || self.revealed;
        self.hovered_hit = None;
        self.delay_pending = false;
        self.revealed = false;
        if had_active {
            TooltipAction::CancelAndHide
        } else {
            TooltipAction::None
        }
    }

    pub fn on_delay_timer_fired(&mut self, has_target: bool) -> TooltipAction {
        self.delay_pending = false;
        if self.hovered_hit.is_some() && has_target {
            self.revealed = true;
            TooltipAction::ShowNow
        } else {
            self.revealed = false;
            TooltipAction::HideNow
        }
    }

    pub fn on_pill_hidden(&mut self, id: u32) -> TooltipAction {
        if self.hovered_hit != Some(id) {
            return TooltipAction::None;
        }
        let had_active = self.delay_pending || self.revealed;
        self.hovered_hit = None;
        self.delay_pending = false;
        self.revealed = false;
        if had_active {
            TooltipAction::CancelAndHide
        } else {
            TooltipAction::None
        }
    }

    pub fn on_target_updated(&mut self, has_target: bool) -> TooltipAction {
        if self.hovered_hit.is_none() {
            return TooltipAction::None;
        }
        if !has_target {
            let had_active = self.delay_pending || self.revealed;
            self.delay_pending = false;
            self.revealed = false;
            if had_active {
                TooltipAction::CancelAndHide
            } else {
                TooltipAction::None
            }
        } else if self.revealed {
            TooltipAction::ShowNow
        } else {
            TooltipAction::None
        }
    }

    pub fn reset(&mut self) -> bool {
        let had = self.hovered_hit.is_some() || self.delay_pending || self.revealed;
        self.hovered_hit = None;
        self.delay_pending = false;
        self.revealed = false;
        had
    }
}

// ---------------------------------------------------------------------------
// Live bar window state & WindowHandler (main thread only)
// ---------------------------------------------------------------------------

/// Linear interpolation of a bar's slide offset (`0.0` = shown, `1.0` = tucked off-edge).
pub fn slide_offset(from: f32, shown: bool, progress: f32) -> f32 {
    let to = if shown { 0.0 } else { 1.0 };
    from + (to - from) * progress.clamp(0.0, 1.0)
}

/// Logical translation to slide the bar off `edge` by `offset` (`0.0..=1.0`).
pub fn bar_slide_translation(edge: BarEdge, size: Size, offset: f32) -> Point {
    let t = offset.clamp(0.0, 1.0);
    match edge {
        BarEdge::Top => Point::new(0.0, -t * size.height),
        BarEdge::Bottom => Point::new(0.0, t * size.height),
        BarEdge::Left => Point::new(-t * size.width, 0.0),
        BarEdge::Right => Point::new(t * size.width, 0.0),
    }
}

struct BarState {
    monitor_name: String,
    edge: BarEdge,
    monitor_bounds: RECT,
    bar_rect_px: RECT,
    dpi: DpiScale,
    hidden: bool,
    slide_shown: bool,
    slide_from: f32,
    config: MarginConfig,
    config_error: Option<String>,
    theme: Theme,
    clock_text: String,
    clock_timer_armed: bool,
    app_tooltip: String,
    crossfade: AppCrossfadeState,
    last_app_pill_rect: Option<Rect>,
    last_error_pill_rect: Option<Rect>,
    last_chip_rects: Vec<(RailChip, Rect)>,
    last_tray_rect: Option<Rect>,
    last_audio_rect: Option<Rect>,
    last_keyboard_rect: Option<Rect>,
    /// Last painted layout, to repaint only when it changes.
    keyboard: Option<crate::keyboard_layout::Snapshot>,
    tooltip_hover: TooltipHoverState,
    /// The button under the pointer.
    hover_hit: Option<u32>,
}

impl BarState {
    fn sync_clock_timer(&mut self, hwnd: HWND) {
        // Idempotent: SetTimer on a live id just resets it.
        unsafe {
            if !self.hidden && self.config.bar.keyboard_indicator {
                SetTimer(hwnd, KEYBOARD_TIMER_ID, KEYBOARD_POLL_MS, None);
            } else {
                let _ = KillTimer(hwnd, KEYBOARD_TIMER_ID);
            }
        }
        let want = !self.hidden && bar_has_clock(&self.config);
        if !want {
            if self.clock_timer_armed {
                unsafe {
                    let _ = KillTimer(hwnd, CLOCK_TIMER_ID);
                }
                self.clock_timer_armed = false;
            }
            return;
        }
        let st = current_local_time();
        let inc_sec = format_includes_seconds(&self.config.modules.clock.format);
        let delay = ms_until_next_clock_tick(&st, inc_sec);
        if unsafe { SetTimer(hwnd, CLOCK_TIMER_ID, delay, None) } != 0 {
            self.clock_timer_armed = true;
        }
    }

    fn refresh_clock_text(&mut self) -> bool {
        let st = current_local_time();
        let next = format_clock_time(&st, &self.config.modules.clock.format);
        if next != self.clock_text {
            self.clock_text = next;
            true
        } else {
            false
        }
    }

    fn pill_screen_rect(&self, dip_rect: Rect) -> RECT {
        let f = self.dpi.factor();
        let left = self.bar_rect_px.left + (dip_rect.x * f).round() as i32;
        let top = self.bar_rect_px.top + (dip_rect.y * f).round() as i32;
        let right = self.bar_rect_px.left + (dip_rect.right() * f).round() as i32;
        let bottom = self.bar_rect_px.top + (dip_rect.bottom() * f).round() as i32;
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    fn tooltip_target_for_hit(&self, hit: u32) -> Option<(Rect, String)> {
        if self.hidden {
            return None;
        }
        match hit {
            HIT_ACTIVE_APP if self.crossfade.is_visible() && !self.app_tooltip.is_empty() => {
                self.last_app_pill_rect
                    .map(|r| (r, self.app_tooltip.clone()))
            }
            HIT_CONFIG_ERROR => match (&self.last_error_pill_rect, &self.config_error) {
                (Some(r), Some(err)) if !err.is_empty() => Some((*r, err.clone())),
                _ => None,
            },
            HIT_KEYBOARD => {
                let name = self.keyboard.as_ref().map(|k| k.name.clone()).filter(|n| !n.is_empty())?;
                self.last_keyboard_rect.map(|r| (r, name))
            }
            _ => None,
        }
    }

    fn active_tooltip_target(&self) -> Option<TooltipTarget> {
        let hit = self.tooltip_hover.hovered_hit()?;
        let (pill_dip, text) = self.tooltip_target_for_hit(hit)?;
        Some(TooltipTarget {
            pill_screen_rect: self.pill_screen_rect(pill_dip),
            edge: self.edge,
            monitor_bounds: self.monitor_bounds,
            dpi: self.dpi,
            theme: self.theme,
            text,
        })
    }
}

fn arm_tooltip_delay_timer(hwnd: HWND, delay_ms: u32) {
    unsafe {
        let _ = SetTimer(hwnd, TOOLTIP_DELAY_TIMER_ID, delay_ms, None);
    }
}

fn cancel_tooltip_delay_timer(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(hwnd, TOOLTIP_DELAY_TIMER_ID);
    }
}

fn execute_tooltip_action(hwnd: HWND, action: TooltipAction, target: Option<TooltipTarget>) {
    let bar_hwnd = hwnd.0 as isize;
    match action {
        TooltipAction::None => {}
        TooltipAction::ArmDelay(delay_ms) => {
            hide_tooltip_for_bar(bar_hwnd);
            arm_tooltip_delay_timer(hwnd, delay_ms);
        }
        TooltipAction::CancelAndHide => {
            cancel_tooltip_delay_timer(hwnd);
            hide_tooltip_for_bar(bar_hwnd);
        }
        TooltipAction::ShowNow => {
            if let Some(t) = target {
                show_tooltip_on_main_thread(
                    bar_hwnd,
                    t.pill_screen_rect,
                    t.edge,
                    t.monitor_bounds,
                    t.dpi,
                    t.theme,
                    &t.text,
                );
            } else {
                hide_tooltip_for_bar(bar_hwnd);
            }
        }
        TooltipAction::HideNow => {
            hide_tooltip_for_bar(bar_hwnd);
        }
    }
}

/// The hit id of a module that is a button (the active-app pill and the error dot are not).
fn button_hit(kind: ModuleKind) -> Option<u32> {
    match kind {
        ModuleKind::Launcher => Some(HIT_LAUNCHER),
        ModuleKind::Clock => Some(HIT_CLOCK),
        ModuleKind::Audio => Some(HIT_AUDIO),
        ModuleKind::Keyboard => Some(HIT_KEYBOARD),
        ModuleKind::Tray => Some(HIT_TRAY),
        ModuleKind::Chip(chip) => Some(chip.hit_id()),
        ModuleKind::ActiveApp | ModuleKind::ConfigError => None,
    }
}

struct BarWindowHandler {
    state: Rc<RefCell<BarState>>,
}

impl WindowHandler for BarWindowHandler {
    fn supports_liquid_glass(&self) -> bool {
        true
    }

    fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        hits: &mut HitMap,
        ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        let now = Instant::now();
        let mut st = self.state.borrow_mut();
        st.dpi = ctx.dpi;
        st.crossfade.finish_if_done(ctx.animations, now);

        let slide_progress = ctx.animations.eased_progress(BAR_SLIDE_ANIM_ID, now);
        let offset = slide_offset(st.slide_from, st.slide_shown, slide_progress);
        if !st.slide_shown && slide_progress >= 1.0 {
            let raw = ctx.hwnd.0 as isize;
            let _ = crate::app::AppHandle.run_on_main_thread(move || {
                hide_bar_if_slid_out(HWND(raw as *mut std::ffi::c_void))
            });
            return Ok(());
        }
        let slide = bar_slide_translation(st.edge, ctx.logical_size, offset);

        let app_frame = if st.crossfade.is_visible() {
            Some(st.crossfade.frame(ctx.animations, now))
        } else {
            None
        };

        let chips = rail::live_chip_contents(&st.config.widgets);
        let mut layout = None;
        painter.with_offset_scale(slide, 1.0, |p| {
            layout = Some(paint_bar_scene_with_chips(
                p,
                &st.theme,
                &st.config,
                st.edge,
                ctx.logical_size,
                &st.clock_text,
                app_frame.as_ref(),
                st.config_error.is_some(),
                &chips,
                crate::systray::open_on(st.monitor_bounds),
                if st.slide_shown && offset < 0.5 { Some(hits) } else { None },
            )?);
            if st.config.bar.hover_effect == BarHover::Fade && ctx.animations.animations_enabled() {
                let target = st.hover_hit.zip(layout.as_ref()).and_then(|(hit, l)| {
                    l.items.iter().find(|item| button_hit(item.kind) == Some(hit))
                });
                if let Some(item) = target {
                    let alpha = HOVER_TINT * ctx.animations.eased_progress(HOVER_ANIM_ID, now);
                    p.fill_rounded_rect(item.rect, item.radius, crate::ui::tokens::with_alpha(st.theme.palette.ink, alpha))?;
                }
            }
            Ok(())
        })?;
        let layout = layout.expect("bar scene painted");

        if ctx.has_composition_backdrop() {
            let glass = st.theme.palette.material == crate::config::Material::Glass;
            for item in &layout.items {
                let shifted = Rect::new(
                    item.rect.x + slide.x,
                    item.rect.y + slide.y,
                    item.rect.width,
                    item.rect.height,
                );
                if glass {
                    ctx.push_backdrop_shape(shifted, item.radius);
                }
                ctx.push_region_spec(shifted, item.radius, None);
            }
        }

        st.last_app_pill_rect = layout.find(ModuleKind::ActiveApp).map(|m| m.rect);
        st.last_error_pill_rect = layout.find(ModuleKind::ConfigError).map(|m| m.rect);
        st.last_audio_rect = layout.find(ModuleKind::Audio).map(|m| m.rect);
        st.last_keyboard_rect = layout.find(ModuleKind::Keyboard).map(|m| m.rect);
        st.last_tray_rect = layout.find(ModuleKind::Tray).map(|m| m.rect);
        let chip_rects: Vec<_> = layout
            .items
            .iter()
            .filter_map(|m| match m.kind {
                ModuleKind::Chip(c) => Some((c, m.rect)),
                _ => None,
            })
            .collect();
        if st.last_chip_rects != chip_rects {
            st.last_chip_rects = chip_rects;
            rail::request_dashboard_anchor_refresh();
            let _ = crate::app::AppHandle.run_on_main_thread(crate::widgets::sync_dashboard_subscribers_on_main_thread);
        }
        Ok(())
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        let (action, target) = {
            let mut st = self.state.borrow_mut();
            let hover = match event {
                PointerEvent::HoverEnter { id, .. } => Some(Some(id)),
                PointerEvent::HoverLeave { .. } => Some(None),
                _ => None,
            };
            if let Some(hit) = hover.filter(|_| st.config.bar.hover_effect == BarHover::Fade) {
                st.hover_hit = hit;
                if hit.is_some() {
                    ctx.animations.start_transition(HOVER_ANIM_ID, HOVER_FADE, Instant::now());
                }
                ctx.request_redraw();
            }
            let action = match event {
                PointerEvent::HoverEnter { id, .. } => {
                    let has_target = st.tooltip_target_for_hit(id).is_some();
                    st.tooltip_hover.on_hover_enter(id, has_target)
                }
                PointerEvent::HoverLeave { id } => st.tooltip_hover.on_hover_leave(id),
                PointerEvent::Click { id: HIT_CLOCK, .. } => {
                    drop(st);
                    crate::systray::quick_settings();
                    return;
                }
                PointerEvent::Click { id: id @ (HIT_AUDIO | HIT_TRAY), .. } => {
                    let rect = if id == HIT_AUDIO { st.last_audio_rect } else { st.last_tray_rect };
                    if let Some(rect) = rect {
                        let anchor = ChipAnchor {
                            chip_rect: st.pill_screen_rect(rect),
                            edge: st.edge,
                            monitor_bounds: st.monitor_bounds,
                            dpi: st.dpi.dpi(),
                        };
                        let theme = st.theme;
                        let _ = crate::app::AppHandle.run_on_main_thread(move || {
                            if id == HIT_AUDIO {
                                crate::audio_popup::toggle(crate::audio_popup::Source::Bar, anchor, theme);
                            } else {
                                crate::systray::toggle(anchor, theme);
                            }
                        });
                    }
                    return;
                }
                PointerEvent::Click { id: HIT_KEYBOARD, .. } => {
                    drop(st);
                    crate::keyboard_layout::switch_next();
                    return;
                }
                PointerEvent::Click { id: HIT_LAUNCHER, .. } => {
                    drop(st);
                    crate::launcher::request_open();
                    return;
                }
                PointerEvent::Click { id, .. } => {
                    let Some(chip) = RailChip::from_hit(id) else {
                        return;
                    };
                    let Some(&(_, rect)) = st.last_chip_rects.iter().find(|(c, _)| *c == chip)
                    else {
                        return;
                    };
                    let anchor = ChipAnchor {
                        chip_rect: st.pill_screen_rect(rect),
                        edge: st.edge,
                        monitor_bounds: st.monitor_bounds,
                        dpi: st.dpi.dpi(),
                    };
                    let theme = st.theme;
                    drop(st);
                    rail::request_toggle(chip, ctx.hwnd.0 as isize, anchor, theme);
                    return;
                }
                _ => return,
            };
            let target = if action == TooltipAction::ShowNow {
                st.active_tooltip_target()
            } else {
                None
            };
            (action, target)
        };

        execute_tooltip_action(ctx.hwnd, action, target);
    }

    fn on_wheel(&mut self, delta: i32, hit: u32, _: &mut WindowCtx<'_>) {
        if hit == HIT_AUDIO {
            crate::audio_devices::step(delta);
        }
    }

    fn on_middle_click(&mut self, hit: u32, _: &mut WindowCtx<'_>) {
        if hit == HIT_AUDIO {
            crate::audio_devices::toggle_mute();
        }
    }

    fn on_context_menu(&mut self, screen_pt: POINT, ctx: &mut WindowCtx<'_>) {
        hide_tooltip_for_bar(ctx.hwnd.0 as isize);
        crate::edit_mode::show_bar_menu(ctx.hwnd, screen_pt);
    }

    fn on_animation_tick(&mut self, now: Instant, ctx: &mut WindowCtx<'_>) {
        let mut st = self.state.borrow_mut();
        st.crossfade.finish_if_done(ctx.animations, now);
    }

    fn on_timer(&mut self, timer_id: usize, ctx: &mut WindowCtx<'_>) {
        if timer_id == KEYBOARD_TIMER_ID {
            let mut st = self.state.borrow_mut();
            let now = crate::keyboard_layout::snapshot();
            if now != st.keyboard {
                st.keyboard = now;
                if !st.hidden {
                    ctx.request_redraw();
                }
            }
            return;
        }
        if timer_id == CLOCK_TIMER_ID {
            let mut st = self.state.borrow_mut();
            let changed = st.refresh_clock_text();
            st.sync_clock_timer(ctx.hwnd);
            if changed && !st.hidden {
                ctx.request_redraw();
            }
            return;
        }
        if timer_id == TOOLTIP_DELAY_TIMER_ID {
            cancel_tooltip_delay_timer(ctx.hwnd);
            let (action, target) = {
                let mut st = self.state.borrow_mut();
                let target = st.active_tooltip_target();
                let action = st.tooltip_hover.on_delay_timer_fired(target.is_some());
                (action, target)
            };
            execute_tooltip_action(ctx.hwnd, action, target);
        }
    }

    fn on_time_change(&mut self, ctx: &mut WindowCtx<'_>) {
        let mut st = self.state.borrow_mut();
        let changed = st.refresh_clock_text();
        st.sync_clock_timer(ctx.hwnd);
        if changed && !st.hidden {
            ctx.request_redraw();
        }
    }
}

struct NativeBarHandle {
    window: SurfaceWindow,
    state: Rc<RefCell<BarState>>,
}

thread_local! {
    static NATIVE_BARS: RefCell<HashMap<isize, NativeBarHandle>> = RefCell::new(HashMap::new());
    static TOOLTIP_HOST: RefCell<Option<TooltipHost>> = const { RefCell::new(None) };
}

pub(crate) fn regional_time_changed() {
    NATIVE_BARS.with(|slot| {
        let Ok(bars) = slot.try_borrow() else { return; };
        for bar in bars.values() {
            let _ = unsafe { PostMessageW(bar.window.hwnd(), WM_TIMECHANGE, WPARAM(0), LPARAM(0)) };
        }
    });
}

fn shared_graphics() -> Option<Rc<Graphics>> {
    crate::ui::surface::shared_graphics()
}

pub(crate) fn show_tooltip_on_main_thread(
    owner_bar_hwnd: isize,
    pill_screen_rect: RECT,
    edge: BarEdge,
    monitor_bounds: RECT,
    dpi: DpiScale,
    theme: Theme,
    text: &str,
) {
    if text.is_empty() {
        hide_tooltip_for_bar(owner_bar_hwnd);
        return;
    }
    let Some(gfx) = shared_graphics() else {
        return;
    };

    let mon_w_dip = dpi.px_to_dip((monitor_bounds.right - monitor_bounds.left).max(100));
    let size_dip = measure_tooltip_size(&gfx, &theme, text, (mon_w_dip - 16.0).max(80.0));
    let size_px = (dpi.dip_to_px(size_dip.width), dpi.dip_to_px(size_dip.height));
    let tip_rect = compute_tooltip_rect(pill_screen_rect, edge, size_px, monitor_bounds, dpi);
    let pos_px = POINT {
        x: tip_rect.left,
        y: tip_rect.top,
    };

    TOOLTIP_HOST.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(host) = guard.as_mut() {
            {
                let mut st = host.state.borrow_mut();
                st.theme = theme;
                st.text = text.to_string();
            }
            host.owner_bar_hwnd = owner_bar_hwnd;
            host.window.set_bounds_dip(pos_px, size_dip, dpi.dpi());
            if !host.visible {
                host.window.set_visible(true);
                host.visible = true;
            }
            return;
        }

        let state = Rc::new(RefCell::new(TooltipState {
            theme,
            text: text.to_string(),
        }));
        let cfg = WindowConfig {
            title: "Margin Tooltip".to_string(),
            mode: WindowMode::Topmost,
            position_px: pos_px,
            logical_size: size_dip,
            dpi: dpi.dpi(),
            visible: true,
        };
        match SurfaceWindow::create_for_material(theme.palette.material, gfx, cfg, || TooltipHandler {
            state: state.clone(),
        }) {
            Ok(window) => {
                TOOLTIP_HWND.store(window.hwnd().0 as isize, Ordering::SeqCst);
                *guard = Some(TooltipHost {
                    window,
                    state,
                    owner_bar_hwnd,
                    visible: true,
                });
            }
            Err(e) => {
                logger::warn(format!("bar: failed to create floating tooltip window: {e}"));
            }
        }
    });
}

pub(crate) fn hide_tooltip_for_bar(owner_bar_hwnd: isize) {
    TOOLTIP_HOST.with(|slot| {
        if let Some(host) = slot.borrow_mut().as_mut() {
            if host.visible && (owner_bar_hwnd == 0 || host.owner_bar_hwnd == owner_bar_hwnd) {
                host.window.set_visible(false);
                host.visible = false;
                host.owner_bar_hwnd = 0;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Public main-thread API called by `appbar.rs`, `config.rs`, and `active_window.rs`
// ---------------------------------------------------------------------------

/// Creates a hidden native Direct2D bar window on the main UI thread.
pub fn create_bar_window(
    monitor: &MonitorInfo,
    edge: BarEdge,
    payload: &ConfigPayload,
) -> Option<HWND> {
    let gfx = shared_graphics()?;
    let dpi = DpiScale::from_dpi(monitor.dpi);
    let theme = Theme::from_config(&payload.config);

    let logical_w = if is_side_edge(edge) {
        payload.config.bar.height as f32
    } else {
        dpi.px_to_dip((monitor.bounds.right - monitor.bounds.left).max(100))
    };
    let logical_h = if is_side_edge(edge) {
        dpi.px_to_dip((monitor.bounds.bottom - monitor.bounds.top).max(100))
    } else {
        payload.config.bar.height as f32
    };

    let now_st = current_local_time();
    let clock_text = format_clock_time(&now_st, &payload.config.modules.clock.format);

    let mut crossfade = AppCrossfadeState::default();
    let mut app_tooltip = String::new();
    if let Some(snap) = active_window::current_snapshot() {
        app_tooltip = format_app_tooltip(&snap.app_name, &snap.title);
        crossfade.set_app(
            Some(AppPillVisual::from_snapshot(&snap)),
            false,
            None,
            Instant::now(),
        );
    }

    let state = Rc::new(RefCell::new(BarState {
        monitor_name: monitor.name.clone(),
        edge,
        monitor_bounds: monitor.bounds,
        bar_rect_px: monitor.bounds,
        dpi,
        hidden: true,
        slide_shown: false,
        slide_from: 1.0,
        config: payload.config.clone(),
        config_error: payload.error.clone(),
        theme,
        clock_text,
        clock_timer_armed: false,
        app_tooltip,
        crossfade,
        last_app_pill_rect: None,
        last_error_pill_rect: None,
        last_chip_rects: Vec::new(),
        last_tray_rect: None,
        last_audio_rect: None,
        last_keyboard_rect: None,
        keyboard: None,
        tooltip_hover: TooltipHoverState::default(),
        hover_hit: None,
    }));

    let cfg = WindowConfig {
        title: format!("Margin Bar ({})", monitor.name),
        mode: WindowMode::Topmost,
        position_px: POINT {
            x: monitor.bounds.left,
            y: monitor.bounds.top,
        },
        logical_size: Size::new(logical_w, logical_h),
        dpi: dpi.dpi(),
        visible: false,
    };

    let window = match SurfaceWindow::create_for_material(
        payload.config.appearance.material,
        gfx,
        cfg,
        || BarWindowHandler {
            state: state.clone(),
        },
    ) {
        Ok(w) => w,
        Err(e) => {
            logger::error(format!(
                "bar: window create failed for {}: {e}",
                monitor.name
            ));
            return None;
        }
    };

    let hwnd = window.hwnd();
    NATIVE_BARS.with(|bars| {
        bars.borrow_mut()
            .insert(hwnd.0 as isize, NativeBarHandle { window, state });
    });

    // Keep active-app icon extraction matched to the bar's monitor DPI.
    if monitor.is_primary {
        active_window::set_target_icon_px(active_window::icon_px_for_dpi(monitor.dpi));
    }

    Some(hwnd)
}

/// Syncs a native bar window's exact physical `ABM_SETPOS` rect, monitor bounds, DPI, edge, and
/// visibility state on the main UI thread.
pub fn sync_bar_rect(
    hwnd: HWND,
    rect: RECT,
    monitor_bounds: RECT,
    dpi: u32,
    edge: BarEdge,
    is_primary: bool,
    hidden: bool,
) {
    let key = hwnd.0 as isize;
    if is_primary {
        active_window::set_target_icon_px(active_window::icon_px_for_dpi(dpi));
    }

    NATIVE_BARS.with(|bars| {
        let map = bars.borrow();
        let Some(handle) = map.get(&key) else {
            return;
        };

        let was_hovered = {
            let mut st = handle.state.borrow_mut();
            let geom_changed = st.bar_rect_px != rect || st.edge != edge || st.dpi.dpi() != dpi;
            st.edge = edge;
            st.monitor_bounds = monitor_bounds;
            st.bar_rect_px = rect;
            st.dpi = DpiScale::from_dpi(dpi);
            st.hidden = hidden;
            st.slide_shown = !hidden;
            st.slide_from = if hidden { 1.0 } else { 0.0 };
            if !hidden {
                st.refresh_clock_text();
            }
            st.sync_clock_timer(hwnd);
            if hidden || geom_changed {
                st.tooltip_hover.reset()
            } else {
                false
            }
        };

        if hidden {
            cancel_tooltip_delay_timer(hwnd);
            handle.window.cancel_hover();
            hide_tooltip_for_bar(key);
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        } else {
            if was_hovered {
                cancel_tooltip_delay_timer(hwnd);
                hide_tooltip_for_bar(key);
            }
            handle.window.set_bounds_px(rect, dpi);
        }
    });
    rail::request_dashboard_anchor_refresh();
}

/// Hides a native bar window (e.g. when a fullscreen app covers its monitor), pausing its clock
/// timer and dismissing any open tooltip.
pub fn hide_bar_window(hwnd: HWND) {
    let key = hwnd.0 as isize;
    close_bar_popovers(key);
    NATIVE_BARS.with(|bars| {
        let map = bars.borrow();
        if let Some(handle) = map.get(&key) {
            {
                let mut st = handle.state.borrow_mut();
                st.hidden = true;
                st.slide_shown = false;
                st.slide_from = 1.0;
                st.tooltip_hover.reset();
                st.sync_clock_timer(hwnd);
            }
            cancel_tooltip_delay_timer(hwnd);
            handle.window.cancel_hover();
        }
    });
    hide_tooltip_for_bar(key);
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    rail::on_bar_hidden(key);
}

/// Closes the tray and audio popovers opened from this bar's monitor. Smart-hide re-applies
/// "hidden" to every covered bar on each pass, so another monitor's popover must survive it.
fn close_bar_popovers(key: isize) {
    let Some(bounds) = NATIVE_BARS.with(|bars| {
        bars.borrow().get(&key).map(|handle| handle.state.borrow().monitor_bounds)
    }) else {
        return;
    };
    if crate::systray::open_on(bounds) {
        crate::systray::close();
    }
    if crate::audio_popup::open_on(crate::audio_popup::Source::Bar, bounds) {
        crate::audio_popup::close();
    }
}

/// Returns true if any popover anchored to `bar_hwnd` on `monitor_bounds` is open (keeps that bar
/// revealed under `smart_hide` while the user interacts with it).
pub fn bar_has_open_popover(bar_hwnd: isize, monitor_bounds: RECT) -> bool {
    crate::systray::open_on(monitor_bounds)
        || crate::audio_popup::open_on(crate::audio_popup::Source::Bar, monitor_bounds)
        || crate::rail::open_on_bar(bar_hwnd)
}

/// Slides a native bar window smoothly toward `shown` over `slide_ms` (instant when Windows
/// animations are disabled), preserving `WS_EX_NOACTIVATE`.
pub fn set_bar_shown(hwnd: HWND, shown: bool, slide_ms: u64) {
    let key = hwnd.0 as isize;
    if !shown {
        close_bar_popovers(key);
        hide_tooltip_for_bar(key);
        rail::on_bar_hidden(key);
    }
    NATIVE_BARS.with(|bars| {
        let map = bars.borrow();
        let Some(handle) = map.get(&key) else {
            return;
        };
        let now = Instant::now();
        let current = {
            let st = handle.state.borrow();
            if st.slide_shown == shown && st.hidden == !shown {
                return;
            }
            let progress = handle.window.eased_progress(BAR_SLIDE_ANIM_ID, now);
            slide_offset(st.slide_from, st.slide_shown, progress)
        };
        {
            let mut st = handle.state.borrow_mut();
            st.slide_from = current;
            st.slide_shown = shown;
            if shown {
                st.hidden = false;
                st.refresh_clock_text();
                st.sync_clock_timer(hwnd);
            } else {
                st.tooltip_hover.reset();
            }
        }
        if shown {
            handle.window.set_visible(true);
        } else {
            cancel_tooltip_delay_timer(hwnd);
        }
        handle.window.cancel_hover();
        handle.window.start_transition(BAR_SLIDE_ANIM_ID, Duration::from_millis(slide_ms), now);
        handle.window.request_redraw();
    });
}

/// Once the slide-out animation finishes, hide the native bar window so it has zero hit area.
fn hide_bar_if_slid_out(hwnd: HWND) {
    let key = hwnd.0 as isize;
    NATIVE_BARS.with(|bars| {
        let map = bars.borrow();
        let Some(handle) = map.get(&key) else {
            return;
        };
        let now = Instant::now();
        let should_hide = {
            let st = handle.state.borrow();
            !st.slide_shown && !st.hidden && handle.window.eased_progress(BAR_SLIDE_ANIM_ID, now) >= 1.0
        };
        if should_hide {
            {
                let mut st = handle.state.borrow_mut();
                st.hidden = true;
                st.tooltip_hover.reset();
                st.sync_clock_timer(hwnd);
            }
            handle.window.cancel_hover();
            handle.window.set_visible(false);
        }
    });
}

/// Destroys a single native bar window on the main UI thread (e.g. monitor unplugged/demoted).
pub fn destroy_bar_window(hwnd: HWND) {
    crate::systray::close();
    if crate::audio_popup::is_open(crate::audio_popup::Source::Bar) {
        crate::audio_popup::close();
    }
    let key = hwnd.0 as isize;
    hide_tooltip_for_bar(key);
    NATIVE_BARS.with(|bars| {
        if let Some(handle) = bars.borrow_mut().remove(&key) {
            unsafe {
                let _ = KillTimer(hwnd, CLOCK_TIMER_ID);
                let _ = KillTimer(hwnd, KEYBOARD_TIMER_ID);
                let _ = KillTimer(hwnd, TOOLTIP_DELAY_TIMER_ID);
            }
            drop(handle);
        }
    });
    rail::refresh_dashboard_anchor();
    crate::widgets::sync_dashboard_subscribers_on_main_thread();
}

/// Destroys all native bar windows and the tooltip window on the main UI thread (shutdown).
pub fn destroy_all_bars() {
    crate::systray::close();
    if crate::audio_popup::is_open(crate::audio_popup::Source::Bar) {
        crate::audio_popup::close();
    }
    hide_tooltip_for_bar(0);
    TOOLTIP_HOST.with(|slot| {
        *slot.borrow_mut() = None;
    });
    NATIVE_BARS.with(|bars| {
        let drained: Vec<(isize, NativeBarHandle)> = bars.borrow_mut().drain().collect();
        for (_, handle) in drained {
            unsafe {
                let _ = KillTimer(handle.window.hwnd(), CLOCK_TIMER_ID);
                let _ = KillTimer(handle.window.hwnd(), KEYBOARD_TIMER_ID);
                let _ = KillTimer(handle.window.hwnd(), TOOLTIP_DELAY_TIMER_ID);
            }
            drop(handle);
        }
    });
}

struct TooltipTarget {
    pill_screen_rect: RECT,
    edge: BarEdge,
    monitor_bounds: RECT,
    dpi: DpiScale,
    theme: Theme,
    text: String,
}

/// Applies hot-reloaded configuration (material, mode, clock format/digits, bar modules, error
/// state) to every live native bar window on the main UI thread.
pub fn apply_config_to_all_bars(payload: &ConfigPayload) {
    crate::systray::close();
    if crate::audio_popup::is_open(crate::audio_popup::Source::Bar) {
        crate::audio_popup::close();
    }
    let theme = Theme::from_config(&payload.config);
    let now_st = current_local_time();

    let mut tooltip_updates: Vec<(HWND, TooltipAction, Option<TooltipTarget>)> = Vec::new();

    NATIVE_BARS.with(|bars| {
        let map = bars.borrow();
        for handle in map.values() {
            let hwnd = handle.window.hwnd();
            let (needs_redraw, tip_action, tip_target) = {
                let mut st = handle.state.borrow_mut();
                let next_edge = payload.config.bar.effective_edge(&st.monitor_name);
                let next_clock = format_clock_time(&now_st, &payload.config.modules.clock.format);
                let changed = st.theme != theme
                    || st.config != payload.config
                    || st.config_error != payload.error
                    || st.edge != next_edge
                    || st.clock_text != next_clock;
                st.config = payload.config.clone();
                st.config_error = payload.error.clone();
                st.theme = theme;
                st.edge = next_edge;
                st.clock_text = next_clock;
                st.sync_clock_timer(hwnd);
                let target = st.active_tooltip_target();
                let action = st.tooltip_hover.on_target_updated(target.is_some());
                (changed && !st.hidden, action, target)
            };

            if needs_redraw {
                handle.window.request_redraw();
            }
            if tip_action != TooltipAction::None {
                tooltip_updates.push((hwnd, tip_action, tip_target));
            }
        }
    });

    for (hwnd, action, target) in tooltip_updates {
        execute_tooltip_action(hwnd, action, target);
    }
}

/// Repaints every visible bar, e.g. after the tray popover opened or closed (main thread).
pub fn redraw_all_bars() {
    NATIVE_BARS.with(|bars| {
        let Ok(bars) = bars.try_borrow() else {
            return;
        };
        for handle in bars.values() {
            if handle.state.try_borrow().is_ok_and(|st| !st.hidden) {
                handle.window.request_redraw();
            }
        }
    });
}

/// Requests a coalesced repaint for every visible Glass Topbar (main thread).
pub(crate) fn redraw_glass_bars() -> usize {
    let mut count = 0;
    NATIVE_BARS.with(|bars| {
        let Ok(bars) = bars.try_borrow() else {
            return;
        };
        for handle in bars.values() {
            if handle
                .state
                .try_borrow()
                .is_ok_and(|st| !st.hidden && st.theme.palette.material == crate::config::Material::Glass)
            {
                handle.window.request_redraw();
                count += 1;
            }
        }
    });
    count
}

/// Requests a coalesced repaint for the floating bar tooltip when visible and using Glass (main thread).
pub(crate) fn redraw_glass_tooltip() -> bool {
    TOOLTIP_HOST.with(|slot| {
        let Ok(guard) = slot.try_borrow() else {
            return false;
        };
        let Some(host) = guard.as_ref() else {
            return false;
        };
        if host.visible
            && host
                .state
                .try_borrow()
                .is_ok_and(|st| st.theme.palette.material == crate::config::Material::Glass)
        {
            host.window.request_redraw();
            true
        } else {
            false
        }
    })
}

/// Anchor of an open Dashboard's chip and the screen rectangles of all available rail triggers.
pub(crate) fn dashboard_anchors(owner: isize, chip: RailChip) -> (Option<ChipAnchor>, Vec<RECT>) {
    NATIVE_BARS.with(|bars| {
        let mut anchor = None;
        let mut triggers = Vec::new();
        for (&key, bar) in bars.borrow().iter() {
            let state = bar.state.borrow();
            if state.hidden {
                continue;
            }
            for &(candidate, logical) in &state.last_chip_rects {
                if !state.config.widgets.rail_chip_active(candidate.key()) {
                    continue;
                }
                let chip_rect = state.pill_screen_rect(logical);
                triggers.push(chip_rect);
                if key == owner && candidate == chip {
                    anchor = Some(ChipAnchor {
                        chip_rect, edge: state.edge, monitor_bounds: state.monitor_bounds, dpi: state.dpi.dpi(),
                    });
                }
            }
        }
        (anchor, triggers)
    })
}

pub(crate) fn rail_provider_sources() -> Vec<(String, u8)> {
    NATIVE_BARS.with(|bars| {
        bars.borrow().values().filter_map(|bar| {
            let state = bar.state.borrow();
            let mask = state.last_chip_rects.iter().filter(|(chip, _)| state.config.widgets.rail_chip_active(chip.key()))
                .fold(0, |mask, (chip, _)| mask | chip.section().widget().bit());
            (mask != 0).then(|| (state.monitor_name.clone(), mask))
        }).collect()
    })
}

/// Repaints every visible bar that shows Zen Rail chips (main thread).
pub fn redraw_rail_chips() {
    NATIVE_BARS.with(|bars| {
        for handle in bars.borrow().values() {
            let st = handle.state.borrow();
            if !st.hidden && !rail::active_chips(&st.config.widgets).is_empty() {
                handle.window.request_redraw();
            }
        }
    });
}

/// Applies the latest active-app snapshot (icon, glow colour, tooltip text) to every native bar
/// window on the main UI thread, driving the 120ms crossfade only when the app identity changes.
pub fn notify_active_app_changed() {
    let snapshot = active_window::current_snapshot();
    let visual = snapshot.as_ref().map(AppPillVisual::from_snapshot);
    let tooltip_text = snapshot
        .as_ref()
        .map(|s| format_app_tooltip(&s.app_name, &s.title))
        .unwrap_or_default();
    let now = Instant::now();

    NATIVE_BARS.with(|bars| {
        let map = bars.borrow();
        for handle in map.values() {
            let hwnd = handle.window.hwnd();
            let anim_enabled = handle.window.is_animations_enabled();
            let (visual_changed, start_anim, tip_action, tip_target, hidden) = {
                let mut st = handle.state.borrow_mut();
                let tip_changed = st.app_tooltip != tooltip_text;
                st.app_tooltip = tooltip_text.clone();
                let (v_changed, started) =
                    st.crossfade
                        .set_app(visual.clone(), anim_enabled, None, now);
                let (action, target) = if !st.crossfade.is_visible() {
                    (st.tooltip_hover.on_pill_hidden(HIT_ACTIVE_APP), None)
                } else if tip_changed {
                    let target = st.active_tooltip_target();
                    let act = st.tooltip_hover.on_target_updated(target.is_some());
                    (act, target)
                } else {
                    (TooltipAction::None, None)
                };
                (v_changed, started, action, target, st.hidden)
            };

            if visual.is_none() {
                handle.window.stop_transition(APP_SWITCH_ANIM_ID);
            }

            if !hidden {
                if start_anim {
                    handle
                        .window
                        .start_transition(APP_SWITCH_ANIM_ID, APP_SWITCH_DURATION, now);
                } else if visual_changed {
                    handle.window.request_redraw();
                }
            }

            if tip_action != TooltipAction::None {
                execute_tooltip_action(hwnd, tip_action, tip_target);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::tokens::rgb;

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
    fn keyboard_chip_sits_before_audio_only_when_wanted() {
        let right = vec!["clock".to_string()];
        let layout = |has_keyboard| {
            layout_bar(&BarLayoutInput {
                edge: BarEdge::Top,
                bar_size: Size::new(1920.0, 38.0),
                metrics: BarMetrics::from_bar_height(38),
                modules_left: &[],
                modules_center: &[],
                modules_right: &right,
                has_active_app: false,
                has_config_error: false,
                has_keyboard,
                chips: &[],
                clock_content_size: Size::new(40.0, 28.0),
            })
        };
        let kinds = |l: &BarLayout| l.items.iter().map(|m| m.kind).collect::<Vec<_>>();
        assert_eq!(
            kinds(&layout(true)),
            [ModuleKind::Keyboard, ModuleKind::Audio, ModuleKind::Tray, ModuleKind::Clock]
        );
        assert_eq!(kinds(&layout(false)), [ModuleKind::Audio, ModuleKind::Tray, ModuleKind::Clock]);
    }

    #[test]
    fn clock_formatting_stacking_and_minute_wake_delay() {
        // Friday 11 Dec 2026 09:05:12.250
        let st = sys_time((2026, 12, 5, 11), (9, 5, 12, 250));
        assert_eq!(format_clock_time(&st, "%H:%M"), "09:05");
        assert_eq!(format_clock_time(&st, "%H:%M:%S"), "09:05:12");
        assert_eq!(format_clock_time(&st, "%a %d %b %Y %%"), "Fri 11 Dec 2026 %");
        assert!(!format_includes_seconds("%H:%M"));
        assert!(!format_includes_seconds("%%S"));
        assert!(format_includes_seconds("%H:%M:%S"));
        assert_eq!(split_stacked_clock("09:05"), vec!["09", "05"]);
        assert_eq!(split_stacked_clock("14:28:59"), vec!["14", "28", "59"]);
        assert_eq!(ms_until_next_clock_tick(&st, false), (60 - 12) * 1000 - 250 + 50);
        assert_eq!(ms_until_next_clock_tick(&st, true), 1000 - 250 + 20);

        let end = sys_time((2026, 12, 5, 11), (9, 5, 59, 999));
        assert_eq!(ms_until_next_clock_tick(&end, false), 51);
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
        let default_format = crate::config::ClockConfig::default().format;
        assert_eq!(format_clock_time(&afternoon, &default_format), format_windows_clock_time(&afternoon));
        assert_eq!(format_clock_time(&afternoon, "%H:%M"), "14:05");
        assert_eq!(format_clock_time(&afternoon, "%I:%M %p"), "02:05 PM");
        assert_eq!(format_clock_time(&midnight, "%I:%M %p"), "12:00 AM");
    }

    #[test]
    fn bar_layout_all_four_edges_hides_inactive_app_and_ignores_unknown_modules() {
        let metrics = BarMetrics::from_bar_height(38);
        let left = vec!["active_window".to_string(), "unknown_future_mod".to_string()];
        let center = vec![];
        let right = vec!["clock".to_string()];

        // Top bar (1920x38): active_window 46x28 at x=5, y=5; clock right-aligned at y=5.
        let top = layout_bar(&BarLayoutInput {
            edge: BarEdge::Top,
            bar_size: Size::new(1920.0, 38.0),
            metrics,
            modules_left: &left,
            modules_center: &center,
            modules_right: &right,
            has_active_app: true,
            has_config_error: false,
            has_keyboard: false,
            chips: &[],
            clock_content_size: Size::new(36.0, 13.0),
        });
        assert_eq!(top.items.len(), 4);
        let app = top.find(ModuleKind::ActiveApp).unwrap();
        assert_eq!(app.rect, Rect::new(5.0, 5.0, 46.0, 28.0));
        assert_eq!(app.radius, 10.0);
        let clk = top.find(ModuleKind::Clock).unwrap();
        assert_eq!(clk.rect.y, 5.0);
        assert_eq!(clk.rect.height, 28.0);
        assert_eq!(clk.rect.width, 58.0); // 36 + 2*11
        let tray = top.find(ModuleKind::Tray).unwrap();
        assert_eq!(tray.rect, Rect::new(clk.rect.x - metrics.gap - 24.0, 7.0, 24.0, 24.0));
        assert_eq!(tray.radius, 10.0);
        assert!((clk.rect.right() - (1920.0 - 5.0)).abs() < 1e-4);

        // Bottom bar (1920x38) with no active app -> active_window pill hidden!
        let bottom_empty = layout_bar(&BarLayoutInput {
            edge: BarEdge::Bottom,
            bar_size: Size::new(1920.0, 38.0),
            metrics,
            modules_left: &left,
            modules_center: &center,
            modules_right: &right,
            has_active_app: false,
            has_config_error: false,
            has_keyboard: false,
            chips: &[],
            clock_content_size: Size::new(36.0, 13.0),
        });
        assert_eq!(bottom_empty.items.len(), 3);
        assert!(bottom_empty.find(ModuleKind::ActiveApp).is_none());
        assert!(bottom_empty.find(ModuleKind::Clock).is_some());

        // Left & Right side bars (38x1080): active_window is 28x46 at (5, 5); clock stacked at bottom.
        for side in [BarEdge::Left, BarEdge::Right] {
            let side_layout = layout_bar(&BarLayoutInput {
                edge: side,
                bar_size: Size::new(38.0, 1080.0),
                metrics,
                modules_left: &left,
                modules_center: &center,
                modules_right: &right,
                has_active_app: true,
                has_config_error: true,
                has_keyboard: false,
                chips: &[],
                clock_content_size: Size::new(16.0, 28.0),
            });
            assert_eq!(side_layout.items.len(), 5);
            let app_s = side_layout.find(ModuleKind::ActiveApp).unwrap();
            assert_eq!(app_s.rect, Rect::new(5.0, 5.0, 28.0, 46.0));
            let err_s = side_layout.find(ModuleKind::ConfigError).unwrap();
            let clk_s = side_layout.find(ModuleKind::Clock).unwrap();
            assert_eq!(clk_s.rect.x, 5.0);
            assert_eq!(clk_s.rect.width, 28.0);
            assert!((clk_s.rect.bottom() - (1080.0 - 5.0)).abs() < 1e-4);
            let tray_s = side_layout.find(ModuleKind::Tray).unwrap();
            let audio_s = side_layout.find(ModuleKind::Audio).unwrap();
            assert_eq!(err_s.rect.bottom() + metrics.gap, audio_s.rect.y);
            assert_eq!(audio_s.rect.bottom() + metrics.gap, tray_s.rect.y);
            assert_eq!(tray_s.rect.bottom() + metrics.gap, clk_s.rect.y);
        }

        // Center zone placement on horizontal & vertical bars, plus extreme bar.height 24 and 64
        let center_only = vec!["active_window".to_string()];
        let h_center = layout_bar(&BarLayoutInput {
            edge: BarEdge::Bottom,
            bar_size: Size::new(1000.0, 24.0),
            metrics: BarMetrics::from_bar_height(24),
            modules_left: &[],
            modules_center: &center_only,
            modules_right: &[],
            has_active_app: true,
            has_config_error: false,
            has_keyboard: false,
            chips: &[],
            clock_content_size: Size::new(36.0, 10.0),
        });
        let c_app = h_center.find(ModuleKind::ActiveApp).unwrap();
        assert_eq!(c_app.rect, Rect::new(477.0, 5.0, 46.0, 14.0));
        assert_eq!(c_app.radius, 7.0);

        let v_center = layout_bar(&BarLayoutInput {
            edge: BarEdge::Right,
            bar_size: Size::new(64.0, 1000.0),
            metrics: BarMetrics::from_bar_height(64),
            modules_left: &[],
            modules_center: &center_only,
            modules_right: &[],
            has_active_app: true,
            has_config_error: false,
            has_keyboard: false,
            chips: &[],
            clock_content_size: Size::new(20.0, 30.0),
        });
        let vc_app = v_center.find(ModuleKind::ActiveApp).unwrap();
        assert_eq!(vc_app.rect, Rect::new(5.0, 477.0, 54.0, 46.0));
        assert_eq!(vc_app.radius, 10.0);
    }

    #[test]
    fn zen_rail_chips_sit_in_the_end_zone_before_the_clock_on_every_edge() {
        let metrics = BarMetrics::from_bar_height(38);
        let left = vec!["active_window".to_string()];
        let right = vec!["clock".to_string()];
        let chips = [
            (RailChip::Weather, 62.0),
            (RailChip::System, 123.0),
            (RailChip::Batteries, 60.0),
        ];
        let top = layout_bar(&BarLayoutInput {
            edge: BarEdge::Top,
            bar_size: Size::new(1920.0, 38.0),
            metrics,
            modules_left: &left,
            modules_center: &[],
            modules_right: &right,
            has_active_app: true,
            has_config_error: true,
            has_keyboard: false,
            chips: &chips,
            clock_content_size: Size::new(36.0, 13.0),
        });
        let kinds: Vec<ModuleKind> = top.items.iter().map(|m| m.kind).collect();
        assert_eq!(
            kinds,
            vec![
                ModuleKind::ActiveApp,
                ModuleKind::ConfigError,
                ModuleKind::Chip(RailChip::Weather),
                ModuleKind::Chip(RailChip::System),
                ModuleKind::Chip(RailChip::Batteries),
                ModuleKind::Audio,
                ModuleKind::Tray,
                ModuleKind::Clock,
            ]
        );
        let clk = top.find(ModuleKind::Clock).unwrap();
        let bat = top.find(ModuleKind::Chip(RailChip::Batteries)).unwrap();
        let sys = top.find(ModuleKind::Chip(RailChip::System)).unwrap();
        assert_eq!(bat.rect.width, 60.0);
        assert_eq!(sys.rect.height, 28.0);
        let tray = top.find(ModuleKind::Tray).unwrap();
        let audio = top.find(ModuleKind::Audio).unwrap();
        assert_eq!(bat.rect.right() + metrics.gap, audio.rect.x);
        assert_eq!(audio.rect.right() + metrics.gap, tray.rect.x);
        assert_eq!(tray.rect.right() + metrics.gap, clk.rect.x);
        assert!((sys.rect.right() + metrics.gap - bat.rect.x).abs() < 1e-4);
        assert!((clk.rect.right() - 1915.0).abs() < 1e-4);

        for side in [BarEdge::Left, BarEdge::Right] {
            let l = layout_bar(&BarLayoutInput {
                edge: side,
                bar_size: Size::new(38.0, 1080.0),
                metrics,
                modules_left: &left,
                modules_center: &[],
                modules_right: &right,
                has_active_app: false,
                has_config_error: false,
                has_keyboard: false,
                chips: &chips[..1],
                clock_content_size: Size::new(16.0, 28.0),
            });
            let chip = l.find(ModuleKind::Chip(RailChip::Weather)).unwrap();
            let clk = l.find(ModuleKind::Clock).unwrap();
            let tray = l.find(ModuleKind::Tray).unwrap();
            assert_eq!(tray.rect, Rect::new(7.0, clk.rect.y - metrics.gap - 24.0, 24.0, 24.0));
            let audio = l.find(ModuleKind::Audio).unwrap();
            assert_eq!(audio.rect.bottom() + metrics.gap, tray.rect.y);
            assert_eq!(chip.rect, Rect::new(5.0, audio.rect.y - metrics.gap - 62.0, 28.0, 62.0));
        }
    }

    #[test]
    fn active_app_pill_geometry_places_dot_beside_on_horizontal_and_below_on_vertical() {
        let h_pill = Rect::new(5.0, 5.0, 46.0, 28.0);
        let hg = active_app_pill_geometry(h_pill, BarEdge::Top);
        assert_eq!(hg.icon_rect, Rect::new(15.0, 11.0, 16.0, 16.0));
        assert_eq!(hg.dot_radius, 2.0);
        assert_eq!(hg.dot_center, Point::new(39.0, 19.0));
        assert!(hg.dot_center.x > hg.icon_rect.right());
        assert!((hg.dot_center.y - hg.glow_center.y).abs() < 1e-4);

        let v_pill = Rect::new(5.0, 5.0, 28.0, 46.0);
        let vg = active_app_pill_geometry(v_pill, BarEdge::Left);
        assert_eq!(vg.icon_rect, Rect::new(11.0, 15.0, 16.0, 16.0));
        assert_eq!(vg.dot_radius, 2.0);
        assert_eq!(vg.dot_center, Point::new(19.0, 39.0));
        assert!(vg.dot_center.y > vg.icon_rect.bottom());
        assert!((vg.dot_center.x - vg.glow_center.x).abs() < 1e-4);
    }

    #[test]
    fn tooltip_positioning_stays_on_screen_side_and_clamps_to_monitor_bounds() {
        let mon = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let s100 = DpiScale::from_dpi(96);

        // Top bar: tooltip below pill
        let top_pill = RECT {
            left: 5,
            top: 5,
            right: 51,
            bottom: 33,
        };
        let top_tip = compute_tooltip_rect(top_pill, BarEdge::Top, (220, 28), mon, s100);
        assert_eq!(top_tip.top, 39); // 33 + 6
        assert_eq!(top_tip.left, 5);

        // Bottom bar: tooltip above pill
        let bot_pill = RECT {
            left: 1860,
            top: 1047,
            right: 1906,
            bottom: 1075,
        };
        let bot_tip = compute_tooltip_rect(bot_pill, BarEdge::Bottom, (220, 28), mon, s100);
        assert_eq!(bot_tip.bottom, 1041); // 1047 - 6
        assert_eq!(bot_tip.right, 1915); // clamped inside 1920 - 5

        // Left bar: tooltip to the right of pill
        let left_pill = RECT {
            left: 5,
            top: 5,
            right: 33,
            bottom: 51,
        };
        let left_tip = compute_tooltip_rect(left_pill, BarEdge::Left, (220, 28), mon, s100);
        assert_eq!(left_tip.left, 39); // 33 + 6
        assert!(left_tip.top >= mon.top + 5);

        // Right bar: tooltip to the left of pill, on negative-origin monitor at 125% DPI
        let neg_mon = RECT {
            left: -1920,
            top: -1080,
            right: 0,
            bottom: 0,
        };
        let s125 = DpiScale::from_dpi(120);
        let right_pill = RECT {
            left: -41,
            top: -1074,
            right: -6,
            bottom: -1016,
        };
        let right_tip = compute_tooltip_rect(right_pill, BarEdge::Right, (260, 35), neg_mon, s125);
        assert!(right_tip.right < right_pill.left);
        assert!(right_tip.left >= neg_mon.left);
        assert!(right_tip.top >= neg_mon.top);
        assert!(right_tip.bottom <= neg_mon.bottom);
    }

    #[test]
    fn crossfade_timing_runs_120ms_on_app_switch_snaps_with_reduced_motion_and_skips_same_app() {
        let t0 = Instant::now();
        let mut clock = AnimationClock::new(true);
        let mut fade = AppCrossfadeState::default();

        let app_a = AppPillVisual {
            app_key: "exe:code.exe".to_string(),
            icon: None,
            glow_color: rgb(0x00, 0x7A, 0xCC),
        };
        let app_b = AppPillVisual {
            app_key: "exe:firefox.exe".to_string(),
            icon: None,
            glow_color: rgb(0xFF, 0x71, 0x39),
        };

        // Initial app A enters with 120ms fade/scale-in
        let (changed, started) = fade.set_app(Some(app_a.clone()), true, Some(&mut clock), t0);
        assert!(changed && started);
        assert!(clock.is_running());

        // Same app_key (e.g. tab title change) does NOT restart animation
        let (changed_same, started_same) =
            fade.set_app(Some(app_a.clone()), true, Some(&mut clock), t0 + Duration::from_millis(50));
        assert!(!changed_same && !started_same);

        // Complete transition at 120ms -> clock stops (zero idle CPU)
        assert!(!clock.tick(t0 + APP_SWITCH_DURATION));
        fade.finish_if_done(&clock, t0 + APP_SWITCH_DURATION);
        assert!(!fade.is_transitioning());
        assert!(!clock.is_running());

        // Switch App A -> App B at t1
        let t1 = t0 + Duration::from_millis(500);
        let (ch2, st2) = fade.set_app(Some(app_b), true, Some(&mut clock), t1);
        assert!(ch2 && st2);
        assert!(clock.is_running());

        // Mid-transition (60ms): both outgoing A and incoming B present, scale between 0.85 and 1.0
        let mid = fade.frame(&clock, t1 + Duration::from_millis(60));
        let (out_v, out_op) = mid.outgoing.expect("outgoing app A during crossfade");
        let (in_v, in_op, in_scale) = mid.incoming.expect("incoming app B during crossfade");
        assert_eq!(out_v.app_key, "exe:code.exe");
        assert_eq!(in_v.app_key, "exe:firefox.exe");
        assert!(out_op > 0.0 && out_op < 1.0);
        assert!(in_op > 0.0 && in_op < 1.0);
        assert!((out_op + in_op - 1.0).abs() < 1e-4);
        assert!(in_scale > APP_SCALE_IN_START && in_scale < 1.0);

        // End of 120ms: retires cleanly
        assert!(!clock.tick(t1 + APP_SWITCH_DURATION));
        fade.finish_if_done(&clock, t1 + APP_SWITCH_DURATION);
        let done = fade.frame(&clock, t1 + APP_SWITCH_DURATION);
        assert!(done.outgoing.is_none());
        assert_eq!(done.incoming.unwrap().1, 1.0);
        assert_eq!(done.incoming.unwrap().2, 1.0);
        assert!(!clock.is_running());

        // Reduced motion (Windows "show animations" off): snaps immediately with zero timer
        clock.set_animations_enabled(false);
        let t2 = t1 + Duration::from_millis(500);
        let (ch3, st3) = fade.set_app(Some(app_a), false, Some(&mut clock), t2);
        assert!(ch3 && !st3);
        assert!(!clock.is_running());
        assert!(!fade.is_transitioning());
        let snap = fade.frame(&clock, t2);
        assert!(snap.outgoing.is_none());
        assert_eq!(snap.incoming.unwrap().1, 1.0);
        assert_eq!(snap.incoming.unwrap().2, 1.0);
    }

    #[test]
    fn launcher_button_is_a_square_module_first_in_the_start_zone_and_clickable() {
        let gfx = Graphics::new().expect("Graphics::new failed");
        let cfg = MarginConfig::default();
        let theme = Theme::from_config(&cfg);
        for (edge, size) in [(BarEdge::Top, Size::new(400.0, 38.0)), (BarEdge::Left, Size::new(38.0, 400.0))] {
            let mut surf = crate::ui::surface::DibSurface::new(gfx.clone(), size.width, size.height, 96).unwrap();
            let mut hits = HitMap::default();
            let mut placed = None;
            surf.render(crate::ui::tokens::TRANSPARENT, |p| {
                let layout = paint_bar_scene(p, &theme, &cfg, edge, size, "14:28", None, false, Some(&mut hits))?;
                placed = layout.find(ModuleKind::Launcher);
                assert_eq!(layout.items.first().map(|m| m.kind), Some(ModuleKind::Launcher));
                Ok(())
            })
            .unwrap();
            let r = placed.expect("launcher button placed").rect;
            assert_eq!((r.width, r.height), (theme.bar.module_thickness, theme.bar.module_thickness));
            assert_eq!((r.x, r.y), (theme.bar.inset, theme.bar.inset));
            let centre = Point::new(r.x + r.width * 0.5, r.y + r.height * 0.5);
            assert_eq!(hits.hit_test_dip(centre, DpiScale::STANDARD).map(|h| h.id), Some(HIT_LAUNCHER));
        }
        // A user list without "launcher" shows no button.
        let mut no_button = MarginConfig::default();
        no_button.bar.modules_left = vec!["active_window".to_string()];
        let layout = layout_bar(&BarLayoutInput {
            edge: BarEdge::Top,
            bar_size: Size::new(400.0, 38.0),
            metrics: theme.bar,
            modules_left: &no_button.bar.modules_left,
            modules_center: &[],
            modules_right: &[],
            has_active_app: true,
            has_config_error: false,
            has_keyboard: false,
            clock_content_size: Size::new(40.0, 14.0),
            chips: &[],
        });
        assert!(layout.find(ModuleKind::Launcher).is_none());
    }

    #[test]
    fn bare_desktop_hides_active_app_pill_with_no_hit_area() {
        let gfx = Graphics::new().expect("Graphics::new failed");
        let mut cfg = MarginConfig::default();
        // The launcher button would sit where the pill was; see the launcher test below.
        cfg.bar.modules_left.retain(|m| m != "launcher");
        let theme = Theme::from_config(&cfg);
        let mut surf = crate::ui::surface::DibSurface::new(gfx, 400.0, 38.0, 96).unwrap();
        let mut hits = HitMap::default();

        surf.render(crate::ui::tokens::TRANSPARENT, |p| {
            let layout = paint_bar_scene(
                p,
                &theme,
                &cfg,
                BarEdge::Top,
                Size::new(400.0, 38.0),
                "14:28",
                None,
                false,
                Some(&mut hits),
            )?;
            assert!(
                layout.find(ModuleKind::ActiveApp).is_none(),
                "active-app pill must be absent on bare desktop"
            );
            Ok(())
        })
        .unwrap();

        // The tray toggle and clock remain interactive when no app pill is present.
        assert!((0..400).all(|x| hits
            .hit_test_dip(Point::new(x as f32, 19.0), DpiScale::STANDARD)
            .is_none_or(|h| matches!(h.id, HIT_CLOCK | HIT_TRAY | HIT_AUDIO))));
        assert!((0..400).any(|x| hits
            .hit_test_dip(Point::new(x as f32, 19.0), DpiScale::STANDARD)
            .is_some_and(|h| h.id == HIT_CLOCK)));
        assert!(hits
            .hit_test_dip(Point::new(20.0, 19.0), DpiScale::STANDARD)
            .is_none());

        // Verify the pixels where the 46x28 active-app pill would have sat are completely transparent.
        let pixels = surf.pixels_pbgra();
        let idx = (19 * 400 + 20) * 4;
        assert_eq!(pixels[idx + 3], 0, "pill area must be unpainted (alpha=0)");
    }

    #[test]
    fn tooltip_hover_waits_250ms_and_closes_immediately_on_leave_or_pill_hide() {
        let mut hover = TooltipHoverState::default();
        assert_eq!(TOOLTIP_HOVER_DELAY_MS, 250);

        // Entering active app pill arms the 250ms timer without showing immediately.
        assert_eq!(
            hover.on_hover_enter(HIT_ACTIVE_APP, true),
            TooltipAction::ArmDelay(250)
        );
        assert!(hover.is_delay_pending());
        assert!(!hover.is_revealed());

        // Re-entering same id while waiting is a no-op (never resets timer).
        assert_eq!(hover.on_hover_enter(HIT_ACTIVE_APP, true), TooltipAction::None);

        // Title updates before 250ms must NOT reveal tooltip early.
        assert_eq!(hover.on_target_updated(true), TooltipAction::None);
        assert!(!hover.is_revealed());

        // Leaving before 250ms cancels timer and never reveals tooltip.
        assert_eq!(
            hover.on_hover_leave(HIT_ACTIVE_APP),
            TooltipAction::CancelAndHide
        );
        assert!(!hover.is_delay_pending());
        assert!(!hover.is_revealed());
        assert_eq!(hover.hovered_hit(), None);

        // Stale timer callback after leave does not show anything.
        assert_eq!(hover.on_delay_timer_fired(true), TooltipAction::HideNow);
        assert!(!hover.is_revealed());

        // Hover again and let the 250ms timer fire -> tooltip reveals.
        assert_eq!(
            hover.on_hover_enter(HIT_ACTIVE_APP, true),
            TooltipAction::ArmDelay(250)
        );
        assert_eq!(hover.on_delay_timer_fired(true), TooltipAction::ShowNow);
        assert!(!hover.is_delay_pending());
        assert!(hover.is_revealed());

        // Title or theme update while revealed updates tooltip in place immediately.
        assert_eq!(hover.on_target_updated(true), TooltipAction::ShowNow);

        // When the active-app pill hides, tooltip closes immediately.
        assert_eq!(
            hover.on_pill_hidden(HIT_ACTIVE_APP),
            TooltipAction::CancelAndHide
        );
        assert!(!hover.is_revealed());
        assert_eq!(hover.hovered_hit(), None);

        // Leaving after reveal also closes immediately.
        assert_eq!(
            hover.on_hover_enter(HIT_ACTIVE_APP, true),
            TooltipAction::ArmDelay(250)
        );
        assert_eq!(hover.on_delay_timer_fired(true), TooltipAction::ShowNow);
        assert_eq!(
            hover.on_hover_leave(HIT_ACTIVE_APP),
            TooltipAction::CancelAndHide
        );
        assert!(!hover.is_revealed());
    }

    #[test]
    fn bar_clock_pill_resolves_jetbrains_mono_13px_in_directwrite() {
        let gfx = Graphics::new().expect("Graphics::new failed");
        let theme = Theme::from_config(&MarginConfig::default());
        assert_eq!(theme.text.bar_clock.size, 13.0);
        let layout = gfx
            .fonts
            .create_layout("14:28", theme.text.bar_clock, TextOptions::default(), 200.0, 28.0)
            .unwrap();
        let runs = crate::ui::fonts::inspect_resolved_runs(&layout).unwrap();
        assert!(!runs.is_empty());
        for run in &runs {
            assert_eq!(run.family, "JetBrains Mono");
            assert_eq!(run.weight, 400);
        }
    }
}
