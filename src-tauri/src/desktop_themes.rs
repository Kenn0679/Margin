use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::config::{self, CardSize, DashboardConfig, LayoutMode, MarginConfig, WallpaperConfig, WallpaperMode,
    WallpaperPreset, WidgetPosition, WidgetSlotConfig, WidgetsConfig};
use crate::monitor::MonitorInfo;
use crate::widgets::WidgetId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    All,
    Wallpaper,
    Layout,
}

impl Scope {
    pub(crate) fn wallpaper(self) -> bool {
        self != Self::Layout
    }

    pub(crate) fn layout(self) -> bool {
        self != Self::Wallpaper
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Layout {
    pub(crate) mode: LayoutMode,
    pub(crate) widgets: BTreeMap<String, WidgetSlotConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) dashboard: Option<DashboardConfig>,
}

impl Layout {
    pub(crate) fn capture(config: &WidgetsConfig) -> Self {
        let widgets = WidgetId::ALL.into_iter().map(|id| {
            let key = id.key();
            let mut slot = WidgetSlotConfig {
                enabled: config.is_widget_enabled(key),
                ..WidgetSlotConfig::default()
            };
            if let Some(position) = config.position(key) {
                slot.monitor = Some(position.monitor);
                slot.x = Some(position.x);
                slot.y = Some(position.y);
            }
            match config.card_size(key) {
                Some(CardSize::Scale(scale)) => slot.scale = Some(scale),
                Some(CardSize::Free { width, height }) => {
                    slot.width = Some(width);
                    slot.height = Some(height);
                }
                None => {}
            }
            (key.to_owned(), slot)
        }).collect();
        Self { mode: config.layout_mode, widgets, dashboard: Some(config.dashboard.clone()) }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Preset {
    pub(crate) wallpaper: WallpaperConfig,
    pub(crate) layout: Layout,
}

impl Preset {
    pub(crate) fn topographic(monitors: &[MonitorInfo], config: &WidgetsConfig) -> Self {
        let mut layout = Layout { mode: LayoutMode::Canvas, widgets: BTreeMap::new(), dashboard: None };
        if let Some(primary) = monitors.iter().find(|monitor| monitor.is_primary) {
            let work = crate::widgets::effective_work_area(primary);
            let primary_clock = config.position("clock").is_none_or(|pos| pos.monitor == primary.name);
            if primary_clock && work.right > work.left && work.bottom > work.top && primary.dpi > 0 {
                let logical = 96.0 / f64::from(primary.dpi);
                let position = WidgetPosition {
                    monitor: primary.name.clone(),
                    x: (f64::from(work.right - work.left) * logical * 0.08).round() as i32,
                    y: (f64::from(work.bottom - work.top) * logical * 0.08).round() as i32,
                };
                layout.widgets.insert("clock".into(), WidgetSlotConfig {
                    monitor: Some(position.monitor), x: Some(position.x), y: Some(position.y),
                    scale: Some(125), ..WidgetSlotConfig::default()
                });
            }
        }
        Self {
            wallpaper: WallpaperConfig {
                mode: WallpaperMode::InkShader,
                shader_preset: WallpaperPreset::Topographic,
                ..WallpaperConfig::default()
            },
            layout,
        }
    }
}

const STORE_VERSION: u32 = 1;
const MAX_PRESETS: usize = 64;
pub(crate) const MAX_NAME: usize = 80;
static PRESET_IO: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NamedPreset {
    pub(crate) name: String,
    pub(crate) preset: Preset,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetFile {
    version: u32,
    presets: Vec<NamedPreset>,
}

fn load_file(path: &Path) -> Result<Vec<NamedPreset>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err("Could not read saved themes.".into()),
    };
    let file: PresetFile = serde_json::from_slice(&bytes)
        .map_err(|_| "Could not read the saved themes file.".to_owned())?;
    if file.version != STORE_VERSION {
        return Err("The saved themes file uses an unsupported version.".into());
    }
    if file.presets.len() > MAX_PRESETS {
        return Err("The saved themes file exceeds the gallery limit.".into());
    }
    Ok(file.presets)
}

pub(crate) fn load() -> Result<Vec<NamedPreset>, String> {
    load_file(&config::config_dir().join("desktop-themes.json"))
}

pub(crate) fn save(
    name: &str,
    current: &MarginConfig,
    display: &str,
) -> Result<Vec<NamedPreset>, String> {
    let preset = Preset {
        wallpaper: current.wallpaper_for(display).clone(),
        layout: Layout::capture(&current.widgets),
    };
    save_file(&config::config_dir().join("desktop-themes.json"), name, preset)
}

fn save_file(path: &Path, name: &str, preset: Preset) -> Result<Vec<NamedPreset>, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err("Enter a theme name of up to 80 characters.".into());
    }
    let _guard = PRESET_IO.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut presets = load_file(path)?;
    if name.eq_ignore_ascii_case("Topographic") || presets.iter().any(|saved| saved.name.to_lowercase() == name.to_lowercase()) {
        return Err("A theme with that name already exists.".into());
    }
    if presets.len() == MAX_PRESETS {
        return Err("Gallery Local can store up to 64 themes.".into());
    }
    presets.push(NamedPreset { name: name.into(), preset });
    let file = PresetFile { version: STORE_VERSION, presets };
    crate::kept::save(path, &file).map_err(|_| "Could not save the theme.".to_owned())?;
    Ok(file.presets)
}

