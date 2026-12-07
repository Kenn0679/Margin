use std::fs;
use std::path::{Path, PathBuf};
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
height = 38               # logical px, 24..64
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

    pub fn from_luminance(luminance: f64) -> Self {
        if luminance > 0.45 {
            Self::Dark
        } else {
            Self::Light
        }
    }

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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolvedBackdrop {
    pub preset: BackdropPreset,
    pub effect: BackdropEffect,
    pub opacity: f64,
    pub tint: String,
    pub ink: String,
    pub ink_muted: String,
    pub border: String,
    pub border_top: String,
    pub shadow_color: String,
    pub text_halo: String,
}

impl BackdropPreset {
    pub fn defaults(self) -> ResolvedBackdrop {
        match self {
            Self::Paper => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::None,
                opacity: 1.0,
                tint: "auto".to_string(),
                ink: "auto".to_string(),
                ink_muted: "auto".to_string(),
                border: "auto".to_string(),
                border_top: "none".to_string(),
                shadow_color: "auto".to_string(),
                text_halo: "none".to_string(),
            },
            Self::Frosted => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Acrylic,
                opacity: 0.72,
                tint: "#F5F5F7".to_string(),
                ink: "#1D1D1F".to_string(),
                ink_muted: "#1D1D1FA6".to_string(),
                border: "#0000001A".to_string(),
                border_top: "#FFFFFF73".to_string(),
                shadow_color: "#00000026".to_string(),
                text_halo: "none".to_string(),
            },
            Self::Mist => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Blur,
                opacity: 0.58,
                tint: "#FFFFFF".to_string(),
                ink: "auto".to_string(),
                ink_muted: "auto".to_string(),
                border: "#FFFFFF66".to_string(),
                border_top: "none".to_string(),
                shadow_color: "#0000001F".to_string(),
                text_halo: AutoInk::DARK_HALO.to_string(),
            },
            Self::Smoke => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Acrylic,
                opacity: 0.72,
                tint: "#1C1C1E".to_string(),
                ink: "#F5F5F7".to_string(),
                ink_muted: "#F5F5F7A6".to_string(),
                border: "#FFFFFF1F".to_string(),
                border_top: "none".to_string(),
                shadow_color: "#00000059".to_string(),
                text_halo: "none".to_string(),
            },
            Self::Clear => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::None,
                opacity: 0.0,
                tint: "auto".to_string(),
                ink: "auto".to_string(),
                ink_muted: "auto".to_string(),
                border: "none".to_string(),
                border_top: "none".to_string(),
                shadow_color: "none".to_string(),
                text_halo: AutoInk::DARK_HALO.to_string(),
            },
        }
    }
}

impl BackdropConfig {
    pub fn uses_auto_ink(&self) -> bool {
        match self.ink.as_deref() {
            Some("auto") => true,
            Some(_) => false,
            None => matches!(self.preset, BackdropPreset::Clear | BackdropPreset::Mist),
        }
    }

    pub fn resolve(&self) -> ResolvedBackdrop {
        self.resolve_with_auto_ink(AutoInk::default())
    }

