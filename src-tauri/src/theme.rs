use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, Manager};

use crate::config::{BackdropEffect, MarginConfig};
use crate::logger;

/// Applies or clears Tauri v2 Windows 11 backdrop effects (Acrylic / Mica) on the `bar`
/// window without restarting or recreating it. The island is styled by CSS only: a window
/// backdrop would frost its whole 480x200 rectangle around the pill.
// shortcut: island has no real backdrop blur; revisit with composition clip in M2
pub fn apply_window_effects(app: &AppHandle, cfg: &MarginConfig) {
    let effects = match cfg.backdrop.effect {
        BackdropEffect::None => None,
        BackdropEffect::Acrylic => Some(EffectsBuilder::new().effect(Effect::Acrylic).build()),
        BackdropEffect::Mica => Some(EffectsBuilder::new().effect(Effect::Mica).build()),
    };

    if let Some(win) = app.get_webview_window("bar") {
        if let Err(e) = win.set_effects(effects) {
            logger::warn(format!(
                "theme::apply_window_effects: set_effects failed on 'bar': {e}"
            ));
        }
    }
}
