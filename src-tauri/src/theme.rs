use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use tauri::{AppHandle, Manager};
use windows::core::{s, w};
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, GWL_EXSTYLE};

use crate::config::{BackdropEffect, BackdropPreset, MarginConfig, ResolvedBackdrop, Rgb, ThemeKind};
use crate::{island, logger};

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_DISABLED: u32 = 0;
const ACCENT_ENABLE_BLURBEHIND: u32 = 3;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;

#[repr(C)]
#[allow(non_snake_case)]
struct ACCENT_POLICY {
    AccentState: u32,
    AccentFlags: u32,
    GradientColor: u32, // AABBGGRR
    AnimationId: u32,
}

#[repr(C)]
#[allow(non_snake_case)]
struct WINDOWCOMPOSITIONATTRIBDATA {
    Attrib: u32,
    pvData: *mut c_void,
    cbData: usize,
}

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WINDOWCOMPOSITIONATTRIBDATA) -> BOOL;

static SET_WCA_FN: OnceLock<Option<SetWindowCompositionAttributeFn>> = OnceLock::new();
static ACCENT_WARNED: AtomicBool = AtomicBool::new(false);
static LAST_GLASS_LOG: Mutex<Option<String>> = Mutex::new(None);

fn load_set_wca() -> Option<SetWindowCompositionAttributeFn> {
    *SET_WCA_FN.get_or_init(|| unsafe {
        let Ok(hmod) = GetModuleHandleW(w!("user32.dll")) else {
            return None;
        };
        let proc = GetProcAddress(hmod, s!("SetWindowCompositionAttribute"))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            SetWindowCompositionAttributeFn,
        >(proc))
    })
}

fn warn_once(msg: impl AsRef<str>) {
    if !ACCENT_WARNED.swap(true, Ordering::SeqCst) {
        logger::warn(msg);
    }
}

fn parse_rgb_hex(hex: &str) -> (u8, u8, u8) {
    let bytes = hex.as_bytes();
    if bytes.len() < 7 || bytes[0] != b'#' {
        return (0, 0, 0);
    }
    let r = u8::from_str_radix(&hex[1..3], 16).unwrap_or(0);
    let g = u8::from_str_radix(&hex[3..5], 16).unwrap_or(0);
    let b = u8::from_str_radix(&hex[5..7], 16).unwrap_or(0);
    (r, g, b)
}

fn build_gradient_color(cfg: &MarginConfig, resolved: &ResolvedBackdrop) -> u32 {
    let surface_hex = if resolved.tint == "auto" {
        match cfg.general.theme {
            ThemeKind::Cozy => cfg.theme.cozy.surface.as_str(),
            ThemeKind::Glass => cfg.theme.glass.surface.as_str(),
        }
    } else {
        resolved.tint.as_str()
    };
    let (r, g, b) = parse_rgb_hex(surface_hex);
    // Keep the accent gradient alpha low (0x01..=0x10, scaled by backdrop.opacity) so Acrylic
    // always gets a non-zero alpha to blur while CSS `--surface-alpha` carries the visible tint
    // without double-tinting.
    let alpha = ((resolved.opacity.clamp(0.0, 1.0) * 16.0).round() as u8).max(0x01);
    ((alpha as u32) << 24) | ((b as u32) << 16) | ((g as u32) << 8) | (r as u32)
}

fn preset_name(preset: BackdropPreset) -> &'static str {
    match preset {
        BackdropPreset::Paper => "paper",
        BackdropPreset::Frosted => "frosted",
        BackdropPreset::Mist => "mist",
        BackdropPreset::Smoke => "smoke",
        BackdropPreset::Clear => "clear",
    }
}

fn effect_name(effect: BackdropEffect) -> &'static str {
    match effect {
        BackdropEffect::None => "none",
        BackdropEffect::Blur => "blur",
        BackdropEffect::Acrylic => "acrylic",
    }
}

fn apply_accent_to_window(
    app: &AppHandle,
    label: &str,
    set_wca: SetWindowCompositionAttributeFn,
    state: u32,
    gradient_color: u32,
) -> Option<(bool, isize)> {
    let win = app.get_webview_window(label)?;
    let raw_hwnd = match win.hwnd() {
        Ok(h) => h,
        Err(e) => {
            logger::warn(format!("theme::apply_window_effects: {label} hwnd failed: {e}"));
            return None;
        }
    };
    let hwnd = HWND(raw_hwnd.0 as *mut c_void);
    let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };

    let mut policy = ACCENT_POLICY {
        AccentState: state,
        AccentFlags: 0,
        GradientColor: gradient_color,
        AnimationId: 0,
    };
    let mut data = WINDOWCOMPOSITIONATTRIBDATA {
        Attrib: WCA_ACCENT_POLICY,
        pvData: (&mut policy as *mut ACCENT_POLICY).cast::<c_void>(),
        cbData: size_of::<ACCENT_POLICY>(),
    };

    // shortcut: undocumented user32 API, stable since Win10 1803; if a Windows update breaks it we fall back to plain transparency
    let ok = unsafe { set_wca(hwnd, &mut data) }.as_bool();
    if !ok {
        logger::warn(format!(
            "SetWindowCompositionAttribute returned FALSE on '{label}' (state={state}, ex_style={ex_style:#x}); falling back to CSS translucency"
        ));
    }
    Some((ok, ex_style))
}

