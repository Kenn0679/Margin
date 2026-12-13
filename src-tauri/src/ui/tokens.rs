//! Ink design tokens mirroring `.claude/DESIGN_FROZEN.md` and `src/styles.css`,
//! selected directly from `crate::config` types (`AppearanceConfig`, `BarConfig`, `ClockDigits`).

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::config::{AppearanceConfig, BarConfig, ClockDigits, ColorMode, MarginConfig, Material};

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

/// Resolved Ink colour palette for a specific `(ColorMode, Material)` pair.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub mode: ColorMode,
    pub material: Material,
    /// Solid fill (`#121212` dark / `#F4F4EF` light).
    pub solid: D2D1_COLOR_F,
    /// Glass fill (`rgb(18 18 18 / 0.72)` dark / `rgb(244 244 239 / 0.78)` light).
    pub glass: D2D1_COLOR_F,
    /// Active surface fill (`glass` or `solid` according to `material`).
    pub surface: D2D1_COLOR_F,
    /// Primary text, icons, dot digits (`#F1F1EC` dark / `#161615` light).
    pub ink: D2D1_COLOR_F,
    /// Secondary text on solid surfaces (`#A6A6A0` dark / `#55554F` light).
    pub muted: D2D1_COLOR_F,
    /// Effective secondary text colour (`ink` on glass, `muted` on solid).
    pub text_muted: D2D1_COLOR_F,
    /// 1px module border, separators, progress tracks, button hover fill.
    pub line: D2D1_COLOR_F,
    /// Red signal (`#E0402F`): live dot, progress fill, active indicator; never body text.
    pub accent: D2D1_COLOR_F,
    /// Battery low warning (`#E8962B` dark / `#B96A0B` light; widgets only).
    pub warn: D2D1_COLOR_F,
    /// Checkmark ink on top of an accent-filled checkbox (`#F4F4EF`).
    pub on_accent: D2D1_COLOR_F,
}

impl Palette {
    pub const fn for_appearance(appearance: &AppearanceConfig) -> Self {
        Self::new(appearance.mode, appearance.material)
    }

    pub const fn new(mode: ColorMode, material: Material) -> Self {
        let (solid, glass, ink, muted, line, warn) = match mode {
            ColorMode::Dark => (
                rgb(0x12, 0x12, 0x12),
                rgba(18, 18, 18, 0.72),
                rgb(0xF1, 0xF1, 0xEC),
                rgb(0xA6, 0xA6, 0xA0),
                rgba(255, 255, 255, 0.13),
                rgb(0xE8, 0x96, 0x2B),
            ),
            ColorMode::Light => (
                rgb(0xF4, 0xF4, 0xEF),
                rgba(244, 244, 239, 0.78),
                rgb(0x16, 0x16, 0x15),
                rgb(0x55, 0x55, 0x4F),
                rgba(0, 0, 0, 0.12),
                rgb(0xB9, 0x6A, 0x0B),
            ),
        };
        let (surface, text_muted) = match material {
            Material::Glass => (glass, ink),
            Material::Solid => (solid, muted),
        };
        Self {
            mode,
            material,
            solid,
            glass,
            surface,
            ink,
            muted,
            text_muted,
            line,
            accent: rgb(0xE0, 0x40, 0x2F),
            warn,
            on_accent: rgb(0xF4, 0xF4, 0xEF),
        }
    }

