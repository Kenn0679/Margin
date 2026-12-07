use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, Manager};

use crate::config::{GlassBackdrop, MarginConfig, ThemeKind};
use crate::logger;

/// Applies or clears Tauri v2 Windows 11 backdrop effects (Acrylic / Mica) on the `bar`
/// window without restarting or recreating it. The island is styled by CSS only: a window
/// backdrop would frost its whole 480x200 rectangle around the pill.
// shortcut: island has no real backdrop blur in glass; revisit with composition clip in M2
pub fn apply_window_effects(app: &AppHandle, cfg: &MarginConfig) {
    let effects = match cfg.general.theme {
        ThemeKind::Cozy => None,
        ThemeKind::Glass => match cfg.theme.glass.backdrop {
            GlassBackdrop::Acrylic => Some(EffectsBuilder::new().effect(Effect::Acrylic).build()),
            GlassBackdrop::Mica => Some(EffectsBuilder::new().effect(Effect::Mica).build()),
            GlassBackdrop::None => None,
        },
    };

    if let Some(win) = app.get_webview_window("bar") {
        if let Err(e) = win.set_effects(effects) {
            logger::warn(format!(
                "theme::apply_window_effects: set_effects failed on 'bar': {e}"
            ));
        }
    }
}
