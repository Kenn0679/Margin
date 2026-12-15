use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use notify::{Config as NotifyConfig, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};

use crate::{appbar, logger, tray};

pub const DEFAULT_CONFIG_TOML: &str = r##"# Margin configuration
# Changes to this file are hot-reloaded automatically.

[general]
autostart = false         # start Margin when you sign in to Windows
settings_hotkey = "Ctrl+Alt+F10"

[appearance]
material = "glass"        # glass | solid
mode = "dark"             # dark | light

[bar]
edge = "top"              # top | bottom | left | right (default for all monitors)
monitors = "primary"      # primary | secondary | both
height = 38               # logical px, 24..64 (bar thickness; width when edge is left/right)
modules_left = ["launcher", "active_window"]
modules_center = []
modules_right = ["clock"]

# Per-monitor edge override. The name is the Windows GDI device name without "\\.\".
# Connected monitor names, bounds and DPI are logged at startup and on display changes.
# [bar.monitor."DISPLAY2"]
# edge = "left"

[modules.clock]
format = "%H:%M"          # tokens: %H %M %S %d %m %Y %a %b %%
digits = "inter"          # inter | dot

[widgets]
mode = "dashboard"        # dashboard | zen_rail | off
# Global hotkey that toggles Edit Widgets mode (move and resize cards; Esc or Done ends it).
# Modifiers: Alt, Ctrl, Shift, Win; key: A-Z, 0-9, F1-F24, Space or Backtick/Grave. While Margin runs, this
# combination no longer reaches other apps (Alt+E often opens an app's Edit menu).
edit_hotkey = "Alt+E"

[widgets.clock]
enabled = false           # the Bar already shows time

[widgets.now_playing]
enabled = false           # the Island already shows playback

[widgets.pomodoro]
enabled = false           # optional desktop Focus Timer

[widgets.rail]
weather = true            # Shown in Zen Rail mode
system = true
batteries = true

[launcher]
# Global hotkey that opens the App Launcher. Same format as edit_hotkey.
# The bar module "launcher" (in modules_left) adds a search button that opens it too.
hotkey = "Alt+Space"

[dock]
hotkey = "Alt+B"           # legacy alias for Show Dock & Topbar (e.g. "Alt+Grave")
enabled = true            # floating App Dock at the bottom of a monitor
# Hide the Windows taskbar while Margin runs (shown again when Margin quits or the dock is off).
hide_windows_taskbar = true
show_launcher_button = true # App Launcher button at the start of the dock
show_power_button = true    # Power button at the end: Lock, Sleep, Restart, Shut down (confirmed)
number_hotkeys = false      # Alt+1..9 open the first nine dock apps (Alt+Shift: new window)
wheel_volume = false        # mouse wheel over the dock changes the volume
speed = "normal"           # calm | normal | quick (slide time)
reserve_space = false       # keep windows clear of the dock (only with visibility = "always_show")
current_monitor_only = false # list only apps whose windows are on the dock's monitor
# always_show: stays visible (hidden only by a fullscreen app on its monitor).
# smart_hide: hides while the active window covers it; push the pointer to the bottom edge.
# auto_hide: hidden until you push the pointer to the bottom edge.
visibility = "smart_hide" # always_show | smart_hide | auto_hide
monitor = "primary"       # primary | secondary | bottom_most | active | all
edge = "bottom"           # bottom | top | left | right
height = 52               # logical px, 32..=72 (dock thickness; width on left/right)
icons = 100               # icon scale in percent, 100..=150
gap = 8                   # logical px from the screen edge, 0..=24 (0 when width = "full")
width = "fit"             # fit | full (full lies flat on the edge with square corners)
# Pinned apps by their name in the App Launcher. Without this key the dock pins your most
# launched apps. Right-click a dock icon to pin or unpin it (this list is then written here).
# pinned = ["Firefox", "Visual Studio Code"]

[wallpaper]
mode = "static"                 # static | ink_shader | video
shader_preset = "topographic"   # topographic | ink_embers | audio_waves
video_path = ""                 # local MP4 or WebM
fps_cap = 30
# Static mode only: show an online picture instead of the Windows wallpaper.
source = "local"               # local | wallhaven | bing_daily | picsum
section = "daily"              # Wallhaven only: daily | calm | nature | space
daily = false                  # fetch a new picture once a day

# When city is empty and the Weather widget is enabled, Margin detects your city once via
# Windows location (rounded to 2 decimals, reverse-geocoded via BigDataCloud) and writes it here.
# Set a city explicitly to override and prevent auto-detection.
# [widgets.weather]
# city = "Ho Chi Minh City"
# units = "celsius"         # celsius | fahrenheit

# Follow Windows location for the Weather card instead of the city above (which is kept for
# when this is off). Without a location fix, the main city of your Windows region is used.
# [weather]
# auto_location = false
"##;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Material {
    #[default]
    Glass,
    Solid,
}

impl Material {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Glass => "glass",
            Self::Solid => "solid",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMode {
    #[default]
    Dark,
    Light,
}

impl ColorMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClockDigits {
    #[default]
    Inter,
    Dot,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutMode {
    #[default]
    Canvas,
    ZenRail,
}

impl LayoutMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Canvas => "canvas",
            Self::ZenRail => "zen_rail",
        }
    }
}

/// `[widgets.rail]`: which Zen Rail chips are shown in the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RailConfig {
    pub weather: bool,
    pub system: bool,
    pub batteries: bool,
}

impl Default for RailConfig {
    fn default() -> Self {
        Self {
            weather: true,
            system: true,
            batteries: true,
        }
    }
}

impl RailConfig {
    pub fn chip_on(&self, key: &str) -> bool {
        match key {
            "weather" => self.weather,
            "system" => self.system,
            "batteries" => self.batteries,
            _ => false,
        }
    }
}

pub const DEFAULT_LAUNCHER_HOTKEY: &str = "Alt+Space";

/// `[launcher]`: the App Launcher's global hotkey.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LauncherConfig {
    pub hotkey: String,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            hotkey: DEFAULT_LAUNCHER_HOTKEY.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockVisibility {
    AlwaysShow,
    #[default]
    SmartHide,
    AutoHide,
}

impl DockVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AlwaysShow => "always_show",
            Self::SmartHide => "smart_hide",
            Self::AutoHide => "auto_hide",
        }
    }
}

/// How fast the Dock slides in and out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockSpeed {
    Calm,
    #[default]
    Normal,
    Quick,
}

impl DockSpeed {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Calm => "calm",
            Self::Normal => "normal",
            Self::Quick => "quick",
        }
    }

    /// Slide time in milliseconds.
    pub const fn slide_ms(self) -> u64 {
        match self {
            Self::Calm => 260,
            Self::Normal => 160,
            Self::Quick => 90,
        }
    }
}

/// Whether the Dock fits its contents or spans its screen edge.
// Adapted from PixelPerch (MIT, (c) Rover1218)
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DockWidth {
    #[default]
    Fit,
    Full,
}

impl DockWidth {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fit => "fit",
            Self::Full => "full",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockMonitor {
    #[default]
    Primary,
    Secondary,
    BottomMost,
    Active,
    /// One dock on every monitor.
    All,
}

impl DockMonitor {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Secondary => "secondary",
            Self::BottomMost => "bottom_most",
            Self::Active => "active",
            Self::All => "all",
        }
    }
}

pub const DEFAULT_DOCK_HOTKEY: &str = "Alt+B";
pub const MAX_DOCK_PINNED: usize = 32;
const MAX_DOCK_PIN_CHARS: usize = 120;

/// `[dock]`: the floating App Dock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DockConfig {
    pub enabled: bool,
    pub hotkey: String,
    pub visibility: DockVisibility,
    pub monitor: DockMonitor,
    /// The screen edge the dock sits on (bottom by default).
    pub edge: BarEdge,
    /// App Launcher names; `None` (key absent) pins the most launched apps instead.
    pub pinned: Option<Vec<String>>,
    /// Hide the Windows taskbar while the dock runs (restored on exit and by margin-guard).
    pub hide_windows_taskbar: bool,
    /// A leading App Launcher button in the dock.
    pub show_launcher_button: bool,
    /// A trailing Power button (Lock, Sleep, Restart, Shut down with a confirming second pick).
    pub show_power_button: bool,
    /// `Alt+1..9` open the first nine Dock apps (`Shift` for a new window). Off by default.
    pub number_hotkeys: bool,
    /// The mouse wheel over the dock steps the volume like the Topbar's volume item. Off by default.
    pub wheel_volume: bool,
    /// Slide speed.
    pub speed: DockSpeed,
    /// Reserve screen space under the dock like a taskbar (only in `always_show`).
    pub reserve_space: bool,
    /// Show only the apps whose windows are on the dock's monitor.
    pub current_monitor_only: bool,
    /// Dock thickness in logical px (`32..=72`, default `52`; width on left/right edges).
    pub height: u32,
    /// Icon scale in percent (`100..=150`, default `100`).
    pub icons: u32,
    /// Gap between the Dock and the work-area edge in logical px (`0..=24`, default `8`; `0` when `full`).
    pub gap: u32,
    /// Fitted pill or full-width flat edge bar (`fit` | `full`).
    pub width: DockWidth,
}

impl Default for DockConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            hotkey: DEFAULT_DOCK_HOTKEY.to_string(),
            visibility: DockVisibility::default(),
            monitor: DockMonitor::default(),
            edge: BarEdge::Bottom,
            pinned: None,
            hide_windows_taskbar: true,
            show_launcher_button: true,
            show_power_button: true,
            number_hotkeys: false,
            wheel_volume: false,
            speed: DockSpeed::default(),
            reserve_space: false,
            current_monitor_only: false,
            height: 52,
            icons: 100,
            gap: 8,
            width: DockWidth::default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OverlayConfig {
    pub summon_hotkey: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IslandConfig {
    pub lyrics: bool,
    pub calendar_alerts: bool,
    pub osd: bool,
    pub tabs: Vec<crate::ui::panel::PanelId>,
}

impl Default for IslandConfig {
    fn default() -> Self {
        Self { lyrics: false, calendar_alerts: true, osd: true, tabs: vec![crate::ui::panel::PanelId::Music, crate::ui::panel::PanelId::Widgets, crate::ui::panel::PanelId::NotesTodo, crate::ui::panel::PanelId::Calendar, crate::ui::panel::PanelId::FileShelf, crate::ui::panel::PanelId::QuickControls, crate::ui::panel::PanelId::TaskManager, crate::ui::panel::PanelId::Tools] }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolsConfig {
    pub screenshot_hotkey: String,
    pub explorer_preview: bool,
}
impl Default for ToolsConfig {
    fn default() -> Self {
        Self { screenshot_hotkey: "Ctrl+Alt+F9".into(), explorer_preview: false }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MarginConfig {
    pub general: GeneralConfig,
    pub appearance: AppearanceConfig,
    pub bar: BarConfig,
    pub modules: ModulesConfig,
    pub widgets: WidgetsConfig,
    pub launcher: LauncherConfig,
    pub dock: DockConfig,
    pub overlay: OverlayConfig,
    pub island: IslandConfig,
    pub tools: ToolsConfig,
    pub weather: WeatherConfig,
    pub wallpaper: WallpaperConfig,
    pub wallpaper_displays: BTreeMap<String, WallpaperConfig>,
}

impl MarginConfig {
    pub fn wallpaper_for(&self, display: &str) -> &WallpaperConfig {
        self.wallpaper_displays.get(display).unwrap_or(&self.wallpaper)
    }

    pub fn summon_hotkey(&self) -> &str {
        self.overlay.summon_hotkey.as_deref().unwrap_or(&self.dock.hotkey)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperMode {
    #[default]
    Static,
    InkShader,
    Video,
}

impl WallpaperMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::InkShader => "ink_shader",
            Self::Video => "video",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperPreset {
    #[default]
    Topographic,
    InkEmbers,
    AudioWaves,
}

impl WallpaperPreset {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Topographic => "topographic",
            Self::InkEmbers => "ink_embers",
            Self::AudioWaves => "audio_waves",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperSource {
    #[default]
    Local,
    Wallhaven,
    BingDaily,
    Picsum,
}
impl WallpaperSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local", Self::Wallhaven => "wallhaven",
            Self::BingDaily => "bing_daily", Self::Picsum => "picsum",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperSection {
    #[default]
    Daily,
    Calm,
    Nature,
    Space,
}
impl WallpaperSection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Daily => "daily", Self::Calm => "calm", Self::Nature => "nature", Self::Space => "space",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WallpaperConfig {
    pub source: WallpaperSource,
    pub section: WallpaperSection,
    pub daily: bool,
    pub mode: WallpaperMode,
    pub shader_preset: WallpaperPreset,
    pub video_path: String,
    pub fps_cap: u32,
}

impl Default for WallpaperConfig {
    fn default() -> Self {
        Self {
            mode: WallpaperMode::Static,
            source: WallpaperSource::Local,
            section: WallpaperSection::Daily,
            daily: false,
            shader_preset: WallpaperPreset::Topographic,
            video_path: String::new(),
            fps_cap: 30,
        }
    }
}

pub fn wallpaper_video_extension(path: &std::path::Path) -> bool {
    path.extension().and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4") || ext.eq_ignore_ascii_case("webm"))
}

/// `[weather]`: where the Weather city comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WeatherConfig {
    /// Follow Windows location; `[widgets.weather] city` is kept and returns when this is off.
    pub auto_location: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetPosition {
    pub monitor: String,
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WidgetSlotConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    /// Card size step in percent (100, 125 or 150); every card except Notes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
    /// Free card size in logical px; Notes only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

impl Default for WidgetSlotConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            monitor: None,
            x: None,
            y: None,
            scale: None,
            width: None,
            height: None,
        }
    }
}

/// A card's saved size: a scale step for fixed-layout cards, or a free size for Notes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardSize {
    Scale(u32),
    Free { width: u32, height: u32 },
}

pub const CARD_SCALE_STEPS: [u32; 3] = [100, 125, 150];
pub const NOTES_MIN_SIZE: (u32, u32) = (240, 160);
pub const NOTES_MAX_SIZE: (u32, u32) = (520, 440);
pub const DEFAULT_EDIT_HOTKEY: &str = "Alt+E";

/// Parses a hotkey such as `"Alt+E"` into `RegisterHotKey` `(modifiers, virtual key)`.
/// Needs at least one modifier (Alt, Ctrl, Shift, Win) and one key (A-Z, 0-9, F1-F24, Space, or Backtick/Grave).
pub fn parse_hotkey(spec: &str) -> Result<(u32, u32), String> {
    let invalid = || format!("hotkey must look like \"Alt+E\" (got '{spec}')");
    let mut mods = 0u32;
    let mut key = None;
    for part in spec.split('+').map(str::trim) {
        let lower = part.to_ascii_lowercase();
        let bit = match lower.as_str() {
            "alt" => 0x1,
            "ctrl" | "control" => 0x2,
            "shift" => 0x4,
            "win" => 0x8,
            _ => 0,
        };
        if bit != 0 {
            mods |= bit;
            continue;
        }
        let vk = match lower.as_bytes() {
            [c @ (b'a'..=b'z' | b'0'..=b'9')] => Some(c.to_ascii_uppercase() as u32),
            b"space" => Some(0x20),
            [0x60] | b"backtick" | b"grave" => Some(windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_3.0 as u32),
            [b'f', rest @ ..] => std::str::from_utf8(rest)
                .ok()
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|n| (1..=24).contains(n))
                .map(|n| 0x6F + n),
            _ => None,
        };
        if key.is_some() || vk.is_none() {
            return Err(invalid());
        }
        key = vk;
    }
    match key {
        Some(vk) if mods != 0 => Ok((mods, vk)),
        _ => Err(invalid()),
    }
}

/// Formats a captured key combination like `Ctrl+Alt+W` (modifier bits as in [`parse_hotkey`]).
/// `None` without a modifier or for a key the shortcut fields do not take (A-Z, 0-9, Space,
/// Grave, F1-F12).
pub fn format_hotkey(mods: u32, vk: u32) -> Option<String> {
    let key = match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from(vk as u8).to_string(),
        0x20 => "Space".to_string(),
        0xC0 => "Grave".to_string(),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        _ => return None,
    };
    let mut parts: Vec<&str> = [(0x2, "Ctrl"), (0x1, "Alt"), (0x4, "Shift"), (0x8, "Win")]
        .into_iter()
        .filter(|(bit, _)| mods & bit != 0)
        .map(|(_, name)| name)
        .collect();
    if parts.is_empty() {
        return None;
    }
    parts.push(&key);
    Some(parts.join("+"))
}

fn validate_card_size(
    name: &str,
    scale: Option<u32>,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<(), String> {
    let notes = name == "notes";
    if let Some(s) = scale {
        if notes {
            return Err("widgets.notes is sized with width and height, not scale".to_string());
        }
        if !CARD_SCALE_STEPS.contains(&s) {
            return Err(format!("widgets.{name}.scale must be 100, 125 or 150 (got {s})"));
        }
    }
    match (width, height) {
        (None, None) => Ok(()),
        (Some(_), Some(_)) if !notes => Err(format!(
            "widgets.{name} uses scale; width and height are only for notes"
        )),
        (Some(w), Some(h)) => {
            let (min_w, min_h) = NOTES_MIN_SIZE;
            let (max_w, max_h) = NOTES_MAX_SIZE;
            if (min_w..=max_w).contains(&w) && (min_h..=max_h).contains(&h) {
                Ok(())
            } else {
                Err(format!(
                    "widgets.notes size must be within {min_w}x{min_h}..{max_w}x{max_h} (got {w}x{h})"
                ))
            }
        }
        _ => Err(format!(
            "widgets.{name} must specify width and height together, or neither"
        )),
    }
}

impl WidgetSlotConfig {
    pub fn position(&self) -> Option<WidgetPosition> {
        match (&self.monitor, self.x, self.y) {
            (Some(monitor), Some(x), Some(y)) => Some(WidgetPosition {
                monitor: monitor.clone(),
                x,
                y,
            }),
            _ => None,
        }
    }

    pub fn set_position(&mut self, pos: Option<WidgetPosition>) {
        match pos {
            Some(p) => {
                self.monitor = Some(p.monitor);
                self.x = Some(p.x);
                self.y = Some(p.y);
            }
            None => {
                self.monitor = None;
                self.x = None;
                self.y = None;
            }
        }
    }
}

pub const DEFAULT_POMODORO_FOCUS_MINUTES: u32 = 25;
pub const DEFAULT_POMODORO_BREAK_MINUTES: u32 = 5;
pub const DEFAULT_POMODORO_LONG_BREAK_MINUTES: u32 = 15;
pub const MIN_POMODORO_MINUTES: u32 = 1;
pub const MAX_POMODORO_MINUTES: u32 = 180;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PomodoroWidgetConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
    pub focus_minutes: u32,
    pub break_minutes: u32,
    pub long_break_minutes: u32,
    pub show_in_island: bool,
}

impl Default for PomodoroWidgetConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            monitor: None,
            x: None,
            y: None,
            scale: None,
            focus_minutes: DEFAULT_POMODORO_FOCUS_MINUTES,
            break_minutes: DEFAULT_POMODORO_BREAK_MINUTES,
            long_break_minutes: DEFAULT_POMODORO_LONG_BREAK_MINUTES,
            show_in_island: true,
        }
    }
}

impl PomodoroWidgetConfig {
    pub fn position(&self) -> Option<WidgetPosition> {
        match (&self.monitor, self.x, self.y) {
            (Some(monitor), Some(x), Some(y)) => Some(WidgetPosition {
                monitor: monitor.clone(),
                x,
                y,
            }),
            _ => None,
        }
    }

    pub fn set_position(&mut self, pos: Option<WidgetPosition>) {
        match pos {
            Some(p) => {
                self.monitor = Some(p.monitor);
                self.x = Some(p.x);
                self.y = Some(p.y);
            }
            None => {
                self.monitor = None;
                self.x = None;
                self.y = None;
            }
        }
    }
}

