//! Shared native Direct2D + DirectWrite UI layer for Margin ("Ink" design).
//!
//! Milestone N1 provides:
//! - [`tokens`]: Ink design tokens (dark/light x glass/solid, accent, radii, spacing, typography)
//! - [`fonts`]: Private DirectWrite font collection for bundled Inter (400/500/600/700) and
//!   JetBrains Mono (400) across `latin`, `latin-ext`, and `vietnamese` subsets with system fallback
//! - [`draw`]: Device-pixel-snapped rounded fills & 1px borders, text (ellipsis, tabular digits,
//!   strikethrough, rotated side-bar text), bitmaps, progress lines, battery rings, dot-matrix
//!   clock digits, and UI icon glyphs
//! - [`surface`]: Shared Direct2D/DirectWrite/WIC context and premultiplied 32bpp DIB surface
//!   with device-loss recovery, layered window presentation, and offscreen PNG export
//! - [`window`]: Per-pixel transparent layered window host (never-activate, topmost or
//!   desktop-pinned reusing existing app code, shape hit-testing, hover/click, DPI change,
//!   on-demand redraw, animation clock respecting Windows animation settings, zero idle CPU)

pub(crate) mod comp_window;
pub(crate) mod liquid_capture;
mod liquid_glass;
pub(crate) mod dashboard;
pub mod draw;
pub mod fonts;
pub mod edit_host;
pub mod panels;
pub mod notes_card;
pub mod surface;
pub mod tokens;
pub mod visualizer;
pub mod widgets;
pub mod window;

#[cfg(test)]
mod gallery;

use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::Direct2D::Common::{D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

/// Logical DIP rectangle.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn from_size(width: f32, height: f32) -> Self {
        Self::new(0.0, 0.0, width, height)
    }

    pub const fn right(self) -> f32 {
        self.x + self.width
    }

    pub const fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn inset(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            width: (self.width - dx * 2.0).max(0.0),
            height: (self.height - dy * 2.0).max(0.0),
        }
    }

    pub fn contains_point(self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

}

/// Logical DIP point.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub const fn to_d2d(self) -> D2D_POINT_2F {
        D2D_POINT_2F {
            x: self.x,
            y: self.y,
        }
    }
}

/// Logical DIP size.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

impl Size {
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }
}

/// DPI scale helper (96 = 100%, 120 = 125%, 144 = 150%, 192 = 200%).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DpiScale {
    dpi: u32,
}

impl DpiScale {
    #[cfg(test)]
    pub const STANDARD: Self = Self { dpi: 96 };

    pub const fn from_dpi(dpi: u32) -> Self {
        Self {
            dpi: if dpi < 96 { 96 } else { dpi },
        }
    }

    pub const fn dpi(self) -> u32 {
        self.dpi
    }

    pub fn factor(self) -> f32 {
        self.dpi as f32 / 96.0
    }

    /// Converts a logical DIP span to at least 1 physical pixel.
    pub fn dip_to_px(self, dip: f32) -> i32 {
        ((dip as f64 * self.dpi as f64) / 96.0).round().max(1.0) as i32
    }

    /// Converts a signed physical pixel coordinate to logical DIPs.
    pub fn px_to_dip(self, px: i32) -> f32 {
        px as f32 / self.factor()
    }

    /// Snaps a logical DIP coordinate to the nearest physical pixel boundary.
    pub fn snap_px(self, dip: f32) -> f32 {
        let s = self.factor();
        (dip * s).round() / s
    }

    /// Snaps a logical stroke width to an integer number of physical pixels (at least 1 physical px).
    /// At 100% (96 DPI), 1.0 DIP -> 1px (1.0 DIP).
    /// At 125% (120 DPI), 1.0 DIP -> 1px (0.8 DIP) so 1px borders stay razor-sharp with no 2px blur.
    pub fn crisp_stroke_width(self, dip: f32) -> f32 {
        let s = self.factor();
        let px = (dip * s).round().max(1.0);
        px / s
    }

    /// Computes a device-pixel-snapped inset rectangle and stroke width for a crisp inside border.
    ///
    /// Aligns the outer edges of `rect` to whole physical pixels, then insets by half of the
    /// snapped stroke width so every horizontal and vertical border segment lands on exact
    /// physical pixel centers (no subpixel softening at 100% or 125% scaling).
    pub fn snap_border_rect(self, rect: Rect, border_dip: f32) -> (D2D_RECT_F, f32) {
        let stroke = self.crisp_stroke_width(border_dip);
        let half = stroke * 0.5;
        let left = self.snap_px(rect.x) + half;
        let top = self.snap_px(rect.y) + half;
        let right = self.snap_px(rect.right()) - half;
        let bottom = self.snap_px(rect.bottom()) - half;
        (
            D2D_RECT_F {
                left,
                top,
                right: right.max(left),
                bottom: bottom.max(top),
            },
            stroke,
        )
    }

