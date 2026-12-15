//! Ink design tokens mirroring `.claude/DESIGN_FROZEN.md` and `src/styles.css`,
//! selected directly from `crate::config` types (`AppearanceConfig`, `BarConfig`, `ClockDigits`).

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use windows::core::w;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::config::{AppearanceConfig, BarConfig, ClockDigits, ColorMode, MarginConfig, Material};

static TRANSPARENCY: AtomicBool = AtomicBool::new(true);
static GLASS_CLARITY: AtomicU8 = AtomicU8::new(50);

#[cfg(test)]
thread_local! {
    static TEST_GLASS_CLARITY: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_test_clarity<T>(clarity: u8, render: impl FnOnce() -> T) -> T {
    struct Reset(Option<u8>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_GLASS_CLARITY.set(self.0);
        }
    }
    let _reset = Reset(TEST_GLASS_CLARITY.replace(Some(clarity.min(100))));
    render()
}

pub(crate) fn set_glass_clarity(clarity: u8) {
    GLASS_CLARITY.store(clarity.min(100), Ordering::Relaxed);
}

pub(crate) fn glass_clarity() -> u8 {
    let c = GLASS_CLARITY.load(Ordering::Relaxed);
    #[cfg(test)]
    let c = TEST_GLASS_CLARITY.get().unwrap_or(c);
    c.min(100)
}

thread_local! {
    static IN_COMP_PAINT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Scopes `Palette::surface()` and `launcher_fill()` to frosted-glass tint alphas while a
/// `CompositionWindow` frame is painting (leaving `LayeredWindow` / `DibSurface` / gallery
/// renders untouched).
pub(crate) fn with_composition_paint<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            IN_COMP_PAINT.set(self.0);
        }
    }
    let _reset = Reset(IN_COMP_PAINT.replace(true));
    f()
}

pub(crate) fn in_composition_paint() -> bool {
    IN_COMP_PAINT.get()
}

#[cfg(test)]
thread_local! {
    static TEST_TRANSPARENCY: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn with_test_transparency<T>(enabled: bool, render: impl FnOnce() -> T) -> T {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_TRANSPARENCY.set(self.0);
        }
    }
    let _reset = Reset(TEST_TRANSPARENCY.replace(Some(enabled)));
    render()
}

pub fn refresh_transparency() {
    let mut enabled = 1u32;
    let mut size = size_of::<u32>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut enabled as *mut u32).cast()),
            Some(&mut size),
        )
    };
    TRANSPARENCY.store(result != ERROR_SUCCESS || enabled != 0, Ordering::Relaxed);
}

pub(crate) fn transparency_enabled() -> bool {
    let enabled = TRANSPARENCY.load(Ordering::Relaxed);
    #[cfg(test)]
    let enabled = TEST_TRANSPARENCY.get().unwrap_or(enabled);
    enabled
}

/// Named frosted-glass tint alphas (Balanced default at clarity = 50; RGB stays locked to Ink Glass).
/// Dark defaults are lowered moderately (0.45 / 0.58) so DWM's fixed-radius blur remains clearly
/// legible over dark wallpapers while keeping #F4F4F6 text well above WCAG AAA contrast.
pub(crate) const BLUR_SURFACE_DARK_ALPHA: f32 = 0.45;
pub(crate) const BLUR_SURFACE_LIGHT_ALPHA: f32 = 0.62;
pub(crate) const BLUR_PANEL_DARK_ALPHA: f32 = 0.58;
pub(crate) const BLUR_PANEL_LIGHT_ALPHA: f32 = 0.72;
pub(crate) const TRANSPARENCY_OFF_DARK_ALPHA: f32 = 0.92;
pub(crate) const TRANSPARENCY_OFF_LIGHT_ALPHA: f32 = 0.94;