pub(crate) fn apply(
    preset: &Preset,
    scope: Scope,
    displays: &[String],
    expected: &MarginConfig,
) -> Result<(), String> {
    if scope.wallpaper() {
        if displays.is_empty() {
            return Err("Choose a connected display.".into());
        }
        if preset.wallpaper.mode == WallpaperMode::Video {
            let before = crate::wallpaper::video_file_stamp(&preset.wallpaper)
                .ok_or("The preset's video file is missing. Restore the file and try again.")?;
            let (status, _) = crate::wallpaper::settings_preview(&displays[0], &preset.wallpaper);
            if status != crate::wallpaper::VideoStatus::Ready
                || crate::wallpaper::video_file_stamp(&preset.wallpaper) != Some(before)
            {
                return Err("Could not read the preset's video. Check the file and try again.".into());
            }
        } else {
            for display in displays {
                crate::wallpaper::feeds::prepare(display, &preset.wallpaper)
                    .map_err(|_| "Could not prepare the preset wallpaper. Try again.".to_owned())?;
            }
        }
    }
    config::apply_desktop_theme(preset, scope, displays, expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_dashboard_round_trips_and_is_optional_in_version_one() {
        let old: Layout = serde_json::from_str(r#"{"mode":"canvas","widgets":{}}"#).unwrap();
        assert_eq!(old.dashboard, None);
        assert!(!serde_json::to_value(&old).unwrap().as_object().unwrap().contains_key("dashboard"));
        let config = WidgetsConfig {
            dashboard: DashboardConfig {
                enabled: true,
                placement: Some(config::DashboardPlacement {
                    position: WidgetPosition { monitor: "DISPLAY2".into(), x: 8, y: 16 },
                    width: 848, height: 400,
                }),
                ..DashboardConfig::default()
            },
            ..WidgetsConfig::default()
        };
        let captured = Layout::capture(&config);
        assert_eq!(captured.dashboard, Some(config.dashboard));
        let raw = serde_json::to_string(&captured).unwrap();
        assert_eq!(serde_json::from_str::<Layout>(&raw).unwrap(), captured);
    }

    #[test]
    fn named_theme_round_trips_and_invalid_store_is_preserved() {
        let dir = std::env::temp_dir().join(format!(
            "margin-themes-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
        ));
        let path = dir.join("desktop-themes.json");
        let config = MarginConfig::default();
        let preset = Preset {
            wallpaper: WallpaperConfig {
                mode: WallpaperMode::Video, video_path: "C:/Videos/desktop.mp4".into(),
                ..WallpaperConfig::default()
            },
            layout: Layout::capture(&config.widgets),
        };
        assert!(load_file(&path).unwrap().is_empty());
        let saved = save_file(&path, "  Thành phố  ", preset.clone()).unwrap();
        assert_eq!(saved[0].name, "Thành phố");
        assert_eq!(saved[0].preset, preset);
        assert_eq!(load_file(&path).unwrap(), saved);
        assert!(save_file(&path, "THÀNH PHỐ", preset.clone()).is_err());

        let unsupported = br#"{"version":2,"presets":[]}"#;
        std::fs::write(&path, unsupported).unwrap();
        assert!(load_file(&path).is_err());
        assert!(save_file(&path, "Another theme", preset).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), unsupported);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn a_missing_local_video_rejects_wallpaper_before_config_io() {
        let config = MarginConfig::default();
        let preset = Preset {
            wallpaper: WallpaperConfig { mode: WallpaperMode::Video, ..WallpaperConfig::default() },
            layout: Layout::capture(&config.widgets),
        };
        let error = apply(&preset, Scope::Wallpaper, &["DISPLAY1".into()], &config).unwrap_err();
        assert!(error.contains("video file is missing"));
    }
}