pub const MAX_WEATHER_CITY_CHARS: usize = 100;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WeatherUnits {
    #[default]
    Celsius,
    Fahrenheit,
}

impl WeatherUnits {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Celsius => "celsius",
            Self::Fahrenheit => "fahrenheit",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WeatherWidgetConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    pub units: WeatherUnits,
}

impl Default for WeatherWidgetConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            monitor: None,
            x: None,
            y: None,
            scale: None,
            city: None,
            units: WeatherUnits::Celsius,
        }
    }
}

impl WeatherWidgetConfig {
    pub fn position(&self) -> Option<WidgetPosition> {
        match (&self.monitor, self.x, self.y) {
            (Some(monitor), Some(x), Some(y)) => Some(WidgetPosition {
                monitor: monitor.clone(),
                x,
                y,
            }),
            _ => None,
        }
    }

    pub fn set_position(&mut self, pos: Option<WidgetPosition>) {
        match pos {
            Some(p) => {
                self.monitor = Some(p.monitor);
                self.x = Some(p.x);
                self.y = Some(p.y);
            }
            None => {
                self.monitor = None;
                self.x = None;
                self.y = None;
            }
        }
    }

    /// Returns the trimmed city name when configured, or `None` when unset or blank.
    pub fn configured_city(&self) -> Option<&str> {
        self.city
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WidgetsConfig {
    pub mode: DesktopMode,
    pub enabled: bool,
    pub audio_visualizer: bool,
    /// Kept so older config files still load; cards are locked unless Edit Widgets mode is on.
    pub locked: bool,
    pub edit_hotkey: String,
    pub layout_mode: LayoutMode,
    pub rail: RailConfig,
    pub dashboard: DashboardConfig,
    pub clock: WidgetSlotConfig,
    pub now_playing: WidgetSlotConfig,
    pub system: WidgetSlotConfig,
    pub batteries: WidgetSlotConfig,
    pub pomodoro: PomodoroWidgetConfig,
    pub notes: WidgetSlotConfig,
    pub weather: WeatherWidgetConfig,
}

impl Default for WidgetsConfig {
    fn default() -> Self {
        Self {
            mode: DesktopMode::Dashboard,
            enabled: true,
            audio_visualizer: false,
            locked: false,
            edit_hotkey: DEFAULT_EDIT_HOTKEY.to_string(),
            layout_mode: LayoutMode::Canvas,
            rail: RailConfig::default(),
            dashboard: DashboardConfig::default(),
            clock: WidgetSlotConfig {
                enabled: false,
                ..WidgetSlotConfig::default()
            },
            now_playing: WidgetSlotConfig {
                enabled: false,
                ..WidgetSlotConfig::default()
            },
            system: WidgetSlotConfig::default(),
            batteries: WidgetSlotConfig::default(),
            pomodoro: PomodoroWidgetConfig {
                enabled: false,
                ..PomodoroWidgetConfig::default()
            },
            notes: WidgetSlotConfig::default(),
            weather: WeatherWidgetConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DashboardConfig {
    pub enabled: bool,
    pub default_tab: DashboardTab,
    pub sections: DashboardSections,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<DashboardPlacement>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopMode {
    #[default]
    Dashboard,
    ZenRail,
    Off,
}

impl DesktopMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dashboard => "dashboard",
            Self::ZenRail => "zen_rail",
            Self::Off => "off",
        }
    }

    fn from_value(value: &toml::Value) -> Option<Self> {
        match value.as_str()? {
            "dashboard" => Some(Self::Dashboard),
            "zen_rail" => Some(Self::ZenRail),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DashboardTab {
    #[default]
    Overview,
    Focus,
    System,
}

impl DashboardTab {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Focus => "focus",
            Self::System => "system",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DashboardSections {
    pub clock: bool,
    pub weather: bool,
    pub now_playing: bool,
    pub focus_timer: bool,
    pub notes: bool,
    pub system: bool,
    pub batteries: bool,
}

impl Default for DashboardSections {
    fn default() -> Self {
        Self { clock: true, weather: true, now_playing: true, focus_timer: true,
            notes: true, system: true, batteries: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashboardPlacement {
    pub position: WidgetPosition,
    pub width: u32,
    pub height: u32,
}

impl WidgetsConfig {
    pub fn slot(&self, key: &str) -> Option<&WidgetSlotConfig> {
        match key {
            "clock" => Some(&self.clock),
            "now_playing" => Some(&self.now_playing),
            "system" => Some(&self.system),
            "batteries" => Some(&self.batteries),
            "notes" => Some(&self.notes),
            _ => None,
        }
    }

    pub fn slot_mut(&mut self, key: &str) -> Option<&mut WidgetSlotConfig> {
        match key {
            "clock" => Some(&mut self.clock),
            "now_playing" => Some(&mut self.now_playing),
            "system" => Some(&mut self.system),
            "batteries" => Some(&mut self.batteries),
            "notes" => Some(&mut self.notes),
            _ => None,
        }
    }

    pub fn is_widget_enabled(&self, key: &str) -> bool {
        match key {
            "pomodoro" => self.pomodoro.enabled,
            "weather" => self.weather.enabled,
            _ => self.slot(key).is_some_and(|slot| slot.enabled),
        }
    }

    pub fn is_widget_active(&self, key: &str) -> bool {
        self.mode != DesktopMode::Off && self.is_widget_enabled(key)
    }

    /// True when the Audio Visualizer is allowed to run (mode != Off and visualizer enabled).
    pub fn audio_visualizer_active(&self) -> bool {
        self.mode != DesktopMode::Off && self.audio_visualizer
    }

    /// True when the desktop Dashboard is active (Dashboard mode).
    pub fn cards_shown(&self) -> bool {
        self.mode == DesktopMode::Dashboard
    }

    /// True when the Zen Rail chip for `key` ("weather", "system", "batteries") is in the bar.
    pub fn rail_chip_active(&self, key: &str) -> bool {
        self.mode == DesktopMode::ZenRail && self.rail.chip_on(key)
    }

    pub fn position(&self, key: &str) -> Option<WidgetPosition> {
        match key {
            "pomodoro" => self.pomodoro.position(),
            "weather" => self.weather.position(),
            _ => self.slot(key).and_then(WidgetSlotConfig::position),
        }
    }

    /// The saved card size for `key`, if any (`scale` for fixed cards, `width`/`height` for Notes).
    pub fn card_size(&self, key: &str) -> Option<CardSize> {
        let (scale, free) = match key {
            "pomodoro" => (self.pomodoro.scale, None),
            "weather" => (self.weather.scale, None),
            _ => {
                let slot = self.slot(key)?;
                (slot.scale, slot.width.zip(slot.height))
            }
        };
        free.map(|(width, height)| CardSize::Free { width, height })
            .or(scale.map(CardSize::Scale))
    }

    pub fn set_card_size(&mut self, key: &str, size: CardSize) {
        let (scale, free) = match size {
            CardSize::Scale(p) => (Some(p), None),
            CardSize::Free { width, height } => (None, Some((width, height))),
        };
        match key {
            "pomodoro" => self.pomodoro.scale = scale,
            "weather" => self.weather.scale = scale,
            _ => {
                if let Some(slot) = self.slot_mut(key) {
                    slot.scale = scale;
                    slot.width = free.map(|f| f.0);
                    slot.height = free.map(|f| f.1);
                }
            }
        }
    }

    pub fn set_position(&mut self, key: &str, pos: Option<WidgetPosition>) -> bool {
        match key {
            "pomodoro" => {
                self.pomodoro.set_position(pos);
                true
            }
            "weather" => {
                self.weather.set_position(pos);
                true
            }
            _ => {
                let Some(slot) = self.slot_mut(key) else {
                    return false;
                };
                slot.set_position(pos);
                true
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeneralConfig {
    pub autostart: bool,
    pub settings_hotkey: String,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self { autostart: false, settings_hotkey: "Ctrl+Alt+F10".into() }
    }
}

fn default_glass_clarity() -> u8 {
    50
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppearanceConfig {
    pub material: Material,
    pub mode: ColorMode,
    #[serde(default = "default_glass_clarity")]
    pub glass_clarity: u8,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            material: Material::default(),
            mode: ColorMode::default(),
            glass_clarity: default_glass_clarity(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BarEdge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

impl BarEdge {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MonitorBarOverride {
    pub edge: Option<BarEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BarConfig {
    pub edge: BarEdge,
    pub monitors: BarMonitorsMode,
    pub height: u32,
    pub modules_left: Vec<String>,
    pub modules_center: Vec<String>,
    pub modules_right: Vec<String>,
    pub monitor: BTreeMap<String, MonitorBarOverride>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarMonitorsMode {
    #[default]
    Primary,
    Secondary,
    Both,
}

impl BarMonitorsMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Secondary => "secondary",
            Self::Both => "both",
        }
    }
}

impl BarConfig {
    /// Returns the effective edge for `monitor_name` (GDI name without `\\.\`),
    /// falling back to the default `bar.edge` when no override is set.
    pub fn effective_edge(&self, monitor_name: &str) -> BarEdge {
        self.monitor
            .get(monitor_name)
            .and_then(|ov| ov.edge)
            .unwrap_or(self.edge)
    }
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            edge: BarEdge::Top,
            monitors: BarMonitorsMode::Primary,
            height: 38,
            modules_left: vec!["launcher".to_string(), "active_window".to_string()],
            modules_center: Vec::new(),
            modules_right: vec!["clock".to_string()],
            monitor: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModulesConfig {
    pub clock: ClockConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClockConfig {
    pub format: String,
    pub digits: ClockDigits,
}

impl Default for ClockConfig {
    fn default() -> Self {
        Self {
            format: "%H:%M".to_string(),
            digits: ClockDigits::Inter,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigPayload {
    pub revision: u64,
    pub config: MarginConfig,
    pub user_css: String,
    pub error: Option<String>,
    pub primary_edge: BarEdge,
}

const SELF_WRITE_SUPPRESS_WINDOW: Duration = Duration::from_secs(3);

struct SelfWriteRecord {
    content: String,
    written_at: Instant,
}

pub struct ConfigState {
    pub current: MarginConfig,
    pub user_css: String,
    pub error: Option<String>,
    pub revision: u64,
    pub primary_monitor: Option<String>,
    last_warned_removed: Vec<&'static str>,
    last_self_write: Option<SelfWriteRecord>,
}

impl ConfigState {
    pub fn new() -> Self {
        Self {
            current: MarginConfig::default(),
            user_css: String::new(),
            error: None,
            revision: 1,
            primary_monitor: None,
            last_warned_removed: Vec::new(),
            last_self_write: None,
        }
    }

    fn record_self_write(&mut self, content: String, now: Instant) {
        self.last_self_write = Some(SelfWriteRecord {
            content,
            written_at: now,
        });
    }

    fn clear_self_write(&mut self) {
        self.last_self_write = None;
    }

    /// Returns true when a watcher-triggered reload matches a recent self-write of `config.toml`
    /// and `user.css` has not changed, preventing a self-reload loop.
    fn should_suppress_self_reload(
        &mut self,
        raw_toml: &str,
        user_css: &std::io::Result<String>,
        now: Instant,
    ) -> bool {
        let Some(rec) = self.last_self_write.as_ref() else {
            return false;
        };
        if now.saturating_duration_since(rec.written_at) > SELF_WRITE_SUPPRESS_WINDOW {
            self.last_self_write = None;
            return false;
        }
        if raw_toml != rec.content {
            self.last_self_write = None;
            return false;
        }
        match user_css {
            Ok(css) => css == &self.user_css,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.user_css.is_empty(),
            Err(_) => true,
        }
    }

    pub fn primary_edge(&self) -> BarEdge {
        match self.primary_monitor.as_deref() {
            Some(name) => self.current.bar.effective_edge(name),
            None => self.current.bar.edge,
        }
    }

    /// Applies a `user.css` read. A missing file clears the styles; any other error (such as the
    /// editor holding a lock while saving) keeps the last successfully read content.
    pub fn apply_user_css(&mut self, read: std::io::Result<String>) {
        match read {
            Ok(css) => self.user_css = css,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.user_css.clear(),
            Err(e) => logger::warn(format!("Failed to read user.css (keeping last good): {e}")),
        }
    }

    pub fn payload(&self) -> ConfigPayload {
        ConfigPayload {
            revision: self.revision,
            config: self.current.clone(),
            user_css: self.user_css.clone(),
            error: self.error.clone(),
            primary_edge: self.primary_edge(),
        }
    }

    /// Parses and validates `raw`, updating `current` on success or keeping the last good
    /// config and recording `error` on failure. Returns `Ok(bar_changed)` on success, where
    /// `bar_changed` is true when the bar's geometry or display placement changes.
    pub fn apply_toml(&mut self, raw: &str) -> Result<bool, String> {
        match parse_runtime_config(raw) {
            Ok((next, removed, mode_error)) => {
                if !removed.is_empty() {
                    if self.last_warned_removed != removed {
                        logger::warn(format!(
                            "Ignoring removed config keys: {}",
                            removed.join(", ")
                        ));
                        self.last_warned_removed = removed;
                    }
                } else {
                    self.last_warned_removed.clear();
                }

                let bar_changed = next.bar.height != self.current.bar.height
                    || next.bar.edge != self.current.bar.edge
                    || next.bar.monitors != self.current.bar.monitors
                    || next.bar.monitor != self.current.bar.monitor;
                self.current = next;
                if let Some(error) = &mode_error {
                    if self.error.as_ref() != Some(error) {
                        logger::error(format!("{error}. Using Dashboard."));
                    }
                }
                self.error = mode_error;
                Ok(bar_changed)
            }
            Err(err) => {
                self.error = Some(err.clone());
                Err(err)
            }
        }
    }
}

static STATE: OnceLock<Mutex<ConfigState>> = OnceLock::new();
static CONFIG_IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn state_lock() -> &'static Mutex<ConfigState> {
    STATE.get_or_init(|| Mutex::new(ConfigState::new()))
}

fn config_io_lock() -> &'static Mutex<()> {
    CONFIG_IO_LOCK.get_or_init(|| Mutex::new(()))
}

pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(".margin")
}

type RuntimeConfig = (MarginConfig, Vec<&'static str>, Option<String>);

fn parse_runtime_config(raw: &str) -> Result<RuntimeConfig, String> {
    let mut table: toml::Table =
        toml::from_str(raw).map_err(|e| format!("TOML parse error: {e}"))?;
    let mut mode_error = None;
    if let Some(widgets) = table.get_mut("widgets").and_then(toml::Value::as_table_mut) {
        if widgets.get("mode").is_some_and(|value| DesktopMode::from_value(value).is_none()) {
            mode_error = Some("widgets.mode must be dashboard, zen_rail or off".to_owned());
            widgets.insert("mode".into(), DesktopMode::Dashboard.as_str().into());
        }
    }
    let (config, removed) = parse_config_table(table)?;
    Ok((config, removed, mode_error))
}

/// Strict validation for config edits. The runtime loader can recover an invalid desktop mode.
pub fn parse_and_validate_with_warnings(
    raw: &str,
) -> Result<(MarginConfig, Vec<&'static str>), String> {
    let (config, removed, error) = parse_runtime_config(raw)?;
    if let Some(error) = error {
        return Err(error);
    }
    Ok((config, removed))
}

fn parse_config_table(mut table: toml::Table) -> Result<(MarginConfig, Vec<&'static str>), String> {

    let mut removed: Vec<&'static str> = Vec::new();
    if let Some(toml::Value::Table(general)) = table.get_mut("general") {
        if general.remove("theme").is_some() {
            removed.push("general.theme");
        }
    }
    if table.remove("theme").is_some() {
        removed.push("[theme.*]");
    }
    if table.remove("backdrop").is_some() {
        removed.push("[backdrop]");
    }

    let explicit_mode = table.get("widgets").and_then(toml::Value::as_table)
        .is_some_and(|widgets| widgets.contains_key("mode"));
    if let Some(widgets) = table.get_mut("widgets").and_then(toml::Value::as_table_mut) {
        if let Some(rail) = widgets.get_mut("rail").and_then(toml::Value::as_table_mut) {
            if rail.remove("clock").is_some() {
                removed.push("widgets.rail.clock");
            }
        }
        if explicit_mode {
            for key in ["enabled", "layout_mode", "locked"] {
                if widgets.remove(key).is_some() {
                    removed.push(match key {
                        "enabled" => "widgets.enabled",
                        "layout_mode" => "widgets.layout_mode",
                        _ => "widgets.locked",
                    });
                }
            }
            if let Some(dashboard) = widgets.get_mut("dashboard").and_then(toml::Value::as_table_mut) {
                if dashboard.remove("enabled").is_some() {
                    removed.push("widgets.dashboard.enabled");
                }
            }
        }
    }

    let mut cfg: MarginConfig = toml::Value::Table(table)
        .try_into()
        .map_err(|e| format!("TOML parse error: {e}"))?;
    cfg.appearance.glass_clarity = cfg.appearance.glass_clarity.min(100);
    let widgets = &mut cfg.widgets;
    if explicit_mode {
        widgets.enabled = widgets.mode != DesktopMode::Off;
        widgets.layout_mode = if widgets.mode == DesktopMode::ZenRail { LayoutMode::ZenRail } else { LayoutMode::Canvas };
    } else {
        widgets.mode = if !widgets.enabled {
            DesktopMode::Off
        } else if widgets.layout_mode == LayoutMode::ZenRail {
            DesktopMode::ZenRail
        } else {
            DesktopMode::Dashboard
        };
        widgets.rail.weather &= widgets.weather.enabled;
        widgets.rail.system &= widgets.system.enabled;
        widgets.rail.batteries &= widgets.batteries.enabled;
    }

    if !(24..=64).contains(&cfg.bar.height) {
        return Err(format!(
            "bar.height must be in 24..=64 (got {})",
            cfg.bar.height
        ));
    }

    let mut seen_modules = std::collections::HashSet::new();
    for (slot, list) in [
        ("bar.modules_left", &cfg.bar.modules_left),
        ("bar.modules_center", &cfg.bar.modules_center),
        ("bar.modules_right", &cfg.bar.modules_right),
    ] {
        for name in list {
            if !matches!(name.as_str(), "launcher" | "active_window" | "clock") {
                return Err(format!("unknown module '{name}' in {slot}"));
            }
            if !seen_modules.insert(name.as_str()) {
                return Err(format!("module '{name}' listed twice"));
            }
        }
    }

    let fmt_len = cfg.modules.clock.format.chars().count();
    if !(1..=32).contains(&fmt_len) {
        return Err(format!(
            "modules.clock.format must be 1..=32 chars (got {fmt_len})"
        ));
    }
    let mut chars = cfg.modules.clock.format.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some('H' | 'M' | 'S' | 'd' | 'm' | 'Y' | 'a' | 'b' | '%') => {}
                Some(other) => {
                    return Err(format!("unsupported clock token '%{other}'"));
                }
                None => {
                    return Err("unsupported clock token '%'".to_string());
                }
            }
        }
    }

    for (name, slot) in [
        ("clock", &cfg.widgets.clock),
        ("now_playing", &cfg.widgets.now_playing),
        ("system", &cfg.widgets.system),
        ("batteries", &cfg.widgets.batteries),
        ("notes", &cfg.widgets.notes),
    ] {
        validate_widget_slot(name, slot)?;
        validate_card_size(name, slot.scale, slot.width, slot.height)?;
    }
    validate_pomodoro_widget(&cfg.widgets.pomodoro)?;
    validate_weather_widget(&cfg.widgets.weather)?;
    validate_card_size("pomodoro", cfg.widgets.pomodoro.scale, None, None)?;
    validate_card_size("weather", cfg.widgets.weather.scale, None, None)?;
    if let Some(placement) = &cfg.widgets.dashboard.placement {
        validate_widget_position("dashboard.position", &placement.position)?;
        if !(640..=32_768).contains(&placement.width) || !(320..=32_768).contains(&placement.height) {
            return Err("widgets.dashboard.placement has an invalid DIP size".into());
        }
    }
    parse_hotkey(&cfg.widgets.edit_hotkey).map_err(|e| format!("widgets.edit_hotkey: {e}"))?;
    parse_hotkey(&cfg.launcher.hotkey).map_err(|e| format!("launcher.hotkey: {e}"))?;
    parse_hotkey(&cfg.dock.hotkey).map_err(|e| format!("dock.hotkey: {e}"))?;
    if let Some(hotkey) = &cfg.overlay.summon_hotkey {
        parse_hotkey(hotkey).map_err(|e| format!("overlay.summon_hotkey: {e}"))?;
    }
    parse_hotkey(&cfg.general.settings_hotkey).map_err(|e| format!("general.settings_hotkey: {e}"))?;
    if !(32..=72).contains(&cfg.dock.height) {
        return Err(format!("dock.height must be in 32..=72 (got {})", cfg.dock.height));
    }
    if !(100..=150).contains(&cfg.dock.icons) {
        return Err(format!("dock.icons must be in 100..=150 (got {})", cfg.dock.icons));
    }
    if cfg.dock.gap > 24 {
        return Err(format!("dock.gap must be in 0..=24 (got {})", cfg.dock.gap));
    }
    if let Some(pinned) = &cfg.dock.pinned {
        if pinned.len() > MAX_DOCK_PINNED {
            return Err(format!("dock.pinned has at most {MAX_DOCK_PINNED} apps"));
        }
        if pinned.iter().any(|n| {
            n.trim().is_empty() || n.chars().count() > MAX_DOCK_PIN_CHARS || n.chars().any(char::is_control)
        }) {
            return Err(format!("dock.pinned names must be 1..={MAX_DOCK_PIN_CHARS} characters"));
        }
    }

    validate_wallpaper("wallpaper", &cfg.wallpaper)?;
    for (display, wallpaper) in &cfg.wallpaper_displays {
        if display.is_empty() || !display.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
            return Err("wallpaper_displays keys must be Windows display names such as DISPLAY1".into());
        }
        validate_wallpaper(&format!("wallpaper_displays.{display}"), wallpaper)?;
    }

    Ok((cfg, removed))
}

fn validate_wallpaper(section: &str, wallpaper: &WallpaperConfig) -> Result<(), String> {
    if !(1..=120).contains(&wallpaper.fps_cap) {
        return Err(format!("{section}.fps_cap must be in 1..=120"));
    }
    let path = &wallpaper.video_path;
    if !path.is_empty() && (path.contains('\0') || !wallpaper_video_extension(Path::new(path))) {
        return Err(format!("{section}.video_path must name an MP4 or WebM file"));
    }
    Ok(())
}

fn validate_widget_slot(name: &str, slot: &WidgetSlotConfig) -> Result<(), String> {
    validate_widget_slot_fields(name, &slot.monitor, slot.x, slot.y)
}

fn validate_widget_slot_fields(
    name: &str,
    monitor: &Option<String>,
    x: Option<i32>,
    y: Option<i32>,
) -> Result<(), String> {
    match (monitor, x, y) {
        (None, None, None) => Ok(()),
        (Some(monitor), Some(x), Some(y)) => validate_widget_position(
            name,
            &WidgetPosition {
                monitor: monitor.clone(),
                x,
                y,
            },
        ),
        _ => Err(format!(
            "widgets.{name} must specify all of monitor, x, and y together, or none of them"
        )),
    }
}

fn validate_pomodoro_widget(pom: &PomodoroWidgetConfig) -> Result<(), String> {
    validate_widget_slot_fields("pomodoro", &pom.monitor, pom.x, pom.y)?;
    for (field, value) in [
        ("focus_minutes", pom.focus_minutes),
        ("break_minutes", pom.break_minutes),
        ("long_break_minutes", pom.long_break_minutes),
    ] {
        if !(MIN_POMODORO_MINUTES..=MAX_POMODORO_MINUTES).contains(&value) {
            return Err(format!(
                "widgets.pomodoro.{field} must be in {MIN_POMODORO_MINUTES}..={MAX_POMODORO_MINUTES} (got {value})"
            ));
        }
    }
    Ok(())
}

fn validate_weather_widget(weather: &WeatherWidgetConfig) -> Result<(), String> {
    validate_widget_slot_fields("weather", &weather.monitor, weather.x, weather.y)?;
    if let Some(ref city) = weather.city {
        // Never include the city string in validation errors because errors are logged.
        if city.chars().any(|c| c.is_control()) {
            return Err("widgets.weather.city must not contain control characters".to_string());
        }
        if city.trim().chars().count() > MAX_WEATHER_CITY_CHARS {
            return Err(format!(
                "widgets.weather.city must be at most {MAX_WEATHER_CITY_CHARS} characters"
            ));
        }
    }
    Ok(())
}

fn validate_widget_position(name: &str, pos: &WidgetPosition) -> Result<(), String> {
    if pos.monitor.is_empty() || pos.monitor.trim() != pos.monitor {
        return Err(format!(
            "widgets.{name}.monitor must be a non-empty GDI device name without surrounding whitespace"
        ));
    }
    if pos.monitor.contains('\\') || pos.monitor.chars().any(|c| c.is_control()) {
        return Err(format!(
            "widgets.{name}.monitor must be the GDI device name without the \\\\.\\ prefix (got '{}')",
            pos.monitor
        ));
    }
    if !(0..=32_768).contains(&pos.x) {
        return Err(format!(
            "widgets.{name}.x must be in 0..=32768 (got {})",
            pos.x
        ));
    }
    if !(0..=32_768).contains(&pos.y) {
        return Err(format!(
            "widgets.{name}.y must be in 0..=32768 (got {})",
            pos.y
        ));
    }
    Ok(())
}

pub fn parse_and_validate(raw: &str) -> Result<MarginConfig, String> {
    parse_and_validate_with_warnings(raw).map(|(cfg, _)| cfg)
}

fn read_file_with_retry(path: &Path) -> std::io::Result<String> {
    let mut last_err = None;
    for attempt in 0..4 {
        match fs::read_to_string(path) {
            Ok(content) => return Ok(content),
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    return Err(e);
                }
                last_err = Some(e);
                if attempt < 3 {
                    thread::sleep(Duration::from_millis(12));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("failed to read file")))
}

/// False when the file could not be read or failed validation: the state then still holds
/// defaults, which must not drive side effects such as removing the autostart entry.
fn load_startup_toml(state: &mut ConfigState, raw: Option<&str>) -> bool {
    let Some(raw) = raw else {
        state.error = Some("Failed to read config.toml".to_string());
        return false;
    };
    match state.apply_toml(raw) {
        Ok(_) => state.error.is_none(),
        Err(err) => {
            if err.starts_with("dock.hotkey:") || err.starts_with("overlay.summon_hotkey:") {
                logger::warn(format!("Config validation failed on startup: {err}"));
            } else {
                logger::error(format!("Config validation failed on startup: {err}"));
            }
            false
        }
    }
}

/// Returns the config to start with, and whether it really came from config.toml.
pub fn init_and_load() -> (MarginConfig, bool) {
    let dir = config_dir();
    if let Err(e) = fs::create_dir_all(&dir) {
        logger::error(format!(
            "Failed to create config dir {}: {e}",
            dir.display()
        ));
    }

    let config_path = dir.join("config.toml");
    if !config_path.exists() {
        match fs::write(&config_path, DEFAULT_CONFIG_TOML) {
            Ok(()) => logger::info(format!("Created default config at {}", config_path.display())),
            Err(e) => logger::error(format!(
                "Failed to write default config {}: {e}",
                config_path.display()
            )),
        }
    }

    let raw_toml = match read_file_with_retry(&config_path) {
        Ok(s) => Some(s),
        Err(e) => {
            logger::error(format!(
                "Failed to read {}: {e}; using defaults",
                config_path.display()
            ));
            None
        }
    };
    let user_css = read_file_with_retry(&dir.join("user.css"));

    let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard.apply_user_css(user_css);
    let loaded = load_startup_toml(&mut guard, raw_toml.as_deref());
    (guard.current.clone(), loaded)
}

pub fn current_payload() -> ConfigPayload {
    let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard.payload()
}

pub fn current_bar_config() -> BarConfig {
    let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard.current.bar.clone()
}

pub fn effective_edge(monitor_name: &str) -> BarEdge {
    let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard.current.bar.effective_edge(monitor_name)
}

/// Updates the active primary monitor name. If the primary monitor's effective edge changed
/// (e.g. after a primary swap), bumps the config revision and returns the updated payload so
/// the island can update its UI offset immediately.
pub fn set_primary_monitor(name: Option<&str>) -> Option<ConfigPayload> {
    let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    let prev_edge = guard.primary_edge();
    guard.primary_monitor = name.map(ToOwned::to_owned);
    let next_edge = guard.primary_edge();
    if next_edge != prev_edge {
        guard.revision += 1;
        Some(guard.payload())
    } else {
        None
    }
}

pub fn reload_now() {
    let dir = config_dir();
    reload_from_disk(&dir, Instant::now(), false);
}

fn set_table_value_preserving_decor(
    table: &mut dyn toml_edit::TableLike,
    key: &str,
    val: toml_edit::Value,
) {
    if let Some(toml_edit::Item::Value(existing)) = table.get_mut(key) {
        let decor = existing.decor().clone();
        let mut replacement = val;
        *replacement.decor_mut() = decor;
        *existing = replacement;
    } else {
        table.insert(key, toml_edit::Item::Value(val));
    }
}

pub fn patch_toml_value(
    raw: &str,
    section: &str,
    key: &str,
    value: impl Into<toml_edit::Value>,
) -> Result<String, String> {
    let mut doc = raw
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("TOML edit parse error: {e}"))?;

    let segments: Vec<&str> = section.split('.').collect();
    if segments.is_empty() || segments.iter().any(|s| s.is_empty()) {
        return Err(format!("invalid section '{section}'"));
    }

    let mut table = doc.as_table_mut();
    for (idx, seg) in segments.iter().enumerate() {
        let is_leaf = idx + 1 == segments.len();
        if !table.contains_key(seg) {
            let mut sub = toml_edit::Table::new();
            if !is_leaf {
                sub.set_implicit(true);
            }
            table[*seg] = toml_edit::Item::Table(sub);
        }
        if is_leaf {
            if let Some(leaf_tbl) = table[*seg].as_table_mut() {
                leaf_tbl.set_implicit(false);
                set_table_value_preserving_decor(leaf_tbl, key, value.into());
            } else if let Some(leaf_like) = table[*seg].as_table_like_mut() {
                set_table_value_preserving_decor(leaf_like, key, value.into());
            } else {
                return Err(format!("section [{section}] is not a table"));
            }
            let updated = doc.to_string();
            parse_and_validate(&updated)?;
            return Ok(updated);
        }
        table = table[*seg]
            .as_table_mut()
            .ok_or_else(|| format!("section [{section}] is not a table"))?;
    }

    Err(format!("invalid section '{section}'"))
}

/// Patches `[widgets.<widget_key>]` (`monitor`, `x`, `y`, and `scale` or `width`/`height` when
/// `size` is given) in one atomic TOML edit while preserving the user's comments and formatting.
pub fn patch_widget_position_toml(
    raw: &str,
    widget_key: &str,
    pos: &WidgetPosition,
    size: Option<CardSize>,
) -> Result<String, String> {
    validate_widget_position(widget_key, pos)?;

    let mut doc = raw
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("TOML edit parse error: {e}"))?;

    let root = doc.as_table_mut();
    if !root.contains_key("widgets") {
        let mut widgets_tbl = toml_edit::Table::new();
        widgets_tbl.set_implicit(true);
        root["widgets"] = toml_edit::Item::Table(widgets_tbl);
    }

    let widgets_tbl = root["widgets"]
        .as_table_mut()
        .ok_or_else(|| "section [widgets] is not a table".to_string())?;

    if !widgets_tbl.contains_key(widget_key) {
        widgets_tbl[widget_key] = toml_edit::Item::Table(toml_edit::Table::new());
    }

    let entry = widgets_tbl
        .get_mut(widget_key)
        .and_then(|item| item.as_table_like_mut())
        .ok_or_else(|| format!("section [widgets.{widget_key}] is not a table"))?;

    set_table_value_preserving_decor(entry, "monitor", pos.monitor.as_str().into());
    set_table_value_preserving_decor(entry, "x", i64::from(pos.x).into());
    set_table_value_preserving_decor(entry, "y", i64::from(pos.y).into());
    match size {
        Some(CardSize::Scale(p)) => {
            set_table_value_preserving_decor(entry, "scale", i64::from(p).into());
        }
        Some(CardSize::Free { width, height }) => {
            set_table_value_preserving_decor(entry, "width", i64::from(width).into());
            set_table_value_preserving_decor(entry, "height", i64::from(height).into());
        }
        None => {}
    }

    let updated = doc.to_string();
    parse_and_validate(&updated)?;
    Ok(updated)
}

fn patch_setting(raw: &str, section: &str, key: &str, value: toml_edit::Value) -> Result<String, String> {
    if section == "widgets" && matches!(key, "enabled" | "layout_mode") {
        let desktop = parse_and_validate(raw)?.widgets.mode;
        let new_mode = match (key, value.as_bool(), value.as_str()) {
            ("enabled", Some(false), _) => DesktopMode::Off,
            ("enabled", Some(true), _) if desktop == DesktopMode::Off => DesktopMode::Dashboard,
            ("enabled", Some(true), _) => desktop,
            ("layout_mode", _, Some("canvas")) => DesktopMode::Dashboard,
            ("layout_mode", _, Some("zen_rail")) => DesktopMode::ZenRail,
            _ => return Err("Invalid desktop mode setting".into()),
        };
        return patch_toml_value(&canonicalize_desktop_config(raw)?, "widgets", "mode", new_mode.as_str());
    }
    let mut updated = patch_toml_value(raw, section, key, value.clone())?;
    if (section, key) == ("overlay", "summon_hotkey") {
        let doc = raw.parse::<toml_edit::DocumentMut>()
            .map_err(|err| format!("TOML edit parse error: {err}"))?;
        let has_legacy_key = doc.get("dock").and_then(|dock| dock.as_table_like())
            .is_some_and(|dock| dock.contains_key("hotkey"));
        if has_legacy_key {
            updated = patch_toml_value(&updated, "dock", "hotkey", value)?;
        }
    }
    Ok(updated)
}

pub fn update_config_key(
    section: &str,
    key: &str,
    value: impl Into<toml_edit::Value>,
) -> Result<(), String> {
    edit_config_file(|raw| patch_setting(raw, section, key, value.into()), false)
}

pub(crate) fn save_wallpaper(
    displays: &[(String, WallpaperConfig)],
    next: &WallpaperConfig,
) -> Result<(), String> {
    edit_config_file(|raw| patch_wallpapers(raw, displays, next), true)
}

struct ThemeRollback {
    before: String,
    applied: String,
    wallpaper: WallpaperConfig,
    waiting: Vec<String>,
}

static THEME_ROLLBACK: Mutex<Option<ThemeRollback>> = Mutex::new(None);

pub(crate) fn apply_desktop_theme(
    preset: &crate::desktop_themes::Preset,
    scope: crate::desktop_themes::Scope,
    displays: &[String],
    expected: &MarginConfig,
) -> Result<(), String> {
    edit_config_file_then(|raw| patch_desktop_theme(raw, preset, scope, displays, expected), true,
        |before, applied| {
            let waiting = if scope.wallpaper() && (preset.wallpaper.mode != WallpaperMode::Static
                || preset.wallpaper.source != WallpaperSource::Local)
            {
                displays.iter().filter(|display| expected.wallpaper_for(display) != &preset.wallpaper)
                    .cloned().collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            *THEME_ROLLBACK.lock().unwrap_or_else(|p| p.into_inner()) =
                (!waiting.is_empty()).then(|| ThemeRollback {
                    before, applied, wallpaper: preset.wallpaper.clone(), waiting,
                });
        })
}

fn patch_desktop_theme(
    raw: &str,
    preset: &crate::desktop_themes::Preset,
    scope: crate::desktop_themes::Scope,
    displays: &[String],
    expected: &MarginConfig,
) -> Result<String, String> {
    use crate::desktop_themes::Layout;
    let current = parse_and_validate(raw)?;
    let mut updated = raw.to_owned();
    if scope.wallpaper() {
        for display in displays {
            let base = expected.wallpaper_for(display);
            if current.wallpaper_for(display) != base {
                return Err("Wallpaper settings changed. Try applying the theme again.".into());
            }
            if base != &preset.wallpaper {
                updated = patch_wallpaper(&updated, display, base, &preset.wallpaper)?;
            }
        }
    }
    if scope.layout() {
        let layout = Layout::capture(&current.widgets);
        let expected_layout = Layout::capture(&expected.widgets);
        if layout.mode != expected_layout.mode || preset.layout.widgets.keys()
            .any(|key| layout.widgets.get(key) != expected_layout.widgets.get(key))
            || (preset.layout.dashboard.is_some() && layout.dashboard != expected_layout.dashboard)
        {
            return Err("Widget layout changed. Try applying the theme again.".into());
        }
        if layout.mode != preset.layout.mode {
            let has_mode = raw.parse::<toml_edit::DocumentMut>().map_err(|e| e.to_string())?
                .get("widgets").and_then(|widgets| widgets.get("mode")).is_some();
            if has_mode {
                let mode = if current.widgets.mode == DesktopMode::Off {
                    DesktopMode::Off
                } else if preset.layout.mode == LayoutMode::ZenRail {
                    DesktopMode::ZenRail
                } else {
                    DesktopMode::Dashboard
                };
                updated = patch_toml_value(&updated, "widgets", "mode", mode.as_str())?;
            } else {
                updated = patch_toml_value(&updated, "widgets", "layout_mode", preset.layout.mode.as_str())?;
            }
        }
        let mut doc = updated.parse::<toml_edit::DocumentMut>().map_err(|err| err.to_string())?;
        for (key, slot) in &preset.layout.widgets {
            let old = layout.widgets.get(key).ok_or("The preset contains an unknown widget.")?;
            if old == slot {
                continue;
            }
            if !doc.contains_key("widgets") {
                doc["widgets"] = toml_edit::Item::Table(toml_edit::Table::new());
            }
            let widgets = doc["widgets"].as_table_like_mut().ok_or("Invalid widget settings.")?;
            if !widgets.contains_key(key) {
                widgets.insert(key, toml_edit::Item::Table(toml_edit::Table::new()));
            }
            let table = widgets.get_mut(key).and_then(toml_edit::Item::as_table_like_mut)
                .ok_or("Invalid widget settings.")?;
            if old.enabled != slot.enabled {
                set_table_value_preserving_decor(table, "enabled", slot.enabled.into());
            }
            if old.monitor != slot.monitor {
                if let Some(monitor) = &slot.monitor {
                    set_table_value_preserving_decor(table, "monitor", monitor.as_str().into());
                } else {
                    table.remove("monitor");
                }
            }
            let fields = [
                ("x", old.x.map(i64::from), slot.x.map(i64::from)),
                ("y", old.y.map(i64::from), slot.y.map(i64::from)),
                ("scale", old.scale.map(i64::from), slot.scale.map(i64::from)),
                ("width", old.width.map(i64::from), slot.width.map(i64::from)),
                ("height", old.height.map(i64::from), slot.height.map(i64::from)),
            ];
            for (field, before, after) in fields {
                if before == after {
                    continue;
                }
                if let Some(value) = after {
                    set_table_value_preserving_decor(table, field, value.into());
                } else {
                    table.remove(field);
                }
            }
        }
        if let Some(next) = &preset.layout.dashboard {
            let old = &current.widgets.dashboard;
            if old != next {
                let dashboard = dashboard_table(&mut doc);
                if old.enabled != next.enabled {
                    let table = dashboard.as_table_like_mut().ok_or("widgets.dashboard must be a table")?;
                    set_table_value_preserving_decor(table, "enabled", next.enabled.into());
                }
                if old.placement != next.placement {
                    set_dashboard_placement(dashboard, next.placement.as_ref())?;
                }
            }
        }
        updated = doc.to_string();
    }
    parse_and_validate(&updated)?;
    Ok(updated)
}

/// A wallpaper startup failure may undo the transaction only while the exact file it wrote is current.
pub(crate) fn desktop_theme_wallpaper_finished(display: &str, wallpaper: &WallpaperConfig, ready: bool) {
    let _guard = config_io_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut pending = THEME_ROLLBACK.lock().unwrap_or_else(|p| p.into_inner());
    let Some(transaction) = pending.as_mut().filter(|transaction| {
        &transaction.wallpaper == wallpaper && transaction.waiting.iter().any(|target| target == display)
    }) else { return; };
    if ready {
        transaction.waiting.retain(|target| target != display);
        if transaction.waiting.is_empty() {
            *pending = None;
        }
        return;
    }
    let transaction = pending.take().expect("matching theme transaction");
    let path = config_dir().join("config.toml");
    if read_file_with_retry(&path).is_ok_and(|current| current == transaction.applied) {
        match crate::kept::write_bytes_atomic(&path, transaction.before.as_bytes()) {
            Ok(()) => {
                let _ = crate::app::AppHandle.run_on_main_thread(crate::settings::theme_wallpaper_rolled_back);
            }
            Err(error) => logger::warn(format!("desktop theme rollback: {error}")),
        }
    }
}

fn patch_wallpapers(raw: &str, displays: &[(String, WallpaperConfig)], next: &WallpaperConfig) -> Result<String, String> {
    displays.iter().try_fold(raw.to_owned(), |text, (display, expected)| {
        patch_wallpaper(&text, display, expected, next)
    })
}

fn patch_wallpaper(raw: &str, display: &str, expected: &WallpaperConfig, next: &WallpaperConfig) -> Result<String, String> {
    let cfg = parse_and_validate(raw)?;
    if cfg.wallpaper_for(display) != expected {
        return Err("Wallpaper settings changed on disk. Reopen Settings and try again.".into());
    }
    let new_display = !cfg.wallpaper_displays.contains_key(display);
    let section = format!("wallpaper_displays.{display}");
    let values: [(bool, &str, toml_edit::Value); 7] = [
        (expected.mode != next.mode, "mode", next.mode.as_str().into()),
        (expected.source != next.source, "source", next.source.as_str().into()),
        (expected.section != next.section, "section", next.section.as_str().into()),
        (expected.daily != next.daily, "daily", next.daily.into()),
        (expected.shader_preset != next.shader_preset, "shader_preset", next.shader_preset.as_str().into()),
        (expected.video_path != next.video_path, "video_path", next.video_path.as_str().into()),
        (expected.fps_cap != next.fps_cap, "fps_cap", i64::from(next.fps_cap).into()),
    ];
    let updated = values.into_iter().filter(|(changed, _, _)| new_display || *changed)
        .try_fold(raw.to_owned(), |text, (_, key, value)| patch_toml_value(&text, &section, key, value))?;
    parse_and_validate(&updated)?;
    Ok(updated)
}

#[cfg(test)]
#[test]
fn desktop_theme_scopes_keep_unrelated_config_and_reject_stale_inputs() {
    use crate::desktop_themes::{Layout, Preset, Scope};
    let original = r#"# config comment
[widgets]
enabled = false # Pure stays on
layout_mode = "zen_rail"
[widgets.weather]
city = "Hanoi" # preserve
[bar]
edge = "top"
"#;
    let base = parse_and_validate(original).unwrap();
    let mut preset = Preset {
        wallpaper: WallpaperConfig { mode: WallpaperMode::InkShader, ..WallpaperConfig::default() },
        layout: Layout::capture(&base.widgets),
    };
    preset.layout.mode = LayoutMode::Canvas;
    preset.layout.widgets.get_mut("weather").unwrap().enabled = false;
    let dashboard = DashboardConfig {
        enabled: true,
        placement: Some(DashboardPlacement {
            position: WidgetPosition { monitor: "DISCONNECTED_DISPLAY".into(), x: 48, y: 64 },
            width: 848, height: 400,
        }),
        ..DashboardConfig::default()
    };
    preset.layout.dashboard = Some(dashboard.clone());
    let displays = ["DISPLAY1".to_owned()];
    for scope in [Scope::All, Scope::Wallpaper, Scope::Layout] {
        let patched = patch_desktop_theme(original, &preset, scope, &displays, &base).unwrap();
        let config = parse_and_validate(&patched).unwrap();
        assert_eq!(config.wallpaper_for("DISPLAY1") == &preset.wallpaper, scope.wallpaper());
        assert_eq!(config.wallpaper_for("DISPLAY2"), base.wallpaper_for("DISPLAY2"));
        assert_eq!(config.widgets.layout_mode == LayoutMode::Canvas, scope.layout());
        assert_eq!(config.widgets.weather.enabled, !scope.layout());
        let expected_dashboard = if scope.layout() { &dashboard } else { &base.widgets.dashboard };
        assert_eq!(&config.widgets.dashboard, expected_dashboard);
        assert!(!config.widgets.enabled);
        assert_eq!(config.bar, base.bar);
        assert!(patched.contains("city = \"Hanoi\" # preserve"));
        assert!(patched.contains("enabled = false # Pure stays on"));
        assert!(patch_desktop_theme(&patched, &preset, scope, &displays, &base).is_err());
        assert_eq!(patch_desktop_theme(&patched, &preset, scope, &displays, &config).unwrap(), patched);
    }
}

#[cfg(test)]
#[test]
fn legacy_theme_preserves_dashboard_and_dashboard_stale_check_is_scoped() {
    use crate::desktop_themes::{Layout, Preset, Scope};
    let original = "[widgets.dashboard]\nenabled = true # current choice\n";
    let base = parse_and_validate(original).unwrap();
    let layout = serde_json::from_str(r#"{"mode":"canvas","widgets":{}}"#).unwrap();
    let mut preset = Preset { wallpaper: base.wallpaper.clone(), layout };
    assert_eq!(preset.layout.dashboard, None);
    let old_draft = MarginConfig::default();
    let monitors = ["DISPLAY1".into()];
    assert_eq!(patch_desktop_theme(original, &preset, Scope::Layout, &monitors, &old_draft).unwrap(), original);
    preset.layout = Layout::capture(&old_draft.widgets);
    let error = patch_desktop_theme(original, &preset, Scope::Layout, &monitors, &old_draft).unwrap_err();
    assert!(error.contains("Widget layout changed"));
    assert_eq!(patch_desktop_theme(original, &preset, Scope::Wallpaper, &monitors, &old_draft).unwrap(), original);
}

#[cfg(test)]
#[test]
fn wallpaper_patch_keeps_other_settings_and_rejects_a_stale_draft() {
    let raw = "[wallpaper]\nmode = 'static' # user choice\nfps_cap = 24\n\n[dock]\nenabled = false\n";
    let current = parse_and_validate(raw).unwrap().wallpaper;
    let next = WallpaperConfig { mode: WallpaperMode::Video, video_path: "D:\\Videos\\scene.mp4".into(), ..current.clone() };
    let patched = patch_wallpaper(raw, "DISPLAY2", &current, &next).unwrap();
    let parsed = parse_and_validate(&patched).unwrap();
    assert_eq!(parsed.wallpaper_for("DISPLAY2"), &next);
    assert_eq!(parsed.wallpaper_for("DISPLAY1"), &current);
    assert!(patched.contains("# user choice"));
    assert!(patched.contains("[dock]\nenabled = false"));
    assert!(patch_wallpaper(&patched, "DISPLAY2", &current, &next).is_err());
    assert!(patch_wallpaper(&patched, "DISPLAY1", &current, &next).is_ok());
}

#[cfg(test)]
#[test]
fn same_wallpaper_for_all_displays_is_one_valid_config_update() {
    let before = parse_and_validate("[wallpaper_displays.DISPLAY2]\nmode = 'ink_shader'\n").unwrap();
    let targets = ["DISPLAY1", "DISPLAY2"].map(|display| (display.to_owned(), before.wallpaper_for(display).clone()));
    let next = WallpaperConfig { mode: WallpaperMode::Video, video_path: "both.mp4".into(), ..WallpaperConfig::default() };
    let updated = patch_wallpapers("[wallpaper_displays.DISPLAY2]\nmode = 'ink_shader'\n", &targets, &next).unwrap();
    let cfg = parse_and_validate(&updated).unwrap();
    assert_eq!(cfg.wallpaper_for("DISPLAY1"), &next);
    assert_eq!(cfg.wallpaper_for("DISPLAY2"), &next);
    assert_eq!(cfg.wallpaper_for("DISPLAY3"), &WallpaperConfig::default());
    assert!(patch_wallpapers(&updated, &targets, &next).is_err());
}

fn child_config_table<'a>(parent: &'a mut toml_edit::Item, key: &str) -> &'a mut toml_edit::Item {
    let empty = if parent.is_inline_table() {
        toml_edit::value(toml_edit::InlineTable::new())
    } else {
        toml_edit::table()
    };
    parent[key].or_insert(empty)
}

fn dashboard_table(doc: &mut toml_edit::DocumentMut) -> &mut toml_edit::Item {
    let widgets = doc["widgets"].or_insert(toml_edit::table());
    child_config_table(widgets, "dashboard")
}

fn set_dashboard_placement(
    dashboard: &mut toml_edit::Item,
    placement: Option<&DashboardPlacement>,
) -> Result<(), String> {
    if let Some(placement) = placement {
        let saved = child_config_table(dashboard, "placement");
        let position = child_config_table(saved, "position");
        let position = position.as_table_like_mut().ok_or("dashboard position must be a table")?;
        set_table_value_preserving_decor(position, "monitor", placement.position.monitor.clone().into());
        set_table_value_preserving_decor(position, "x", i64::from(placement.position.x).into());
        set_table_value_preserving_decor(position, "y", i64::from(placement.position.y).into());
        let saved = saved.as_table_like_mut().ok_or("dashboard placement must be a table")?;
        set_table_value_preserving_decor(saved, "width", i64::from(placement.width).into());
        set_table_value_preserving_decor(saved, "height", i64::from(placement.height).into());
    } else {
        dashboard.as_table_like_mut().ok_or("widgets.dashboard must be a table")?.remove("placement");
    }
    Ok(())
}

pub(crate) fn save_dashboard_placement(placement: &DashboardPlacement) -> Result<(), String> {
    edit_config_file_then(
        |raw| {
            let mut doc = raw.parse::<toml_edit::DocumentMut>().map_err(|e| e.to_string())?;
            set_dashboard_placement(dashboard_table(&mut doc), Some(placement))?;
            let updated = doc.to_string();
            parse_and_validate(&updated)?;
            Ok(updated)
        },
        true,
        |_, updated| {
            let mut state = state_lock().lock().unwrap_or_else(|p| p.into_inner());
            state.record_self_write(updated, Instant::now());
            state.current.widgets.dashboard.placement = Some(placement.clone());
        },
    )
}

fn canonicalize_desktop_config(raw: &str) -> Result<String, String> {
    let config = parse_and_validate(raw)?;
    let mut doc = raw.parse::<toml_edit::DocumentMut>().map_err(|error| error.to_string())?;
    let widgets = doc["widgets"].or_insert(toml_edit::table());
    let explicit_mode = widgets.get("mode").is_some();
    let rail = child_config_table(widgets, "rail").as_table_like_mut().ok_or("widgets.rail must be a table")?;
    rail.remove("clock");
    if !explicit_mode {
        for (key, enabled) in [
            ("weather", config.widgets.rail.weather),
            ("system", config.widgets.rail.system),
            ("batteries", config.widgets.rail.batteries),
        ] {
            if !enabled || rail.contains_key(key) {
                set_table_value_preserving_decor(rail, key, enabled.into());
            }
        }
    }
    if let Some(dashboard) = widgets.get_mut("dashboard").and_then(toml_edit::Item::as_table_like_mut) {
        dashboard.remove("enabled");
    }
    let widgets = widgets.as_table_like_mut().ok_or("widgets must be a table")?;
    for key in ["enabled", "layout_mode", "locked"] {
        widgets.remove(key);
    }
    set_table_value_preserving_decor(widgets, "mode", config.widgets.mode.as_str().into());
    let result = doc.to_string();
    parse_and_validate(&result)?;
    Ok(result)
}

fn edit_config_file(
    patch: impl FnOnce(&str) -> Result<String, String>,
    atomic: bool,
) -> Result<(), String> {
    edit_config_file_then(patch, atomic, |_, _| {})
}

fn edit_config_file_then(
    patch: impl FnOnce(&str) -> Result<String, String>,
    atomic: bool,
    committed: impl FnOnce(String, String),
) -> Result<(), String> {
    let _io_guard = config_io_lock().lock().unwrap_or_else(|p| p.into_inner());

    // Do not overwrite config.toml while it currently has a validation error.
    {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(ref err) = guard.error {
            return Err(format!("refusing to edit invalid config.toml: {err}"));
        }
    }

    let path = config_dir().join("config.toml");
    let raw = read_file_with_retry(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_and_validate(&raw)?;

    let updated = patch(&raw)?;
    if updated == raw {
        return Ok(());
    }
    let updated = canonicalize_desktop_config(&updated)?;
    {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.clear_self_write();
    }
    if atomic {
        if updated != raw {
            crate::kept::write_bytes_atomic(&path, updated.as_bytes())?;
            committed(raw, updated);
        }
    } else {
        fs::write(&path, &updated).map_err(|e| format!("failed to write {}: {e}", path.display()))?;
        committed(raw, updated);
    }
    Ok(())
}

/// Persists a single widget's position to `config.toml` while preserving user comments and
/// formatting, refusing to overwrite a broken config, and suppressing the resulting file-watcher
/// self-reload loop.
pub fn save_widget_layout(
    widget_key: &str,
    pos: &WidgetPosition,
    size: Option<CardSize>,
) -> Result<(), String> {
    let _io_guard = config_io_lock().lock().unwrap_or_else(|p| p.into_inner());

    // Never overwrite config.toml while it currently has a validation error.
    {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(ref err) = guard.error {
            return Err(format!("refusing to save widget position into invalid config.toml: {err}"));
        }
    }

    let path = config_dir().join("config.toml");
    let raw = read_file_with_retry(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_and_validate(&raw)?;

    let updated = patch_widget_position_toml(&raw, widget_key, pos, size)?;

    // Record self-write BEFORE touching disk so the watcher recognizes it even if notified immediately.
    {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(ref err) = guard.error {
            return Err(format!("refusing to save widget position into invalid config.toml: {err}"));
        }
        guard.record_self_write(updated.clone(), Instant::now());
    }

    if let Err(e) = fs::write(&path, &updated) {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.clear_self_write();
        return Err(format!("failed to write {}: {e}", path.display()));
    }

    {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.current.widgets.set_position(widget_key, Some(pos.clone()));
        if let Some(size) = size {
            guard.current.widgets.set_card_size(widget_key, size);
        }
    }

    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeatherCityPatchOutcome {
    Patched(String),
    AlreadyConfigured,
    WidgetInactive,
}

/// Patches `[widgets.weather] city` in `raw` only when `raw` is valid, the Weather widget is
/// active (both `[widgets] enabled` and `[widgets.weather] enabled` are true), and
/// `[widgets.weather] city` is currently missing or blank. Preserves comments and formatting.
pub fn patch_weather_city_if_unset_toml(
    raw: &str,
    city: &str,
) -> Result<WeatherCityPatchOutcome, String> {
    let parsed = parse_and_validate(raw)?;
    if !parsed.widgets.is_widget_active("weather") {
        return Ok(WeatherCityPatchOutcome::WidgetInactive);
    }
    if parsed.widgets.weather.configured_city().is_some() {
        return Ok(WeatherCityPatchOutcome::AlreadyConfigured);
    }
    let updated = patch_toml_value(raw, "widgets.weather", "city", city)?;
    Ok(WeatherCityPatchOutcome::Patched(updated))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveWeatherCityOutcome {
    Written { persisted: bool },
    AlreadyConfigured,
    WidgetInactive,
    ConfigBroken,
}

/// Persists an auto-detected `[widgets.weather] city` to `config.toml` only when the config is
/// valid, the Weather widget is active, and no city is already configured on disk. Preserves
/// comments and formatting, suppresses the resulting file-watcher self-reload loop, and never
/// includes the city name in returned errors.
pub fn save_weather_city_if_unset(city: &str) -> Result<SaveWeatherCityOutcome, String> {
    let _io_guard = config_io_lock().lock().unwrap_or_else(|p| p.into_inner());

    {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if guard.error.is_some() {
            return Ok(SaveWeatherCityOutcome::ConfigBroken);
        }
        if !guard.current.widgets.is_widget_active("weather") {
            return Ok(SaveWeatherCityOutcome::WidgetInactive);
        }
        if guard.current.widgets.weather.configured_city().is_some() {
            return Ok(SaveWeatherCityOutcome::AlreadyConfigured);
        }
    }

    let path = config_dir().join("config.toml");
    let raw = read_file_with_retry(&path)
        .map_err(|e| format!("failed to read config.toml: {e}"))?;

    let updated = match patch_weather_city_if_unset_toml(&raw, city) {
        Ok(WeatherCityPatchOutcome::Patched(updated)) => updated,
        Ok(WeatherCityPatchOutcome::AlreadyConfigured) => {
            return Ok(SaveWeatherCityOutcome::AlreadyConfigured);
        }
        Ok(WeatherCityPatchOutcome::WidgetInactive) => {
            return Ok(SaveWeatherCityOutcome::WidgetInactive);
        }
        Err(_) => {
            return Ok(SaveWeatherCityOutcome::ConfigBroken);
        }
    };

    let has_mode = raw.parse::<toml_edit::DocumentMut>().map_err(|error| error.to_string())?
        .get("widgets").and_then(|widgets| widgets.get("mode")).is_some();
    // The first migrated write belongs to a desktop settings action, not auto-detection.
    {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if guard.error.is_some() {
            return Ok(SaveWeatherCityOutcome::ConfigBroken);
        }
        if !guard.current.widgets.is_widget_active("weather") {
            return Ok(SaveWeatherCityOutcome::WidgetInactive);
        }
        if guard.current.widgets.weather.configured_city().is_some() {
            return Ok(SaveWeatherCityOutcome::AlreadyConfigured);
        }
        if !has_mode {
            guard.current.widgets.weather.city = Some(city.to_string());
            return Ok(SaveWeatherCityOutcome::Written { persisted: false });
        }
        guard.record_self_write(updated.clone(), Instant::now());
    }

    if let Err(e) = fs::write(&path, &updated) {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.clear_self_write();
        return Err(format!("failed to write config.toml: {e}"));
    }

    {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.current.widgets.weather.city = Some(city.to_string());
    }

    Ok(SaveWeatherCityOutcome::Written { persisted: true })
}

fn is_relevant_event(event: &Event) -> bool {
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    if event.paths.is_empty() {
        return true;
    }
    event.paths.iter().any(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .map(|name| {
                let lower = name.to_ascii_lowercase();
                lower == "config.toml" || lower == "user.css"
            })
            .unwrap_or(false)
    })
}

fn reload_from_disk(dir: &Path, started_at: Instant, allow_suppress: bool) {
    let config_path = dir.join("config.toml");
    let raw_toml = match read_file_with_retry(&config_path) {
        Ok(s) => Ok(s),
        Err(e) => Err(format!("Failed to read config.toml: {e}")),
    };
    let user_css = read_file_with_retry(&dir.join("user.css"));

    if allow_suppress {
        if let Ok(ref raw) = raw_toml {
            let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
            if guard.should_suppress_self_reload(raw, &user_css, Instant::now()) {
                return;
            }
        }
    }

    let (payload, bar_changed, reload_ok, rev) = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.apply_user_css(user_css);

        let (bar_changed, reload_ok) = match raw_toml {
            Ok(raw) => match guard.apply_toml(&raw) {
                Ok(changed) => (changed, true),
                Err(err) => {
                    if err.starts_with("dock.hotkey:") || err.starts_with("overlay.summon_hotkey:") {
                        logger::warn(format!("Config reload refused (keeping last good): {err}"));
                    } else {
                        logger::error(format!("Config reload error (keeping last good): {err}"));
                    }
                    (false, false)
                }
            },
            Err(err) => {
                logger::error(format!("{err} (keeping last good)"));
                guard.error = Some(err);
                (false, false)
            }
        };

        guard.revision += 1;
        let rev = guard.revision;
        (guard.payload(), bar_changed, reload_ok, rev)
    };

    if reload_ok {
        crate::autostart::apply(payload.config.general.autostart);
        crate::pomodoro::apply_config(&payload.config.widgets);
        crate::weather::apply_config(&payload.config);
        crate::widgets::apply_config(&payload.config.widgets);
    }

    let payload_for_main = payload.clone();
    if let Err(e) = crate::app::AppHandle.run_on_main_thread(move || {
        tray::sync_with_config(&payload_for_main.config);
        crate::bar::apply_config_to_all_bars(&payload_for_main);
        crate::island::apply_config(&payload_for_main);
        crate::clipboard::configure();
        crate::reminders::configure();
        crate::screen_time::configure();
        crate::screen_capture::configure();
        crate::explorer_preview::configure();
        crate::island_osd::configure();
        crate::ui::widgets::apply_config(&payload_for_main);
        crate::ui::dashboard::refresh_canvas();
        crate::edit_mode::apply_config(&payload_for_main.config.widgets);
        crate::rail::apply_config(&payload_for_main.config);
        crate::settings::apply_config(&payload_for_main);
        crate::launcher::apply_config(&payload_for_main.config.launcher);
        crate::ui::panels::search::apply_config(&payload_for_main);
        crate::overlay::apply_config(&payload_for_main.config);
        crate::dock::apply_config(&payload_for_main);
        crate::ui::visualizer::apply_config(&payload_for_main.config);
        crate::wallpaper::apply_config(&payload_for_main.config);
    }) {
        logger::warn(format!("config reload: run_on_main_thread failed: {e}"));
    }

    if bar_changed {
        crate::monitor::set_bar_logical_height(payload.config.bar.height);
        appbar::request_reconcile(appbar::ReconcileReason::ConfigChanged);
    }

    logger::info(format!(
        "config applied in {} ms (rev={rev})",
        started_at.elapsed().as_millis()
    ));
}

pub fn start_watcher() {
    let dir = config_dir();
    let _ = fs::create_dir_all(&dir);

    thread::Builder::new()
        .name("margin-config-watcher".to_string())
        .spawn(move || {
            let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
            let mut watcher = match RecommendedWatcher::new(
                move |res| {
                    let _ = tx.send(res);
                },
                NotifyConfig::default(),
            ) {
                Ok(w) => w,
                Err(e) => {
                    logger::error(format!("Failed to create config watcher: {e}"));
                    return;
                }
            };

            if let Err(e) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
                logger::error(format!(
                    "Failed to watch config dir {}: {e}",
                    dir.display()
                ));
                return;
            }
            logger::info(format!("Watching config directory: {}", dir.display()));

            const DEBOUNCE: Duration = Duration::from_millis(150);
            const MAX_WAIT: Duration = Duration::from_millis(300);

            loop {
                let first = match rx.recv() {
                    Ok(Ok(ev)) if is_relevant_event(&ev) => Instant::now(),
                    Ok(Ok(_)) => continue,
                    Ok(Err(e)) => {
                        logger::warn(format!("Config watcher error: {e}"));
                        continue;
                    }
                    Err(_) => break,
                };

                loop {
                    let elapsed = first.elapsed();
                    if elapsed >= MAX_WAIT {
                        break;
                    }
                    let wait = DEBOUNCE.min(MAX_WAIT - elapsed);
                    match rx.recv_timeout(wait) {
                        Ok(Ok(_)) => continue,
                        Ok(Err(e)) => {
                            logger::warn(format!("Config watcher error: {e}"));
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }

                reload_from_disk(&dir, first, true);
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_location_defaults_off_round_trips_and_keeps_the_saved_city() {
        // An old config without [weather] loads unchanged.
        let old = "[widgets.weather]\ncity = \"Hanoi\"\n";
        let cfg = parse_and_validate(old).unwrap();
        assert!(!cfg.weather.auto_location);
        // The writer adds the new section; the saved city is untouched.
        let on = patch_toml_value(old, "weather", "auto_location", true).unwrap();
        let cfg = parse_and_validate(&on).unwrap();
        assert!(cfg.weather.auto_location);
        assert_eq!(cfg.widgets.weather.city.as_deref(), Some("Hanoi"));
        let off = patch_toml_value(&on, "weather", "auto_location", false).unwrap();
        assert!(!parse_and_validate(&off).unwrap().weather.auto_location);
        assert!(parse_and_validate("[weather]\nauto_location = true\nmystery = 1\n").is_err());
    }

    #[test]
    fn captured_key_combos_format_like_the_config_and_need_a_modifier() {
        assert_eq!(format_hotkey(0x2 | 0x1, 0x57).as_deref(), Some("Ctrl+Alt+W"));
        assert_eq!(format_hotkey(0x8 | 0x4, 0x20).as_deref(), Some("Shift+Win+Space"));
        assert_eq!(format_hotkey(0x1, 0xC0).as_deref(), Some("Alt+Grave"));
        assert_eq!(format_hotkey(0x2, 0x7B).as_deref(), Some("Ctrl+F12"));
        assert_eq!(format_hotkey(0x1, 0x35).as_deref(), Some("Alt+5"));
        assert_eq!(format_hotkey(0, 0x57), None, "a modifier is required");
        assert_eq!(format_hotkey(0x1, 0x09), None, "Tab is not a shortcut key");
        assert_eq!(format_hotkey(0x1, 0x7C), None, "F13 is outside F1-F12");
        for (mods, vk) in [(0x3, 0x57), (0xC, 0x20), (0x1, 0xC0), (0x2, 0x70), (0xF, 0x30)] {
            let spec = format_hotkey(mods, vk).unwrap();
            assert_eq!(parse_hotkey(&spec), Ok((mods, vk)), "{spec}");
        }
    }

    #[test]
    fn valid_default_config_parses_and_validates() {
        let (cfg, removed) =
            parse_and_validate_with_warnings(DEFAULT_CONFIG_TOML).expect("default config valid");
        assert!(removed.is_empty());
        assert!(!cfg.general.autostart);
        assert_eq!(cfg.appearance.material, Material::Glass);
        assert_eq!(cfg.appearance.mode, ColorMode::Dark);
        assert_eq!(cfg.appearance.glass_clarity, 50);
        assert_eq!(cfg.bar.edge, BarEdge::Top);
        assert_eq!(cfg.bar.height, 38);
        assert_eq!(cfg.bar.modules_left, vec!["launcher", "active_window"]);
        assert!(cfg.bar.modules_center.is_empty());
        assert_eq!(cfg.bar.modules_right, vec!["clock"]);
        assert_eq!(cfg.modules.clock.format, "%H:%M");
        assert_eq!(cfg.modules.clock.digits, ClockDigits::Inter);
        assert!(cfg.widgets.enabled);
    }

    #[test]
    fn partial_config_uses_defaults() {
        let cfg = parse_and_validate(
            r#"
            [appearance]
            mode = "light"
            [bar]
            height = 48
            "#,
        )
        .expect("partial config should be valid");
        assert_eq!(cfg.appearance.material, Material::Glass);
        assert_eq!(cfg.appearance.mode, ColorMode::Light);
        assert_eq!(cfg.bar.height, 48);
        assert_eq!(cfg.modules.clock.digits, ClockDigits::Inter);
    }

    #[test]
    fn appearance_and_clock_digits_parse_valid_and_reject_invalid() {
        let cfg = parse_and_validate(
            r#"
            [appearance]
            material = "solid"
            mode = "light"
            [modules.clock]
            digits = "dot"
            "#,
        )
        .expect("valid appearance and clock digits should parse");
        assert_eq!(cfg.appearance.material, Material::Solid);
        assert_eq!(cfg.appearance.mode, ColorMode::Light);
        assert_eq!(cfg.modules.clock.digits, ClockDigits::Dot);

        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in [
            "[appearance]\nmaterial = \"acrylic\"\n",
            "[appearance]\nmaterial = \"GLASS\"\n",
            "[appearance]\nmode = \"sepia\"\n",
            "[appearance]\nmode = \"DARK\"\n",
            "[appearance]\nextra = true\n",
            "[modules.clock]\ndigits = \"lcd\"\n",
            "[modules.clock]\ndigits = \"DOT\"\n",
        ] {
            assert!(
                parse_and_validate(bad).is_err(),
                "expected invalid config to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn legacy_removed_keys_are_ignored_and_reported_for_warning() {
        let legacy = r##"
            [general]
            theme = "cozy"
            autostart = true

            [theme.cozy]
            surface = "#FAF5EB"
            ink = "#2B241D"
            accent = "#E2A03F"
            border_width = 2
            shadow_offset = 3
            font_family = "Playpen Sans"

            [theme.glass]
            surface = "#202020"
            ink = "#F5F5F5"
            accent = "#0A84FF"

            [backdrop]
            preset = "smoke"
            opacity = 0.72

            [bar]
            height = 42
        "##;

        let (cfg, removed) =
            parse_and_validate_with_warnings(legacy).expect("legacy config should still load");
        assert_eq!(removed, vec!["general.theme", "[theme.*]", "[backdrop]"]);
        assert!(cfg.general.autostart);
        assert_eq!(cfg.bar.height, 42);
        assert_eq!(cfg.appearance.material, Material::Glass);
        assert_eq!(cfg.appearance.mode, ColorMode::Dark);
        assert_eq!(cfg.appearance.glass_clarity, 50);

        let mut state = ConfigState::new();
        assert_eq!(state.apply_toml(legacy), Ok(true));
        assert!(state.error.is_none());
        assert_eq!(state.current.bar.height, 42);

        // Tray edits must still work on a legacy config that hasn't removed old keys yet.
        let patched = patch_toml_value(legacy, "appearance", "material", "solid")
            .expect("patching legacy config should succeed");
        let parsed = parse_and_validate(&patched).expect("patched legacy config should load");
        assert_eq!(parsed.appearance.material, Material::Solid);
        assert!(parsed.general.autostart);
    }

    #[test]
    fn unknown_keys_remain_rejected_even_with_legacy_keys_present() {
        let bad_top = parse_and_validate("[general]\ntheme = \"cozy\"\nmystery = 1\n").unwrap_err();
        assert!(bad_top.contains("unknown field"), "got: {bad_top}");

        let bad_root = parse_and_validate("[backdrop]\npreset = \"paper\"\n[unknown]\nx = 1\n")
            .unwrap_err();
        assert!(bad_root.contains("unknown field"), "got: {bad_root}");
    }

    #[test]
    fn out_of_range_height_is_rejected() {
        let err = parse_and_validate(
            r#"
            [bar]
            height = 500
            "#,
        )
        .unwrap_err();
        assert!(err.contains("bar.height"));

        let err_low = parse_and_validate(
            r#"
            [bar]
            height = 10
            "#,
        )
        .unwrap_err();
        assert!(err_low.contains("bar.height"));
    }

    #[test]
    fn user_css_survives_transient_read_errors() {
        use std::io::{Error, ErrorKind};
        let mut state = ConfigState::new();
        state.apply_user_css(Ok(".bar {}".to_string()));
        state.apply_user_css(Err(Error::from(ErrorKind::PermissionDenied)));
        assert_eq!(state.user_css, ".bar {}");
        state.apply_user_css(Err(Error::from(ErrorKind::NotFound)));
        assert_eq!(state.user_css, "");
    }

    #[test]
    fn unknown_key_is_rejected() {
        let err = parse_and_validate(
            r#"
            [bar]
            height = 38
            mystery_key = true
            "#,
        )
        .unwrap_err();
        assert!(err.contains("unknown field"));
    }

    #[test]
    fn invalid_toml_and_bad_values_keep_last_good_config() {
        let mut state = ConfigState::new();
        assert!(state
            .apply_toml(
                r#"
                [appearance]
                material = "solid"
                mode = "light"
                [bar]
                height = 44
                "#,
            )
            .is_ok());
        assert_eq!(state.current.appearance.material, Material::Solid);
        assert_eq!(state.current.appearance.mode, ColorMode::Light);
        assert_eq!(state.current.bar.height, 44);
        assert!(state.error.is_none());

        // Broken TOML syntax -> last good kept, error recorded
        assert!(state.apply_toml("[bar\nheight = ???").is_err());
        assert_eq!(state.current.appearance.material, Material::Solid);
        assert_eq!(state.current.bar.height, 44);
        assert!(state.error.is_some());

        // Invalid appearance value -> last good kept, error recorded
        assert!(state.apply_toml("[appearance]\nmaterial = \"frosted\"").is_err());
        assert_eq!(state.current.appearance.material, Material::Solid);
        assert!(state.error.is_some());

        // Out-of-range height -> last good kept, error recorded
        assert!(state.apply_toml("[bar]\nheight = 500").is_err());
        assert_eq!(state.current.bar.height, 44);
        assert!(state.error.is_some());

        // Valid config again -> error cleared
        assert!(state.apply_toml("[bar]\nheight = 38").is_ok());
        assert_eq!(state.current.bar.height, 38);
        assert!(state.error.is_none());
    }

    #[test]
    fn toml_edit_preserves_comments_and_handles_nested_sections() {
        let updated = patch_toml_value(DEFAULT_CONFIG_TOML, "appearance", "material", "solid")
            .expect("material patch should succeed");
        let updated = patch_toml_value(&updated, "appearance", "mode", "light")
            .expect("mode patch should succeed");
        let updated = patch_toml_value(&updated, "modules.clock", "digits", "dot")
            .expect("clock digits patch should succeed");

        assert!(updated.contains("# Margin configuration"));
        assert!(updated.contains("# glass | solid"));
        assert!(updated.contains("# dark | light"));
        assert!(updated.contains("# inter | dot"));

        let parsed = parse_and_validate(&updated).expect("patched TOML should validate");
        assert_eq!(parsed.appearance.material, Material::Solid);
        assert_eq!(parsed.appearance.mode, ColorMode::Light);
        assert_eq!(parsed.modules.clock.digits, ClockDigits::Dot);

        // Creating missing nested [modules.clock] from an empty file
        let from_empty = patch_toml_value("", "modules.clock", "digits", "dot")
            .expect("nested patch on empty TOML should succeed");
        assert!(from_empty.contains("[modules.clock]"));
        assert!(!from_empty.contains("[modules]\n"));
        let parsed_empty = parse_and_validate(&from_empty).expect("should validate");
        assert_eq!(parsed_empty.modules.clock.digits, ClockDigits::Dot);
    }

    #[test]
    fn startup_load_reports_unreadable_or_invalid_config() {
        let mut state = ConfigState::new();
        assert!(!load_startup_toml(&mut state, None));
        assert!(!load_startup_toml(
            &mut state,
            Some("[general]\nautostart = tru\n")
        ));
        assert!(!load_startup_toml(
            &mut state,
            Some("[bar]\nheight = 999\n")
        ));
        assert!(load_startup_toml(
            &mut state,
            Some("[general]\nautostart = true\n")
        ));
        assert!(state.current.general.autostart);
    }

    #[test]
    fn default_config_has_modules() {
        let cfg = parse_and_validate("").expect("empty TOML should parse to defaults");
        assert_eq!(cfg.bar.modules_left, vec!["launcher", "active_window"]);
        assert!(cfg.bar.modules_center.is_empty());
        assert_eq!(cfg.bar.modules_right, vec!["clock"]);
        assert_eq!(cfg.modules.clock.format, "%H:%M");
        assert_eq!(cfg.modules.clock.digits, ClockDigits::Inter);
        assert_eq!(cfg.appearance.material, Material::Glass);
        assert_eq!(cfg.appearance.mode, ColorMode::Dark);
        assert_eq!(cfg.appearance.glass_clarity, 50);
        assert!(!cfg.general.autostart);
        assert!(cfg.widgets.enabled);
    }

    #[test]
    fn unknown_module_is_error() {
        let err = parse_and_validate(
            r#"
            [bar]
            modules_left = ["cpu"]
            "#,
        )
        .unwrap_err();
        assert!(err.contains("unknown module 'cpu'"), "got: {err}");
    }

    #[test]
    fn duplicate_module_is_error() {
        let err = parse_and_validate(
            r#"
            [bar]
            modules_left = ["clock"]
            modules_right = ["clock"]
            "#,
        )
        .unwrap_err();
        assert!(err.contains("listed twice"), "got: {err}");
    }

    #[test]
    fn clock_format_tokens() {
        for valid in ["%H:%M", "%a %d %b %H:%M:%S", "100%%"] {
            let toml = format!("[modules.clock]\nformat = \"{valid}\"\n");
            let cfg = parse_and_validate(&toml).unwrap_or_else(|e| panic!("{valid} failed: {e}"));
            assert_eq!(cfg.modules.clock.format, valid);
        }

        let err = parse_and_validate("[modules.clock]\nformat = \"%Q\"\n").unwrap_err();
        assert!(err.contains("unsupported clock token '%Q'"), "got: {err}");

        assert!(parse_and_validate("[modules.clock]\nformat = \"\"\n").is_err());

        let too_long = "a".repeat(33);
        let toml = format!("[modules.clock]\nformat = \"{too_long}\"\n");
        assert!(parse_and_validate(&toml).is_err());
    }

    #[test]
    fn patch_toml_bool() {
        let updated = patch_toml_value("[general]\n", "general", "autostart", true)
            .expect("bool patch should succeed");
        let parsed = parse_and_validate(&updated).expect("patched TOML should validate");
        assert!(parsed.general.autostart);
    }

    #[test]
    fn bar_edge_parses_all_four_edges_and_rejects_invalid() {
        for (raw, expected) in [
            ("top", BarEdge::Top),
            ("bottom", BarEdge::Bottom),
            ("left", BarEdge::Left),
            ("right", BarEdge::Right),
        ] {
            let cfg = parse_and_validate(&format!("[bar]\nedge = \"{raw}\"\n"))
                .unwrap_or_else(|e| panic!("edge '{raw}' should parse: {e}"));
            assert_eq!(cfg.bar.edge, expected);
        }

        let mut state = ConfigState::new();
        assert_eq!(state.apply_toml("[bar]\nedge = \"left\"\n"), Ok(true));
        assert_eq!(state.current.bar.edge, BarEdge::Left);
        assert!(state.error.is_none());

        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in ["\"center\"", "\"TOP\"", "\"\"", "42"] {
            assert!(
                state.apply_toml(&format!("[bar]\nedge = {bad}\n")).is_err(),
                "edge = {bad} should be rejected"
            );
            assert_eq!(state.current.bar.edge, BarEdge::Left);
            assert!(state.error.is_some());
        }
    }

    #[test]
    fn apply_toml_reports_edge_and_height_changes() {
        let mut state = ConfigState::new();
        assert_eq!(state.apply_toml("[bar]\nedge = \"top\"\nheight = 38\n"), Ok(false));
        // Edge-only change
        assert_eq!(state.apply_toml("[bar]\nedge = \"right\"\nheight = 38\n"), Ok(true));
        assert_eq!(state.current.bar.edge, BarEdge::Right);
        // No-op reload (only clock format changed)
        assert_eq!(
            state.apply_toml(
                "[bar]\nedge = \"right\"\nheight = 38\n[modules.clock]\nformat = \"%H:%M:%S\"\n"
            ),
            Ok(false)
        );
        // Height-only change
        assert_eq!(state.apply_toml("[bar]\nedge = \"right\"\nheight = 44\n"), Ok(true));
        assert_eq!(state.current.bar.height, 44);
        // Monitor override change triggers bar_changed
        assert_eq!(
            state.apply_toml(
                "[bar]\nedge = \"right\"\nheight = 44\n[bar.monitor.\"DISPLAY2\"]\nedge = \"left\"\n"
            ),
            Ok(true)
        );
        // Repeating the same override is a no-op
        assert_eq!(
            state.apply_toml(
                "[bar]\nedge = \"right\"\nheight = 44\n[bar.monitor.\"DISPLAY2\"]\nedge = \"left\"\n"
            ),
            Ok(false)
        );
    }

    #[test]
    fn monitor_overrides_parse_effective_edge_and_reject_invalid_or_unknown() {
        let cfg = parse_and_validate(
            r#"
            [bar]
            edge = "top"

            [bar.monitor."DISPLAY2"]
            edge = "left"

            [bar.monitor."DISPLAY3"]
            edge = "bottom"

            [bar.monitor."DISPLAY4"]
            "#,
        )
        .expect("valid per-monitor overrides should parse");

        assert_eq!(cfg.bar.effective_edge("DISPLAY1"), BarEdge::Top);
        assert_eq!(cfg.bar.effective_edge("DISPLAY2"), BarEdge::Left);
        assert_eq!(cfg.bar.effective_edge("DISPLAY3"), BarEdge::Bottom);
        // Empty monitor table falls back to default bar.edge
        assert_eq!(cfg.bar.effective_edge("DISPLAY4"), BarEdge::Top);
        // Unplugged / unmentioned monitor falls back to default bar.edge
        assert_eq!(cfg.bar.effective_edge("DISPLAY9"), BarEdge::Top);

        // Invalid edge values in override are rejected
        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in [
            "[bar.monitor.\"DISPLAY2\"]\nedge = \"center\"\n",
            "[bar.monitor.\"DISPLAY2\"]\nedge = \"LEFT\"\n",
            "[bar.monitor.\"DISPLAY2\"]\nedge = \"\"\n",
            "[bar.monitor.\"DISPLAY2\"]\nedge = 123\n",
        ] {
            assert!(
                parse_and_validate(bad).is_err(),
                "expected invalid monitor edge to be rejected: {bad}"
            );
        }

        // Only `edge` is overridable; height, modules, and unknown keys must be rejected
        for bad_key in [
            "[bar.monitor.\"DISPLAY2\"]\nedge = \"left\"\nheight = 48\n",
            "[bar.monitor.\"DISPLAY2\"]\nmodules_left = [\"clock\"]\n",
            "[bar.monitor.\"DISPLAY2\"]\nunknown_field = true\n",
        ] {
            let err = parse_and_validate(bad_key).unwrap_err();
            assert!(
                err.contains("unknown field"),
                "expected unknown field error for {bad_key}, got: {err}"
            );
        }
    }

    #[test]
    fn primary_edge_follows_primary_monitor_effective_edge() {
        let mut state = ConfigState::new();
        state
            .apply_toml(
                r#"
                [bar]
                edge = "top"

                [bar.monitor."DISPLAY2"]
                edge = "left"
                "#,
            )
            .expect("valid config");

        // Before primary is known, falls back to bar.edge
        assert_eq!(state.primary_edge(), BarEdge::Top);

        state.primary_monitor = Some("DISPLAY1".to_string());
        assert_eq!(state.primary_edge(), BarEdge::Top);
        assert_eq!(state.payload().primary_edge, BarEdge::Top);

        // Primary swap to DISPLAY2 switches primary_edge to left
        state.primary_monitor = Some("DISPLAY2".to_string());
        assert_eq!(state.primary_edge(), BarEdge::Left);
        assert_eq!(state.payload().primary_edge, BarEdge::Left);
    }

    #[test]
    fn widgets_enabled_defaults_true_parses_bool_and_rejects_invalid_or_unknown() {
        assert!(DEFAULT_CONFIG_TOML.contains("[widgets]"));
        assert!(DEFAULT_CONFIG_TOML.contains("enabled = true"));

        // Omitted [widgets] and empty [widgets] both default to enabled = true.
        assert!(parse_and_validate("").expect("empty").widgets.enabled);
        assert!(
            parse_and_validate("[widgets]\n")
                .expect("empty [widgets]")
                .widgets
                .enabled
        );
        assert!(
            parse_and_validate("[widgets]\nenabled = true\n")
                .expect("explicit true")
                .widgets
                .enabled
        );
        assert!(
            !parse_and_validate("[widgets]\nenabled = false\n")
                .expect("explicit false")
                .widgets
                .enabled
        );

        // Wrong types for enabled are rejected.
        for bad_value in [
            "[widgets]\nenabled = \"false\"\n",
            "[widgets]\nenabled = \"true\"\n",
            "[widgets]\nenabled = 0\n",
            "[widgets]\nenabled = 1\n",
        ] {
            assert!(
                parse_and_validate(bad_value).is_err(),
                "expected invalid [widgets] value to be rejected: {bad_value}"
            );
        }

        // Unknown keys under [widgets] are rejected like elsewhere.
        for bad_key in [
            "[widgets]\nunknown = true\n",
            "[widgets]\nenabled = false\nposition = \"left\"\n",
        ] {
            let err = parse_and_validate(bad_key).unwrap_err();
            assert!(
                err.contains("unknown field"),
                "expected unknown field error for {bad_key}, got: {err}"
            );
        }
    }

    #[test]
    fn widgets_enabled_patch_preserves_comments_and_creates_missing_section() {
        use crate::settings::{click_edit, Ctl};

        let toggle_pure = |raw: &str| {
            let cfg = parse_and_validate(raw).expect("valid config before toggling Pure");
            let edit = click_edit(Ctl::Pure, &cfg).expect("Pure toggle produces a config edit");
            patch_setting(raw, &edit.section, edit.key, edit.value.into())
                .expect("Pure edit should patch the config")
        };
        let patched_off = toggle_pure(DEFAULT_CONFIG_TOML);
        assert_eq!(
            patched_off,
            DEFAULT_CONFIG_TOML.replacen(
                "mode = \"dashboard\"        # dashboard | zen_rail | off",
                "mode = \"off\"        # dashboard | zen_rail | off",
                1,
            )
        );
        assert!(!parse_and_validate(&patched_off).expect("valid").widgets.enabled);

        let patched_on = toggle_pure(&patched_off);
        assert_eq!(patched_on, DEFAULT_CONFIG_TOML);
        assert!(parse_and_validate(&patched_on).expect("valid").widgets.enabled);

        // Existing user config without [widgets] gets the section added while keeping comments.
        let without_widgets = "# My custom comment\n[appearance]\nmode = \"light\" # keep me\n";
        let added = toggle_pure(without_widgets);
        assert!(added.contains("# My custom comment"));
        assert!(added.contains("# keep me"));
        assert!(added.contains("[widgets]"));
        let parsed = parse_and_validate(&added).expect("patched config should validate");
        assert!(!parsed.widgets.enabled);
        assert_eq!(parsed.appearance.mode, ColorMode::Light);
    }

    #[test]
    fn broken_config_at_startup_or_reload_does_not_flip_widgets_enabled() {
        // Broken config at startup keeps default (true) and records an error.
        let mut startup_state = ConfigState::new();
        assert!(!load_startup_toml(&mut startup_state, None));
        assert!(startup_state.current.widgets.enabled);
        assert!(startup_state.error.is_some());

        for broken in [
            "[widgets]\nenabled = fals\n",
            "[widgets]\nenabled = false\nunknown_key = 1\n",
            "[widgets]\nenabled = false\n[bar]\nheight = 999\n",
        ] {
            let mut st = ConfigState::new();
            assert!(!load_startup_toml(&mut st, Some(broken)));
            assert!(
                st.current.widgets.enabled,
                "broken startup config must not flip widgets.enabled: {broken}"
            );
            assert!(st.error.is_some());
        }

        // Valid startup with widgets disabled -> broken reloads must keep false.
        let mut state = ConfigState::new();
        assert!(load_startup_toml(
            &mut state,
            Some("[widgets]\nenabled = false\n")
        ));
        assert!(!state.current.widgets.enabled);
        assert!(state.error.is_none());

        for broken_reload in [
            "[widgets\nenabled = true",
            "[widgets]\nenabled = \"yes\"\n",
            "[widgets]\nenabled = true\nunknown = 1\n",
            "[widgets]\nenabled = true\n[bar]\nheight = 999\n",
        ] {
            assert!(state.apply_toml(broken_reload).is_err());
            assert!(
                !state.current.widgets.enabled,
                "broken reload must not flip widgets.enabled from false to true: {broken_reload}"
            );
            assert!(state.error.is_some());
        }

        // Valid reload flipping to true clears error, and subsequent broken reload keeps true.
        assert_eq!(state.apply_toml("[widgets]\nenabled = true\n"), Ok(false));
        assert!(state.current.widgets.enabled);
        assert!(state.error.is_none());

        assert!(state
            .apply_toml("[widgets]\nenabled = false\n[bar]\nheight = 5\n")
            .is_err());
        assert!(state.current.widgets.enabled);
        assert!(state.error.is_some());
    }

    #[test]
    fn widgets_locked_and_positions_parse_validate_and_reject_invalid() {
        assert!(!DEFAULT_CONFIG_TOML.contains("locked ="));

        // Defaults include only the four clean Canvas cards, with no saved positions.
        let empty = parse_and_validate("").expect("empty config");
        assert!(!empty.widgets.locked);
        for key in [
            "clock",
            "now_playing",
            "system",
            "batteries",
            "pomodoro",
            "notes",
            "weather",
        ] {
            let enabled = matches!(key, "system" | "batteries" | "notes" | "weather");
            assert_eq!(empty.widgets.is_widget_enabled(key), enabled);
            assert_eq!(empty.widgets.is_widget_active(key), enabled);
            assert!(empty.widgets.position(key).is_none());
        }

        let valid = parse_and_validate(
            r#"
            [widgets]
            enabled = true
            locked = true

            [widgets.clock]
            monitor = "DISPLAY1"
            x = 824
            y = 120

            [widgets.now_playing]
            enabled = false
            monitor = "DISPLAY2"
            x = 0
            y = 272

            [widgets.system]
            enabled = false

            [widgets.batteries]
            enabled = true
            monitor = "DISPLAY1"
            x = 1136
            y = 300
            "#,
        )
        .expect("valid widget positions should parse");
        assert!(valid.widgets.locked);
        assert!(valid.widgets.clock.enabled);
        assert_eq!(
            valid.widgets.clock.position(),
            Some(WidgetPosition {
                monitor: "DISPLAY1".to_string(),
                x: 824,
                y: 120,
            })
        );
        assert!(!valid.widgets.now_playing.enabled);
        assert!(!valid.widgets.is_widget_active("now_playing"));
        assert_eq!(
            valid.widgets.now_playing.position(),
            Some(WidgetPosition {
                monitor: "DISPLAY2".to_string(),
                x: 0,
                y: 272,
            })
        );
        assert!(!valid.widgets.system.enabled);
        assert!(valid.widgets.system.position().is_none());
        assert!(valid.widgets.batteries.enabled);
        assert_eq!(
            valid.widgets.batteries.position(),
            Some(WidgetPosition {
                monitor: "DISPLAY1".to_string(),
                x: 1136,
                y: 300,
            })
        );

        // Invalid values and partial / unknown tables must be rejected.
        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in [
            "[widgets]\nlocked = \"true\"\n",
            "[widgets]\nlocked = 1\n",
            "[widgets.clock]\nenabled = \"false\"\n",
            "[widgets.system]\nenabled = 0\n",
            "[widgets.batteries]\nenabled = true\nmonitor = \"DISPLAY1\"\nx = 100\n",
            "[widgets.clock]\nmonitor = \"DISPLAY1\"\nx = 100\n",
            "[widgets.clock]\nmonitor = \"\"\nx = 10\ny = 20\n",
            "[widgets.clock]\nmonitor = \" DISPLAY1\"\nx = 10\ny = 20\n",
            "[widgets.clock]\nmonitor = \"\\\\\\\\.\\\\DISPLAY1\"\nx = 10\ny = 20\n",
            "[widgets.clock]\nmonitor = \"DISPLAY1\"\nx = -1\ny = 20\n",
            "[widgets.clock]\nmonitor = \"DISPLAY1\"\nx = 10\ny = -5\n",
            "[widgets.clock]\nmonitor = \"DISPLAY1\"\nx = 10.5\ny = 20\n",
            "[widgets.clock]\nmonitor = \"DISPLAY1\"\nx = 99999\ny = 20\n",
            "[widgets.clock]\nmonitor = \"DISPLAY1\"\nx = 10\ny = 20\nextra = 1\n",
            "[widgets.now_playing]\nmonitor = \"DISPLAY1\"\nx = \"10\"\ny = 20\n",
            "[widgets.unknown_widget]\nmonitor = \"DISPLAY1\"\nx = 10\ny = 20\n",
            "[widgets.unknown_widget]\nenabled = false\n",
        ] {
            assert!(
                parse_and_validate(bad).is_err(),
                "expected invalid widget config to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn broken_config_preserves_saved_widget_positions() {
        let mut state = ConfigState::new();
        assert!(state
            .apply_toml(
                r#"
                [widgets]
                locked = false
                [widgets.clock]
                monitor = "DISPLAY1"
                x = 400
                y = 120
                "#,
            )
            .is_ok());

        // Broken reload must keep saved position and record error.
        assert!(state
            .apply_toml(
                r#"
                [widgets.clock]
                monitor = "DISPLAY2"
                x = -50
                y = 10
                "#,
            )
            .is_err());
        assert_eq!(
            state.current.widgets.clock.position(),
            Some(WidgetPosition {
                monitor: "DISPLAY1".to_string(),
                x: 400,
                y: 120,
            })
        );
        assert!(state.error.is_some());
    }

    #[test]
    fn patch_widget_position_preserves_comments_and_formatting_and_handles_missing_sections() {
        let pos1 = WidgetPosition {
            monitor: "DISPLAY1".to_string(),
            x: 824,
            y: 120,
        };
        let patched = patch_widget_position_toml(DEFAULT_CONFIG_TOML, "clock", &pos1, None)
            .expect("patching clock position into default config should succeed");
        assert!(patched.contains("# Margin configuration"));
        assert!(patched.contains("# dashboard | zen_rail | off"));
        assert!(patched.contains("[widgets.clock]"));
        let parsed = parse_and_validate(&patched).expect("patched default config valid");
        assert_eq!(parsed.widgets.clock.position(), Some(pos1.clone()));
        assert!(!parsed.widgets.clock.enabled);
        assert!(parsed.widgets.now_playing.position().is_none());

        // Updating an existing [widgets.clock] keeps inline comments on every key.
        let with_comments = "# Header\n[widgets.clock]\nmonitor = \"DISPLAY1\" # main screen\nx = 10 # left\ny = 20 # top\n";
        let pos2 = WidgetPosition {
            monitor: "DISPLAY2".to_string(),
            x: 500,
            y: 300,
        };
        let updated = patch_widget_position_toml(with_comments, "clock", &pos2, None)
            .expect("updating existing clock section should succeed");
        assert!(updated.contains("# Header"));
        assert!(updated.contains("# main screen"));
        assert!(updated.contains("# left"));
        assert!(updated.contains("# top"));
        let parsed2 = parse_and_validate(&updated).expect("updated config valid");
        assert_eq!(parsed2.widgets.clock.position(), Some(pos2));

        // Patching widgets.locked into a file that only had [widgets.clock] must emit [widgets].
        let locked_added = patch_toml_value(&updated, "widgets", "locked", true)
            .expect("adding locked to implicit [widgets] should succeed");
        let parsed3 = parse_and_validate(&locked_added).expect("locked config valid");
        assert!(parsed3.widgets.locked);
        assert_eq!(
            parsed3.widgets.clock.position(),
            Some(WidgetPosition {
                monitor: "DISPLAY2".to_string(),
                x: 500,
                y: 300,
            })
        );

        // Missing [widgets] section entirely creates [widgets.now_playing] cleanly.
        let minimal = "# user file\n[appearance]\nmode = \"light\"\n";
        let np_pos = WidgetPosition {
            monitor: "DISPLAY1".to_string(),
            x: 16,
            y: 280,
        };
        let with_np = patch_widget_position_toml(minimal, "now_playing", &np_pos, None)
            .expect("adding now_playing to minimal config should succeed");
        assert!(with_np.contains("# user file"));
        assert!(with_np.contains("[widgets.now_playing]"));
        let parsed_np = parse_and_validate(&with_np).expect("valid");
        assert_eq!(parsed_np.widgets.now_playing.position(), Some(np_pos));
    }

    #[test]
    fn saving_widget_position_preserves_enabled_and_toggling_enabled_preserves_position() {
        let initial = "# Header\n[widgets]\nenabled = true\n\n[widgets.system]\nenabled = false # hidden\n";
        let pos = WidgetPosition {
            monitor: "DISPLAY1".to_string(),
            x: 1136,
            y: 120,
        };
        let with_pos = patch_widget_position_toml(initial, "system", &pos, None)
            .expect("saving position must preserve enabled");
        assert!(with_pos.contains("# hidden"));
        let parsed = parse_and_validate(&with_pos).expect("valid");
        assert!(!parsed.widgets.system.enabled);
        assert_eq!(parsed.widgets.system.position(), Some(pos.clone()));

        // Now toggle enabled back to true -> must preserve saved position and comments.
        let re_enabled = patch_toml_value(&with_pos, "widgets.system", "enabled", true)
            .expect("toggling enabled must preserve position");
        assert!(re_enabled.contains("# hidden"));
        let parsed2 = parse_and_validate(&re_enabled).expect("valid");
        assert!(parsed2.widgets.system.enabled);
        assert_eq!(parsed2.widgets.system.position(), Some(pos.clone()));

        // Works for inline table too.
        let inline = "[widgets]\nbatteries = { monitor = \"DISPLAY1\", x = 1136, y = 264 }\n";
        let toggled_inline = patch_toml_value(inline, "widgets.batteries", "enabled", false)
            .expect("toggling enabled on inline table should succeed");
        let parsed_inline = parse_and_validate(&toggled_inline).expect("valid");
        assert!(!parsed_inline.widgets.batteries.enabled);
        assert_eq!(
            parsed_inline.widgets.batteries.position(),
            Some(WidgetPosition {
                monitor: "DISPLAY1".to_string(),
                x: 1136,
                y: 264,
            })
        );

        // Master switch off disables is_widget_active while keeping per-widget enabled intact.
        let master_off = patch_toml_value(&re_enabled, "widgets", "enabled", false)
            .expect("disabling master switch should succeed");
        let parsed_off = parse_and_validate(&master_off).expect("valid");
        assert!(!parsed_off.widgets.enabled);
        assert!(parsed_off.widgets.system.enabled);
        assert!(!parsed_off.widgets.is_widget_active("system"));
        assert_eq!(parsed_off.widgets.system.position(), Some(pos));
    }

    #[test]
    fn self_reload_suppression_skips_own_write_but_allows_external_edits_and_css_changes() {
        use std::io::{Error, ErrorKind};

        let mut state = ConfigState::new();
        let now = Instant::now();
        let written = "[widgets.clock]\nmonitor = \"DISPLAY1\"\nx = 100\ny = 200\n";
        state.record_self_write(written.to_string(), now);

        let no_css: std::io::Result<String> = Err(Error::from(ErrorKind::NotFound));
        // Matching content within window and unchanged CSS -> suppressed.
        assert!(state.should_suppress_self_reload(written, &no_css, now + Duration::from_millis(200)));
        // Duplicate OS notification within window -> still suppressed.
        assert!(state.should_suppress_self_reload(written, &no_css, now + Duration::from_millis(400)));
        // user.css changed -> do NOT suppress!
        assert!(!state.should_suppress_self_reload(
            written,
            &Ok(".bar { color: red; }".to_string()),
            now + Duration::from_millis(500)
        ));
        // External edit to config.toml -> do NOT suppress, and clears record.
        let external = "[widgets.clock]\nmonitor = \"DISPLAY1\"\nx = 500\ny = 200\n";
        assert!(!state.should_suppress_self_reload(
            external,
            &no_css,
            now + Duration::from_millis(600)
        ));
        // Even reverting back to old text after record was cleared will reload.
        assert!(!state.should_suppress_self_reload(
            written,
            &no_css,
            now + Duration::from_millis(700)
        ));

        // Expired window -> do NOT suppress.
        state.record_self_write(written.to_string(), now);
        assert!(!state.should_suppress_self_reload(
            written,
            &no_css,
            now + SELF_WRITE_SUPPRESS_WINDOW + Duration::from_millis(1)
        ));
    }

    #[test]
    fn pomodoro_config_defaults_validates_bounds_and_preserves_settings_on_patches() {
        let empty = parse_and_validate("").expect("empty config");
        assert!(!empty.widgets.pomodoro.enabled);
        assert_eq!(empty.widgets.pomodoro.focus_minutes, 25);
        assert_eq!(empty.widgets.pomodoro.break_minutes, 5);
        assert_eq!(empty.widgets.pomodoro.long_break_minutes, 15);
        assert!(empty.widgets.pomodoro.show_in_island);
        assert!(empty.widgets.pomodoro.position().is_none());

        // Boundary values 1 and 180 and show_in_island = false are accepted.
        let valid = parse_and_validate(
            r#"
            [widgets.pomodoro]
            enabled = true
            focus_minutes = 1
            break_minutes = 180
            long_break_minutes = 45
            show_in_island = false
            monitor = "DISPLAY1"
            x = 464
            y = 120
            "#,
        )
        .expect("valid pomodoro config");
        assert_eq!(valid.widgets.pomodoro.focus_minutes, 1);
        assert_eq!(valid.widgets.pomodoro.break_minutes, 180);
        assert_eq!(valid.widgets.pomodoro.long_break_minutes, 45);
        assert!(!valid.widgets.pomodoro.show_in_island);
        assert_eq!(
            valid.widgets.pomodoro.position(),
            Some(WidgetPosition {
                monitor: "DISPLAY1".to_string(),
                x: 464,
                y: 120,
            })
        );

        // Out-of-range durations, invalid types, partial position, and unknown keys are rejected.
        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in [
            "[widgets.pomodoro]\nfocus_minutes = 0\n",
            "[widgets.pomodoro]\nfocus_minutes = 181\n",
            "[widgets.pomodoro]\nbreak_minutes = 0\n",
            "[widgets.pomodoro]\nbreak_minutes = 181\n",
            "[widgets.pomodoro]\nlong_break_minutes = 0\n",
            "[widgets.pomodoro]\nlong_break_minutes = 181\n",
            "[widgets.pomodoro]\nfocus_minutes = -5\n",
            "[widgets.pomodoro]\nfocus_minutes = 25.5\n",
            "[widgets.pomodoro]\nfocus_minutes = \"25\"\n",
            "[widgets.pomodoro]\nshow_in_island = \"true\"\n",
            "[widgets.pomodoro]\nshow_in_island = 1\n",
            "[widgets.pomodoro]\nmonitor = \"DISPLAY1\"\nx = 464\n",
            "[widgets.pomodoro]\nrounds = 4\n",
        ] {
            assert!(
                parse_and_validate(bad).is_err(),
                "expected invalid pomodoro config to be rejected: {bad}"
            );
        }

        // Saving position and toggling enabled preserve pomodoro duration/island settings and comments.
        let initial = "# Header\n[widgets.pomodoro]\nfocus_minutes = 50 # deep work\nshow_in_island = false\n";
        let pos = WidgetPosition {
            monitor: "DISPLAY1".to_string(),
            x: 464,
            y: 120,
        };
        let with_pos = patch_widget_position_toml(initial, "pomodoro", &pos, None)
            .expect("saving pomodoro position should succeed");
        assert!(with_pos.contains("# deep work"));
        let parsed = parse_and_validate(&with_pos).expect("valid");
        assert_eq!(parsed.widgets.pomodoro.focus_minutes, 50);
        assert!(!parsed.widgets.pomodoro.show_in_island);
        assert_eq!(parsed.widgets.pomodoro.position(), Some(pos.clone()));

        let disabled = patch_toml_value(&with_pos, "widgets.pomodoro", "enabled", false)
            .expect("toggling pomodoro enabled should succeed");
        assert!(disabled.contains("# deep work"));
        let parsed2 = parse_and_validate(&disabled).expect("valid");
        assert!(!parsed2.widgets.pomodoro.enabled);
        assert!(!parsed2.widgets.is_widget_active("pomodoro"));
        assert_eq!(parsed2.widgets.pomodoro.focus_minutes, 50);
        assert!(!parsed2.widgets.pomodoro.show_in_island);
        assert_eq!(parsed2.widgets.pomodoro.position(), Some(pos));
    }

    #[test]
    fn notes_widget_config_parses_validates_and_patches() {
        let valid = parse_and_validate(
            r#"
            [widgets.notes]
            enabled = false
            monitor = "DISPLAY1"
            x = 464
            y = 298
            "#,
        )
        .expect("valid notes widget config");
        assert!(!valid.widgets.notes.enabled);
        assert!(!valid.widgets.is_widget_active("notes"));
        assert_eq!(
            valid.widgets.position("notes"),
            Some(WidgetPosition {
                monitor: "DISPLAY1".to_string(),
                x: 464,
                y: 298,
            })
        );

        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in [
            "[widgets.notes]\nenabled = \"false\"\n",
            "[widgets.notes]\nmonitor = \"DISPLAY1\"\nx = 464\n",
            "[widgets.notes]\nunknown = true\n",
        ] {
            assert!(
                parse_and_validate(bad).is_err(),
                "expected invalid notes config to be rejected: {bad}"
            );
        }

        let pos = WidgetPosition {
            monitor: "DISPLAY1".to_string(),
            x: 464,
            y: 298,
        };
        let patched = patch_widget_position_toml(DEFAULT_CONFIG_TOML, "notes", &pos, None)
            .expect("patch notes position");
        let toggled =
            patch_toml_value(&patched, "widgets.notes", "enabled", false).expect("toggle notes");
        let parsed = parse_and_validate(&toggled).expect("valid patched config");
        assert!(!parsed.widgets.notes.enabled);
        assert_eq!(parsed.widgets.notes.position(), Some(pos));
    }

    #[test]
    fn weather_widget_config_defaults_validates_and_preserves_settings_on_patches() {
        let empty = parse_and_validate("").expect("empty config");
        assert!(empty.widgets.weather.enabled);
        assert!(empty.widgets.weather.city.is_none());
        assert!(empty.widgets.weather.configured_city().is_none());
        assert_eq!(empty.widgets.weather.units, WeatherUnits::Celsius);
        assert!(empty.widgets.weather.position().is_none());
        assert!(empty.widgets.is_widget_active("weather"));

        // Default config leaves city unset so no network request happens out of the box.
        let default_cfg = parse_and_validate(DEFAULT_CONFIG_TOML).expect("default config");
        assert!(default_cfg.widgets.weather.enabled);
        assert!(default_cfg.widgets.weather.configured_city().is_none());
        assert_eq!(default_cfg.widgets.weather.units, WeatherUnits::Celsius);

        // Blank / whitespace-only city is accepted and normalized to None (no request).
        let blank_city = parse_and_validate("[widgets.weather]\ncity = \"   \"\n")
            .expect("whitespace city should parse");
        assert!(blank_city.widgets.weather.configured_city().is_none());

        // Valid city, fahrenheit units, and position.
        let valid = parse_and_validate(
            r#"
            [widgets.weather]
            enabled = true
            city = "  Ho Chi Minh City  "
            units = "fahrenheit"
            monitor = "DISPLAY1"
            x = 1136
            y = 476
            "#,
        )
        .expect("valid weather config");
        assert!(valid.widgets.weather.enabled);
        assert_eq!(
            valid.widgets.weather.configured_city(),
            Some("Ho Chi Minh City")
        );
        assert_eq!(valid.widgets.weather.units, WeatherUnits::Fahrenheit);
        assert_eq!(
            valid.widgets.position("weather"),
            Some(WidgetPosition {
                monitor: "DISPLAY1".to_string(),
                x: 1136,
                y: 476,
            })
        );

        // Invalid units, types, control chars, overly long city, partial position, unknown keys.
        let too_long_city = format!(
            "[widgets.weather]\ncity = \"{}\"\n",
            "a".repeat(MAX_WEATHER_CITY_CHARS + 1)
        );
        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in [
            "[widgets.weather]\nunits = \"kelvin\"\n",
            "[widgets.weather]\nunits = \"CELSIUS\"\n",
            "[widgets.weather]\nunits = \"C\"\n",
            "[widgets.weather]\nunits = 1\n",
            "[widgets.weather]\ncity = 123\n",
            "[widgets.weather]\ncity = \"Hanoi\\nEvil\"\n",
            "[widgets.weather]\nenabled = \"true\"\n",
            "[widgets.weather]\nmonitor = \"DISPLAY1\"\nx = 10\n",
            "[widgets.weather]\nprovider = \"other\"\n",
            too_long_city.as_str(),
        ] {
            let err = parse_and_validate(bad).expect_err(&format!(
                "expected invalid weather config to be rejected: {bad}"
            ));
            // Validation errors must never echo the city text (errors are logged).
            assert!(
                !err.contains("Hanoi") && !err.contains("Evil"),
                "error leaked city text: {err}"
            );
        }

        // Patching position and toggling enabled preserve city, units, and comments.
        let initial =
            "# Header\n[widgets.weather]\ncity = \"Ho Chi Minh City\" # home\nunits = \"celsius\"\n";
        let pos = WidgetPosition {
            monitor: "DISPLAY1".to_string(),
            x: 1136,
            y: 476,
        };
        let with_pos = patch_widget_position_toml(initial, "weather", &pos, None)
            .expect("saving weather position should succeed");
        assert!(with_pos.contains("# home"));
        let parsed = parse_and_validate(&with_pos).expect("valid");
        assert_eq!(
            parsed.widgets.weather.configured_city(),
            Some("Ho Chi Minh City")
        );
        assert_eq!(parsed.widgets.weather.units, WeatherUnits::Celsius);
        assert_eq!(parsed.widgets.weather.position(), Some(pos.clone()));

        let disabled = patch_toml_value(&with_pos, "widgets.weather", "enabled", false)
            .expect("toggling weather enabled should succeed");
        assert!(disabled.contains("# home"));
        let parsed2 = parse_and_validate(&disabled).expect("valid");
        assert!(!parsed2.widgets.weather.enabled);
        assert!(!parsed2.widgets.is_widget_active("weather"));
        assert_eq!(
            parsed2.widgets.weather.configured_city(),
            Some("Ho Chi Minh City")
        );
        assert_eq!(parsed2.widgets.weather.position(), Some(pos));
    }

    #[test]
    fn patch_weather_city_if_unset_preserves_comments_and_never_overwrites_typed_or_broken_config() {
        // Default config documents one-time auto-detection and patches cleanly while keeping comments.
        assert!(DEFAULT_CONFIG_TOML.contains("Windows location"));
        assert!(DEFAULT_CONFIG_TOML.contains("BigDataCloud"));
        let patched_default = match patch_weather_city_if_unset_toml(
            DEFAULT_CONFIG_TOML,
            "Ho Chi Minh City",
        )
        .expect("default config should patch cleanly")
        {
            WeatherCityPatchOutcome::Patched(s) => s,
            other => panic!("expected Patched, got {other:?}"),
        };
        assert!(patched_default.contains("# Margin configuration"));
        assert!(patched_default.contains("Windows location"));
        let parsed_default = parse_and_validate(&patched_default).expect("patched default valid");
        assert_eq!(
            parsed_default.widgets.weather.configured_city(),
            Some("Ho Chi Minh City")
        );

        // Existing [widgets.weather] with blank city preserves inline comments and units.
        let with_blank =
            "# Header\n[widgets.weather]\ncity = \"   \" # auto\nunits = \"fahrenheit\" # F\n";
        let patched_blank = match patch_weather_city_if_unset_toml(with_blank, "Hồ Chí Minh")
            .expect("blank city should patch")
        {
            WeatherCityPatchOutcome::Patched(s) => s,
            other => panic!("expected Patched, got {other:?}"),
        };
        assert!(patched_blank.contains("# Header"));
        assert!(patched_blank.contains("# auto"));
        assert!(patched_blank.contains("# F"));
        let parsed_blank = parse_and_validate(&patched_blank).expect("patched blank valid");
        assert_eq!(
            parsed_blank.widgets.weather.configured_city(),
            Some("Hồ Chí Minh")
        );
        assert_eq!(parsed_blank.widgets.weather.units, WeatherUnits::Fahrenheit);

        // Existing [widgets.weather] without city key (and inline table) patches cleanly.
        let inline = "[widgets]\nweather = { units = \"fahrenheit\" }\n";
        let patched_inline = match patch_weather_city_if_unset_toml(inline, "Tokyo")
            .expect("inline table should patch")
        {
            WeatherCityPatchOutcome::Patched(s) => s,
            other => panic!("expected Patched, got {other:?}"),
        };
        let parsed_inline = parse_and_validate(&patched_inline).expect("patched inline valid");
        assert_eq!(parsed_inline.widgets.weather.configured_city(), Some("Tokyo"));
        assert_eq!(parsed_inline.widgets.weather.units, WeatherUnits::Fahrenheit);

        // User-typed city is NEVER overwritten.
        let typed = "[widgets.weather]\ncity = \"Paris\"\n";
        assert_eq!(
            patch_weather_city_if_unset_toml(typed, "Tokyo").expect("typed check"),
            WeatherCityPatchOutcome::AlreadyConfigured
        );

        // Disabled master switch or disabled Weather widget skips writing.
        assert_eq!(
            patch_weather_city_if_unset_toml("[widgets]\nenabled = false\n", "Tokyo")
                .expect("master off"),
            WeatherCityPatchOutcome::WidgetInactive
        );
        assert_eq!(
            patch_weather_city_if_unset_toml("[widgets.weather]\nenabled = false\n", "Tokyo")
                .expect("weather off"),
            WeatherCityPatchOutcome::WidgetInactive
        );

        // Broken config is NEVER overwritten.
        assert!(patch_weather_city_if_unset_toml("[widgets\nenabled = true", "Tokyo").is_err());
        assert!(patch_weather_city_if_unset_toml("[bar]\nheight = 999\n", "Tokyo").is_err());
        assert!(patch_weather_city_if_unset_toml("[widgets.weather]\nunknown = 1\n", "Tokyo").is_err());

        // Control chars in candidate city are rejected without leaking city text.
        let err = patch_weather_city_if_unset_toml("", "Bad\nCity").unwrap_err();
        assert!(!err.contains("Bad") && !err.contains("City"));
    }

    #[test]
    fn summon_recording_synchronizes_only_an_existing_legacy_key() {
        let legacy = "[dock]\nhotkey = \"Alt+J\" # Keep this comment\n";
        assert_eq!(parse_and_validate(legacy).unwrap().summon_hotkey(), "Alt+J");
        let updated = patch_setting(legacy, "overlay", "summon_hotkey", "Ctrl+Alt+F5".into()).unwrap();
        let config = parse_and_validate(&updated).unwrap();
        assert_eq!(config.summon_hotkey(), "Ctrl+Alt+F5");
        assert_eq!(config.dock.hotkey, "Ctrl+Alt+F5");
        assert!(updated.contains("# Keep this comment"));
        let updated = patch_setting("[dock]\nenabled = false\n", "overlay", "summon_hotkey", "Alt+J".into()).unwrap();
        assert_eq!(parse_and_validate(&updated).unwrap().summon_hotkey(), "Alt+J");
        let doc = updated.parse::<toml_edit::DocumentMut>().unwrap();
        assert!(doc["dock"].get("hotkey").is_none());
        let updated = patch_toml_value(&updated, "island", "tabs", toml_edit::Array::new()).unwrap();
        assert!(parse_and_validate(&updated).unwrap().island.tabs.is_empty());
    }

    #[test]
    fn dock_hotkey_defaults_and_parses_grave_aliases() {
        let cfg = parse_and_validate("[dock]\nenabled = true\n").unwrap();
        assert_eq!(cfg.dock.hotkey, "Alt+B");
        for alias in [
            String::from(char::from(0x60)),
            "Backtick".into(),
            "gRaVe".into(),
        ] {
            assert_eq!(parse_hotkey(&format!("Ctrl+Alt+{alias}")), Ok((3, 0xC0)));
            assert!(parse_hotkey(&alias).is_err());
        }
        let with_hotkey = patch_toml_value("", "dock", "hotkey", "Shift+Alt+Grave").unwrap();
        assert_eq!(
            parse_and_validate(&with_hotkey).unwrap().dock.hotkey,
            "Shift+Alt+Grave"
        );
        assert!(parse_and_validate("[dock]\nhotkey = 'B'")
            .unwrap_err()
            .starts_with("dock.hotkey"));
    }

    #[test]
    fn edit_hotkey_parses_modifiers_letters_digits_and_function_keys() {
        assert_eq!(parse_hotkey("Alt+E"), Ok((0x1, b'E' as u32)));
        assert_eq!(parse_hotkey(" ctrl + shift + 7 "), Ok((0x2 | 0x4, b'7' as u32)));
        assert_eq!(parse_hotkey("Win+F12"), Ok((0x8, 0x7B)));
        assert_eq!(parse_hotkey("Alt+F1"), Ok((0x1, 0x70)));
        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in ["E", "Alt", "Alt+", "Alt+EE", "Alt+E+R", "Alt+F25", "Alt+F0", "Hyper+E", ""] {
            assert!(parse_hotkey(bad).is_err(), "{bad} should be rejected");
        }
        // Default config carries the documented default and a warning about stealing the key.
        let cfg = parse_and_validate(DEFAULT_CONFIG_TOML).expect("default valid");
        assert_eq!(cfg.widgets.edit_hotkey, "Alt+E");
        assert!(DEFAULT_CONFIG_TOML.contains("no longer reaches other apps"));
        assert_eq!(WidgetsConfig::default().edit_hotkey, DEFAULT_EDIT_HOTKEY);
        assert!(parse_and_validate("[widgets]\nedit_hotkey = \"E\"\n").is_err());
        assert_eq!(
            parse_and_validate("[widgets]\nedit_hotkey = \"Ctrl+Alt+W\"\n")
                .expect("valid")
                .widgets
                .edit_hotkey,
            "Ctrl+Alt+W"
        );
    }

    #[test]
    fn card_sizes_validate_scale_steps_and_notes_limits_and_persist_with_position() {
        // Scale steps on fixed cards; free size on Notes only, within 240x160..520x440.
        let ok = parse_and_validate(
            "[widgets.clock]\nscale = 125\n[widgets.weather]\nscale = 150\n\
             [widgets.pomodoro]\nscale = 100\n[widgets.notes]\nwidth = 520\nheight = 160\n",
        )
        .expect("valid sizes");
        assert_eq!(ok.widgets.card_size("clock"), Some(CardSize::Scale(125)));
        assert_eq!(ok.widgets.card_size("weather"), Some(CardSize::Scale(150)));
        assert_eq!(ok.widgets.card_size("pomodoro"), Some(CardSize::Scale(100)));
        assert_eq!(
            ok.widgets.card_size("notes"),
            Some(CardSize::Free { width: 520, height: 160 })
        );
        assert_eq!(ok.widgets.card_size("system"), None);
        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in [
            "[widgets.clock]\nscale = 110\n",
            "[widgets.weather]\nscale = 200\n",
            "[widgets.notes]\nscale = 125\n",
            "[widgets.notes]\nwidth = 239\nheight = 200\n",
            "[widgets.notes]\nwidth = 300\nheight = 441\n",
            "[widgets.notes]\nwidth = 300\n",
            "[widgets.system]\nwidth = 300\nheight = 200\n",
        ] {
            assert!(parse_and_validate(bad).is_err(), "{bad:?} should be rejected");
        }

        // Saving a resize writes position and size in one edit and keeps comments.
        let initial = "# keep\n[widgets.notes]\nenabled = true # mine\n";
        let pos = WidgetPosition {
            monitor: "DISPLAY1".to_string(),
            x: 16,
            y: 24,
        };
        let notes = patch_widget_position_toml(
            initial,
            "notes",
            &pos,
            Some(CardSize::Free { width: 360, height: 280 }),
        )
        .expect("notes layout saves");
        assert!(notes.contains("# keep") && notes.contains("# mine"));
        let parsed = parse_and_validate(&notes).expect("valid");
        assert_eq!(parsed.widgets.notes.position(), Some(pos.clone()));
        assert_eq!(
            parsed.widgets.card_size("notes"),
            Some(CardSize::Free { width: 360, height: 280 })
        );

        let clock = patch_widget_position_toml(&notes, "clock", &pos, Some(CardSize::Scale(150)))
            .expect("clock layout saves");
        let parsed = parse_and_validate(&clock).expect("valid");
        assert_eq!(parsed.widgets.card_size("clock"), Some(CardSize::Scale(150)));
        // A move without size keeps the saved size.
        let moved = WidgetPosition { x: 40, ..pos };
        let clock2 = patch_widget_position_toml(&clock, "clock", &moved, None).expect("move saves");
        let parsed = parse_and_validate(&clock2).expect("valid");
        assert_eq!(parsed.widgets.card_size("clock"), Some(CardSize::Scale(150)));
        assert_eq!(parsed.widgets.clock.position(), Some(moved));

        // Out-of-range sizes are never written.
        assert!(patch_widget_position_toml(initial, "notes", &parsed.widgets.clock.position().unwrap(), Some(CardSize::Free { width: 600, height: 280 })).is_err());

        // set_card_size mirrors what was saved, switching kinds cleanly.
        let mut w = WidgetsConfig::default();
        w.set_card_size("notes", CardSize::Free { width: 300, height: 200 });
        w.set_card_size("pomodoro", CardSize::Scale(125));
        assert_eq!(w.card_size("notes"), Some(CardSize::Free { width: 300, height: 200 }));
        assert_eq!(w.card_size("pomodoro"), Some(CardSize::Scale(125)));
    }

    #[test]
    fn desktop_mode_migration_preserves_precedence_and_rail_state() {
        for (raw, expected) in [
            ("", DesktopMode::Dashboard),
            ("[widgets]\nlayout_mode = 'canvas'\n", DesktopMode::Dashboard),
            ("[widgets]\nlayout_mode = 'zen_rail'\n", DesktopMode::ZenRail),
            ("[widgets]\nenabled = false\nlayout_mode = 'zen_rail'\n", DesktopMode::Off),
            ("[widgets.dashboard]\nenabled = false\n", DesktopMode::Dashboard),
            ("[widgets]\nmode = 'dashboard'\nenabled = false\nlayout_mode = 'zen_rail'\n", DesktopMode::Dashboard),
        ] {
            assert_eq!(parse_and_validate(raw).unwrap().widgets.mode, expected);
        }
        let legacy = "# keep header\n[widgets]\nlayout_mode = 'zen_rail' # old\n[widgets.rail]\nclock = true\n[widgets.system]\nenabled = false\n[widgets.weather]\ncity = 'Hanoi' # keep city\n";
        let (config, removed) = parse_and_validate_with_warnings(legacy).unwrap();
        assert_eq!(config.widgets.dashboard.sections, DashboardSections::default());
        assert!(!config.widgets.rail.system);
        assert!(removed.contains(&"widgets.rail.clock"));
        let updated = canonicalize_desktop_config(legacy).unwrap();
        assert!(updated.contains("# keep header"));
        assert!(updated.contains("# keep city"));
        assert!(!updated.contains("layout_mode"));
        assert!(!updated.contains("clock = true"));
        assert_eq!(parse_and_validate(&updated).unwrap().widgets.rail, config.widgets.rail);
        assert_eq!(canonicalize_desktop_config(&updated).unwrap(), updated);
    }

    #[test]
    fn invalid_desktop_mode_uses_dashboard_and_keeps_other_runtime_settings() {
        let mut state = ConfigState::new();
        state.apply_toml("[widgets]\nmode = 'off'\n").unwrap();
        let raw = "[widgets]\nmode = 'typo'\n[bar]\nheight = 40\n";
        assert!(parse_and_validate(raw).is_err());
        state.apply_toml(raw).unwrap();
        assert_eq!(state.current.widgets.mode, DesktopMode::Dashboard);
        assert_eq!(state.current.bar.height, 40);
        assert!(state.error.as_ref().is_some_and(|message| message.contains("widgets.mode")));
        state.apply_toml("[widgets]\nmode = 'zen_rail'\n").unwrap();
        assert_eq!(state.current.widgets.mode, DesktopMode::ZenRail);
        assert!(state.error.is_none());
    }

    #[test]
    fn layout_mode_rail_and_launcher_parse_validate_and_round_trip() {
        let cfg = parse_and_validate(DEFAULT_CONFIG_TOML).expect("default valid");
        assert_eq!(cfg.widgets.layout_mode, LayoutMode::Canvas);
        assert_eq!(cfg.widgets.rail, RailConfig::default());
        assert_eq!(cfg.launcher.hotkey, DEFAULT_LAUNCHER_HOTKEY);
        // Older configs without the new keys still load with the same defaults.
        let old = parse_and_validate("[widgets]\nenabled = true\n").expect("old config");
        assert_eq!(old.widgets.layout_mode, LayoutMode::Canvas);
        assert_eq!(old.launcher, LauncherConfig::default());

        let zen = parse_and_validate(
            "[widgets]\nlayout_mode = \"zen_rail\"\n[widgets.rail]\nsystem = false\n[launcher]\nhotkey = \"Ctrl+Space\"\n",
        )
        .expect("zen config");
        assert_eq!(zen.widgets.layout_mode, LayoutMode::ZenRail);
        assert!(zen.widgets.rail.weather && !zen.widgets.rail.system && zen.widgets.rail.batteries);
        assert_eq!(parse_hotkey("Ctrl+Space"), Ok((0x2, 0x20)));

        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in [
            "[widgets]\nlayout_mode = \"rail\"\n",
            "[widgets]\nlayout_mode = \"ZEN_RAIL\"\n",
            "[launcher]\nhotkey = \"Space\"\n",
            "[launcher]\nhotkey = \"Alt+Spacebar\"\n",
            "[launcher]\nother = 1\n",
        ] {
            assert!(parse_and_validate(bad).is_err(), "should reject: {bad}");
        }
        let err = parse_and_validate("[launcher]\nhotkey = \"Q\"\n").unwrap_err();
        assert!(err.starts_with("launcher.hotkey"), "{err}");

        // Settings writes go through patch_toml_value; comments survive and the value round-trips.
        let patched = patch_toml_value(DEFAULT_CONFIG_TOML, "widgets", "mode", "zen_rail")
            .expect("patch layout");
        assert!(patched.contains("# dashboard | zen_rail | off"));
        let patched = patch_toml_value(&patched, "widgets.rail", "weather", false).expect("patch rail");
        let patched = patch_toml_value(&patched, "launcher", "hotkey", "Win+Space").expect("patch hk");
        let back = parse_and_validate(&patched).expect("round trip");
        assert_eq!(back.widgets.layout_mode, LayoutMode::ZenRail);
        assert!(!back.widgets.rail.weather);
        assert_eq!(back.launcher.hotkey, "Win+Space");
        assert!(patch_toml_value(&patched, "widgets", "mode", "grid").is_err());
        assert!(patch_toml_value(&patched, "launcher", "hotkey", "Space").is_err());
        // Saved card positions are untouched by switching layouts.
        let with_pos = patch_toml_value(
            "[widgets.clock]\nmonitor = \"DISPLAY1\"\nx = 40\ny = 80\n",
            "widgets",
            "layout_mode",
            "zen_rail",
        )
        .expect("patch");
        let parsed = parse_and_validate(&with_pos).expect("parse");
        assert_eq!(parsed.widgets.clock.x, Some(40));
        assert_eq!(parsed.widgets.layout_mode.as_str(), "zen_rail");
    }

    #[test]
    fn online_wallpaper_keys_default_to_local_and_validate() {
        let cfg = parse_and_validate(DEFAULT_CONFIG_TOML).expect("default valid");
        assert_eq!((cfg.wallpaper.source, cfg.wallpaper.section, cfg.wallpaper.daily),
            (WallpaperSource::Local, WallpaperSection::Daily, false));
        let c = parse_and_validate("[wallpaper]\nsource = \"wallhaven\"\nsection = \"space\"\ndaily = true\n").unwrap();
        assert_eq!((c.wallpaper.source, c.wallpaper.section, c.wallpaper.daily),
            (WallpaperSource::Wallhaven, WallpaperSection::Space, true));
        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in ["[wallpaper]\nsource = \"flickr\"\n", "[wallpaper]\nsection = \"nsfw\"\n"] {
            assert!(parse_and_validate(bad).is_err(), "{bad}");
        }
        assert_eq!(WallpaperSource::BingDaily.as_str(), "bing_daily");
    }

    #[test]
    fn dock_config_defaults_validates_and_round_trips() {
        let cfg = parse_and_validate(DEFAULT_CONFIG_TOML).expect("default valid");
        assert_eq!(cfg.dock, DockConfig::default());
        assert!(cfg.dock.enabled && cfg.dock.pinned.is_none());
        assert_eq!(cfg.dock.visibility, DockVisibility::SmartHide);
        assert_eq!(cfg.dock.monitor, DockMonitor::Primary);
        assert_eq!(cfg.wallpaper, WallpaperConfig::default());
        // Configs from before N10 load with the same defaults.
        assert_eq!(parse_and_validate("[launcher]\nhotkey = \"Alt+Space\"\n").unwrap().dock, DockConfig::default());

        let c = parse_and_validate(
            "[dock]\nenabled = false\nvisibility = \"auto_hide\"\nmonitor = \"bottom_most\"\npinned = []\n",
        )
        .expect("dock config");
        assert!(!c.dock.enabled);
        assert_eq!((c.dock.visibility, c.dock.monitor), (DockVisibility::AutoHide, DockMonitor::BottomMost));
        assert_eq!(c.dock.pinned, Some(vec![]));
        assert!(c.dock.hide_windows_taskbar && c.dock.show_launcher_button, "absent keys default to on");
        assert!(c.dock.show_power_button && !c.dock.number_hotkeys, "power button on, number keys opt-in");
        assert_eq!((c.dock.speed, c.dock.reserve_space, c.dock.current_monitor_only), (DockSpeed::Normal, false, false));
        let quick = parse_and_validate("[dock]\nspeed = \"quick\"\nreserve_space = true\n").unwrap();
        assert_eq!((quick.dock.speed.slide_ms(), quick.dock.reserve_space), (90, true));
        let keys = parse_and_validate("[dock]\nshow_power_button = false\nnumber_hotkeys = true\n").unwrap();
        assert!(!keys.dock.show_power_button && keys.dock.number_hotkeys);
        assert_eq!((c.dock.edge, c.dock.wheel_volume), (BarEdge::Bottom, false), "bottom edge, wheel off by default");
        assert_eq!((c.dock.height, c.dock.icons, c.dock.gap, c.dock.width), (52, 100, 8, DockWidth::Fit));
        let sized = parse_and_validate("[dock]\nheight = 64\nicons = 125\ngap = 16\nwidth = \"full\"\n").unwrap();
        assert_eq!((sized.dock.height, sized.dock.icons, sized.dock.gap, sized.dock.width), (64, 125, 16, DockWidth::Full));
        let side = parse_and_validate("[dock]\nedge = \"left\"\nmonitor = \"all\"\nwheel_volume = true\n").unwrap();
        assert_eq!((side.dock.edge, side.dock.monitor, side.dock.wheel_volume), (BarEdge::Left, DockMonitor::All, true));
        let secondary = parse_and_validate("[dock]\nmonitor = \"secondary\"\n[bar]\nmonitors = \"both\"\n").unwrap();
        assert_eq!(secondary.dock.monitor, DockMonitor::Secondary);
        assert_eq!(secondary.bar.monitors, BarMonitorsMode::Both);
        let off = parse_and_validate("[dock]\nhide_windows_taskbar = false\nshow_launcher_button = false\n").unwrap();
        assert!(!off.dock.hide_windows_taskbar && !off.dock.show_launcher_button);
        let p = patch_toml_value(DEFAULT_CONFIG_TOML, "dock", "hide_windows_taskbar", false).expect("patch");
        assert!(!parse_and_validate(&p).unwrap().dock.hide_windows_taskbar);
        let parsed = parse_and_validate("[appearance]\nglass_clarity = 140\n")
            .expect("out-of-range glass_clarity should clamp");
        assert_eq!(parsed.appearance.glass_clarity, 100);

        let parsed_zero = parse_and_validate("[appearance]\nglass_clarity = 0\n")
            .expect("zero glass_clarity should parse");
        assert_eq!(parsed_zero.appearance.glass_clarity, 0);

        for bad in [
            "[dock]\nvisibility = \"smart\"\n",
            "[dock]\nmonitor = \"anywhere\"\n",
            "[dock]\nwidth = \"wide\"\n",
            "[dock]\nheight = 31\n",
            "[dock]\nheight = 73\n",
            "[dock]\nicons = 99\n",
            "[dock]\nicons = 151\n",
            "[dock]\ngap = 25\n",
            "[dock]\npinned = [\"\"]\n",
            "[dock]\npinned = [\"a\\tb\"]\n",
            "[dock]\nother = 1\n",
        ] {
            assert!(parse_and_validate(bad).is_err(), "should reject: {bad}");
        }
        let many = format!("[dock]\npinned = [{}]\n", vec!["\"x\""; MAX_DOCK_PINNED + 1].join(","));
        assert!(parse_and_validate(&many).is_err());

        let p = patch_toml_value(DEFAULT_CONFIG_TOML, "dock", "visibility", "always_show").expect("patch");
        let p = patch_toml_value(&p, "dock", "monitor", "bottom_most").expect("patch");
        let p = patch_toml_value(&p, "dock", "height", 60).expect("patch height");
        let p = patch_toml_value(&p, "dock", "icons", 125).expect("patch icons");
        let p = patch_toml_value(&p, "dock", "gap", 0).expect("patch gap");
        let p = patch_toml_value(&p, "dock", "width", "full").expect("patch width");
        let list: toml_edit::Array = ["Firefox", "Tiếng Việt"].into_iter().collect();
        let p = patch_toml_value(&p, "dock", "pinned", list).expect("patch list");
        assert!(p.contains("# always_show | smart_hide | auto_hide"));
        let back = parse_and_validate(&p).expect("round trip");
        assert_eq!(back.dock.visibility, DockVisibility::AlwaysShow);
        assert_eq!(back.dock.monitor, DockMonitor::BottomMost);
        assert_eq!((back.dock.height, back.dock.icons, back.dock.gap, back.dock.width), (60, 125, 0, DockWidth::Full));
        assert_eq!(back.dock.pinned, Some(vec!["Firefox".to_string(), "Tiếng Việt".to_string()]));
    }

    #[test]
    fn rail_chip_activity_follows_layout_chip_and_widget_switches() {
        let mut w = WidgetsConfig::default();
        assert!(w.cards_shown());
        assert!(!w.rail_chip_active("weather"), "dashboard shows no chips");
        w.mode = DesktopMode::ZenRail;
        w.layout_mode = LayoutMode::ZenRail;
        assert!(!w.cards_shown());
        for key in ["weather", "system", "batteries"] {
            assert!(w.rail_chip_active(key));
        }
        assert!(!w.rail_chip_active("clock"));
        w.rail.system = false;
        assert!(!w.rail_chip_active("system"));
        w.rail.weather = false;
        assert!(!w.rail_chip_active("weather"));
        w.mode = DesktopMode::Off;
        w.enabled = false;
        assert!(!w.rail_chip_active("batteries"));
        assert!(!w.cards_shown());
        assert!(!w.audio_visualizer_active());
    }

    #[test]
    fn off_mode_disables_desktop_surfaces_and_preserves_saved_settings_on_restore() {
        let raw = r#"
[widgets]
mode = "dashboard"
audio_visualizer = true
[widgets.dashboard]
default_tab = "focus"
[widgets.dashboard.placement]
width = 700
height = 420
[widgets.dashboard.placement.position]
monitor = "DISPLAY2"
x = 40
y = 24
[widgets.dashboard.sections]
clock = false
notes = true
"#;
        let off_toml = patch_toml_value(raw, "widgets", "mode", "off").unwrap();
        let off = parse_and_validate(&off_toml).unwrap();
        assert_eq!(off.widgets.mode, DesktopMode::Off);
        assert!(!off.widgets.cards_shown());
        assert!(!off.widgets.audio_visualizer_active());
        assert!(!off.widgets.rail_chip_active("weather"));
        assert!(!off.widgets.rail_chip_active("system"));
        assert!(!off.widgets.rail_chip_active("batteries"));

        let restored_toml = patch_toml_value(&off_toml, "widgets", "mode", "dashboard").unwrap();
        let restored = parse_and_validate(&restored_toml).unwrap();
        assert_eq!(restored.widgets.mode, DesktopMode::Dashboard);
        assert!(restored.widgets.cards_shown());
        assert!(restored.widgets.audio_visualizer_active());
        assert_eq!(restored.widgets.dashboard.default_tab, DashboardTab::Focus);
        assert!(!restored.widgets.dashboard.sections.clock);
        assert!(restored.widgets.dashboard.sections.notes);
        let p = restored.widgets.dashboard.placement.unwrap();
        assert_eq!((p.position.monitor.as_str(), p.position.x, p.position.y, p.width, p.height), ("DISPLAY2", 40, 24, 700, 420));
    }

    #[test]
    fn desktop_migration_and_settings_write_preserve_all_wallpaper_configs() {
        let legacy = r#"
# user header comment
[widgets]
enabled = true
layout_mode = "canvas"

[wallpaper]
mode = "ink_shader"
shader_preset = "topographic"

[wallpaper_displays.DISPLAY1]
mode = "static"
source = "wallhaven"
section = "calm"
daily = true

[wallpaper_displays.DISPLAY2]
mode = "video"
video_path = "C:\\Videos\\loop.mp4"
fps_cap = 30
"#;
        let parsed = parse_and_validate(legacy).unwrap();
        assert_eq!(parsed.widgets.mode, DesktopMode::Dashboard);
        assert_eq!(parsed.wallpaper.mode, WallpaperMode::InkShader);
        assert_eq!(parsed.wallpaper.shader_preset, WallpaperPreset::Topographic);
        assert_eq!(parsed.wallpaper_for("DISPLAY1").source, WallpaperSource::Wallhaven);
        assert_eq!(parsed.wallpaper_for("DISPLAY2").mode, WallpaperMode::Video);

        let migrated = canonicalize_desktop_config(legacy).unwrap();
        assert!(migrated.contains("# user header comment"));
        let after = parse_and_validate(&migrated).unwrap();
        assert_eq!(after.wallpaper, parsed.wallpaper);
        assert_eq!(after.wallpaper_displays, parsed.wallpaper_displays);
    }
}