    /// Computes a device-pixel-snapped fill rectangle matching the outer bounds of `snap_border_rect`.
    pub fn snap_fill_rect(self, rect: Rect) -> D2D_RECT_F {
        let left = self.snap_px(rect.x);
        let top = self.snap_px(rect.y);
        let right = self.snap_px(rect.right());
        let bottom = self.snap_px(rect.bottom());
        D2D_RECT_F {
            left,
            top,
            right: right.max(left),
            bottom: bottom.max(top),
        }
    }
}

/// Queries the Windows "Show animations in Windows" accessibility/visual setting
/// (`SPI_GETCLIENTAREAANIMATION`). Returns `true` when animations are allowed.
pub fn system_animations_enabled() -> bool {
    let mut enabled = BOOL(1);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut enabled as *mut BOOL).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    match ok {
        Ok(()) => enabled.as_bool(),
        Err(_) => true,
    }
}

/// Summary of visible Glass surfaces that received a coalesced repaint request.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GlassRedrawReport {
    pub bars: usize,
    pub bar_tooltip: bool,
    pub island: bool,
    pub dashboard: bool,
    pub rail_popup: bool,
    pub docks: usize,
    pub dock_menu: bool,
    pub dock_preview: bool,
    pub systray: bool,
    pub explorer_preview: bool,
    pub audio_popup: bool,
}

#[cfg(test)]
impl GlassRedrawReport {
    pub fn total(self) -> usize {
        self.bars
            + usize::from(self.bar_tooltip)
            + usize::from(self.island)
            + usize::from(self.dashboard)
            + usize::from(self.rail_popup)
            + self.docks
            + usize::from(self.dock_menu)
            + usize::from(self.dock_preview)
            + usize::from(self.systray)
            + usize::from(self.explorer_preview)
            + usize::from(self.audio_popup)
    }
}