/// Maps `glass_clarity` (`0..=100`, default `50` = Balanced, `85` = Clear) to tint alpha only.
pub(crate) fn blurred_tint_alpha(mode: ColorMode, panel: bool, clarity: u8) -> f32 {
    let (a0, a50, a85, a100) = match (mode, panel) {
        (ColorMode::Dark, false) => (0.68, BLUR_SURFACE_DARK_ALPHA, 0.32, 0.26),
        (ColorMode::Light, false) => (0.78, BLUR_SURFACE_LIGHT_ALPHA, 0.48, 0.42),
        (ColorMode::Dark, true) => (0.76, BLUR_PANEL_DARK_ALPHA, 0.45, 0.38),
        (ColorMode::Light, true) => (0.84, BLUR_PANEL_LIGHT_ALPHA, 0.58, 0.52),
    };
    let c = clarity.min(100) as f32;
    if c <= 50.0 {
        a0 + (a50 - a0) * (c / 50.0)
    } else if c <= 85.0 {
        a50 + (a85 - a50) * ((c - 50.0) / 35.0)
    } else {
        a85 + (a100 - a85) * ((c - 85.0) / 15.0)
    }
}

/// Constructs a straight-alpha `D2D1_COLOR_F` from sRGB 0..=255 components and alpha 0.0..=1.0.
pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

/// Constructs an opaque `D2D1_COLOR_F` from sRGB 0..=255 components.
pub const fn rgb(r: u8, g: u8, b: u8) -> D2D1_COLOR_F {
    rgba(r, g, b, 1.0)
}

/// Fully transparent black for clearing layered surfaces.
pub const TRANSPARENT: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};

/// Returns `c` with its alpha multiplied by `factor` (clamped to `0.0..=1.0`).
pub fn with_alpha(c: D2D1_COLOR_F, alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        a: alpha.clamp(0.0, 1.0),
        ..c
    }
}

/// Resolved Ink colors for a specific mode and material.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub mode: ColorMode,
    pub material: Material,
    pub solid: D2D1_COLOR_F,
    pub glass: D2D1_COLOR_F,
    pub surface: D2D1_COLOR_F,
    pub ink: D2D1_COLOR_F,
    pub muted: D2D1_COLOR_F,
    pub metadata: D2D1_COLOR_F,
    pub text_muted: D2D1_COLOR_F,
    pub line: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub on_accent: D2D1_COLOR_F,
}

impl Palette {
    pub fn for_appearance(appearance: &AppearanceConfig) -> Self {
        set_glass_clarity(appearance.glass_clarity);
        Self::new(appearance.mode, appearance.material)
    }

    pub fn new(mode: ColorMode, material: Material) -> Self {
        let enabled = TRANSPARENCY.load(Ordering::Relaxed);
        #[cfg(test)]
        let enabled = TEST_TRANSPARENCY.get().unwrap_or(enabled);
        Self::with_transparency(mode, material, enabled)
    }

    pub const fn with_transparency(mode: ColorMode, material: Material, enabled: bool) -> Self {
        let (solid, glass, ink, muted, line, accent, on_accent) = match mode {
            ColorMode::Dark => (
                rgb(18, 18, 21),
                rgba(17, 17, 20, if enabled { 0.84 } else { 0.92 }),
                rgb(244, 244, 246),
                rgb(161, 161, 170),
                rgba(255, 255, 255, 0.10),
                rgb(239, 68, 68),
                rgb(17, 17, 19),
            ),
            ColorMode::Light => (
                rgb(255, 255, 255),
                rgba(248, 248, 250, if enabled { 0.88 } else { 0.94 }),
                rgb(17, 17, 19),
                rgb(82, 82, 91),
                rgba(0, 0, 0, 0.08),
                rgb(225, 29, 72),
                rgb(255, 255, 255),
            ),
        };
        let surface = match material {
            Material::Glass => glass,
            Material::Solid => solid,
        };
        Self {
            mode,
            material,
            solid,
            glass,
            surface,
            ink,
            muted,
            metadata: rgb(113, 113, 122),
            text_muted: muted,
            line,
            accent,
            on_accent,
        }
    }

    pub fn surface(&self) -> D2D1_COLOR_F {
        if self.material == Material::Glass {
            if in_composition_paint() {
                self.glass_surface(true)
            } else {
                Self::new(self.mode, self.material).surface
            }
        } else {
            self.solid
        }
    }

