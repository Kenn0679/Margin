use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::{self, CardSize, LayoutMode, MarginConfig, WallpaperConfig, WallpaperMode,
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
        Self { mode: config.layout_mode, widgets }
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
        let mut layout = Layout { mode: LayoutMode::Canvas, widgets: BTreeMap::new() };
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