    /// Shared palette for desktop cards, Zen Rail chips and Settings.
    pub const fn warm(mode: ColorMode, material: Material) -> Self {
        let (solid, glass, ink, muted, glass_muted, line, accent, warn, on_accent) = match mode {
            ColorMode::Dark => (
                rgb(32, 27, 24),
                rgba(34, 28, 24, 0.88),
                rgb(250, 234, 211),
                rgb(198, 175, 152),
                rgb(226, 206, 181),
                rgba(247, 213, 173, 0.27),
                rgb(247, 196, 135),
                rgb(249, 147, 103),
                rgb(51, 31, 16),
            ),
            ColorMode::Light => (
                rgb(250, 242, 229),
                rgba(253, 244, 231, 0.92),
                rgb(49, 34, 22),
                rgb(105, 78, 56),
                rgb(91, 62, 40),
                rgba(98, 62, 33, 0.23),
                rgb(142, 79, 32),
                rgb(158, 64, 34),
                rgb(255, 244, 225),
            ),
        };
        let (surface, text_muted) = match material {
            Material::Glass => (glass, glass_muted),
            Material::Solid => (solid, muted),
        };
        Self {
            mode,
            material,
            solid,
            glass,
            surface,
            ink,
            muted,
            text_muted,
            line,
            accent,
            warn,
            on_accent,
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
    pub const MODULE_MAX: f32 = 10.0;
    pub const TOOLTIP: f32 = 8.0;
    pub const ISLAND_PILL: f32 = 9.0;
    pub const ISLAND_OPEN: f32 = 22.0;
    pub const WIDGET_CARD: f32 = 18.0;
    pub const LAUNCHER: f32 = 14.0;
    pub const COVER_LG: f32 = 10.0;
    pub const CONTROL_BTN: f32 = 8.0;
    pub const WIDGET_BTN: f32 = 10.0;
    pub const INPUT: f32 = 10.0;
    pub const LAUNCHER_ROW: f32 = 8.0;
    pub const NOTES_ROW: f32 = 6.0;
    pub const CHECKBOX: f32 = 4.0;
    pub const PROGRESS: f32 = 3.0;
}

/// Fixed layout spacing & sizing constants in logical DIPs.
pub mod spacing {
    pub const BORDER_WIDTH: f32 = 1.0;
    pub const FOCUS_RING_WIDTH: f32 = 2.0;
    pub const FOCUS_RING_OFFSET: f32 = 2.0;

    pub const APP_PILL_MAIN: f32 = 46.0;
    pub const APP_ICON_SIZE: f32 = 16.0;
    pub const APP_DOT_SIZE: f32 = 4.0;
    pub const APP_ICON_DOT_GAP: f32 = 6.0;
    pub const TOOLTIP_GAP: f32 = 6.0;
    pub const TOOLTIP_PAD_X: f32 = 10.0;
    pub const TOOLTIP_PAD_Y: f32 = 6.0;
    pub const TOOLTIP_MAX_W: f32 = 420.0;

    pub const ISLAND_OPEN_W: f32 = 360.0;
    pub const ISLAND_OPEN_H: f32 = 132.0;
    pub const ISLAND_PILL_W: f32 = 64.0;
    pub const ISLAND_PILL_H: f32 = 18.0;
    pub const ISLAND_EQ_BAR_W: f32 = 3.0;
    pub const ISLAND_EQ_BAR_GAP: f32 = 3.0;
    pub const ISLAND_DOT_SIZE: f32 = 7.0;
    pub const ISLAND_COVER_LG: f32 = 46.0;

    pub const WIDGET_W: f32 = 320.0;
    pub const WIDGET_GAP: f32 = 16.0;
    pub const WIDGET_TOP_OFFSET: f32 = 120.0;
    pub const WIDGET_PAD_X: f32 = 20.0;
    pub const WIDGET_PAD_Y: f32 = 18.0;
    pub const WIDGET_CLOCK_DOT: f32 = 8.0;
    pub const WIDGET_COVER_SIZE: f32 = 64.0;
    pub const PROGRESS_HEIGHT: f32 = 3.0;
    pub const BATTERY_RING_SIZE: f32 = 46.0;
    pub const BATTERY_RING_STROKE: f32 = 3.0;
    pub const WEATHER_ICON_SIZE: f32 = 40.0;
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

    pub fn warm(mut self) -> Self {
        self.palette = Palette::warm(self.palette.mode, self.palette.material);
        self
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

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn dark_and_light_glass_and_solid_match_design_frozen() {
        let dg = Palette::new(ColorMode::Dark, Material::Glass);
        assert!(approx(dg.surface.r, 18.0 / 255.0));
        assert!(approx(dg.surface.a, 0.72));
        assert_eq!(dg.text_muted, dg.ink);
        assert!(approx(dg.line.a, 0.13));
        assert!(approx(dg.accent.r, 0xE0 as f32 / 255.0));

        let ds = Palette::new(ColorMode::Dark, Material::Solid);
        assert!(approx(ds.surface.a, 1.0));
        assert_eq!(ds.text_muted, ds.muted);
        assert_ne!(ds.text_muted, ds.ink);

        let lg = Palette::new(ColorMode::Light, Material::Glass);
        assert!(approx(lg.surface.r, 244.0 / 255.0));
        assert!(approx(lg.surface.b, 239.0 / 255.0));
        assert!(approx(lg.surface.a, 0.78));
        assert_eq!(lg.text_muted, lg.ink);
        assert!(approx(lg.line.a, 0.12));

        let ls = Palette::new(ColorMode::Light, Material::Solid);
        assert!(approx(ls.surface.a, 1.0));
        assert_eq!(ls.text_muted, ls.muted);
        assert!(approx(ls.warn.r, 0xB9 as f32 / 255.0));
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