/// Applies or clears accent-policy backdrop blur on `bar` (and on `island` when Glass is active)
/// without recreating either window. In Glass mode, `island` is clipped to the pill with
/// `SetWindowRgn` so the blur stays inside the pill without frosting the full 480x200 frame.
// shortcut: Glass island uses SetWindowRgn + SetWindowCompositionAttribute instead of DirectComposition clip; revisit in M2 if sub-pixel AA is needed
pub fn apply_window_effects(app: &AppHandle, cfg: &MarginConfig) {
    let Some(set_wca) = load_set_wca() else {
        warn_once(
            "user32!SetWindowCompositionAttribute unavailable; falling back to plain transparency",
        );
        return;
    };

    let (resolved, _) = cfg.resolve_backdrop(Rgb::default());
    let (state, gradient_color) = match resolved.effect {
        BackdropEffect::None => (ACCENT_DISABLED, 0),
        BackdropEffect::Blur => (ACCENT_ENABLE_BLURBEHIND, build_gradient_color(cfg, &resolved)),
        BackdropEffect::Acrylic => (
            ACCENT_ENABLE_ACRYLICBLURBEHIND,
            build_gradient_color(cfg, &resolved),
        ),
    };

    let _ = apply_accent_to_window(app, "bar", set_wca, state, gradient_color);

    if cfg.general.theme == ThemeKind::Glass {
        // Use ACCENT_ENABLE_BLURBEHIND (3) for the island in every Glass preset so SetWindowRgn
        // clips the blur to the pill shape (acrylic state 4 can ignore the window region on Win11).
        let island_res = apply_accent_to_window(
            app,
            "island",
            set_wca,
            ACCENT_ENABLE_BLURBEHIND,
            gradient_color,
        );
        island::reassert_region();
        let (rw, rh) = island::current_region_size();
        let line = format!(
            "glass: preset={} effect={} opacity={:.2} island_state={} island_region={}x{}",
            preset_name(resolved.preset),
            effect_name(resolved.effect),
            resolved.opacity,
            ACCENT_ENABLE_BLURBEHIND,
            rw,
            rh
        );
        let should_log = if let Ok(mut guard) = LAST_GLASS_LOG.lock() {
            if guard.as_deref() == Some(line.as_str()) {
                false
            } else {
                *guard = Some(line.clone());
                true
            }
        } else {
            true
        };
        if should_log {
            if let Some((ok, ex_style)) = island_res {
                logger::info(format!("{line} (wca_ok={ok}, island_ex_style={ex_style:#x})"));
            } else {
                logger::info(line);
            }
        }
    } else {
        let _ = apply_accent_to_window(app, "island", set_wca, ACCENT_DISABLED, 0);
        if let Ok(mut guard) = LAST_GLASS_LOG.lock() {
            *guard = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gradient_color_packs_aabbggrr_with_clamped_low_alpha() {
        let mut cfg = MarginConfig::default();
        cfg.general.theme = ThemeKind::Cozy;
        cfg.theme.cozy.surface = "#112233".to_string();

        cfg.backdrop.opacity = Some(0.0);
        assert_eq!(build_gradient_color(&cfg, &cfg.resolve_backdrop(Rgb::default()).0), 0x0133_2211);

        cfg.backdrop.opacity = Some(1.0);
        assert_eq!(build_gradient_color(&cfg, &cfg.resolve_backdrop(Rgb::default()).0), 0x1033_2211);

        cfg.general.theme = ThemeKind::Glass;
        cfg.theme.glass.surface = "#204060".to_string();
        cfg.backdrop.opacity = Some(0.5);
        // Glass paper defaults to warm light tint #FAF5EB.
        assert_eq!(build_gradient_color(&cfg, &cfg.resolve_backdrop(Rgb::default()).0), 0x08EB_F5FA);

        // Explicit tint = "auto" falls back to theme.glass.surface.
        cfg.backdrop.tint = Some("auto".to_string());
        assert_eq!(build_gradient_color(&cfg, &cfg.resolve_backdrop(Rgb::default()).0), 0x0860_4020);

        // Explicit tint (e.g. smoke preset) overrides theme surface color.
        cfg.backdrop.tint = Some("#1C1C1E".to_string());
        cfg.backdrop.opacity = Some(0.70);
        assert_eq!(build_gradient_color(&cfg, &cfg.resolve_backdrop(Rgb::default()).0), 0x0B1E_1C1C);
    }
}
