use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use notify::{Config as NotifyConfig, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::{appbar, island, logger, theme, tray};

pub const DEFAULT_CONFIG_TOML: &str = r##"# Margin configuration
# Changes to this file are hot-reloaded automatically.

[general]
theme = "cozy"            # cozy | glass
autostart = false         # start Margin when you sign in to Windows

[theme.cozy]
surface = "#FAF5EB"
ink = "#2B241D"
accent = "#E2A03F"
border_width = 2          # px, 0..6
shadow_offset = 3         # px, 0..8
font_family = "Playpen Sans"

[theme.glass]             # light-on-dark palette
surface = "#202020"
ink = "#F5F5F5"
accent = "#0A84FF"

[backdrop]                # applies to whichever theme is active
preset = "paper"          # paper | frosted | mist | smoke | clear
# Presets own their color scheme (tint, ink, border, shadow, halo):
#   paper   : effect = "none",    opacity = 1.00, theme colors as-is
#   frosted : effect = "acrylic", opacity = 0.72, tint = "#F5F5F7", ink = "#1D1D1F" (light glass)
#   mist    : effect = "blur",    opacity = 0.58, tint = "#FFFFFF", ink = "auto"    (airy light blur)
#   smoke   : effect = "acrylic", opacity = 0.72, tint = "#1C1C1E", ink = "#F5F5F7" (dark smoked glass)
#   clear   : effect = "none",    opacity = 0.00, ink = "auto"                      (wallpaper-adaptive + halo)
# Any key below overrides the preset. Leave them out to use the preset values.
# effect  = "acrylic"     # none | blur | acrylic (bar only; none + opacity < 1 = plain see-through)
# opacity = 0.72          # 0.0..1.0, alpha of the backdrop surface color
# tint    = "auto"        # auto (= theme surface) | "#RRGGBB"
# ink     = "auto"        # auto (= wallpaper-adaptive + halo) | "#RRGGBB" (derives ink-muted at 65% alpha)
# border  = "auto"        # auto | none | "#RRGGBBAA" (auto = theme default)

[bar]
edge = "top"              # top | bottom | left | right
height = 38               # logical px, 24..64 (bar thickness; width when edge is left/right)
modules_left = ["active_window"]
modules_center = []
modules_right = ["clock"]

[modules.clock]
format = "%H:%M"          # tokens: %H %M %S %d %m %Y %a %b %%
"##;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeKind {
    Cozy,
    Glass,
}

