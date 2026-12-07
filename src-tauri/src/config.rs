use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use notify::{Config as NotifyConfig, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::{appbar, logger, theme};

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
accent = "#E2A03F"

[backdrop]                # applies to whichever theme is active
preset = "paper"          # paper | frosted | mist | smoke | clear
# Presets:
#   paper   : effect = "none",    opacity = 1.00, tint = "auto",    border = "auto"       (solid, default look)
#   frosted : effect = "acrylic", opacity = 0.55, tint = "auto",    border = "auto"       (macOS-like frosted glass)
#   mist    : effect = "blur",    opacity = 0.35, tint = "auto",    border = "auto"       (light blur, wallpaper visible)
#   smoke   : effect = "acrylic", opacity = 0.70, tint = "#1C1C1E", border = "#FFFFFF22"  (dark smoked glass)
#   clear   : effect = "none",    opacity = 0.00, tint = "auto",    border = "none"       (no background, text only)
# Any key below overrides the preset. Leave them out to use the preset values.
# effect  = "acrylic"     # none | blur | acrylic (bar only; none + opacity < 1 = plain see-through)
# opacity = 0.55          # 0.0..1.0, alpha of the backdrop surface color
# tint    = "auto"        # auto (= theme surface) | "#RRGGBB"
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
    pub border: Option<String>,
}

impl Default for BackdropConfig {
    fn default() -> Self {
        Self {
            preset: BackdropPreset::Paper,
            effect: None,
            opacity: None,
            tint: None,
            border: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolvedBackdrop {
    pub preset: BackdropPreset,
    pub effect: BackdropEffect,
    pub opacity: f64,
    pub tint: String,
    pub border: String,
}

impl BackdropPreset {
    pub fn defaults(self) -> ResolvedBackdrop {
        match self {
            Self::Paper => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::None,
                opacity: 1.0,
                tint: "auto".to_string(),
                border: "auto".to_string(),
            },
            Self::Frosted => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Acrylic,
                opacity: 0.55,
                tint: "auto".to_string(),
                border: "auto".to_string(),
            },
            Self::Mist => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Blur,
                opacity: 0.35,
                tint: "auto".to_string(),
                border: "auto".to_string(),
            },
            Self::Smoke => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::Acrylic,
                opacity: 0.70,
                tint: "#1C1C1E".to_string(),
                border: "#FFFFFF22".to_string(),
            },
            Self::Clear => ResolvedBackdrop {
                preset: self,
                effect: BackdropEffect::None,
                opacity: 0.0,
                tint: "auto".to_string(),
                border: "none".to_string(),
            },
        }
    }
}

impl BackdropConfig {
    pub fn resolve(&self) -> ResolvedBackdrop {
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
            accent: "#E2A03F".to_string(),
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
    bar_acked: bool,
    island_acked: bool,
}

pub struct ConfigState {
    pub current: MarginConfig,
    pub user_css: String,
    pub error: Option<String>,
    pub revision: u64,
    pending_ack: Option<PendingAck>,
}

impl ConfigState {
    pub fn new() -> Self {
        Self {
            current: MarginConfig::default(),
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
            backdrop: self.current.backdrop.resolve(),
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

pub fn ack_applied(window: &str, revision: u64) {
    let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    let Some(pending) = guard.pending_ack.as_mut() else {
        return;
    };
    if pending.revision != revision {
        return;
    }

    match window {
        "bar" => pending.bar_acked = true,
        "island" => pending.island_acked = true,
        _ => return,
    }

    if pending.bar_acked && pending.island_acked {
        let elapsed_ms = pending.started_at.elapsed().as_millis();
        logger::info(format!(
            "config applied in {elapsed_ms} ms (rev={revision})"
        ));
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
    let config_path = dir.join("config.toml");
    let raw_toml = match read_file_with_retry(&config_path) {
        Ok(s) => Ok(s),
        Err(e) => Err(format!("Failed to read config.toml: {e}")),
    };
    let user_css = read_file_with_retry(&dir.join("user.css"));

    let (payload, height_changed) = {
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

        guard.revision += 1;
        let rev = guard.revision;
        guard.pending_ack = Some(PendingAck {
            revision: rev,
            started_at,
            bar_acked: false,
            island_acked: false,
        });

        (guard.payload(), height_changed)
    };

    let cfg_for_main = payload.config.clone();
    let app_for_main = app.clone();
    if let Err(e) = app.run_on_main_thread(move || {
        theme::apply_window_effects(&app_for_main, &cfg_for_main);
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
            "border = 'none'",
            "border = '#FFFFFF2E'",
        ] {
            assert!(parse_and_validate(&format!("[backdrop]\n{line}")).is_ok(), "{line}");
        }
    }

    #[test]
    fn each_preset_resolves_to_expected_values() {
        let cases = [
            ("paper", BackdropPreset::Paper, BackdropEffect::None, 1.0, "auto", "auto"),
            ("frosted", BackdropPreset::Frosted, BackdropEffect::Acrylic, 0.55, "auto", "auto"),
            ("mist", BackdropPreset::Mist, BackdropEffect::Blur, 0.35, "auto", "auto"),
            ("smoke", BackdropPreset::Smoke, BackdropEffect::Acrylic, 0.70, "#1C1C1E", "#FFFFFF22"),
            ("clear", BackdropPreset::Clear, BackdropEffect::None, 0.0, "auto", "none"),
        ];
        for (name, preset, effect, opacity, tint, border) in cases {
            let cfg = parse_and_validate(&format!("[backdrop]\npreset = '{name}'"))
                .unwrap_or_else(|e| panic!("preset {name} failed: {e}"));
            let r = cfg.backdrop.resolve();
            assert_eq!(r.preset, preset);
            assert_eq!(r.effect, effect);
            assert_eq!(r.opacity, opacity);
            assert_eq!(r.tint, tint);
            assert_eq!(r.border, border);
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
        assert_eq!(r.tint, "auto");
        assert_eq!(r.border, "auto");

        let smoke = parse_and_validate(
            r##"
            [backdrop]
            preset = "smoke"
            tint = "#102030"
            "##,
        )
        .expect("smoke with tint override should be valid");
        let sr = smoke.backdrop.resolve();
        assert_eq!(sr.preset, BackdropPreset::Smoke);
        assert_eq!(sr.effect, BackdropEffect::Acrylic);
        assert_eq!(sr.opacity, 0.70);
        assert_eq!(sr.tint, "#102030");
        assert_eq!(sr.border, "#FFFFFF22");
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
}
