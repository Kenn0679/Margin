use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use notify::{Config as NotifyConfig, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::{appbar, logger, tray};

pub const DEFAULT_CONFIG_TOML: &str = r##"# Margin configuration
# Changes to this file are hot-reloaded automatically.

[general]
autostart = false         # start Margin when you sign in to Windows

[appearance]
material = "glass"        # glass | solid
mode = "dark"             # dark | light

[bar]
edge = "top"              # top | bottom | left | right
height = 38               # logical px, 24..64 (bar thickness; width when edge is left/right)
modules_left = ["active_window"]
modules_center = []
modules_right = ["clock"]

[modules.clock]
format = "%H:%M"          # tokens: %H %M %S %d %m %Y %a %b %%
digits = "inter"          # inter | dot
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MarginConfig {
    pub general: GeneralConfig,
    pub appearance: AppearanceConfig,
    pub bar: BarConfig,
    pub modules: ModulesConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeneralConfig {
    pub autostart: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppearanceConfig {
    pub material: Material,
    pub mode: ColorMode,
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
    pub user_css: String,
    pub error: Option<String>,
    pub revision: u64,
    last_warned_removed: Vec<&'static str>,
    pending_ack: Option<PendingAck>,
}

impl ConfigState {
    pub fn new() -> Self {
        Self {
            current: MarginConfig::default(),
            user_css: String::new(),
            error: None,
            revision: 1,
            last_warned_removed: Vec::new(),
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
            user_css: self.user_css.clone(),
            error: self.error.clone(),
        }
    }

    /// Parses and validates `raw`, updating `current` on success or keeping the last good
    /// config and recording `error` on failure. Returns `Ok(bar_changed)` on success, where
    /// `bar_changed` is true when `bar.height` or `bar.edge` changed.
    pub fn apply_toml(&mut self, raw: &str) -> Result<bool, String> {
        match parse_and_validate_with_warnings(raw) {
            Ok((next, removed)) => {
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

/// Parses and validates `raw`, ignoring removed legacy keys (`general.theme`, `[theme.*]`,
/// `[backdrop]`) and returning their names so callers can log a single warning.
pub fn parse_and_validate_with_warnings(
    raw: &str,
) -> Result<(MarginConfig, Vec<&'static str>), String> {
    let mut table: toml::Table =
        toml::from_str(raw).map_err(|e| format!("TOML parse error: {e}"))?;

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

    let cfg: MarginConfig = toml::Value::Table(table)
        .try_into()
        .map_err(|e| format!("TOML parse error: {e}"))?;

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

    Ok((cfg, removed))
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
        table = table[*seg]
            .as_table_mut()
            .ok_or_else(|| format!("section [{section}] is not a table"))?;
    }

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
    let (payload, bar_changed, reload_ok, rev) = {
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

        (guard.payload(), bar_changed, reload_ok, rev)
    };

    if reload_ok {
        crate::autostart::apply(payload.config.general.autostart);
    }

    let emit_start = Instant::now();
    let cfg_for_main = payload.config.clone();
    if let Err(e) = app.run_on_main_thread(move || {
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
        let (cfg, removed) =
            parse_and_validate_with_warnings(DEFAULT_CONFIG_TOML).expect("default config valid");
        assert!(removed.is_empty());
        assert!(!cfg.general.autostart);
        assert_eq!(cfg.appearance.material, Material::Glass);
        assert_eq!(cfg.appearance.mode, ColorMode::Dark);
        assert_eq!(cfg.bar.edge, BarEdge::Top);
        assert_eq!(cfg.bar.height, 38);
        assert_eq!(cfg.bar.modules_left, vec!["active_window"]);
        assert!(cfg.bar.modules_center.is_empty());
        assert_eq!(cfg.bar.modules_right, vec!["clock"]);
        assert_eq!(cfg.modules.clock.format, "%H:%M");
        assert_eq!(cfg.modules.clock.digits, ClockDigits::Inter);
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
        assert_eq!(cfg.bar.modules_left, vec!["active_window"]);
        assert!(cfg.bar.modules_center.is_empty());
        assert_eq!(cfg.bar.modules_right, vec!["clock"]);
        assert_eq!(cfg.modules.clock.format, "%H:%M");
        assert_eq!(cfg.modules.clock.digits, ClockDigits::Inter);
        assert_eq!(cfg.appearance.material, Material::Glass);
        assert_eq!(cfg.appearance.mode, ColorMode::Dark);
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
    }
}