/// Requests a coalesced repaint on every currently visible Glass surface without creating or
/// showing hidden surfaces. No-op when Windows Transparency effects are disabled.
pub(crate) fn redraw_all_glass_surfaces() -> GlassRedrawReport {
    if !tokens::transparency_enabled() {
        return GlassRedrawReport::default();
    }
    GlassRedrawReport {
        bars: crate::bar::redraw_glass_bars(),
        bar_tooltip: crate::bar::redraw_glass_tooltip(),
        island: crate::island::redraw_glass(),
        dashboard: dashboard::redraw_glass(),
        rail_popup: crate::rail::redraw_glass(),
        docks: crate::dock::redraw_glass(),
        dock_menu: crate::dock_menu::redraw_glass(),
        dock_preview: crate::dock_preview::redraw_glass(),
        systray: crate::systray::redraw_glass(),
        explorer_preview: crate::explorer_preview::redraw_glass(),
        audio_popup: crate::audio_popup::redraw_glass(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crisp_border_snapping_aligns_to_exact_device_pixels_at_100_and_125() {
        for dpi in [96u32, 120, 144, 192] {
            let scale = DpiScale::from_dpi(dpi);
            let f = scale.factor();
            let (r, stroke) = scale.snap_border_rect(Rect::new(0.0, 0.0, 190.0, 28.0), 1.0);
            let stroke_px = stroke * f;
            assert!(
                (stroke_px - stroke_px.round()).abs() < 1e-4 && stroke_px >= 1.0,
                "dpi={dpi}: stroke_px={stroke_px} must be integer >= 1"
            );
            // Outer edge (left - stroke/2) and (right + stroke/2) must sit on integer physical pixels.
            let outer_l = (r.left - stroke * 0.5) * f;
            let outer_t = (r.top - stroke * 0.5) * f;
            let outer_r = (r.right + stroke * 0.5) * f;
            let outer_b = (r.bottom + stroke * 0.5) * f;
            for v in [outer_l, outer_t, outer_r, outer_b] {
                assert!(
                    (v - v.round()).abs() < 1e-4,
                    "dpi={dpi}: outer edge {v} not on integer pixel"
                );
            }
        }
        // Specifically at 125% (120 DPI), 1 DIP rounds to 1 physical pixel (0.8 DIP) rather than blurring across 2px.
        let s125 = DpiScale::from_dpi(120);
        assert!((s125.crisp_stroke_width(1.0) * 1.25 - 1.0).abs() < 1e-4);
    }

    #[test]
    fn redraw_all_glass_surfaces_repaints_visible_glass_only_and_respects_solid_hidden_and_transparency_off() {
        use crate::config::{BarEdge, ColorMode, ConfigPayload, MarginConfig, Material};
        use crate::monitor::MonitorInfo;
        use crate::ui::tokens::{glass_clarity, with_test_clarity, with_test_transparency, Palette};
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;

        // 1. With no surfaces registered, redraw_all_glass_surfaces is a no-op and creates nothing.
        let empty = with_test_transparency(true, || {
            with_test_clarity(72, || {
                assert_eq!(glass_clarity(), 72);
                redraw_all_glass_surfaces()
            })
        });
        assert_eq!(empty, GlassRedrawReport::default());

        // 2. Register two visible Glass Topbars (DISPLAY1 & DISPLAY2 off-screen fixtures),
        //    one hidden Glass Topbar, and one visible Solid Topbar.
        let make_mon = |name: &str, x: i32| MonitorInfo {
            name: name.to_string(),
            bounds: RECT { left: x, top: -32000, right: x + 1920, bottom: -30920 },
            work: RECT { left: x, top: -32000, right: x + 1920, bottom: -30960 },
            dpi: 96,
            is_primary: x == -32000,
        };
        let mut glass_cfg = MarginConfig::default();
        glass_cfg.appearance.material = Material::Glass;
        let glass_payload = ConfigPayload {
            config: glass_cfg,
            user_css: String::new(),
            error: None,
            revision: 1,
            primary_edge: BarEdge::Top,
        };
        let mut solid_cfg = MarginConfig::default();
        solid_cfg.appearance.material = Material::Solid;
        let solid_payload = ConfigPayload {
            config: solid_cfg,
            user_css: String::new(),
            error: None,
            revision: 2,
            primary_edge: BarEdge::Top,
        };

        let bar1 = crate::bar::create_bar_window(&make_mon("GLASS_D1", -32000), BarEdge::Top, &glass_payload)
            .expect("create glass bar 1");
        let bar2 = crate::bar::create_bar_window(&make_mon("GLASS_D2", -30080), BarEdge::Top, &glass_payload)
            .expect("create glass bar 2");
        let bar_hidden = crate::bar::create_bar_window(&make_mon("GLASS_HIDDEN", -28160), BarEdge::Top, &glass_payload)
            .expect("create hidden glass bar");
        let bar_solid = crate::bar::create_bar_window(&make_mon("SOLID_D1", -26240), BarEdge::Top, &solid_payload)
            .expect("create solid bar");

        crate::bar::set_bar_shown(bar1, true, 0);
        crate::bar::set_bar_shown(bar2, true, 0);
        crate::bar::hide_bar_window(bar_hidden);
        crate::bar::set_bar_shown(bar_solid, true, 0);

        // Visible Glass bars (2) receive repaint requests; hidden and Solid bars are skipped.
        let report = with_test_transparency(true, || {
            with_test_clarity(85, redraw_all_glass_surfaces)
        });
        assert_eq!(report.bars, 2, "only the 2 visible Glass bars should repaint");
        assert_eq!(report.total(), 2, "no other unopened surface should repaint");
        assert!(
            !unsafe { IsWindowVisible(bar_hidden).as_bool() },
            "hidden bar must never be shown by redraw_all_glass_surfaces"
        );
        // Verify dynamic tint alpha reflects the new clarity on Glass while Solid stays opaque.
        with_test_transparency(true, || {
            let dark_glass = Palette::new(ColorMode::Dark, Material::Glass);
            let dark_solid = Palette::new(ColorMode::Dark, Material::Solid);
            let a85 = with_test_clarity(85, || dark_glass.glass_surface(true).a);
            let a15 = with_test_clarity(15, || dark_glass.glass_surface(true).a);
            assert!(a15 > a85, "higher clarity must lower Glass tint alpha ({a85} < {a15})");
            assert_eq!(dark_solid.glass_surface(true), dark_solid.solid);
        });

        // 3. When Windows Transparency effects are off, redraw_all_glass_surfaces is a no-op
        //    and Glass fallback alpha is unaffected by clarity changes.
        let off_report = with_test_transparency(false, || {
            with_test_clarity(90, || {
                let r = redraw_all_glass_surfaces();
                let dark_glass = Palette::new(ColorMode::Dark, Material::Glass);
                assert!((dark_glass.glass_surface(true).a - 0.92).abs() < 1e-4);
                r
            })
        });
        assert_eq!(off_report, GlassRedrawReport::default());

        // Clean up native test windows.
        crate::bar::destroy_bar_window(bar1);
        crate::bar::destroy_bar_window(bar2);
        crate::bar::destroy_bar_window(bar_hidden);
        crate::bar::destroy_bar_window(bar_solid);
    }
}

pub mod panel;