    pub fn resolve_with_auto_ink(&self, auto_ink: AutoInk) -> ResolvedBackdrop {
        let mut resolved = self.preset.defaults();
        if let Some(effect) = self.effect {
            resolved.effect = effect;
        }
        if let Some(opacity) = self.opacity {
            resolved.opacity = opacity;
        }
        if let Some(ref tint) = self.tint {
            resolved.tint = tint.clone();
        }
        if self.uses_auto_ink() {
            resolved.ink = auto_ink.ink().to_string();
            resolved.ink_muted = auto_ink.ink_muted();
            resolved.text_halo = auto_ink.text_halo().to_string();
        } else if let Some(ref ink) = self.ink {
            resolved.ink = ink.clone();
            // Derive ink-muted at 65% alpha (0xA6 = 166/255 ≈ 65.1%).
            resolved.ink_muted = format!("{ink}A6");
        }
        if let Some(ref border) = self.border {
            resolved.border = border.clone();
        }
        resolved
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MarginConfig {
    pub general: GeneralConfig,
    pub theme: ThemeConfig,
    pub backdrop: BackdropConfig,
    pub bar: BarConfig,
}

impl Default for MarginConfig {
    fn default() -> Self {
        Self {
            general: GeneralConfig::default(),
            theme: ThemeConfig::default(),
            backdrop: BackdropConfig::default(),
            bar: BarConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeneralConfig {
    pub theme: ThemeKind,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            theme: ThemeKind::Cozy,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BarConfig {
    pub height: u32,
}

impl Default for BarConfig {
    fn default() -> Self {
        Self { height: 38 }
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
    pub auto_ink: AutoInk,
    pub user_css: String,
    pub error: Option<String>,
    pub revision: u64,
    pending_ack: Option<PendingAck>,
}

impl ConfigState {
    pub fn new() -> Self {
        Self {
            current: MarginConfig::default(),
            auto_ink: AutoInk::default(),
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
        ConfigPayload {
            revision: self.revision,
            config: self.current.clone(),
            backdrop: self.current.backdrop.resolve_with_auto_ink(self.auto_ink),
            user_css: self.user_css.clone(),
            error: self.error.clone(),
        }
    }

    /// Parses and validates `raw`, updating `current` on success or keeping the last good
    /// config and recording `error` on failure. Returns `Ok(height_changed)` on success.
    pub fn apply_toml(&mut self, raw: &str) -> Result<bool, String> {
        match parse_and_validate(raw) {
            Ok(next) => {
                let height_changed = next.bar.height != self.current.bar.height;
                self.current = next;
                self.error = None;
                Ok(height_changed)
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

pub fn init_and_load() -> MarginConfig {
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
    if let Some(raw) = raw_toml {
        if let Err(err) = guard.apply_toml(&raw) {
            logger::error(format!("Config validation failed on startup: {err}"));
        }
    }
    guard.current.clone()
}

pub fn current_payload() -> ConfigPayload {
    let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard.payload()
}

pub fn reload_now(app: &AppHandle) {
    let dir = config_dir();
    reload_from_disk(app, &dir, Instant::now());
}

pub fn apply_auto_ink(app: &AppHandle, auto_ink: AutoInk) {
    let payload = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if guard.auto_ink == auto_ink {
            return;
        }
        guard.auto_ink = auto_ink;
        if !guard.current.backdrop.uses_auto_ink() {
            return;
        }
        guard.revision += 1;
        guard.payload()
    };

    if let Err(e) = app.emit_to("bar", "config-updated", &payload) {
        logger::warn(format!("auto-ink update: emit_to('bar') failed: {e}"));
    }
    if let Err(e) = app.emit_to("island", "config-updated", &payload) {
        logger::warn(format!("auto-ink update: emit_to('island') failed: {e}"));
    }
}

pub fn patch_toml_value(raw: &str, section: &str, key: &str, value: &str) -> Result<String, String> {
    let mut doc = raw
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("TOML edit parse error: {e}"))?;

    if !doc.contains_key(section) {
        doc[section] = toml_edit::table();
    }
    let table = doc[section]
        .as_table_mut()
        .ok_or_else(|| format!("section [{section}] is not a table"))?;

    if let Some(toml_edit::Item::Value(existing)) = table.get_mut(key) {
        let decor = existing.decor().clone();
        let mut replacement = toml_edit::Value::from(value);
        *replacement.decor_mut() = decor;
        *existing = replacement;
    } else {
        table[key] = toml_edit::value(value);
    }

    let updated = doc.to_string();
    parse_and_validate(&updated)?;
    Ok(updated)
}

pub fn update_config_key(section: &str, key: &str, value: &str) -> Result<(), String> {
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
    let (payload, height_changed, rev) = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.apply_user_css(user_css);

        let height_changed = match raw_toml {
            Ok(raw) => match guard.apply_toml(&raw) {
                Ok(changed) => changed,
                Err(err) => {
                    logger::error(format!("Config reload error (keeping last good): {err}"));
                    false
                }
            },
            Err(err) => {
                logger::error(format!("{err} (keeping last good)"));
                guard.error = Some(err);
                false
            }
        };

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

        (guard.payload(), height_changed, rev)
    };

    let emit_start = Instant::now();
    let cfg_for_main = payload.config.clone();
    let app_for_main = app.clone();
    if let Err(e) = app.run_on_main_thread(move || {
        theme::apply_window_effects(&app_for_main, &cfg_for_main);
        tray::sync_with_config(&cfg_for_main);
        island::set_notch_mode(cfg_for_main.general.theme == ThemeKind::Glass);
        if height_changed {
            appbar::update_bar_height(cfg_for_main.bar.height);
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
                "auto",
                "auto",
                "auto",
                "auto",
                "none",
                "auto",
                "none",
            ),
            (
                "frosted",
                BackdropPreset::Frosted,
                BackdropEffect::Acrylic,
                0.72,
                "#F5F5F7",
                "#1D1D1F",
                "#1D1D1FA6",
                "#0000001A",
                "#FFFFFF73",
                "#00000026",
                "none",
            ),
            (
                "mist",
                BackdropPreset::Mist,
                BackdropEffect::Blur,
                0.58,
                "#FFFFFF",
                "#FFFFFF",
                "#FFFFFFA6",
                "#FFFFFF66",
                "none",
                "#0000001F",
                "0 1px 3px #000000B3, 0 0 8px #00000066",
            ),
            (
                "smoke",
                BackdropPreset::Smoke,
                BackdropEffect::Acrylic,
                0.72,
                "#1C1C1E",
                "#F5F5F7",
                "#F5F5F7A6",
                "#FFFFFF1F",
                "none",
                "#00000059",
                "none",
            ),
            (
                "clear",
                BackdropPreset::Clear,
                BackdropEffect::None,
                0.0,
                "auto",
                "#FFFFFF",
                "#FFFFFFA6",
                "none",
                "none",
                "none",
                "0 1px 3px #000000B3, 0 0 8px #00000066",
            ),
        ];
        for (name, preset, effect, opacity, tint, ink, ink_muted, border, border_top, shadow_color, text_halo) in cases {
            let cfg = parse_and_validate(&format!("[backdrop]\npreset = '{name}'"))
                .unwrap_or_else(|e| panic!("preset {name} failed: {e}"));
            let r = cfg.backdrop.resolve();
            assert_eq!(r.preset, preset);
            assert_eq!(r.effect, effect);
            assert_eq!(r.opacity, opacity);
            assert_eq!(r.tint, tint);
            assert_eq!(r.ink, ink);
            assert_eq!(r.ink_muted, ink_muted);
            assert_eq!(r.border, border);
            assert_eq!(r.border_top, border_top);
            assert_eq!(r.shadow_color, shadow_color);
            assert_eq!(r.text_halo, text_halo);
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
        let r = cfg.backdrop.resolve();
        assert_eq!(r.preset, BackdropPreset::Frosted);
        assert_eq!(r.effect, BackdropEffect::Acrylic);
        assert_eq!(r.opacity, 0.3);
        assert_eq!(r.tint, "#F5F5F7");
        assert_eq!(r.ink, "#1D1D1F");
        assert_eq!(r.border, "#0000001A");

        let ink_override = parse_and_validate(
            r##"
            [backdrop]
            preset = "smoke"
            ink = "#AABBCC"
            "##,
        )
        .expect("smoke with ink override should be valid");
        let ir = ink_override.backdrop.resolve();
        assert_eq!(ir.ink, "#AABBCC");
        assert_eq!(ir.ink_muted, "#AABBCCA6");
        assert_eq!(ir.tint, "#1C1C1E");

        // Explicit ink = "auto" enables wallpaper-adaptive ink on any preset.
        let auto_on_smoke = parse_and_validate(
            r#"
            [backdrop]
            preset = "smoke"
            ink = "auto"
            "#,
        )
        .expect("smoke with ink = auto should be valid");
        assert!(auto_on_smoke.backdrop.uses_auto_ink());
        let dark = auto_on_smoke.backdrop.resolve_with_auto_ink(AutoInk::Dark);
        assert_eq!(dark.ink, "#1D1D1F");
        assert_eq!(dark.ink_muted, "#1D1D1FA6");
        assert_eq!(dark.text_halo, "0 0 6px #FFFFFFB3");
        let light = auto_on_smoke.backdrop.resolve_with_auto_ink(AutoInk::Light);
        assert_eq!(light.ink, "#FFFFFF");
        assert_eq!(light.ink_muted, "#FFFFFFA6");
        assert_eq!(light.text_halo, "0 1px 3px #000000B3, 0 0 8px #00000066");
    }

    #[test]
    fn preset_wcag_contrast_meets_aa_over_worst_case_backgrounds() {
        fn parse_rgb(hex: &str) -> (u8, u8, u8) {
            (
                u8::from_str_radix(&hex[1..3], 16).unwrap(),
                u8::from_str_radix(&hex[3..5], 16).unwrap(),
                u8::from_str_radix(&hex[5..7], 16).unwrap(),
            )
        }
        fn linear(c: u8) -> f64 {
            let v = c as f64 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        }
        fn luminance(rgb: (u8, u8, u8)) -> f64 {
            0.2126 * linear(rgb.0) + 0.7152 * linear(rgb.1) + 0.0722 * linear(rgb.2)
        }
        fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
            let la = luminance(a);
            let lb = luminance(b);
            let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
            (hi + 0.05) / (lo + 0.05)
        }
        fn composite(fg: (u8, u8, u8), alpha: f64, bg: (u8, u8, u8)) -> (u8, u8, u8) {
            let mix = |f: u8, b: u8| -> u8 {
                ((f as f64 * alpha) + (b as f64 * (1.0 - alpha)))
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            (mix(fg.0, bg.0), mix(fg.1, bg.1), mix(fg.2, bg.2))
        }

        let backgrounds = [(0u8, 0u8, 0u8), (255, 255, 255), (128, 128, 128)];
        let defaults = MarginConfig::default();

        // Paper: opacity 1.0 vs its own theme surface (both cozy and glass themes).
        for (name, surface, ink) in [
            ("paper/cozy", &defaults.theme.cozy.surface, &defaults.theme.cozy.ink),
            ("paper/glass", &defaults.theme.glass.surface, &defaults.theme.glass.ink),
        ] {
            let ratio = contrast(parse_rgb(ink), parse_rgb(surface));
            assert!(ratio >= 4.5, "{name} contrast {ratio:.2} < 4.5");
        }

        // Translucent presets with fixed ink: ink vs tint composited at preset opacity over
        // black, white, mid-gray. (`mist` and `clear` use wallpaper-adaptive `auto` ink + halo.)
        for preset in [BackdropPreset::Frosted, BackdropPreset::Smoke] {
            let r = preset.defaults();
            let fg = parse_rgb(&r.ink);
            let tint = parse_rgb(&r.tint);
            for bg in backgrounds {
                let comp = composite(tint, r.opacity, bg);
                let ratio = contrast(fg, comp);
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
}