    /// Standard surface fill (bars, dock, widgets, collapsed Island): uses frosted tint when
    /// `blurred` is true and Windows Transparency effects are on; falls back to 0.92/0.94 when
    /// Transparency is off, or standard layered Glass (0.84/0.88) when unblurred.
    pub(crate) fn glass_surface(&self, blurred: bool) -> D2D1_COLOR_F {
        if self.material != Material::Glass {
            return self.solid;
        }
        if !blurred {
            return self.surface();
        }
        let alpha = if transparency_enabled() {
            blurred_tint_alpha(self.mode, false, glass_clarity())
        } else {
            match self.mode {
                ColorMode::Dark => TRANSPARENCY_OFF_DARK_ALPHA,
                ColorMode::Light => TRANSPARENCY_OFF_LIGHT_ALPHA,
            }
        };
        with_alpha(self.glass, alpha)
    }

    /// Dense panel / popover fill (Island Panel, Audio popover, Systray drawer, Dock menu, Rail):
    /// uses panel frosted tint when `blurred` is true and Windows Transparency effects are on;
    /// falls back to 0.92/0.94 otherwise.
    pub(crate) fn glass_panel_surface(&self, blurred: bool) -> D2D1_COLOR_F {
        if self.material != Material::Glass {
            return self.solid;
        }
        let alpha = if blurred && transparency_enabled() {
            blurred_tint_alpha(self.mode, true, glass_clarity())
        } else {
            match self.mode {
                ColorMode::Dark => TRANSPARENCY_OFF_DARK_ALPHA,
                ColorMode::Light => TRANSPARENCY_OFF_LIGHT_ALPHA,
            }
        };
        with_alpha(self.glass, alpha)
    }

    /// Island collapsed/hover fill when backed by `CompositionWindow` backdrop blur.
    pub(crate) fn island_blurred_surface(&self) -> D2D1_COLOR_F {
        self.glass_surface(true)
    }

    /// Island Panel fill when backed by `CompositionWindow` backdrop blur.
    pub(crate) fn island_panel_blurred_surface(&self) -> D2D1_COLOR_F {
        self.glass_panel_surface(true)
    }

    /// Opaque version of a subtle Ink overlay on the solid surface, for native edit controls.
    pub fn solid_layer(&self) -> D2D1_COLOR_F {
        let mix =
            |background, foreground| background + (foreground - background) * self.line.a * 0.35;
        D2D1_COLOR_F {
            r: mix(self.solid.r, self.ink.r),
            g: mix(self.solid.g, self.ink.g),
            b: mix(self.solid.b, self.ink.b),
            a: 1.0,
        }
    }

    /// Disabled control ink (`opacity: 0.35` in `src/styles.css`).
    pub fn disabled_ink(&self) -> D2D1_COLOR_F {
        with_alpha(self.ink, self.ink.a * 0.35)
    }

    /// Placeholder text colour (`opacity: 0.65` on `text_muted`).
    pub fn placeholder(&self) -> D2D1_COLOR_F {
        with_alpha(self.text_muted, self.text_muted.a * 0.65)
    }
}

/// Font family role matching `src/styles.css`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontFamily {
    Inter,
    JetBrainsMono,
}

/// Font weight supported by the bundled private font collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontWeight {
    Regular = 400,
    Medium = 500,
    SemiBold = 600,
    Bold = 700,
}

impl FontWeight {
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Reusable typographic style token (logical DIP size, weight, optional tabular digits).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TypeStyle {
    pub family: FontFamily,
    pub weight: FontWeight,
    pub size: f32,
    pub line_height: f32,
    pub tabular_nums: bool,
}

impl TypeStyle {
    pub const fn inter(weight: FontWeight, size: f32, line_height: f32) -> Self {
        Self {
            family: FontFamily::Inter,
            weight,
            size,
            line_height,
            tabular_nums: false,
        }
    }

    pub const fn inter_tabular(weight: FontWeight, size: f32, line_height: f32) -> Self {
        Self {
            family: FontFamily::Inter,
            weight,
            size,
            line_height,
            tabular_nums: true,
        }
    }

