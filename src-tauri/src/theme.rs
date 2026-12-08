use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use tauri::{AppHandle, Manager};
use windows::core::{s, w};
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

use crate::config::{BackdropEffect, MarginConfig, ResolvedBackdrop, Rgb, ThemeKind};
use crate::logger;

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

/// Applies or clears accent-policy backdrop blur on the never-active `bar` window without
/// recreating it. The island is styled by CSS only: a window blur would frost its whole
/// 480x200 rectangle around the pill.
// shortcut: island has no real backdrop blur; revisit with composition clip in M2
pub fn apply_window_effects(app: &AppHandle, cfg: &MarginConfig) {
    let Some(win) = app.get_webview_window("bar") else {
        return;
    };
    let raw_hwnd = match win.hwnd() {
        Ok(h) => h,
        Err(e) => {
            logger::warn(format!("theme::apply_window_effects: bar hwnd failed: {e}"));
            return;
        }
    };
    let hwnd = HWND(raw_hwnd.0 as *mut c_void);
    let (resolved, _) = cfg.resolve_backdrop(Rgb::default());

    let (state, gradient_color) = match resolved.effect {
        BackdropEffect::None => (ACCENT_DISABLED, 0),
        BackdropEffect::Blur => (ACCENT_ENABLE_BLURBEHIND, build_gradient_color(cfg, &resolved)),
        BackdropEffect::Acrylic => (
            ACCENT_ENABLE_ACRYLICBLURBEHIND,
            build_gradient_color(cfg, &resolved),
        ),
    };

    let Some(set_wca) = load_set_wca() else {
        warn_once(
            "user32!SetWindowCompositionAttribute unavailable; falling back to plain transparency",
        );
        return;
    };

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
        warn_once(
            "SetWindowCompositionAttribute returned FALSE; falling back to plain transparency",
        );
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
