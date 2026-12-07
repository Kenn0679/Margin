use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, Manager};

use crate::config::{GlassBackdrop, MarginConfig, ThemeKind};
use crate::logger;

/// Applies or clears Tauri v2 Windows 11 backdrop effects (Acrylic / Mica) on both
/// `bar` and `island` windows without restarting or recreating them.
pub fn apply_window_effects(app: &AppHandle, cfg: &MarginConfig) {
    let effects = match cfg.general.theme {
        ThemeKind::Cozy => None,
        ThemeKind::Glass => match cfg.theme.glass.backdrop {
            GlassBackdrop::Acrylic => Some(EffectsBuilder::new().effect(Effect::Acrylic).build()),
            GlassBackdrop::Mica => Some(EffectsBuilder::new().effect(Effect::Mica).build()),
            GlassBackdrop::None => None,
        },
    };

    for label in ["bar", "island"] {
        if let Some(win) = app.get_webview_window(label) {
            if let Err(e) = win.set_effects(effects.clone()) {
                logger::warn(format!(
                    "theme::apply_window_effects: set_effects failed on '{label}': {e}"
                ));
            }
        }
    }
}