    pub const fn mono(size: f32, line_height: f32) -> Self {
        Self {
            family: FontFamily::JetBrainsMono,
            weight: FontWeight::Regular,
            size,
            line_height,
            tabular_nums: true,
        }
    }
}

/// Bar & collapsed Island metrics derived from `bar.height` (24..=64, default 38),
/// matching the CSS custom properties in `src/styles.css`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarMetrics {
    pub bar_height: f32,
    pub inset: f32,
    pub gap: f32,
    pub module_thickness: f32,
    pub module_radius: f32,
    pub module_pad_x: f32,
    pub module_pad_y: f32,
    pub island_idle_width: f32,
    pub island_width: f32,
    pub island_gap: f32,
    pub title_max_width: f32,
    pub module_font_size: f32,
    pub island_font_size: f32,
    pub clock_font_size: f32,
    pub clock_side_font_size: f32,
    pub dot_height: f32,
    pub dot_side_height: f32,
    pub island_art_size: f32,
    pub island_art_radius: f32,
    pub island_eq_height: f32,
}

impl BarMetrics {
    pub fn from_bar_height(bar_height: u32) -> Self {
        let bar_h = (bar_height.clamp(24, 64)) as f32;
        let inset = 5.0;
        let mod_t = bar_h - inset * 2.0;
        let mod_r = 10.0f32.min(mod_t * 0.5);
        let dot_h = (mod_t - 4.0).clamp(8.0, 13.0);
        Self {
            bar_height: bar_h,
            inset,
            gap: 6.0,
            module_thickness: mod_t,
            module_radius: mod_r,
            module_pad_x: (mod_t * 0.4).clamp(6.0, 11.0),
            module_pad_y: (mod_t * 0.35).clamp(5.0, 9.0),
            island_idle_width: 128.0,
            island_width: 190.0,
            island_gap: 12.0,
            title_max_width: 360.0,
            module_font_size: (mod_t - 3.0).clamp(10.0, 12.5),
            island_font_size: (mod_t - 3.0).clamp(10.0, 12.0),
            clock_font_size: (mod_t - 3.0).clamp(10.0, 13.0),
            clock_side_font_size: ((mod_t - 2.0) * 0.72).clamp(8.5, 13.0),
            dot_height: dot_h,
            dot_side_height: dot_h.min((mod_t - 4.0) * (5.0 / 7.0)),
            island_art_size: 18.0f32.min(mod_t - 4.0),
            island_art_radius: 4.0f32.min(mod_t * 0.25),
            island_eq_height: 10.0f32.min(mod_t - 4.0),
        }
    }

    pub fn from_bar_config(bar: &BarConfig) -> Self {
        Self::from_bar_height(bar.height)
    }
}

/// Fixed corner radii in logical DIPs (`.claude/DESIGN_FROZEN.md` & `src/styles.css`).
pub mod radii {
    pub const TOOLTIP: f32 = 8.0;
    pub const WIDGET_CARD: f32 = 18.0;
    pub const LAUNCHER: f32 = 14.0;
    pub const COVER_LG: f32 = 10.0;
    pub const CONTROL_BTN: f32 = 8.0;
    #[cfg(test)]
    pub const WIDGET_BTN: f32 = 10.0;
    pub const INPUT: f32 = 10.0;
    pub const LAUNCHER_ROW: f32 = 8.0;
    pub const NOTES_ROW: f32 = 6.0;
    pub const CHECKBOX: f32 = 4.0;
}

/// Fixed layout spacing & sizing constants in logical DIPs.
pub mod spacing {
    pub const BORDER_WIDTH: f32 = 1.0;

    pub const APP_PILL_MAIN: f32 = 46.0;
    pub const APP_ICON_SIZE: f32 = 16.0;
    pub const APP_DOT_SIZE: f32 = 4.0;
    pub const APP_ICON_DOT_GAP: f32 = 6.0;
    pub const TOOLTIP_GAP: f32 = 6.0;
    pub const TOOLTIP_PAD_X: f32 = 10.0;
    pub const TOOLTIP_PAD_Y: f32 = 6.0;
    pub const TOOLTIP_MAX_W: f32 = 420.0;

    pub const ISLAND_OPEN_W: f32 = 360.0;
    pub const ISLAND_OPEN_H: f32 = 160.0;
    pub const ISLAND_EQ_BAR_W: f32 = 3.0;
    pub const ISLAND_EQ_BAR_GAP: f32 = 3.0;
    pub const ISLAND_DOT_SIZE: f32 = 7.0;
    pub const ISLAND_COVER_LG: f32 = 46.0;