impl Default for ThemeKind {
    fn default() -> Self {
        Self::Cozy
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackdropPreset {
    #[default]
    Paper,
    Frosted,
    Mist,
    Smoke,
    Clear,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackdropEffect {
    #[default]
    None,
    Blur,
    Acrylic,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BackdropConfig {
    pub preset: BackdropPreset,
    pub effect: Option<BackdropEffect>,
    pub opacity: Option<f64>,
    pub tint: Option<String>,
    pub ink: Option<String>,
    pub border: Option<String>,
}

impl Default for BackdropConfig {
    fn default() -> Self {
        Self {
            preset: BackdropPreset::Paper,
            effect: None,
            opacity: None,
            tint: None,
            ink: None,
            border: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        let bytes = hex.as_bytes();
        if bytes.len() < 7 || bytes[0] != b'#' {
            return None;
        }
        let r = u8::from_str_radix(&hex[1..3], 16).ok()?;
        let g = u8::from_str_radix(&hex[3..5], 16).ok()?;
        let b = u8::from_str_radix(&hex[5..7], 16).ok()?;
        Some(Self { r, g, b })
    }

    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

pub const COZY_PILL_MIN_ALPHA: f64 = 0.85;
pub const PILL_BEHIND_GRAY: Rgb = Rgb::new(0x80, 0x80, 0x80);

static GLASS_EFFECT_NONE_WARNED: AtomicBool = AtomicBool::new(false);

pub fn composite(tint: Rgb, alpha: f64, behind: Rgb) -> Rgb {
    let a = alpha.clamp(0.0, 1.0);
    let mix = |f: u8, b: u8| -> u8 {
        ((f as f64 * a) + (b as f64 * (1.0 - a)))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Rgb::new(
        mix(tint.r, behind.r),
        mix(tint.g, behind.g),
        mix(tint.b, behind.b),
    )
}

fn srgb_to_linear(channel: u8) -> f64 {
    let v = channel as f64 / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub fn relative_luminance(rgb: Rgb) -> f64 {
    0.2126 * srgb_to_linear(rgb.r)
        + 0.7152 * srgb_to_linear(rgb.g)
        + 0.0722 * srgb_to_linear(rgb.b)
}

pub fn contrast(l1: f64, l2: f64) -> f64 {
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

pub fn pick_ink(surface: Rgb) -> AutoInk {
    let l_surface = relative_luminance(surface);
    let l_dark = relative_luminance(Rgb::new(0x1D, 0x1D, 0x1F));
    let l_light = relative_luminance(Rgb::new(0xFF, 0xFF, 0xFF));
    if contrast(l_dark, l_surface) >= contrast(l_light, l_surface) {
        AutoInk::Dark
    } else {
        AutoInk::Light
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AutoInk {
    Dark,
    #[default]
    Light,
}

impl AutoInk {
    pub const DARK_INK: &'static str = "#1D1D1F";
    pub const LIGHT_INK: &'static str = "#FFFFFF";
    pub const LIGHT_HALO: &'static str = "0 0 6px #FFFFFFB3";
    pub const DARK_HALO: &'static str = "0 1px 3px #000000B3, 0 0 8px #00000066";

    pub fn ink(self) -> &'static str {
        match self {
            Self::Dark => Self::DARK_INK,
            Self::Light => Self::LIGHT_INK,
        }
    }

    pub fn ink_muted(self) -> String {
        format!("{}A6", self.ink())
    }

    pub fn text_halo(self) -> &'static str {
        match self {
            Self::Dark => Self::LIGHT_HALO,
            Self::Light => Self::DARK_HALO,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AutoInkResolution {
    pub bar_surface: Rgb,
    pub bar_luminance: f64,
    pub bar_ink: AutoInk,
    pub pill_surface: Rgb,
    pub pill_luminance: f64,
    pub pill_ink: AutoInk,
}

impl AutoInkResolution {
    pub fn log_line(&self) -> String {
        format!(
            "auto ink: bar surface={} L={:.2} -> {}; pill surface={} L={:.2} -> {}",
            self.bar_surface.to_hex(),
            self.bar_luminance,
            self.bar_ink.ink(),
            self.pill_surface.to_hex(),
            self.pill_luminance,
            self.pill_ink.ink(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolvedBackdrop {
    pub preset: BackdropPreset,
    pub effect: BackdropEffect,
    pub opacity: f64,
    pub pill_opacity: f64,
    pub tint: String,
    pub pill_tint: String,
    pub bar_ink: String,
    pub bar_ink_muted: String,
    pub bar_halo: String,
    pub pill_ink: String,
    pub pill_ink_muted: String,
    pub border: String,
    pub border_top: String,
    pub shadow_color: String,
}

impl BackdropPreset {
    pub fn defaults_for(self, theme: ThemeKind) -> ResolvedBackdrop {
        match theme {
            ThemeKind::Cozy => self.cozy_defaults(),
            ThemeKind::Glass => self.glass_defaults(),
        }
    }

    fn cozy_defaults(self) -> ResolvedBackdrop {
        match self {
            Self::Paper => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::None,
                opacity: 1.0,
                pill_opacity: 1.0,
                tint: "auto".to_string(),
                pill_tint: "auto".to_string(),
                bar_ink: "auto".to_string(),
                bar_ink_muted: "auto".to_string(),
                bar_halo: "none".to_string(),
                pill_ink: "auto".to_string(),
                pill_ink_muted: "auto".to_string(),
                border: "auto".to_string(),
                border_top: "none".to_string(),
                shadow_color: "auto".to_string(),
            },
            Self::Frosted => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Acrylic,
                opacity: 0.72,
                pill_opacity: COZY_PILL_MIN_ALPHA,
                tint: "#F5F5F7".to_string(),
                pill_tint: "#F5F5F7".to_string(),
                bar_ink: "#1D1D1F".to_string(),
                bar_ink_muted: "#1D1D1FA6".to_string(),
                bar_halo: "none".to_string(),
                pill_ink: "#1D1D1F".to_string(),
                pill_ink_muted: "#1D1D1FA6".to_string(),
                border: "#0000001A".to_string(),
                border_top: "#FFFFFF73".to_string(),
                shadow_color: "#00000026".to_string(),
            },
            Self::Mist => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Blur,
                opacity: 0.58,
                pill_opacity: COZY_PILL_MIN_ALPHA,
                tint: "#FFFFFF".to_string(),
                pill_tint: "#FFFFFF".to_string(),
                bar_ink: "auto".to_string(),
                bar_ink_muted: "auto".to_string(),
                bar_halo: AutoInk::DARK_HALO.to_string(),
                pill_ink: "auto".to_string(),
                pill_ink_muted: "auto".to_string(),
                border: "#FFFFFF66".to_string(),
                border_top: "none".to_string(),
                shadow_color: "#0000001F".to_string(),
            },
            Self::Smoke => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Acrylic,
                opacity: 0.72,
                pill_opacity: COZY_PILL_MIN_ALPHA,
                tint: "#1C1C1E".to_string(),
                pill_tint: "#1C1C1E".to_string(),
                bar_ink: "#F5F5F7".to_string(),
                bar_ink_muted: "#F5F5F7A6".to_string(),
                bar_halo: "none".to_string(),
                pill_ink: "#F5F5F7".to_string(),
                pill_ink_muted: "#F5F5F7A6".to_string(),
                border: "#FFFFFF1F".to_string(),
                border_top: "none".to_string(),
                shadow_color: "#00000059".to_string(),
            },
            Self::Clear => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::None,
                opacity: 0.0,
                pill_opacity: COZY_PILL_MIN_ALPHA,
                tint: "auto".to_string(),
                pill_tint: "auto".to_string(),
                bar_ink: "auto".to_string(),
                bar_ink_muted: "auto".to_string(),
                bar_halo: AutoInk::DARK_HALO.to_string(),
                pill_ink: "auto".to_string(),
                pill_ink_muted: "auto".to_string(),
                border: "none".to_string(),
                border_top: "none".to_string(),
                shadow_color: "none".to_string(),
            },
        }
    }

    fn glass_defaults(self) -> ResolvedBackdrop {
        match self {
            Self::Paper => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Acrylic,
                opacity: 0.60,
                pill_opacity: 0.60,
                tint: "#FAF5EB".to_string(),
                pill_tint: "#FAF5EB".to_string(),
                bar_ink: "#1D1D1F".to_string(),
                bar_ink_muted: "#1D1D1FA6".to_string(),
                bar_halo: "none".to_string(),
                pill_ink: "#1D1D1F".to_string(),
                pill_ink_muted: "#1D1D1FA6".to_string(),
                border: "#FFFFFF99".to_string(),
                border_top: "none".to_string(),
                shadow_color: "none".to_string(),
            },
            Self::Frosted => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Acrylic,
                opacity: 0.55,
                pill_opacity: 0.55,
                tint: "#F5F5F7".to_string(),
                pill_tint: "#F5F5F7".to_string(),
                bar_ink: "#1D1D1F".to_string(),
                bar_ink_muted: "#1D1D1FA6".to_string(),
                bar_halo: "none".to_string(),
                pill_ink: "#1D1D1F".to_string(),
                pill_ink_muted: "#1D1D1FA6".to_string(),
                border: "#FFFFFF8C".to_string(),
                border_top: "none".to_string(),
                shadow_color: "none".to_string(),
            },
            Self::Mist => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Blur,
                opacity: 0.55,
                pill_opacity: 0.55,
                tint: "#FFFFFF".to_string(),
                pill_tint: "#FFFFFF".to_string(),
                bar_ink: "#1D1D1F".to_string(),
                bar_ink_muted: "#1D1D1FA6".to_string(),
                bar_halo: "none".to_string(),
                pill_ink: "#1D1D1F".to_string(),
                pill_ink_muted: "#1D1D1FA6".to_string(),
                border: "#FFFFFF80".to_string(),
                border_top: "none".to_string(),
                shadow_color: "none".to_string(),
            },
            Self::Smoke => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Acrylic,
                opacity: 0.65,
                pill_opacity: 0.65,
                tint: "#1C1C1E".to_string(),
                pill_tint: "#1C1C1E".to_string(),
                bar_ink: "#F5F5F7".to_string(),
                bar_ink_muted: "#F5F5F7A6".to_string(),
                bar_halo: "none".to_string(),
                pill_ink: "#F5F5F7".to_string(),
                pill_ink_muted: "#F5F5F7A6".to_string(),
                border: "#FFFFFF2E".to_string(),
                border_top: "none".to_string(),
                shadow_color: "none".to_string(),
            },
            // Clear's bar relies on auto ink, text halo, and bar legibility chips;
            // clear's pill uses a fixed smoked tint #1C1C1E at 0.55 so white text stays readable.
            Self::Clear => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Blur,
                opacity: 0.18,
                pill_opacity: 0.55,
                tint: "#808080".to_string(),
                pill_tint: "#1C1C1E".to_string(),
                bar_ink: "auto".to_string(),
                bar_ink_muted: "auto".to_string(),
                bar_halo: AutoInk::DARK_HALO.to_string(),
                pill_ink: "auto".to_string(),
                pill_ink_muted: "auto".to_string(),
                border: "#FFFFFF40".to_string(),
                border_top: "none".to_string(),
                shadow_color: "none".to_string(),
            },
        }
    }
}

impl BackdropConfig {
    pub fn uses_auto_ink_for(&self, theme: ThemeKind) -> bool {
        match self.ink.as_deref() {
            Some("auto") => true,
            Some(_) => false,
            None => match theme {
                ThemeKind::Cozy => matches!(self.preset, BackdropPreset::Clear | BackdropPreset::Mist),
                ThemeKind::Glass => matches!(self.preset, BackdropPreset::Clear),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MarginConfig {
    pub general: GeneralConfig,
    pub theme: ThemeConfig,
    pub backdrop: BackdropConfig,
    pub bar: BarConfig,
    pub modules: ModulesConfig,
}

impl Default for MarginConfig {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            theme: ThemeConfig::default(),
            backdrop: BackdropConfig::default(),
            bar: BarConfig::default(),
            modules: ModulesConfig::default(),
        }
    }
}

impl MarginConfig {
    pub fn uses_auto_ink(&self) -> bool {
        self.backdrop.uses_auto_ink_for(self.general.theme)
    }

    pub fn resolve_backdrop(&self, wallpaper: Rgb) -> (ResolvedBackdrop, Option<AutoInkResolution>) {
        let mut resolved = self.backdrop.preset.defaults_for(self.general.theme);
        if let Some(effect) = self.backdrop.effect {
            if self.general.theme == ThemeKind::Glass && effect == BackdropEffect::None {
                if !GLASS_EFFECT_NONE_WARNED.swap(true, Ordering::SeqCst) {
                    logger::warn("glass theme requires blur; effect none ignored");
                }
            } else {
                resolved.effect = effect;
            }
        }
        if let Some(opacity) = self.backdrop.opacity {
            resolved.opacity = opacity;
        }
        if let Some(ref tint) = self.backdrop.tint {
            resolved.tint = tint.clone();
            resolved.pill_tint = tint.clone();
        }
        if let Some(ref border) = self.backdrop.border {
            resolved.border = border.clone();
        }

        resolved.pill_opacity = match self.general.theme {
            ThemeKind::Cozy => resolved.opacity.max(COZY_PILL_MIN_ALPHA),
            ThemeKind::Glass => self.backdrop.opacity.unwrap_or(resolved.pill_opacity),
        };

        let auto_info = if self.uses_auto_ink() {
            let active_theme_surface = match self.general.theme {
                ThemeKind::Cozy => self.theme.cozy.surface.as_str(),
                ThemeKind::Glass => self.theme.glass.surface.as_str(),
            };
            let surface_tint = if resolved.tint == "auto" {
                Rgb::from_hex(active_theme_surface)
            } else {
                Rgb::from_hex(&resolved.tint)
            }
            .unwrap_or_default();
            let pill_tint_rgb = if resolved.pill_tint == "auto" {
                Rgb::from_hex(active_theme_surface)
            } else {
                Rgb::from_hex(&resolved.pill_tint)
            }
            .unwrap_or_default();

            let bar_surface = composite(surface_tint, resolved.opacity, wallpaper);
            let bar_luminance = relative_luminance(bar_surface);
            let bar_ink = pick_ink(bar_surface);

            let pill_surface = composite(pill_tint_rgb, resolved.pill_opacity, PILL_BEHIND_GRAY);
            let pill_luminance = relative_luminance(pill_surface);
            let pill_ink = pick_ink(pill_surface);

            resolved.bar_ink = bar_ink.ink().to_string();
            resolved.bar_ink_muted = bar_ink.ink_muted();
            resolved.bar_halo = bar_ink.text_halo().to_string();
            resolved.pill_ink = pill_ink.ink().to_string();
            resolved.pill_ink_muted = pill_ink.ink_muted();

            Some(AutoInkResolution {
                bar_surface,
                bar_luminance,
                bar_ink,
                pill_surface,
                pill_luminance,
                pill_ink,
            })
        } else {
            if let Some(ref ink) = self.backdrop.ink {
                resolved.bar_ink = ink.clone();
                // Derive ink-muted at 65% alpha (0xA6 = 166/255 ≈ 65.1%).
                resolved.bar_ink_muted = format!("{ink}A6");
                resolved.pill_ink = ink.clone();
                resolved.pill_ink_muted = format!("{ink}A6");
            }
            None
        };

        (resolved, auto_info)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeneralConfig {
    pub theme: ThemeKind,
    pub autostart: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            theme: ThemeKind::Cozy,
            autostart: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeConfig {
    pub cozy: CozyThemeConfig,
    pub glass: GlassThemeConfig,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            cozy: CozyThemeConfig::default(),
            glass: GlassThemeConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CozyThemeConfig {
    pub surface: String,
    pub ink: String,
    pub accent: String,
    pub border_width: u32,
    pub shadow_offset: u32,
    pub font_family: String,
}

impl Default for CozyThemeConfig {
    fn default() -> Self {
        Self {
            surface: "#FAF5EB".to_string(),
            ink: "#2B241D".to_string(),
            accent: "#E2A03F".to_string(),
            border_width: 2,
            shadow_offset: 3,
            font_family: "Playpen Sans".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GlassThemeConfig {
    pub surface: String,
    pub ink: String,
    pub accent: String,
}

impl Default for GlassThemeConfig {
    fn default() -> Self {
        Self {
            surface: "#202020".to_string(),
            ink: "#F5F5F5".to_string(),
            accent: "#0A84FF".to_string(),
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BarConfig {
    pub edge: BarEdge,
    pub height: u32,
    pub modules_left: Vec<String>,
    pub modules_center: Vec<String>,
    pub modules_right: Vec<String>,
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            edge: BarEdge::Top,
            height: 38,
            modules_left: vec!["active_window".to_string()],
            modules_center: Vec::new(),
            modules_right: vec!["clock".to_string()],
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
}

impl Default for ClockConfig {
    fn default() -> Self {
        Self {
            format: "%H:%M".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigPayload {
    pub revision: u64,
    pub config: MarginConfig,
    pub backdrop: ResolvedBackdrop,
    pub user_css: String,
    pub error: Option<String>,
}

struct PendingAck {
    revision: u64,
    started_at: Instant,
    read_ms: u128,
    parse_ms: u128,
    emit_started_at: Instant,
    emit_ms: Option<u128>,
    bar_ack_ms: Option<u128>,
    island_ack_ms: Option<u128>,
}

pub struct ConfigState {
    pub current: MarginConfig,
    pub wallpaper_rgb: Option<Rgb>,
    pub last_auto_ink_log: Option<String>,
    pub user_css: String,
    pub error: Option<String>,
    pub revision: u64,
    pending_ack: Option<PendingAck>,
}

impl ConfigState {
    pub fn new() -> Self {
        Self {
            current: MarginConfig::default(),
            wallpaper_rgb: None,
            last_auto_ink_log: None,
            user_css: String::new(),
            error: None,
            revision: 1,
            pending_ack: None,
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
        let (backdrop, _) = self
            .current
            .resolve_backdrop(self.wallpaper_rgb.unwrap_or_default());
        ConfigPayload {
            revision: self.revision,
            config: self.current.clone(),
            backdrop,
            user_css: self.user_css.clone(),
            error: self.error.clone(),
        }
    }

    /// Resolves the current backdrop and returns a new auto-ink log line if it changed.
    fn take_auto_ink_log_if_changed(&mut self) -> Option<String> {
        let (_, auto_info) = self
            .current
            .resolve_backdrop(self.wallpaper_rgb.unwrap_or_default());
        match auto_info {
            Some(info) => {
                let line = info.log_line();
                if self.last_auto_ink_log.as_deref() == Some(line.as_str()) {
                    None
                } else {
                    self.last_auto_ink_log = Some(line.clone());
                    Some(line)
                }
            }
            None => {
                self.last_auto_ink_log = None;
                None
            }
        }
    }

    /// Parses and validates `raw`, updating `current` on success or keeping the last good
    /// config and recording `error` on failure. Returns `Ok(bar_changed)` on success, where
    /// `bar_changed` is true when `bar.height` or `bar.edge` changed.
    pub fn apply_toml(&mut self, raw: &str) -> Result<bool, String> {
        match parse_and_validate(raw) {
            Ok(next) => {
                let bar_changed =
                    next.bar.height != self.current.bar.height || next.bar.edge != self.current.bar.edge;
                self.current = next;
                self.error = None;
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

fn state_lock() -> &'static Mutex<ConfigState> {
    STATE.get_or_init(|| Mutex::new(ConfigState::new()))
}

pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(".margin")
}

pub fn validate_hex_color(value: &str, field: &str) -> Result<(), String> {
    let bytes = value.as_bytes();
    let valid_len = bytes.len() == 7 || bytes.len() == 9;
    if !valid_len || bytes[0] != b'#' || !bytes[1..].iter().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "invalid color for {field}: '{value}' (expected #RRGGBB or #RRGGBBAA)"
        ));
    }
    Ok(())
}

pub fn parse_and_validate(raw: &str) -> Result<MarginConfig, String> {
    let cfg: MarginConfig =
        toml::from_str(raw).map_err(|e| format!("TOML parse error: {e}"))?;

    validate_hex_color(&cfg.theme.cozy.surface, "theme.cozy.surface")?;
    validate_hex_color(&cfg.theme.cozy.ink, "theme.cozy.ink")?;
    validate_hex_color(&cfg.theme.cozy.accent, "theme.cozy.accent")?;

    if cfg.theme.cozy.border_width > 6 {
        return Err(format!(
            "theme.cozy.border_width must be in 0..=6 (got {})",
            cfg.theme.cozy.border_width
        ));
    }
    if cfg.theme.cozy.shadow_offset > 8 {
        return Err(format!(
            "theme.cozy.shadow_offset must be in 0..=8 (got {})",
            cfg.theme.cozy.shadow_offset
        ));
    }
    let font = cfg.theme.cozy.font_family.trim();
    if font.is_empty()
        || font.contains('\n')
        || font.contains('\r')
        || font.contains(';')
        || font.contains('{')
        || font.contains('}')
        || font.contains('"')
        || font.contains('\\')
    {
        return Err(format!(
            "invalid theme.cozy.font_family: '{}'",
            cfg.theme.cozy.font_family
        ));
    }

    validate_hex_color(&cfg.theme.glass.surface, "theme.glass.surface")?;
    validate_hex_color(&cfg.theme.glass.ink, "theme.glass.ink")?;
    validate_hex_color(&cfg.theme.glass.accent, "theme.glass.accent")?;

    if let Some(opacity) = cfg.backdrop.opacity {
        if !(0.0..=1.0).contains(&opacity) {
            return Err(format!(
                "backdrop.opacity must be in 0.0..=1.0 (got {opacity})"
            ));
        }
    }
    if let Some(ref tint) = cfg.backdrop.tint {
        let t = tint.as_str();
        if t != "auto" && (t.len() != 7 || validate_hex_color(t, "backdrop.tint").is_err()) {
            return Err(format!(
                "invalid backdrop.tint: '{t}' (expected auto or #RRGGBB)"
            ));
        }
    }
    if let Some(ref ink) = cfg.backdrop.ink {
        let i = ink.as_str();
        if i != "auto" && (i.len() != 7 || validate_hex_color(i, "backdrop.ink").is_err()) {
            return Err(format!(
                "invalid backdrop.ink: '{i}' (expected auto or #RRGGBB)"
            ));
        }
    }
    if let Some(ref border) = cfg.backdrop.border {
        let b = border.as_str();
        if !matches!(b, "auto" | "none")
            && (b.len() != 9 || validate_hex_color(b, "backdrop.border").is_err())
        {
            return Err(format!(
                "invalid backdrop.border: '{b}' (expected auto, none or #RRGGBBAA)"
            ));
        }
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
            if !matches!(name.as_str(), "active_window" | "clock") {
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

    Ok(cfg)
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
        return false;
    };
    match state.apply_toml(raw) {
        Ok(_) => true,
        Err(err) => {
            logger::error(format!("Config validation failed on startup: {err}"));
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

pub fn reload_now(app: &AppHandle) {
    let dir = config_dir();
    reload_from_disk(app, &dir, Instant::now());
}

pub fn apply_wallpaper_color(app: &AppHandle, rgb: Rgb) {
    let (payload, log_line) = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if guard.wallpaper_rgb == Some(rgb) {
            return;
        }
        guard.wallpaper_rgb = Some(rgb);
        if !guard.current.uses_auto_ink() {
            return;
        }
        let log_line = guard.take_auto_ink_log_if_changed();
        guard.revision += 1;
        (guard.payload(), log_line)
    };

    if let Some(line) = log_line {
        logger::info(line);
    }

    if let Err(e) = app.emit_to("bar", "config-updated", &payload) {
        logger::warn(format!("auto-ink update: emit_to('bar') failed: {e}"));
    }
    if let Err(e) = app.emit_to("island", "config-updated", &payload) {
        logger::warn(format!("auto-ink update: emit_to('island') failed: {e}"));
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

    if !doc.contains_key(section) {
        doc[section] = toml_edit::table();
    }
    let table = doc[section]
        .as_table_mut()
        .ok_or_else(|| format!("section [{section}] is not a table"))?;

    let val: toml_edit::Value = value.into();
    if let Some(toml_edit::Item::Value(existing)) = table.get_mut(key) {
        let decor = existing.decor().clone();
        let mut replacement = val;
        *replacement.decor_mut() = decor;
        *existing = replacement;
    } else {
        table[key] = toml_edit::Item::Value(val);
    }

    let updated = doc.to_string();
    parse_and_validate(&updated)?;
    Ok(updated)
}

pub fn update_config_key(
    section: &str,
    key: &str,
    value: impl Into<toml_edit::Value>,
) -> Result<(), String> {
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

    let updated = patch_toml_value(&raw, section, key, value)?;
    fs::write(&path, updated).map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    Ok(())
}

pub fn ack_applied(window: &str, revision: u64) {
    let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    let Some(pending) = guard.pending_ack.as_mut() else {
        return;
    };
    if pending.revision != revision {
        return;
    }

    let ack_ms = pending.started_at.elapsed().as_millis();
    match window {
        "bar" => pending.bar_ack_ms = Some(ack_ms),
        "island" => pending.island_ack_ms = Some(ack_ms),
        _ => return,
    }

    if let (Some(bar_ms), Some(island_ms)) = (pending.bar_ack_ms, pending.island_ack_ms) {
        let elapsed_ms = pending.started_at.elapsed().as_millis();
        if elapsed_ms > 300 {
            let emit_ms = pending
                .emit_ms
                .unwrap_or_else(|| pending.emit_started_at.elapsed().as_millis());
            logger::info(format!(
                "config applied in {elapsed_ms} ms (rev={revision}; read={} ms, parse={} ms, emit={emit_ms} ms, bar ack={bar_ms} ms, island ack={island_ms} ms)",
                pending.read_ms, pending.parse_ms
            ));
        } else {
            logger::info(format!(
                "config applied in {elapsed_ms} ms (rev={revision})"
            ));
        }
        guard.pending_ack = None;
    }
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

fn reload_from_disk(app: &AppHandle, dir: &Path, started_at: Instant) {
    let read_start = Instant::now();
    let config_path = dir.join("config.toml");
    let raw_toml = match read_file_with_retry(&config_path) {
        Ok(s) => Ok(s),
        Err(e) => Err(format!("Failed to read config.toml: {e}")),
    };
    let user_css = read_file_with_retry(&dir.join("user.css"));
    let read_ms = read_start.elapsed().as_millis();

    let parse_start = Instant::now();
    let (payload, bar_changed, reload_ok, rev, auto_ink_log) = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.apply_user_css(user_css);

        let (bar_changed, reload_ok) = match raw_toml {
            Ok(raw) => match guard.apply_toml(&raw) {
                Ok(changed) => (changed, true),
                Err(err) => {
                    logger::error(format!("Config reload error (keeping last good): {err}"));
                    (false, false)
                }
            },
            Err(err) => {
                logger::error(format!("{err} (keeping last good)"));
                guard.error = Some(err);
                (false, false)
            }
        };

        let auto_ink_log = guard.take_auto_ink_log_if_changed();
        let parse_ms = parse_start.elapsed().as_millis();
        guard.revision += 1;
        let rev = guard.revision;
        guard.pending_ack = Some(PendingAck {
            revision: rev,
            started_at,
            read_ms,
            parse_ms,
            emit_started_at: Instant::now(),
            emit_ms: None,
            bar_ack_ms: None,
            island_ack_ms: None,
        });

        (guard.payload(), bar_changed, reload_ok, rev, auto_ink_log)
    };

    if let Some(line) = auto_ink_log {
        logger::info(line);
    }

    if reload_ok {
        crate::autostart::apply(payload.config.general.autostart);
    }

    let emit_start = Instant::now();
    let cfg_for_main = payload.config.clone();
    let app_for_main = app.clone();
    if let Err(e) = app.run_on_main_thread(move || {
        island::set_glass_mode(cfg_for_main.general.theme == ThemeKind::Glass);
        theme::apply_window_effects(&app_for_main, &cfg_for_main);
        tray::sync_with_config(&cfg_for_main);
        if bar_changed {
            appbar::update_bar_layout(cfg_for_main.bar.edge, cfg_for_main.bar.height);
        }
    }) {
        logger::warn(format!("config reload: run_on_main_thread failed: {e}"));
    }

    if let Err(e) = app.emit_to("bar", "config-updated", &payload) {
        logger::warn(format!("config reload: emit_to('bar') failed: {e}"));
    }
    if let Err(e) = app.emit_to("island", "config-updated", &payload) {
        logger::warn(format!("config reload: emit_to('island') failed: {e}"));
    }
    let emit_ms = emit_start.elapsed().as_millis();
    {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(pending) = guard.pending_ack.as_mut() {
            if pending.revision == rev {
                pending.emit_ms = Some(emit_ms);
            }
        }
    }
}

pub fn start_watcher(app: AppHandle) {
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

                reload_from_disk(&app, &dir, first);
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_default_config_parses_and_validates() {
        let cfg = parse_and_validate(DEFAULT_CONFIG_TOML).expect("default config should be valid");
        assert_eq!(cfg.general.theme, ThemeKind::Cozy);
        assert_eq!(cfg.theme.cozy.surface, "#FAF5EB");
        assert_eq!(cfg.theme.cozy.ink, "#2B241D");
        assert_eq!(cfg.theme.cozy.accent, "#E2A03F");
        assert_eq!(cfg.theme.cozy.border_width, 2);
        assert_eq!(cfg.theme.cozy.shadow_offset, 3);
        assert_eq!(cfg.theme.cozy.font_family, "Playpen Sans");
        assert_eq!(cfg.theme.glass.surface, "#202020");
        assert_eq!(cfg.theme.glass.accent, "#0A84FF");
        assert_eq!(cfg.backdrop, BackdropConfig::default());
        assert_eq!(cfg.bar.edge, BarEdge::Top);
        assert_eq!(cfg.bar.height, 38);
    }

    #[test]
    fn partial_config_uses_defaults() {
        let cfg = parse_and_validate(
            r#"
            [general]
            theme = "glass"
            [bar]
            height = 48
            "#,
        )
        .expect("partial config should be valid");
        assert_eq!(cfg.general.theme, ThemeKind::Glass);
        assert_eq!(cfg.bar.height, 48);
        assert_eq!(cfg.theme.cozy.surface, "#FAF5EB");
    }

    #[test]
    fn bad_color_is_rejected() {
        let err = parse_and_validate(
            r##"
            [theme.cozy]
            accent = "not-a-color"
            "##,
        )
        .unwrap_err();
        assert!(err.contains("theme.cozy.accent"));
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
    fn font_family_that_breaks_the_css_list_is_rejected() {
        // TOML literal strings, so the quote and backslash reach the validator unescaped.
        for bad in [r#"a"b"#, r"a\b"] {
            let toml = format!("[theme.cozy]\nfont_family = '{bad}'");
            let err = parse_and_validate(&toml).unwrap_err();
            assert!(err.contains("font_family"), "{bad}: {err}");
        }
    }

    #[test]
    fn bad_backdrop_values_are_rejected() {
        for (line, field) in [
            ("preset = 'velvet'", "velvet"),
            ("opacity = 1.5", "backdrop.opacity"),
            ("opacity = -0.1", "backdrop.opacity"),
            ("opacity = nan", "backdrop.opacity"),
            ("tint = '#11223344'", "backdrop.tint"),
            ("tint = 'blue'", "backdrop.tint"),
            ("ink = '#11223344'", "backdrop.ink"),
            ("ink = 'green'", "backdrop.ink"),
            ("border = '#FFFFFF'", "backdrop.border"),
            ("border = 'red'", "backdrop.border"),
            ("effect = 'mica'", "mica"),
        ] {
            let err = parse_and_validate(&format!("[backdrop]\n{line}")).unwrap_err();
            assert!(err.contains(field), "{line}: {err}");
        }
        for line in [
            "preset = 'paper'",
            "preset = 'frosted'",
            "preset = 'mist'",
            "preset = 'smoke'",
            "preset = 'clear'",
            "effect = 'none'",
            "effect = 'blur'",
            "effect = 'acrylic'",
            "opacity = 0.0",
            "tint = 'auto'",
            "tint = '#1C1C1E'",
            "ink = 'auto'",
            "ink = '#1D1D1F'",
            "border = 'none'",
            "border = '#FFFFFF2E'",
        ] {
            assert!(parse_and_validate(&format!("[backdrop]\n{line}")).is_ok(), "{line}");
        }
    }

    #[test]
    fn each_preset_resolves_to_expected_values() {
        let cases = [
            (
                "paper",
                BackdropPreset::Paper,
                BackdropEffect::None,
                1.0,
                1.0,
                "auto",
                "auto",
                "auto",
                "none",
                "auto",
                "auto",
                "auto",
                "none",
                "auto",
            ),
            (
                "frosted",
                BackdropPreset::Frosted,
                BackdropEffect::Acrylic,
                0.72,
                0.85,
                "#F5F5F7",
                "#1D1D1F",
                "#1D1D1FA6",
                "none",
                "#1D1D1F",
                "#1D1D1FA6",
                "#0000001A",
                "#FFFFFF73",
                "#00000026",
            ),
            (
                "mist",
                BackdropPreset::Mist,
                BackdropEffect::Blur,
                0.58,
                0.85,
                "#FFFFFF",
                "#1D1D1F",
                "#1D1D1FA6",
                "0 0 6px #FFFFFFB3",
                "#1D1D1F",
                "#1D1D1FA6",
                "#FFFFFF66",
                "none",
                "#0000001F",
            ),
            (
                "smoke",
                BackdropPreset::Smoke,
                BackdropEffect::Acrylic,
                0.72,
                0.85,
                "#1C1C1E",
                "#F5F5F7",
                "#F5F5F7A6",
                "none",
                "#F5F5F7",
                "#F5F5F7A6",
                "#FFFFFF1F",
                "none",
                "#00000059",
            ),
            (
                "clear",
                BackdropPreset::Clear,
                BackdropEffect::None,
                0.0,
                0.85,
                "auto",
                "#FFFFFF",
                "#FFFFFFA6",
                "0 1px 3px #000000B3, 0 0 8px #00000066",
                "#1D1D1F",
                "#1D1D1FA6",
                "none",
                "none",
                "none",
            ),
        ];
        for (
            name,
            preset,
            effect,
            opacity,
            pill_opacity,
            tint,
            bar_ink,
            bar_ink_muted,
            bar_halo,
            pill_ink,
            pill_ink_muted,
            border,
            border_top,
            shadow_color,
        ) in cases
        {
            let cfg = parse_and_validate(&format!("[backdrop]\npreset = '{name}'"))
                .unwrap_or_else(|e| panic!("preset {name} failed: {e}"));
            let (r, _) = cfg.resolve_backdrop(Rgb::default());
            assert_eq!(r.preset, preset);
            assert_eq!(r.effect, effect);
            assert_eq!(r.opacity, opacity);
            assert_eq!(r.pill_opacity, pill_opacity);
            assert_eq!(r.tint, tint);
            assert_eq!(r.bar_ink, bar_ink);
            assert_eq!(r.bar_ink_muted, bar_ink_muted);
            assert_eq!(r.bar_halo, bar_halo);
            assert_eq!(r.pill_ink, pill_ink);
            assert_eq!(r.pill_ink_muted, pill_ink_muted);
            assert_eq!(r.border, border);
            assert_eq!(r.border_top, border_top);
            assert_eq!(r.shadow_color, shadow_color);
        }
    }

    #[test]
    fn preset_override_replaces_only_its_field() {
        let cfg = parse_and_validate(
            r#"
            [backdrop]
            preset = "frosted"
            opacity = 0.3
            "#,
        )
        .expect("frosted with opacity override should be valid");
        let (r, _) = cfg.resolve_backdrop(Rgb::default());
        assert_eq!(r.preset, BackdropPreset::Frosted);
        assert_eq!(r.effect, BackdropEffect::Acrylic);
        assert_eq!(r.opacity, 0.3);
        assert_eq!(r.pill_opacity, 0.85);
        assert_eq!(r.tint, "#F5F5F7");
        assert_eq!(r.bar_ink, "#1D1D1F");
        assert_eq!(r.pill_ink, "#1D1D1F");
        assert_eq!(r.border, "#0000001A");

        let ink_override = parse_and_validate(
            r##"
            [backdrop]
            preset = "smoke"
            ink = "#AABBCC"
            "##,
        )
        .expect("smoke with ink override should be valid");
        let (ir, _) = ink_override.resolve_backdrop(Rgb::default());
        assert_eq!(ir.bar_ink, "#AABBCC");
        assert_eq!(ir.bar_ink_muted, "#AABBCCA6");
        assert_eq!(ir.pill_ink, "#AABBCC");
        assert_eq!(ir.pill_ink_muted, "#AABBCCA6");
        assert_eq!(ir.tint, "#1C1C1E");

        // Explicit ink = "auto" enables contrast-based auto ink on any preset.
        let auto_on_smoke = parse_and_validate(
            r#"
            [backdrop]
            preset = "smoke"
            ink = "auto"
            "#,
        )
        .expect("smoke with ink = auto should be valid");
        assert!(auto_on_smoke.uses_auto_ink());
        let (resolved, _) = auto_on_smoke.resolve_backdrop(Rgb::new(0xFF, 0xFF, 0xFF));
        // Smoke (#1C1C1E at 0.72 over white) is still dark (#5C5C5D) -> light ink.
        assert_eq!(resolved.bar_ink, "#FFFFFF");
        assert_eq!(resolved.bar_ink_muted, "#FFFFFFA6");
        assert_eq!(resolved.bar_halo, AutoInk::DARK_HALO);
        assert_eq!(resolved.pill_ink, "#FFFFFF");
        assert_eq!(resolved.pill_ink_muted, "#FFFFFFA6");
    }

    #[test]
    fn mist_over_dark_wallpaper_picks_dark_bar_ink() {
        let cfg = parse_and_validate("[backdrop]\npreset = 'mist'").unwrap();
        let (r, info) = cfg.resolve_backdrop(Rgb::new(0x20, 0x20, 0x20));
        assert_eq!(r.bar_ink, "#1D1D1F");
        assert_eq!(r.bar_ink_muted, "#1D1D1FA6");
        assert_eq!(r.bar_halo, AutoInk::LIGHT_HALO);
        assert_eq!(info.unwrap().bar_ink, AutoInk::Dark);
    }

    #[test]
    fn clear_over_dark_wallpaper_picks_white_bar_ink() {
        let cfg = parse_and_validate("[backdrop]\npreset = 'clear'").unwrap();
        let (r, info) = cfg.resolve_backdrop(Rgb::new(0x20, 0x20, 0x20));
        assert_eq!(r.bar_ink, "#FFFFFF");
        assert_eq!(r.bar_ink_muted, "#FFFFFFA6");
        assert_eq!(r.bar_halo, AutoInk::DARK_HALO);
        assert_eq!(info.unwrap().bar_ink, AutoInk::Light);
    }

    #[test]
    fn clear_over_light_wallpaper_picks_dark_bar_ink() {
        let cfg = parse_and_validate("[backdrop]\npreset = 'clear'").unwrap();
        let (r, info) = cfg.resolve_backdrop(Rgb::new(0xF0, 0xF0, 0xF0));
        assert_eq!(r.bar_ink, "#1D1D1F");
        assert_eq!(r.bar_ink_muted, "#1D1D1FA6");
        assert_eq!(r.bar_halo, AutoInk::LIGHT_HALO);
        assert_eq!(info.unwrap().bar_ink, AutoInk::Dark);
    }

    #[test]
    fn cozy_mist_pill_picks_dark_ink_independent_of_wallpaper() {
        let cfg = parse_and_validate(
            r##"
            [general]
            theme = "cozy"
            [backdrop]
            preset = "mist"
            tint = "#FAF5EB"
            "##,
        )
        .unwrap();
        for wp in [
            Rgb::new(0x00, 0x00, 0x00),
            Rgb::new(0x20, 0x20, 0x20),
            Rgb::new(0xF0, 0xF0, 0xF0),
            Rgb::new(0xFF, 0xFF, 0xFF),
        ] {
            let (r, info) = cfg.resolve_backdrop(wp);
            assert_eq!(r.pill_opacity, 0.85);
            assert_eq!(r.pill_ink, "#1D1D1F");
            assert_eq!(r.pill_ink_muted, "#1D1D1FA6");
            assert_eq!(info.unwrap().pill_ink, AutoInk::Dark);
        }
    }

    #[test]
    fn cozy_clear_pill_alpha_resolves_to_0_85() {
        let cfg = parse_and_validate(
            r#"
            [general]
            theme = "cozy"
            [backdrop]
            preset = "clear"
            "#,
        )
        .unwrap();
        let (r, _) = cfg.resolve_backdrop(Rgb::new(0x20, 0x20, 0x20));
        assert_eq!(r.opacity, 0.0);
        assert_eq!(r.pill_opacity, 0.85);
        assert_eq!(r.pill_ink, "#1D1D1F");
    }

    #[test]
    fn glass_pill_uses_preset_opacity_and_cozy_stays_0_85() {
        for (preset, expected_glass_bar, expected_glass_pill, expected_cozy) in [
            ("clear", 0.18, 0.55, 0.85),
            ("smoke", 0.65, 0.65, 0.85),
            ("mist", 0.55, 0.55, 0.85),
            ("frosted", 0.55, 0.55, 0.85),
            ("paper", 0.60, 0.60, 1.0),
        ] {
            let glass_cfg = parse_and_validate(&format!(
                "[general]\ntheme = 'glass'\n[backdrop]\npreset = '{preset}'"
            ))
            .unwrap();
            let (gr, _) = glass_cfg.resolve_backdrop(Rgb::new(0xF0, 0xF0, 0xF0));
            assert_eq!(gr.opacity, expected_glass_bar, "glass/{preset} bar opacity");
            assert_eq!(gr.pill_opacity, expected_glass_pill, "glass/{preset} pill opacity");

            let cozy_cfg = parse_and_validate(&format!(
                "[general]\ntheme = 'cozy'\n[backdrop]\npreset = '{preset}'"
            ))
            .unwrap();
            let (cr, _) = cozy_cfg.resolve_backdrop(Rgb::new(0xF0, 0xF0, 0xF0));
            assert_eq!(cr.pill_opacity, expected_cozy, "cozy/{preset}");
        }
    }

    #[test]
    fn glass_presets_meet_wcag_aa_contrast_over_worst_case_backgrounds() {
        let backgrounds = [
            Rgb::new(0x00, 0x00, 0x00),
            Rgb::new(0xFF, 0xFF, 0xFF),
            Rgb::new(0x80, 0x80, 0x80),
        ];
        for name in ["paper", "frosted", "mist", "smoke"] {
            let cfg = parse_and_validate(&format!(
                "[general]\ntheme = 'glass'\n[backdrop]\npreset = '{name}'"
            ))
            .unwrap();
            let (r, _) = cfg.resolve_backdrop(Rgb::default());
            let fg = Rgb::from_hex(&r.bar_ink).unwrap();
            let tint = Rgb::from_hex(&r.tint).unwrap();
            assert_eq!(r.bar_ink, r.pill_ink, "glass/{name} bar and pill ink match");
            for bg in backgrounds {
                let comp = composite(tint, r.opacity, bg);
                let ratio = contrast(relative_luminance(fg), relative_luminance(comp));
                assert!(
                    ratio >= 4.5,
                    "glass/{name} over {}: contrast {ratio:.2} < 4.5",
                    bg.to_hex()
                );
            }
        }
    }

    #[test]
    fn no_glass_preset_resolves_to_effect_none_or_solid_opacity() {
        for name in ["paper", "frosted", "mist", "smoke", "clear"] {
            let cfg = parse_and_validate(&format!(
                "[general]\ntheme = 'glass'\n[backdrop]\npreset = '{name}'"
            ))
            .unwrap();
            let (r, _) = cfg.resolve_backdrop(Rgb::new(0x20, 0x20, 0x20));
            assert_ne!(r.effect, BackdropEffect::None, "glass/{name} must blur");
            assert!(r.opacity < 1.0, "glass/{name} bar opacity must be < 1.0");
            assert!(r.pill_opacity < 1.0, "glass/{name} pill opacity must be < 1.0");

            // Explicit effect = "none" is ignored in Glass.
            let cfg_none = parse_and_validate(&format!(
                "[general]\ntheme = 'glass'\n[backdrop]\npreset = '{name}'\neffect = 'none'"
            ))
            .unwrap();
            let (r_none, _) = cfg_none.resolve_backdrop(Rgb::new(0x20, 0x20, 0x20));
            assert_ne!(
                r_none.effect,
                BackdropEffect::None,
                "glass/{name} must ignore effect = none"
            );
        }
    }

    #[test]
    fn glass_clear_pill_uses_smoke_tint() {
        let cfg = parse_and_validate("[general]\ntheme = 'glass'\n[backdrop]\npreset = 'clear'")
            .unwrap();
        let (r, info) = cfg.resolve_backdrop(Rgb::new(0x80, 0x80, 0x80));
        assert_eq!(r.pill_tint, "#1C1C1E");
        assert_eq!(r.pill_opacity, 0.55);
        assert_eq!(r.pill_ink, "#FFFFFF");
        let auto = info.expect("glass clear should produce AutoInkResolution");
        assert_eq!(auto.pill_surface, Rgb::new(0x49, 0x49, 0x4A));
    }

    #[test]
    fn glass_clear_pill_contrast_on_black_and_white() {
        let tint = Rgb::new(0x1C, 0x1C, 0x1E);
        let white_ink = relative_luminance(Rgb::new(0xFF, 0xFF, 0xFF));

        let on_black = composite(tint, 0.55, Rgb::new(0x00, 0x00, 0x00));
        let ratio_black = contrast(white_ink, relative_luminance(on_black));
        assert!(
            ratio_black >= 4.5,
            "glass/clear pill over black: contrast {ratio_black:.2} < 4.5"
        );

        let on_white = composite(tint, 0.55, Rgb::new(0xFF, 0xFF, 0xFF));
        let ratio_white = contrast(white_ink, relative_luminance(on_white));
        assert!(
            ratio_white >= 3.5,
            "glass/clear pill over white: contrast {ratio_white:.2} < 3.5"
        );
    }

    #[test]
    fn glass_tint_override_sets_pill_tint() {
        let cfg = parse_and_validate(
            r##"
            [general]
            theme = "glass"
            [backdrop]
            preset = "clear"
            tint = "#334455"
            "##,
        )
        .unwrap();
        let (r, _) = cfg.resolve_backdrop(Rgb::new(0x80, 0x80, 0x80));
        assert_eq!(r.tint, "#334455");
        assert_eq!(r.pill_tint, "#334455");
    }

    #[test]
    fn glass_opacity_override_sets_pill_opacity() {
        let cfg = parse_and_validate(
            r#"
            [general]
            theme = "glass"
            [backdrop]
            preset = "clear"
            opacity = 0.30
            "#,
        )
        .unwrap();
        let (r, _) = cfg.resolve_backdrop(Rgb::new(0x80, 0x80, 0x80));
        assert_eq!(r.opacity, 0.30);
        assert_eq!(r.pill_opacity, 0.30);
    }

    #[test]
    fn cozy_pill_tint_equals_tint() {
        for (preset, expected_pill_opacity) in [
            ("paper", 1.0),
            ("frosted", 0.85),
            ("mist", 0.85),
            ("smoke", 0.85),
            ("clear", 0.85),
        ] {
            let cfg = parse_and_validate(&format!(
                "[general]\ntheme = 'cozy'\n[backdrop]\npreset = '{preset}'"
            ))
            .unwrap();
            let (r, _) = cfg.resolve_backdrop(Rgb::new(0x80, 0x80, 0x80));
            assert_eq!(r.pill_tint, r.tint, "cozy/{preset} pill_tint == tint");
            assert_eq!(
                r.pill_opacity, expected_pill_opacity,
                "cozy/{preset} pill_opacity"
            );
        }
    }

    #[test]
    fn glass_non_clear_pill_tint_and_opacity_match_bar() {
        for (preset, expected_opacity) in [
            ("paper", 0.60),
            ("frosted", 0.55),
            ("mist", 0.55),
            ("smoke", 0.65),
        ] {
            let cfg = parse_and_validate(&format!(
                "[general]\ntheme = 'glass'\n[backdrop]\npreset = '{preset}'"
            ))
            .unwrap();
            let (r, _) = cfg.resolve_backdrop(Rgb::new(0x80, 0x80, 0x80));
            assert_eq!(r.pill_tint, r.tint, "glass/{preset} pill_tint == tint");
            assert_eq!(r.pill_opacity, expected_opacity, "glass/{preset} pill_opacity");
        }
    }

    #[test]
    fn cozy_paper_remains_solid_with_effect_none() {
        let cfg = parse_and_validate("[general]\ntheme = 'cozy'\n[backdrop]\npreset = 'paper'")
            .unwrap();
        let (r, _) = cfg.resolve_backdrop(Rgb::new(0x20, 0x20, 0x20));
        assert_eq!(r.effect, BackdropEffect::None);
        assert_eq!(r.opacity, 1.0);
        assert_eq!(r.pill_opacity, 1.0);
    }

    #[test]
    fn manual_ink_overrides_both_bar_and_pill() {
        let cfg = parse_and_validate(
            r##"
            [backdrop]
            preset = "clear"
            ink = "#FF0000"
            "##,
        )
        .unwrap();
        let (r, info) = cfg.resolve_backdrop(Rgb::new(0x20, 0x20, 0x20));
        assert!(info.is_none());
        assert_eq!(r.bar_ink, "#FF0000");
        assert_eq!(r.bar_ink_muted, "#FF0000A6");
        assert_eq!(r.pill_ink, "#FF0000");
        assert_eq!(r.pill_ink_muted, "#FF0000A6");
    }

    #[test]
    fn preset_wcag_contrast_meets_aa_over_worst_case_backgrounds() {
        let backgrounds = [
            Rgb::new(0, 0, 0),
            Rgb::new(255, 255, 255),
            Rgb::new(128, 128, 128),
        ];
        let defaults = MarginConfig::default();

        // Paper: opacity 1.0 vs its own theme surface (both cozy and glass themes).
        for (name, surface, ink) in [
            ("paper/cozy", &defaults.theme.cozy.surface, &defaults.theme.cozy.ink),
            ("paper/glass", &defaults.theme.glass.surface, &defaults.theme.glass.ink),
        ] {
            let ratio = contrast(
                relative_luminance(Rgb::from_hex(ink).unwrap()),
                relative_luminance(Rgb::from_hex(surface).unwrap()),
            );
            assert!(ratio >= 4.5, "{name} contrast {ratio:.2} < 4.5");
        }

        // Translucent presets with fixed ink: ink vs tint composited at preset opacity over
        // black, white, mid-gray. (`mist` and `clear` use wallpaper-adaptive `auto` ink + halo.)
        for preset in [BackdropPreset::Frosted, BackdropPreset::Smoke] {
            let r = preset.defaults_for(ThemeKind::Cozy);
            let fg = Rgb::from_hex(&r.bar_ink).unwrap();
            let tint = Rgb::from_hex(&r.tint).unwrap();
            for bg in backgrounds {
                let comp = composite(tint, r.opacity, bg);
                let ratio = contrast(relative_luminance(fg), relative_luminance(comp));
                assert!(
                    ratio >= 4.5,
                    "preset {:?} over {:?}: contrast {:.2} < 4.5",
                    preset,
                    bg,
                    ratio
                );
            }
        }
    }

    #[test]
    fn removed_glass_keys_are_rejected() {
        for line in ["backdrop = 'acrylic'", "tint = '#20202080'"] {
            let err = parse_and_validate(&format!("[theme.glass]\n{line}")).unwrap_err();
            assert!(err.contains("unknown field"), "{line}: {err}");
        }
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
                r##"
                [general]
                theme = "glass"
                [theme.glass]
                accent = "#112233"
                [bar]
                height = 44
                "##,
            )
            .is_ok());
        assert_eq!(state.current.general.theme, ThemeKind::Glass);
        assert_eq!(state.current.bar.height, 44);
        assert!(state.error.is_none());

        // Broken TOML syntax -> last good kept, error recorded
        assert!(state.apply_toml("[bar\nheight = ???").is_err());
        assert_eq!(state.current.general.theme, ThemeKind::Glass);
        assert_eq!(state.current.bar.height, 44);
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
    fn toml_edit_preserves_comments_and_formatting() {
        let updated = patch_toml_value(DEFAULT_CONFIG_TOML, "general", "theme", "glass")
            .expect("theme patch should succeed");
        let updated = patch_toml_value(&updated, "backdrop", "preset", "smoke")
            .expect("preset patch should succeed");

        assert!(updated.contains("# Margin configuration"));
        assert!(updated.contains("# cozy | glass"));
        assert!(updated.contains("# paper | frosted | mist | smoke | clear"));
        assert!(updated.contains("# Presets own their color scheme"));
        assert!(updated.contains("# effect  = \"acrylic\""));

        let parsed = parse_and_validate(&updated).expect("patched TOML should validate");
        assert_eq!(parsed.general.theme, ThemeKind::Glass);
        assert_eq!(parsed.backdrop.preset, BackdropPreset::Smoke);
    }

    #[test]
    fn startup_load_reports_unreadable_or_invalid_config() {
        let mut state = ConfigState::new();
        assert!(!load_startup_toml(&mut state, None));
        assert!(!load_startup_toml(&mut state, Some("[general]
autostart = tru
")));
        assert!(!load_startup_toml(&mut state, Some("[bar]
height = 999
")));
        assert!(load_startup_toml(&mut state, Some("[general]
autostart = true
")));
        assert!(state.current.general.autostart);
    }

    #[test]
    fn default_config_has_modules() {
        let cfg = parse_and_validate("").expect("empty TOML should parse to defaults");
        assert_eq!(cfg.bar.modules_left, vec!["active_window"]);
        assert!(cfg.bar.modules_center.is_empty());
        assert_eq!(cfg.bar.modules_right, vec!["clock"]);
        assert_eq!(cfg.modules.clock.format, "%H:%M");
        assert!(!cfg.general.autostart);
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
        let updated = patch_toml_value("[general]\ntheme = \"cozy\"\n", "general", "autostart", true)
            .expect("bool patch should succeed");
        let parsed = parse_and_validate(&updated).expect("patched TOML should validate");
        assert!(parsed.general.autostart);
        assert_eq!(parsed.general.theme, ThemeKind::Cozy);
    }

    #[test]
    fn existing_config_without_new_keys_still_valid() {
        let cfg = parse_and_validate("[general]\ntheme = \"glass\"\n[backdrop]\npreset = \"paper\"\n")
            .expect("existing config without new keys should parse");
        assert_eq!(cfg.general.theme, ThemeKind::Glass);
        assert_eq!(cfg.backdrop.preset, BackdropPreset::Paper);
        assert!(!cfg.general.autostart);
        assert_eq!(cfg.bar.edge, BarEdge::Top);
        assert_eq!(cfg.bar.modules_left, vec!["active_window"]);
        assert_eq!(cfg.bar.modules_right, vec!["clock"]);
        assert_eq!(cfg.modules.clock.format, "%H:%M");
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
            state.apply_toml("[bar]\nedge = \"right\"\nheight = 38\n[modules.clock]\nformat = \"%H:%M:%S\"\n"),
            Ok(false)
        );
        // Height-only change
        assert_eq!(state.apply_toml("[bar]\nedge = \"right\"\nheight = 44\n"), Ok(true));
        assert_eq!(state.current.bar.height, 44);
    }
}