    #[cfg(test)]
    pub const WIDGET_W: f32 = 320.0;
    pub const WIDGET_PAD_X: f32 = 20.0;
    pub const WIDGET_PAD_Y: f32 = 18.0;
    #[cfg(test)]
    pub const WIDGET_CLOCK_DOT: f32 = 8.0;
    pub const PROGRESS_HEIGHT: f32 = 3.0;
    #[cfg(test)]
    pub const BATTERY_RING_SIZE: f32 = 46.0;
    #[cfg(test)]
    pub const BATTERY_RING_STROKE: f32 = 3.0;
    pub const NOTES_ROW_H: f32 = 28.0;
    pub const NOTES_CHECKBOX_SIZE: f32 = 16.0;

    pub const LAUNCHER_W: f32 = 540.0;
    pub const LAUNCHER_SEARCH_H: f32 = 48.0;
    pub const LAUNCHER_ROW_H: f32 = 40.0;
    pub const LAUNCHER_ACCENT_BAR_W: f32 = 3.0;
}

/// Complete resolved Ink theme bundle built from `MarginConfig`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub palette: Palette,
    pub bar: BarMetrics,
    pub clock_digits: ClockDigits,
    pub text: TypeScale,
}

/// Pre-built typography scale mirroring `DESIGN_FROZEN.md` and `src/styles.css`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TypeScale {
    pub bar_module: TypeStyle,
    pub bar_clock: TypeStyle,
    pub bar_clock_side: TypeStyle,
    pub tooltip: TypeStyle,
    pub island_pill: TypeStyle,
    pub island_title: TypeStyle,
    pub island_subtitle: TypeStyle,
    pub island_mono: TypeStyle,
    pub widget_clock_time: TypeStyle,
    pub widget_clock_date: TypeStyle,
    pub widget_media_title: TypeStyle,
    pub widget_media_sub: TypeStyle,
    pub widget_label: TypeStyle,
    pub widget_row_name: TypeStyle,
    pub widget_mono_stat: TypeStyle,
    pub widget_mono_detail: TypeStyle,
    pub widget_battery_name: TypeStyle,
    pub widget_battery_caption: TypeStyle,
    pub widget_display_num: TypeStyle,
    pub widget_body: TypeStyle,
    pub widget_weather_cond: TypeStyle,
    pub launcher_input: TypeStyle,
    pub launcher_row_title: TypeStyle,
    pub launcher_row_tag: TypeStyle,
}

impl TypeScale {
    pub const fn for_bar(bar: &BarMetrics) -> Self {
        Self {
            bar_module: TypeStyle::inter(FontWeight::Medium, bar.module_font_size, 1.0),
            bar_clock: TypeStyle::mono(bar.clock_font_size, 1.0),
            bar_clock_side: TypeStyle::mono(bar.clock_side_font_size, 1.0),
            tooltip: TypeStyle::inter(FontWeight::Medium, 12.0, 1.2),
            island_pill: TypeStyle::inter(FontWeight::SemiBold, bar.island_font_size, 1.0),
            island_title: TypeStyle::inter(FontWeight::SemiBold, 13.0, 1.35),
            island_subtitle: TypeStyle::inter(FontWeight::Regular, 12.0, 1.35),
            island_mono: TypeStyle::mono(11.0, 1.2),
            widget_clock_time: TypeStyle::inter_tabular(FontWeight::Regular, 72.0, 1.0),
            widget_clock_date: TypeStyle::inter(FontWeight::Medium, 15.0, 1.2),
            widget_media_title: TypeStyle::inter(FontWeight::SemiBold, 16.0, 1.25),
            widget_media_sub: TypeStyle::inter(FontWeight::Regular, 13.0, 1.3),
            widget_label: TypeStyle::inter(FontWeight::Medium, 13.0, 1.2),
            widget_row_name: TypeStyle::inter(FontWeight::SemiBold, 13.0, 1.2),
            widget_mono_stat: TypeStyle::mono(11.5, 1.2),
            widget_mono_detail: TypeStyle::mono(11.0, 1.25),
            widget_battery_name: TypeStyle::inter(FontWeight::Medium, 11.0, 1.25),
            widget_battery_caption: TypeStyle::inter(FontWeight::Regular, 11.0, 1.25),
            widget_display_num: TypeStyle::inter_tabular(FontWeight::SemiBold, 48.0, 1.0),
            widget_body: TypeStyle::inter(FontWeight::Regular, 13.0, 1.3),
            widget_weather_cond: TypeStyle::inter(FontWeight::Medium, 15.0, 1.25),
            launcher_input: TypeStyle::inter(FontWeight::Medium, 15.0, 1.25),
            launcher_row_title: TypeStyle::inter(FontWeight::SemiBold, 13.0, 1.25),
            launcher_row_tag: TypeStyle::inter(FontWeight::Regular, 11.0, 1.25),
        }
    }
}

impl Theme {
    pub fn from_config(cfg: &MarginConfig) -> Self {
        let bar = BarMetrics::from_bar_config(&cfg.bar);
        Self {
            palette: Palette::for_appearance(&cfg.appearance),
            bar,
            clock_digits: cfg.modules.clock.digits,
            text: TypeScale::for_bar(&bar),
        }
    }

    pub fn new(mode: ColorMode, material: Material, bar_height: u32) -> Self {
        let bar = BarMetrics::from_bar_height(bar_height);
        Self {
            palette: Palette::new(mode, material),
            bar,
            clock_digits: ClockDigits::Inter,
            text: TypeScale::for_bar(&bar),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparency_fallback_preserves_rgb_and_solid_alpha() {
        for (mode, floor) in [(ColorMode::Dark, 0.92), (ColorMode::Light, 0.94)] {
            let glass = Palette::with_transparency(mode, Material::Glass, true);
            let fallback = Palette::with_transparency(mode, Material::Glass, false);
            assert_eq!(fallback.surface, with_alpha(glass.surface, floor));
            assert_eq!(Palette::with_transparency(mode, Material::Solid, false).surface.a, 1.0);
        }
    }

    #[test]
    fn island_blurred_tint_constants_and_transparency_off_fallback() {
        with_test_transparency(true, || {
            let dark = Palette::new(ColorMode::Dark, Material::Glass);
            assert_eq!(dark.glass_surface(true), rgba(17, 17, 20, BLUR_SURFACE_DARK_ALPHA));
            assert_eq!(dark.glass_panel_surface(true), rgba(17, 17, 20, BLUR_PANEL_DARK_ALPHA));
            assert_eq!(dark.island_blurred_surface(), rgba(17, 17, 20, BLUR_SURFACE_DARK_ALPHA));
            assert_eq!(dark.island_panel_blurred_surface(), rgba(17, 17, 20, BLUR_PANEL_DARK_ALPHA));
            // Unblurred layered tokens remain unchanged.
            assert_eq!(dark.glass_surface(false), rgba(17, 17, 20, 0.84));
            assert_eq!(dark.glass_panel_surface(false), rgba(17, 17, 20, 0.92));

            let light = Palette::new(ColorMode::Light, Material::Glass);
            assert_eq!(light.glass_surface(true), rgba(248, 248, 250, BLUR_SURFACE_LIGHT_ALPHA));
            assert_eq!(light.glass_panel_surface(true), rgba(248, 248, 250, BLUR_PANEL_LIGHT_ALPHA));
            assert_eq!(light.glass_surface(false), rgba(248, 248, 250, 0.88));
            assert_eq!(light.glass_panel_surface(false), rgba(248, 248, 250, 0.94));

            let solid = Palette::new(ColorMode::Dark, Material::Solid);
            assert_eq!(solid.glass_surface(true), solid.solid);
            assert_eq!(solid.glass_panel_surface(true), solid.solid);
        });

        with_test_transparency(false, || {
            with_test_clarity(100, || {
                let dark = Palette::new(ColorMode::Dark, Material::Glass);
                assert_eq!(dark.glass_surface(true), rgba(17, 17, 20, 0.92));
                assert_eq!(dark.glass_panel_surface(true), rgba(17, 17, 20, 0.92));

                let light = Palette::new(ColorMode::Light, Material::Glass);
                assert_eq!(light.glass_surface(true), rgba(248, 248, 250, 0.94));
                assert_eq!(light.glass_panel_surface(true), rgba(248, 248, 250, 0.94));
            });
        });

        // Clarity extremes: 0 (Subtle), 50 (Balanced), 85 (Clear), 100 (Max Clear).
        with_test_transparency(true, || {
            let dark = Palette::new(ColorMode::Dark, Material::Glass);
            let light = Palette::new(ColorMode::Light, Material::Glass);
            with_test_clarity(0, || {
                assert!(approx(dark.glass_surface(true).a, 0.68));
                assert!(approx(dark.glass_panel_surface(true).a, 0.76));
                assert!(approx(light.glass_surface(true).a, 0.78));
                assert!(approx(light.glass_panel_surface(true).a, 0.84));
            });
            with_test_clarity(50, || {
                assert!(approx(dark.glass_surface(true).a, BLUR_SURFACE_DARK_ALPHA));
                assert!(approx(dark.glass_panel_surface(true).a, BLUR_PANEL_DARK_ALPHA));
            });
            with_test_clarity(85, || {
                assert!(approx(dark.glass_surface(true).a, 0.32));
                assert!(approx(dark.glass_panel_surface(true).a, 0.45));
                assert!(approx(light.glass_surface(true).a, 0.48));
                assert!(approx(light.glass_panel_surface(true).a, 0.58));
            });
            with_test_clarity(100, || {
                assert!(approx(dark.glass_surface(true).a, 0.26));
                assert!(approx(dark.glass_panel_surface(true).a, 0.38));
                assert!(approx(light.glass_surface(true).a, 0.42));
                assert!(approx(light.glass_panel_surface(true).a, 0.52));
            });
        });
    }


    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn ink_colors_match_design_frozen() {
        let dark = Palette::new(ColorMode::Dark, Material::Glass);
        assert_eq!(dark.surface, rgba(17, 17, 20, 0.84));
        assert_eq!(dark.solid, rgb(18, 18, 21));
        assert_eq!(dark.ink, rgb(244, 244, 246));
        assert_eq!(dark.muted, rgb(161, 161, 170));
        assert_eq!(dark.metadata, rgb(113, 113, 122));
        assert_eq!(dark.line, rgba(255, 255, 255, 0.10));
        assert_eq!(dark.accent, rgb(239, 68, 68));
        let light = Palette::new(ColorMode::Light, Material::Glass);
        assert_eq!(light.surface, rgba(248, 248, 250, 0.88));
        assert_eq!(light.solid, rgb(255, 255, 255));
        assert_eq!(light.ink, rgb(17, 17, 19));
        assert_eq!(light.muted, rgb(82, 82, 91));
        assert_eq!(light.metadata, dark.metadata);
        assert_eq!(light.line, rgba(0, 0, 0, 0.08));
        assert_eq!(light.accent, rgb(225, 29, 72));
    }

    #[test]
    fn theme_follows_margin_config_defaults_and_overrides() {
        let mut cfg = MarginConfig::default();
        let t = Theme::from_config(&cfg);
        assert_eq!(t.palette.mode, ColorMode::Dark);
        assert_eq!(t.palette.material, Material::Glass);
        assert!(approx(t.bar.module_thickness, 28.0));
        assert!(approx(t.bar.module_radius, 10.0));
        assert!(approx(t.bar.module_pad_x, 11.0));
        assert!(approx(t.text.bar_module.size, 12.5));
        assert!(approx(t.text.island_pill.size, 12.0));
        assert!(approx(t.text.bar_clock.size, 13.0));
        assert_eq!(t.text.bar_clock.family, FontFamily::JetBrainsMono);
        assert_eq!(t.text.bar_clock.weight, FontWeight::Regular);
        assert_eq!(t.text.bar_clock_side.family, FontFamily::JetBrainsMono);
        assert!(t.text.bar_clock.tabular_nums);
        assert!(t.text.widget_clock_time.tabular_nums);
        assert_eq!(t.text.widget_mono_stat.family, FontFamily::JetBrainsMono);

        cfg.appearance.mode = ColorMode::Light;
        cfg.appearance.material = Material::Solid;
        cfg.bar.height = 24;
        cfg.modules.clock.digits = ClockDigits::Dot;
        let t2 = Theme::from_config(&cfg);
        assert_eq!(t2.palette.mode, ColorMode::Light);
        assert_eq!(t2.palette.material, Material::Solid);
        assert_eq!(t2.clock_digits, ClockDigits::Dot);
        assert!(approx(t2.bar.module_thickness, 14.0));
        assert!(approx(t2.bar.module_radius, 7.0));
        assert!(approx(t2.text.bar_module.size, 11.0));
    }
}
