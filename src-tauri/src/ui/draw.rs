//! Direct2D drawing primitives for Margin's "Ink" design:
//! device-pixel-snapped rounded fills and 1px borders, DirectWrite text (ellipsis, tabular
//! digits, strikethrough, vertical side-bar rotation), cover-cropped bitmaps, progress lines,
//! circular rings, equaliser bars, 3x5 dot-matrix clock digits, and every UI icon glyph.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use windows::core::Result;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1Geometry, ID2D1PathGeometry, ID2D1RadialGradientBrush, ID2D1RenderTarget,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT,
    D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_FLAT, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_CUSTOM,
    D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_GAMMA_2_2, D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS, D2D1_LINE_JOIN_ROUND,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use crate::ui::fonts::TextOptions;
use crate::ui::surface::{Graphics, ImageData};
use crate::ui::tokens::{with_alpha, TypeStyle};
use crate::ui::{DpiScale, Point, Rect};

/// Every vector icon glyph used across the bar, Island, desktop widgets, and app launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    // Media & Focus timer controls
    Prev,
    Play,
    Pause,
    Next,
    // Only the gallery paints it today.
    #[cfg_attr(not(test), allow(dead_code))]
    Reset,
    // Bar & App launcher
    Search,
    // Dock power button
    Power,
    // Dock overflow (more) button
    More,
    // Notes checklist
    Check,
    Close,
    // Batteries widget
    // Only the gallery paints it today.
    #[cfg_attr(not(test), allow(dead_code))]
    Bolt,
    DevicePc,
    DeviceHeadphones,
    DeviceSpeaker,
    DeviceMouse,
    DeviceKeyboard,
    DeviceGamepad,
    DevicePhone,
    DeviceBluetooth,
    // Zen Rail battery chip: battery outline, or a plug without a battery
    Battery,
    Plug,
    // Weather widget
    WeatherClearDay,
    WeatherClearNight,
    WeatherPartlyCloudyDay,
    WeatherPartlyCloudyNight,
    WeatherCloudy,
    WeatherFog,
    WeatherDrizzle,
    WeatherRain,
    WeatherSnow,
    WeatherThunderstorm,
}

/// Immediate-mode Direct2D painter scoped to one `BeginDraw`..`EndDraw` frame.
pub struct Painter<'a> {
    rt: &'a ID2D1RenderTarget,
    gfx: &'a Graphics,
    scale: DpiScale,
}

impl<'a> Painter<'a> {
    pub fn new(rt: &'a ID2D1RenderTarget, gfx: &'a Graphics, scale: DpiScale) -> Self {
        Self { rt, gfx, scale }
    }

    #[cfg(test)]
    pub fn scale(&self) -> DpiScale {
        self.scale
    }

    fn brush(&self, color: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
        unsafe { self.rt.CreateSolidColorBrush(&color, None) }
    }

    fn round_stroke_style(&self) -> Result<ID2D1StrokeStyle> {
        let props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 10.0,
            ..Default::default()
        };
        unsafe { self.gfx.d2d.CreateStrokeStyle(&props, None) }
    }

    pub fn fill_rect(&self, rect: Rect, color: D2D1_COLOR_F) -> Result<()> {
        let b = self.brush(color)?;
        let r = self.scale.snap_fill_rect(rect);
        unsafe {
            self.rt.FillRectangle(&r, &b);
        }
        Ok(())
    }

    pub fn fill_rounded_rect(&self, rect: Rect, radius: f32, color: D2D1_COLOR_F) -> Result<()> {
        let b = self.brush(color)?;
        let r = self.scale.snap_fill_rect(rect);
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.rt.FillRoundedRectangle(&rr, &b);
        }
        Ok(())
    }

    fn build_bottom_rounded_fill_path(&self, r: D2D_RECT_F, radius: f32) -> Result<ID2D1PathGeometry> {
        let w = (r.right - r.left).max(0.0);
        let h = (r.bottom - r.top).max(0.0);
        let rad = radius.clamp(0.0, (w * 0.5).min(h));
        let path = unsafe { self.gfx.d2d.CreatePathGeometry()? };
        let sink = unsafe { path.Open()? };
        unsafe {
            sink.BeginFigure(D2D_POINT_2F { x: r.left, y: r.top }, D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(D2D_POINT_2F { x: r.right, y: r.top });
            if rad > 0.0 {
                sink.AddLine(D2D_POINT_2F { x: r.right, y: r.bottom - rad });
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: D2D_POINT_2F { x: r.right - rad, y: r.bottom },
                    size: D2D_SIZE_F { width: rad, height: rad },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
                sink.AddLine(D2D_POINT_2F { x: r.left + rad, y: r.bottom });
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: D2D_POINT_2F { x: r.left, y: r.bottom - rad },
                    size: D2D_SIZE_F { width: rad, height: rad },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
            } else {
                sink.AddLine(D2D_POINT_2F { x: r.right, y: r.bottom });
                sink.AddLine(D2D_POINT_2F { x: r.left, y: r.bottom });
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
        }
        Ok(path)
    }

    /// Fills a notch rectangle with square top corners and bottom corners rounded by `radius`.
    pub fn fill_bottom_rounded_rect(&self, rect: Rect, radius: f32, color: D2D1_COLOR_F) -> Result<()> {
        let b = self.brush(color)?;
        let r = self.scale.snap_fill_rect(rect);
        let path = self.build_bottom_rounded_fill_path(r, radius)?;
        unsafe {
            self.rt.FillGeometry(&path, &b, None);
        }
        Ok(())
    }

    /// Strokes a crisp 1px inside border on the three visible sides (left, bottom with rounded
    /// corners, right) of a top-edge notch, leaving the top edge (`rect.y`) open.
    pub fn stroke_bottom_rounded_rect(
        &self,
        rect: Rect,
        radius: f32,
        border_dip: f32,
        color: D2D1_COLOR_F,
    ) -> Result<()> {
        let b = self.brush(color)?;
        let (r, stroke) = self.scale.snap_border_rect(rect, border_dip);
        let top_y = self.scale.snap_fill_rect(rect).top;
        let w = (r.right - r.left).max(0.0);
        let h = (r.bottom - top_y).max(0.0);
        let inner_r = (radius - stroke * 0.5).clamp(0.0, (w * 0.5).min(h));
        let path = unsafe { self.gfx.d2d.CreatePathGeometry()? };
        let sink = unsafe { path.Open()? };
        unsafe {
            sink.BeginFigure(D2D_POINT_2F { x: r.left, y: top_y }, D2D1_FIGURE_BEGIN_HOLLOW);
            if inner_r > 0.0 {
                sink.AddLine(D2D_POINT_2F { x: r.left, y: r.bottom - inner_r });
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: D2D_POINT_2F { x: r.left + inner_r, y: r.bottom },
                    size: D2D_SIZE_F { width: inner_r, height: inner_r },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
                sink.AddLine(D2D_POINT_2F { x: r.right - inner_r, y: r.bottom });
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: D2D_POINT_2F { x: r.right, y: r.bottom - inner_r },
                    size: D2D_SIZE_F { width: inner_r, height: inner_r },
                    rotationAngle: 0.0,
                    sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
            } else {
                sink.AddLine(D2D_POINT_2F { x: r.left, y: r.bottom });
                sink.AddLine(D2D_POINT_2F { x: r.right, y: r.bottom });
            }
            sink.AddLine(D2D_POINT_2F { x: r.right, y: top_y });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            self.rt.DrawGeometry(&path, &b, stroke, None);
        }
        Ok(())
    }

    /// Strokes a crisp device-pixel-snapped inside border (default 1px crisp at 100% and 125%).
    pub fn stroke_rounded_rect(
        &self,
        rect: Rect,
        radius: f32,
        border_dip: f32,
        color: D2D1_COLOR_F,
    ) -> Result<()> {
        let b = self.brush(color)?;
        let (r, stroke) = self.scale.snap_border_rect(rect, border_dip);
        let inner_r = (radius - stroke * 0.5).max(0.0);
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: inner_r,
            radiusY: inner_r,
        };
        unsafe {
            self.rt.DrawRoundedRectangle(&rr, &b, stroke, None);
        }
        Ok(())
    }

    pub fn stroke_proximity_border(
        &self,
        rect: Rect,
        radius: f32,
        cursor: Point,
        ink: D2D1_COLOR_F,
    ) -> Result<()> {
        let (rect, stroke) = self.scale.snap_border_rect(rect, 1.0);
        let radius = (radius - stroke * 0.5).max(0.0);
        let rr = D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius };
        let stops = [
            D2D1_GRADIENT_STOP { position: 0.0, color: D2D1_COLOR_F { a: 0.27, ..ink } },
            D2D1_GRADIENT_STOP { position: 1.0, color: D2D1_COLOR_F { a: 0.0, ..ink } },
        ];
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: cursor.to_d2d(),
            gradientOriginOffset: Default::default(),
            radiusX: 42.0,
            radiusY: 42.0,
        };
        unsafe {
            let stops = self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let brush = self.rt.CreateRadialGradientBrush(&props, None, &stops)?;
            self.rt.DrawRoundedRectangle(&rr, &brush, stroke, None);
        }
        Ok(())
    }

    /// Strokes a dashed inside border (4px dash, 3px gap) for Edit Widgets mode.
    pub fn stroke_dashed_rounded_rect(
        &self,
        rect: Rect,
        radius: f32,
        border_dip: f32,
        color: D2D1_COLOR_F,
    ) -> Result<()> {
        let b = self.brush(color)?;
        let (r, stroke) = self.scale.snap_border_rect(rect, border_dip);
        let inner_r = (radius - stroke * 0.5).max(0.0);
        let rr = D2D1_ROUNDED_RECT {
            rect: r,
            radiusX: inner_r,
            radiusY: inner_r,
        };
        let props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_FLAT,
            endCap: D2D1_CAP_STYLE_FLAT,
            dashCap: D2D1_CAP_STYLE_FLAT,
            dashStyle: D2D1_DASH_STYLE_CUSTOM,
            miterLimit: 10.0,
            ..Default::default()
        };
        // Dash lengths are in stroke widths: 4px / 3px at a 1px stroke.
        let dashes = [4.0 / stroke.max(0.5), 3.0 / stroke.max(0.5)];
        let style = unsafe { self.gfx.d2d.CreateStrokeStyle(&props, Some(&dashes)) }?;
        unsafe {
            self.rt.DrawRoundedRectangle(&rr, &b, stroke, &style);
        }
        Ok(())
    }

    /// Fills a rounded Ink surface and draws its crisp 1px inside border.
    pub fn fill_and_stroke_rounded_rect(
        &self,
        rect: Rect,
        radius: f32,
        fill: D2D1_COLOR_F,
        border: D2D1_COLOR_F,
    ) -> Result<()> {
        self.fill_rounded_rect(rect, radius, fill)?;
        self.stroke_rounded_rect(rect, radius, 1.0, border)
    }

    /// Draws a 2px accent focus ring at 2px offset around `rect` (`.claude/DESIGN_FROZEN.md`).
    pub fn draw_focus_ring(&self, rect: Rect, radius: f32, color: D2D1_COLOR_F) -> Result<()> {
        let ring_rect = rect.inset(-4.0, -4.0);
        self.stroke_rounded_rect(ring_rect, radius + 4.0, 2.0, color)
    }

    /// Draws a device-pixel-snapped horizontal or vertical separator line (1px crisp).
    pub fn draw_line(
        &self,
        from: Point,
        to: Point,
        width_dip: f32,
        color: D2D1_COLOR_F,
    ) -> Result<()> {
        let b = self.brush(color)?;
        let stroke = self.scale.crisp_stroke_width(width_dip);
        let half = stroke * 0.5;
        let p0 = if (from.y - to.y).abs() < 1e-4 {
            D2D_POINT_2F {
                x: self.scale.snap_px(from.x),
                y: self.scale.snap_px(from.y) + half,
            }
        } else if (from.x - to.x).abs() < 1e-4 {
            D2D_POINT_2F {
                x: self.scale.snap_px(from.x) + half,
                y: self.scale.snap_px(from.y),
            }
        } else {
            from.to_d2d()
        };
        let p1 = if (from.y - to.y).abs() < 1e-4 {
            D2D_POINT_2F {
                x: self.scale.snap_px(to.x),
                y: self.scale.snap_px(to.y) + half,
            }
        } else if (from.x - to.x).abs() < 1e-4 {
            D2D_POINT_2F {
                x: self.scale.snap_px(to.x) + half,
                y: self.scale.snap_px(to.y),
            }
        } else {
            to.to_d2d()
        };
        unsafe {
            self.rt.DrawLine(p0, p1, &b, stroke, None);
        }
        Ok(())
    }

    pub fn fill_circle(&self, center: Point, radius: f32, color: D2D1_COLOR_F) -> Result<()> {
        let b = self.brush(color)?;
        let e = D2D1_ELLIPSE {
            point: center.to_d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.rt.FillEllipse(&e, &b);
        }
        Ok(())
    }

    pub fn stroke_circle(
        &self,
        center: Point,
        radius: f32,
        stroke_width: f32,
        color: D2D1_COLOR_F,
    ) -> Result<()> {
        let b = self.brush(color)?;
        let e = D2D1_ELLIPSE {
            point: center.to_d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            self.rt.DrawEllipse(&e, &b, stroke_width, None);
        }
        Ok(())
    }

    /// Measures text with the bundled DirectWrite `FontBank`.
    pub fn measure_text(
        &self,
        text: &str,
        style: TypeStyle,
        opts: TextOptions,
        max_width: f32,
        max_height: f32,
    ) -> Result<(f32, f32)> {
        self.gfx
            .fonts
            .measure(text, style, opts, max_width, max_height)
    }

    /// Draws text inside `rect` using the bundled Inter / JetBrains Mono font collection.
    pub fn draw_text(
        &self,
        text: &str,
        rect: Rect,
        style: TypeStyle,
        color: D2D1_COLOR_F,
        opts: TextOptions,
    ) -> Result<()> {
        let layout = self
            .gfx
            .fonts
            .create_layout(text, style, opts, rect.width, rect.height)?;
        let brush = self.brush(color)?;
        let origin = D2D_POINT_2F {
            x: self.scale.snap_px(rect.x),
            y: self.scale.snap_px(rect.y),
        };
        unsafe {
            self.rt.DrawTextLayout(
                origin,
                &layout,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
        Ok(())
    }

    /// Draws `draw` scaled by `s` with its origin moved to `origin` (gallery previews of scaled
    /// cards; live cards get their scale from the window DPI instead).
    pub fn with_offset_scale<F>(&self, origin: Point, s: f32, draw: F) -> Result<()>
    where
        F: FnOnce(&Painter<'a>) -> Result<()>,
    {
        let xform = Matrix3x2 {
            M11: s,
            M12: 0.0,
            M21: 0.0,
            M22: s,
            M31: origin.x,
            M32: origin.y,
        };
        let mut prev = Matrix3x2::identity();
        unsafe {
            self.rt.GetTransform(&mut prev);
            self.rt.SetTransform(&mul_matrix(xform, prev));
        }
        let res = draw(self);
        unsafe {
            self.rt.SetTransform(&prev);
        }
        res
    }

    /// Clips drawing inside `draw` strictly to the flat-top, bottom-rounded notch rectangle.
    pub fn with_bottom_rounded_clip<F>(&self, clip_rect: Rect, clip_radius: f32, draw: F) -> Result<()>
    where
        F: FnOnce(&Painter<'_>) -> Result<()>,
    {
        if clip_rect.width <= 0.0 || clip_rect.height <= 0.0 {
            return Ok(());
        }
        let snapped = self.scale.snap_fill_rect(clip_rect);
        let clip_geom = self.build_bottom_rounded_fill_path(snapped, clip_radius.max(0.0))?;
        unsafe {
            let mask: ID2D1Geometry = windows::core::Interface::cast(&clip_geom)?;
            let layer = self.rt.CreateLayer(None)?;
            let params = D2D1_LAYER_PARAMETERS {
                contentBounds: snapped,
                geometricMask: std::mem::ManuallyDrop::new(Some(mask)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            };
            self.rt.PushLayer(&params, &layer);
            let res = draw(self);
            self.rt.PopLayer();
            let _ = std::mem::ManuallyDrop::into_inner(params.geometricMask);
            let _ = std::mem::ManuallyDrop::into_inner(params.opacityBrush);
            res
        }
    }

    /// Clips drawing inside `draw` to the axis-aligned rectangle `clip_rect`.
    /// Lighter than `with_rounded_clip` because it avoids allocating a Direct2D layer.
    pub fn with_clip<F>(&self, clip_rect: Rect, draw: F) -> Result<()>
    where
        F: FnOnce(&Painter<'_>) -> Result<()>,
    {
        if clip_rect.width <= 0.0 || clip_rect.height <= 0.0 {
            return Ok(());
        }
        let snapped = self.scale.snap_fill_rect(clip_rect);
        unsafe {
            self.rt
                .PushAxisAlignedClip(&snapped, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let res = draw(self);
            self.rt.PopAxisAlignedClip();
            res
        }
    }

    /// Clips drawing inside `draw` strictly to the rounded rectangle `(clip_rect, clip_radius)`
    /// using a Direct2D geometric mask layer.
    pub fn with_rounded_clip<F>(&self, clip_rect: Rect, clip_radius: f32, draw: F) -> Result<()>
    where
        F: FnOnce(&Painter<'_>) -> Result<()>,
    {
        if clip_rect.width <= 0.0 || clip_rect.height <= 0.0 {
            return Ok(());
        }
        let snapped = self.scale.snap_fill_rect(clip_rect);
        let rr = D2D1_ROUNDED_RECT {
            rect: snapped,
            radiusX: clip_radius.max(0.0),
            radiusY: clip_radius.max(0.0),
        };
        unsafe {
            let clip_geom = self.gfx.d2d.CreateRoundedRectangleGeometry(&rr)?;
            let mask: ID2D1Geometry = windows::core::Interface::cast(&clip_geom)?;
            let layer = self.rt.CreateLayer(None)?;
            let params = D2D1_LAYER_PARAMETERS {
                contentBounds: snapped,
                geometricMask: std::mem::ManuallyDrop::new(Some(mask)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            };
            self.rt.PushLayer(&params, &layer);
            let res = draw(self);
            self.rt.PopLayer();
            let _ = std::mem::ManuallyDrop::into_inner(params.geometricMask);
            let _ = std::mem::ManuallyDrop::into_inner(params.opacityBrush);
            res
        }
    }

    /// Draws a soft, low-opacity radial glow tinted to `color`, strictly clipped to
    /// `(clip_rect, clip_radius)` so the glow never spills outside a pill's rounded border.
    pub fn draw_radial_glow(
        &self,
        clip_rect: Rect,
        clip_radius: f32,
        center: Point,
        radius: f32,
        color: D2D1_COLOR_F,
        peak_alpha: f32,
    ) -> Result<()> {
        let alpha = peak_alpha.clamp(0.0, 1.0);
        if alpha <= 0.001 || radius <= 0.0 || clip_rect.width <= 0.0 || clip_rect.height <= 0.0 {
            return Ok(());
        }
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: with_alpha(color, alpha),
            },
            D2D1_GRADIENT_STOP {
                position: 0.55,
                color: with_alpha(color, alpha * 0.34),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: with_alpha(color, 0.0),
            },
        ];
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: center.to_d2d(),
            gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 },
            radiusX: radius,
            radiusY: radius,
        };
        let snapped = self.scale.snap_fill_rect(clip_rect);
        let rr = D2D1_ROUNDED_RECT {
            rect: snapped,
            radiusX: clip_radius,
            radiusY: clip_radius,
        };
        let ellipse = D2D1_ELLIPSE {
            point: center.to_d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            let stop_coll =
                self.rt
                    .CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
            let brush: ID2D1RadialGradientBrush =
                self.rt.CreateRadialGradientBrush(&props, None, &stop_coll)?;
            let clip_geom = self.gfx.d2d.CreateRoundedRectangleGeometry(&rr)?;
            let mask: ID2D1Geometry = windows::core::Interface::cast(&clip_geom)?;
            let layer = self.rt.CreateLayer(None)?;
            let params = D2D1_LAYER_PARAMETERS {
                contentBounds: snapped,
                geometricMask: std::mem::ManuallyDrop::new(Some(mask)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: 1.0,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            };
            self.rt.PushLayer(&params, &layer);
            self.rt.FillEllipse(&ellipse, &brush);
            self.rt.PopLayer();
            let _ = std::mem::ManuallyDrop::into_inner(params.geometricMask);
            let _ = std::mem::ManuallyDrop::into_inner(params.opacityBrush);
        }
        Ok(())
    }

    /// Draws a CPU-side `ImageData` bitmap into `dest` using `object-fit: cover` aspect cropping,
    /// optionally clipped to a rounded rectangle of corner radius `radius`.
    pub fn draw_image(&self, image: &ImageData, dest: Rect, radius: f32) -> Result<()> {
        self.draw_image_ex(image, dest, radius, 1.0, 1.0)
    }

    /// Draws a CPU-side `ImageData` bitmap into `dest` with `opacity` (`0.0..=1.0`) and a
    /// centered `scale` factor (e.g. `0.85..=1.0` for crossfade scale-in).
    pub fn draw_image_ex(
        &self,
        image: &ImageData,
        dest: Rect,
        radius: f32,
        opacity: f32,
        scale: f32,
    ) -> Result<()> {
        let opacity = opacity.clamp(0.0, 1.0);
        if opacity <= 0.001
            || scale <= 0.001
            || image.width == 0
            || image.height == 0
            || dest.width <= 0.0
            || dest.height <= 0.0
        {
            return Ok(());
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let bitmap: ID2D1Bitmap = unsafe {
            self.rt.CreateBitmap(
                D2D_SIZE_U {
                    width: image.width,
                    height: image.height,
                },
                Some(image.pbgra.as_ptr().cast()),
                image.width * 4,
                &props,
            )?
        };

        // Center-crop (`object-fit: cover`).
        let src_w = image.width as f32;
        let src_h = image.height as f32;
        let src_aspect = src_w / src_h;
        let dst_aspect = dest.width / dest.height;
        let src_rect = if src_aspect > dst_aspect {
            let crop_w = src_h * dst_aspect;
            let x = (src_w - crop_w) * 0.5;
            D2D_RECT_F {
                left: x,
                top: 0.0,
                right: x + crop_w,
                bottom: src_h,
            }
        } else {
            let crop_h = src_w / dst_aspect;
            let y = (src_h - crop_h) * 0.5;
            D2D_RECT_F {
                left: 0.0,
                top: y,
                right: src_w,
                bottom: y + crop_h,
            }
        };
        let dst_rect = if (scale - 1.0).abs() < 1e-4 {
            self.scale.snap_fill_rect(dest)
        } else {
            let cx = dest.x + dest.width * 0.5;
            let cy = dest.y + dest.height * 0.5;
            let sw = dest.width * scale;
            let sh = dest.height * scale;
            D2D_RECT_F {
                left: cx - sw * 0.5,
                top: cy - sh * 0.5,
                right: cx + sw * 0.5,
                bottom: cy + sh * 0.5,
            }
        };

        unsafe {
            if radius > 0.0 {
                let rr = D2D1_ROUNDED_RECT {
                    rect: dst_rect,
                    radiusX: radius * scale,
                    radiusY: radius * scale,
                };
                let clip_geom = self.gfx.d2d.CreateRoundedRectangleGeometry(&rr)?;
                let mask: ID2D1Geometry = windows::core::Interface::cast(&clip_geom)?;
                let layer = self.rt.CreateLayer(None)?;
                let params = D2D1_LAYER_PARAMETERS {
                    contentBounds: dst_rect,
                    geometricMask: std::mem::ManuallyDrop::new(Some(mask)),
                    maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                    maskTransform: Matrix3x2::identity(),
                    opacity: 1.0,
                    opacityBrush: std::mem::ManuallyDrop::new(None),
                    layerOptions: D2D1_LAYER_OPTIONS_NONE,
                };
                self.rt.PushLayer(&params, &layer);
                self.rt.DrawBitmap(
                    &bitmap,
                    Some(&dst_rect),
                    opacity,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    Some(&src_rect),
                );
                self.rt.PopLayer();
                // Release the ManuallyDrop geometricMask owned inside params.
                let _ = std::mem::ManuallyDrop::into_inner(params.geometricMask);
                let _ = std::mem::ManuallyDrop::into_inner(params.opacityBrush);
            } else {
                self.rt.DrawBitmap(
                    &bitmap,
                    Some(&dst_rect),
                    opacity,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    Some(&src_rect),
                );
            }
        }
        Ok(())
    }

    /// Draws a pill-ended horizontal progress line (`height` typically 3 DIPs).
    pub fn draw_progress_line(
        &self,
        rect: Rect,
        fraction: f32,
        track_color: D2D1_COLOR_F,
        fill_color: D2D1_COLOR_F,
    ) -> Result<()> {
        let r = rect.height * 0.5;
        self.fill_rounded_rect(rect, r, track_color)?;
        let f = fraction.clamp(0.0, 1.0);
        if f > 0.0 {
            let fill_w = (rect.width * f).max(rect.height.min(rect.width));
            self.fill_rounded_rect(Rect::new(rect.x, rect.y, fill_w, rect.height), r, fill_color)?;
        }
        Ok(())
    }

    /// Draws a circular progress ring (e.g. Batteries 56px ring, 5px stroke).
    /// `fraction`: `None` draws track only ("Plugged in"); `Some(0.0..=1.0)` draws rounded-cap
    /// clockwise arc starting from 12 o'clock.
    pub fn draw_ring(
        &self,
        center: Point,
        diameter: f32,
        stroke_width: f32,
        fraction: Option<f32>,
        track_color: D2D1_COLOR_F,
        arc_color: D2D1_COLOR_F,
    ) -> Result<()> {
        let radius = ((diameter - stroke_width) * 0.5).max(1.0);
        self.stroke_circle(center, radius, stroke_width, track_color)?;

        let Some(raw) = fraction else {
            return Ok(());
        };
        let frac = raw.clamp(0.0, 1.0);
        if frac <= 0.0 {
            return Ok(());
        }
        if frac >= 0.999 {
            return self.stroke_circle(center, radius, stroke_width, arc_color);
        }

        let start_angle = -FRAC_PI_2;
        let sweep = frac * TAU;
        let end_angle = start_angle + sweep;
        let p0 = D2D_POINT_2F {
            x: center.x + radius * start_angle.cos(),
            y: center.y + radius * start_angle.sin(),
        };
        let p1 = D2D_POINT_2F {
            x: center.x + radius * end_angle.cos(),
            y: center.y + radius * end_angle.sin(),
        };

        let brush = self.brush(arc_color)?;
        let style = self.round_stroke_style()?;
        unsafe {
            let geom: ID2D1PathGeometry = self.gfx.d2d.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(p0, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: p1,
                size: D2D_SIZE_F {
                    width: radius,
                    height: radius,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: if sweep > PI {
                    D2D1_ARC_SIZE_LARGE
                } else {
                    D2D1_ARC_SIZE_SMALL
                },
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            self.rt.DrawGeometry(&geom, &brush, stroke_width, &style);
        }
        Ok(())
    }

    /// Draws one Windows icon-font glyph centred in `rect`.
    pub fn draw_glyph(&self, glyph: char, rect: Rect, size: f32, color: D2D1_COLOR_F) -> Result<()> {
        let layout = self.gfx.fonts.glyph_layout(glyph, size, rect.width, rect.height)?;
        let brush = self.brush(color)?;
        let origin = D2D_POINT_2F { x: self.scale.snap_px(rect.x), y: self.scale.snap_px(rect.y) };
        unsafe {
            self.rt.DrawTextLayout(origin, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
        }
        Ok(())
    }

    /// Draws the four Island equaliser bars (3px wide, 3px apart, bottom-aligned inside `rect`).
    /// Each height in `bar_fractions` is in `0.0..=1.0`.
    pub fn draw_equaliser(
        &self,
        rect: Rect,
        bar_fractions: [f32; 4],
        color: D2D1_COLOR_F,
    ) -> Result<()> {
        let bar_w = 3.0;
        let step = 6.0; // 3px bar + 3px gap
        let bottom = rect.bottom();
        for (i, frac) in bar_fractions.iter().enumerate() {
            let h = (rect.height * frac.clamp(0.05, 1.0)).max(1.0);
            let x = rect.x + (i as f32) * step;
            self.fill_rect(Rect::new(x, bottom - h, bar_w, h), color)?;
        }
        Ok(())
    }

    /// Draws 3x5 dot-matrix clock glyphs (`0-9` and `:`) matching `src/modules/dotDigits.tsx`.
    pub fn draw_dot_digits(
        &self,
        text: &str,
        origin: Point,
        height: f32,
        color: D2D1_COLOR_F,
    ) -> Result<()> {
        let cell = height / 5.0;
        let dot_r = cell * 0.44;
        let brush = self.brush(color)?;
        let mut cursor_x = 0.0f32;
        for ch in text.chars() {
            let Some((w, bits)) = dot_glyph(ch) else {
                continue;
            };
            for (i, b) in bits.bytes().enumerate() {
                if b == b'1' {
                    let gx = (i % w) as f32;
                    let gy = (i / w) as f32;
                    let e = D2D1_ELLIPSE {
                        point: D2D_POINT_2F {
                            x: origin.x + (cursor_x + gx + 0.5) * cell,
                            y: origin.y + (gy + 0.5) * cell,
                        },
                        radiusX: dot_r,
                        radiusY: dot_r,
                    };
                    unsafe {
                        self.rt.FillEllipse(&e, &brush);
                    }
                }
            }
            cursor_x += w as f32 + 1.0;
        }
        Ok(())
    }

    /// Draws any Margin UI vector icon scaled cleanly into `rect`.
    pub fn draw_icon(&self, icon: Icon, rect: Rect, color: D2D1_COLOR_F) -> Result<()> {
        let vb = icon_viewbox(icon);
        let sx = rect.width / vb;
        let sy = rect.height / vb;
        let xform = Matrix3x2 {
            M11: sx,
            M12: 0.0,
            M21: 0.0,
            M22: sy,
            M31: rect.x,
            M32: rect.y,
        };
        let brush = self.brush(color)?;
        let stroke_style = self.round_stroke_style()?;

        let mut prev = Matrix3x2::identity();
        unsafe {
            self.rt.GetTransform(&mut prev);
            self.rt.SetTransform(&mul_matrix(xform, prev));
        }
        let res = self.draw_icon_in_viewbox(icon, &brush, &stroke_style);
        unsafe {
            self.rt.SetTransform(&prev);
        }
        res
    }

    fn draw_icon_in_viewbox(
        &self,
        icon: Icon,
        brush: &ID2D1SolidColorBrush,
        round: &ID2D1StrokeStyle,
    ) -> Result<()> {
        match icon {
            // 16x16 filled media/pomodoro controls (matching src/App.tsx)
            Icon::Prev => {
                self.vb_fill_rect(2.0, 3.0, 2.0, 10.0, brush);
                self.vb_fill_poly(&[(14.0, 3.0), (14.0, 13.0), (5.0, 8.0)], brush)?;
            }
            Icon::Play => {
                self.vb_fill_poly(&[(4.0, 3.0), (4.0, 13.0), (13.0, 8.0)], brush)?;
            }
            Icon::Pause => {
                self.vb_fill_rect(4.0, 3.0, 3.0, 10.0, brush);
                self.vb_fill_rect(9.0, 3.0, 3.0, 10.0, brush);
            }
            Icon::Next => {
                self.vb_fill_rect(12.0, 3.0, 2.0, 10.0, brush);
                self.vb_fill_poly(&[(2.0, 3.0), (2.0, 13.0), (11.0, 8.0)], brush)?;
            }
            Icon::Reset => {
                // M3.5 8 a 4.5 4.5 0 1 0 1.2 -3.05  +  M3.5 3 v2.5 H6
                self.vb_stroke_arc(
                    (3.5, 8.0),
                    (4.7, 4.95),
                    4.5,
                    true,
                    false,
                    1.6,
                    brush,
                    round,
                )?;
                self.vb_stroke_poly(&[(3.5, 3.0), (3.5, 5.5), (6.0, 5.5)], false, 1.6, brush, round)?;
            }
            // 16x16 search icon (bar search button & app launcher)
            Icon::Search => {
                self.vb_stroke_circle(7.2, 7.2, 4.4, 1.6, brush);
                self.vb_stroke_line(10.5, 10.5, 13.8, 13.8, 1.6, brush, round);
            }
            // 16x16 more: three dots
            Icon::More => {
                for x in [3.5_f32, 8.0, 12.5] {
                    self.vb_stroke_line(x, 8.0, x + 0.01, 8.0, 2.4, brush, round);
                }
            }
            // 16x16 power: an open ring and the stem
            Icon::Power => {
                self.vb_stroke_arc((4.79, 4.77), (11.21, 4.77), 5.0, true, false, 1.6, brush, round)?;
                self.vb_stroke_line(8.0, 2.6, 8.0, 7.6, 1.6, brush, round);
            }
            // 12x12 notes check & close
            Icon::Check => {
                self.vb_stroke_poly(
                    &[(2.25, 6.25), (4.75, 8.75), (9.75, 3.25)],
                    false,
                    2.0,
                    brush,
                    round,
                )?;
            }
            Icon::Close => {
                self.vb_stroke_line(3.0, 3.0, 9.0, 9.0, 1.6, brush, round);
                self.vb_stroke_line(9.0, 3.0, 3.0, 9.0, 1.6, brush, round);
            }
            // 12x12 charging bolt
            Icon::Bolt => {
                self.vb_fill_poly(
                    &[
                        (6.8, 1.0),
                        (2.5, 6.8),
                        (5.6, 6.8),
                        (5.2, 11.0),
                        (9.5, 5.2),
                        (6.4, 5.2),
                    ],
                    brush,
                )?;
            }
            // 20x20 battery outline with a level-independent terminal (Zen Rail chip)
            Icon::Battery => {
                self.vb_stroke_rrect(2.5, 6.0, 13.0, 8.0, 1.75, 1.6, brush, round);
                self.vb_stroke_line(17.5, 8.75, 17.5, 11.25, 1.6, brush, round);
                self.vb_fill_rect(5.0, 8.5, 6.5, 3.0, brush);
            }
            // 12x12 mains plug
            Icon::Plug => {
                self.vb_stroke_line(4.5, 1.5, 4.5, 3.75, 1.3, brush, round);
                self.vb_stroke_line(7.5, 1.5, 7.5, 3.75, 1.3, brush, round);
                self.vb_stroke_rrect(2.75, 4.0, 6.5, 3.5, 1.25, 1.3, brush, round);
                self.vb_stroke_line(6.0, 7.75, 6.0, 10.5, 1.3, brush, round);
            }
            // 20x20 battery device icons (matching BatteryDeviceIcon in src/App.tsx)
            Icon::DevicePc => {
                self.vb_stroke_rrect(2.5, 3.5, 15.0, 10.5, 1.75, 1.6, brush, round);
                self.vb_stroke_line(7.5, 16.5, 12.5, 16.5, 1.6, brush, round);
                self.vb_stroke_line(10.0, 14.0, 10.0, 16.5, 1.6, brush, round);
            }
            Icon::DeviceHeadphones => {
                self.vb_stroke_line(3.5, 12.0, 3.5, 10.5, 1.6, brush, round);
                self.vb_stroke_arc((3.5, 10.5), (16.5, 10.5), 6.5, false, true, 1.6, brush, round)?;
                self.vb_stroke_line(16.5, 10.5, 16.5, 12.0, 1.6, brush, round);
                self.vb_stroke_rrect(2.5, 11.0, 3.0, 5.5, 1.25, 1.6, brush, round);
                self.vb_stroke_rrect(14.5, 11.0, 3.0, 5.5, 1.25, 1.6, brush, round);
            }
            Icon::DeviceSpeaker => {
                self.vb_stroke_rrect(5.0, 2.5, 10.0, 15.0, 2.0, 1.6, brush, round);
                self.vb_stroke_circle(10.0, 6.5, 1.1, 1.6, brush);
                self.vb_stroke_circle(10.0, 12.5, 2.5, 1.6, brush);
            }
            Icon::DeviceMouse => {
                self.vb_stroke_rrect(5.5, 2.5, 9.0, 15.0, 4.5, 1.6, brush, round);
                self.vb_stroke_line(10.0, 6.0, 10.0, 8.5, 1.6, brush, round);
            }
            Icon::DeviceKeyboard => {
                self.vb_stroke_rrect(2.5, 5.0, 15.0, 10.0, 1.75, 1.6, brush, round);
                self.vb_stroke_line(5.5, 8.5, 6.5, 8.5, 1.6, brush, round);
                self.vb_stroke_line(8.5, 8.5, 9.5, 8.5, 1.6, brush, round);
                self.vb_stroke_line(11.5, 8.5, 12.5, 8.5, 1.6, brush, round);
                self.vb_stroke_line(14.5, 8.5, 14.55, 8.5, 1.6, brush, round);
                self.vb_stroke_line(6.5, 12.0, 13.5, 12.0, 1.6, brush, round);
            }
            Icon::DeviceGamepad => {
                self.vb_stroke_poly(
                    &[
                        (5.5, 6.5),
                        (14.5, 6.5),
                        (17.4, 10.2),
                        (16.7, 13.3),
                        (13.2, 14.3),
                        (11.7, 12.9),
                        (8.3, 12.9),
                        (6.8, 14.3),
                        (3.3, 13.3),
                        (2.6, 10.2),
                    ],
                    true,
                    1.6,
                    brush,
                    round,
                )?;
                self.vb_stroke_line(6.5, 9.2, 6.5, 11.4, 1.6, brush, round);
                self.vb_stroke_line(5.4, 10.3, 7.6, 10.3, 1.6, brush, round);
                self.vb_fill_circle(13.8, 9.6, 0.7, brush);
                self.vb_fill_circle(12.4, 11.0, 0.7, brush);
            }
            Icon::DevicePhone => {
                self.vb_stroke_rrect(5.5, 2.5, 9.0, 15.0, 1.75, 1.6, brush, round);
                self.vb_stroke_line(9.0, 14.75, 11.0, 14.75, 1.6, brush, round);
            }
            Icon::DeviceBluetooth => {
                self.vb_stroke_poly(
                    &[
                        (6.5, 6.5),
                        (13.5, 13.0),
                        (10.0, 16.5),
                        (10.0, 3.5),
                        (13.5, 7.0),
                        (6.5, 13.5),
                    ],
                    false,
                    1.6,
                    brush,
                    round,
                )?;
            }
            // 40x40 weather line icons (matching WeatherConditionIcon in src/App.tsx)
            Icon::WeatherClearDay => {
                self.vb_stroke_circle(20.0, 20.0, 7.0, 2.0, brush);
                for (x0, y0, x1, y1) in [
                    (20.0, 5.5, 20.0, 9.0),
                    (20.0, 31.0, 20.0, 34.5),
                    (5.5, 20.0, 9.0, 20.0),
                    (31.0, 20.0, 34.5, 20.0),
                    (9.75, 9.75, 12.25, 12.25),
                    (27.75, 27.75, 30.25, 30.25),
                    (30.25, 9.75, 27.75, 12.25),
                    (12.25, 27.75, 9.75, 30.25),
                ] {
                    self.vb_stroke_line(x0, y0, x1, y1, 2.0, brush, round);
                }
            }
            Icon::WeatherClearNight => {
                self.vb_draw_crescent(27.5, 24.5, 15.5, 12.5, 10.5, 2.0, brush, round)?;
            }
            Icon::WeatherPartlyCloudyDay => {
                self.vb_stroke_arc((15.5, 18.0), (23.1, 13.8), 5.0, true, true, 2.0, brush, round)?;
                for (x0, y0, x1, y1) in [
                    (17.0, 7.5, 17.0, 9.5),
                    (10.5, 10.5, 11.9, 11.9),
                    (8.0, 17.0, 10.0, 17.0),
                    (23.5, 10.5, 22.1, 11.9),
                ] {
                    self.vb_stroke_line(x0, y0, x1, y1, 2.0, brush, round);
                }
                self.vb_draw_cloud(13.0, 30.0, 16.5, 5.5, 7.5, (15.7, 18.0), 2.0, brush, round)?;
            }
            Icon::WeatherPartlyCloudyNight => {
                self.vb_stroke_arc((19.5, 15.5), (14.5, 6.8), 6.5, false, true, 2.0, brush, round)?;
                self.vb_stroke_arc((14.5, 6.8), (22.7, 15.0), 6.5, true, false, 2.0, brush, round)?;
                self.vb_draw_cloud(13.0, 30.0, 16.5, 5.5, 7.5, (15.7, 18.0), 2.0, brush, round)?;
            }
            Icon::WeatherCloudy => {
                self.vb_draw_cloud(10.5, 28.0, 19.0, 6.0, 8.5, (13.7, 15.0), 2.0, brush, round)?;
            }
            Icon::WeatherFog => {
                self.vb_draw_cloud(11.0, 23.0, 18.0, 5.0, 7.0, (16.0, 12.0), 2.0, brush, round)?;
                self.vb_stroke_line(9.0, 27.5, 31.0, 27.5, 2.0, brush, round);
                self.vb_stroke_line(12.0, 32.0, 28.0, 32.0, 2.0, brush, round);
            }
            Icon::WeatherDrizzle => {
                self.vb_draw_cloud(11.0, 24.0, 18.0, 5.0, 7.0, (16.0, 13.0), 2.0, brush, round)?;
                for x in [14.5, 20.5, 26.5] {
                    self.vb_stroke_line(x, 29.0, x - 1.0, 31.5, 2.0, brush, round);
                }
            }
            Icon::WeatherRain => {
                self.vb_draw_cloud(11.0, 23.0, 18.0, 5.0, 7.0, (16.0, 12.0), 2.0, brush, round)?;
                for x in [14.5, 20.5, 26.5] {
                    self.vb_stroke_line(x, 27.5, x - 2.0, 33.0, 2.0, brush, round);
                }
            }
            Icon::WeatherSnow => {
                self.vb_draw_cloud(11.0, 23.0, 18.0, 5.0, 7.0, (16.0, 12.0), 2.0, brush, round)?;
                for cx in [14.0, 26.0] {
                    self.vb_stroke_line(cx, 28.5, cx, 32.5, 2.0, brush, round);
                    self.vb_stroke_line(cx - 1.7, 29.5, cx + 1.7, 31.5, 2.0, brush, round);
                    self.vb_stroke_line(cx + 1.7, 29.5, cx - 1.7, 31.5, 2.0, brush, round);
                }
                self.vb_fill_circle(20.0, 30.5, 0.9, brush);
            }
            Icon::WeatherThunderstorm => {
                self.vb_draw_cloud(11.0, 22.5, 18.0, 5.0, 7.0, (16.0, 11.5), 2.0, brush, round)?;
                self.vb_stroke_poly(
                    &[(21.0, 23.0), (17.5, 29.0), (21.5, 29.0), (19.5, 34.5)],
                    false,
                    2.0,
                    brush,
                    round,
                )?;
            }
        }
        Ok(())
    }

    fn vb_fill_rect(&self, x: f32, y: f32, w: f32, h: f32, brush: &ID2D1SolidColorBrush) {
        let r = D2D_RECT_F {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        unsafe {
            self.rt.FillRectangle(&r, brush);
        }
    }

    fn vb_fill_circle(&self, cx: f32, cy: f32, r: f32, brush: &ID2D1SolidColorBrush) {
        let e = D2D1_ELLIPSE {
            point: D2D_POINT_2F { x: cx, y: cy },
            radiusX: r,
            radiusY: r,
        };
        unsafe {
            self.rt.FillEllipse(&e, brush);
        }
    }

    fn vb_stroke_circle(
        &self,
        cx: f32,
        cy: f32,
        r: f32,
        w: f32,
        brush: &ID2D1SolidColorBrush,
    ) {
        let e = D2D1_ELLIPSE {
            point: D2D_POINT_2F { x: cx, y: cy },
            radiusX: r,
            radiusY: r,
        };
        unsafe {
            self.rt.DrawEllipse(&e, brush, w, None);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn vb_stroke_rrect(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        stroke: f32,
        brush: &ID2D1SolidColorBrush,
        style: &ID2D1StrokeStyle,
    ) {
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            },
            radiusX: r,
            radiusY: r,
        };
        unsafe {
            self.rt.DrawRoundedRectangle(&rr, brush, stroke, style);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn vb_stroke_line(
        &self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke: f32,
        brush: &ID2D1SolidColorBrush,
        style: &ID2D1StrokeStyle,
    ) {
        unsafe {
            self.rt.DrawLine(
                D2D_POINT_2F { x: x0, y: y0 },
                D2D_POINT_2F { x: x1, y: y1 },
                brush,
                stroke,
                style,
            );
        }
    }

    fn vb_fill_poly(&self, pts: &[(f32, f32)], brush: &ID2D1SolidColorBrush) -> Result<()> {
        if pts.len() < 3 {
            return Ok(());
        }
        unsafe {
            let geom = self.gfx.d2d.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(
                D2D_POINT_2F {
                    x: pts[0].0,
                    y: pts[0].1,
                },
                D2D1_FIGURE_BEGIN_FILLED,
            );
            for &(x, y) in &pts[1..] {
                sink.AddLine(D2D_POINT_2F { x, y });
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.rt.FillGeometry(&geom, brush, None);
        }
        Ok(())
    }

    fn vb_stroke_poly(
        &self,
        pts: &[(f32, f32)],
        closed: bool,
        stroke: f32,
        brush: &ID2D1SolidColorBrush,
        style: &ID2D1StrokeStyle,
    ) -> Result<()> {
        if pts.len() < 2 {
            return Ok(());
        }
        unsafe {
            let geom = self.gfx.d2d.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(
                D2D_POINT_2F {
                    x: pts[0].0,
                    y: pts[0].1,
                },
                D2D1_FIGURE_BEGIN_HOLLOW,
            );
            for &(x, y) in &pts[1..] {
                sink.AddLine(D2D_POINT_2F { x, y });
            }
            sink.EndFigure(if closed {
                D2D1_FIGURE_END_CLOSED
            } else {
                D2D1_FIGURE_END_OPEN
            });
            sink.Close()?;
            self.rt.DrawGeometry(&geom, brush, stroke, style);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn vb_stroke_arc(
        &self,
        start: (f32, f32),
        end: (f32, f32),
        radius: f32,
        large: bool,
        clockwise: bool,
        stroke: f32,
        brush: &ID2D1SolidColorBrush,
        style: &ID2D1StrokeStyle,
    ) -> Result<()> {
        unsafe {
            let geom = self.gfx.d2d.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(
                D2D_POINT_2F {
                    x: start.0,
                    y: start.1,
                },
                D2D1_FIGURE_BEGIN_HOLLOW,
            );
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: D2D_POINT_2F { x: end.0, y: end.1 },
                size: D2D_SIZE_F {
                    width: radius,
                    height: radius,
                },
                rotationAngle: 0.0,
                sweepDirection: if clockwise {
                    D2D1_SWEEP_DIRECTION_CLOCKWISE
                } else {
                    D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                },
                arcSize: if large {
                    D2D1_ARC_SIZE_LARGE
                } else {
                    D2D1_ARC_SIZE_SMALL
                },
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            self.rt.DrawGeometry(&geom, brush, stroke, style);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn vb_draw_crescent(
        &self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        r: f32,
        stroke: f32,
        brush: &ID2D1SolidColorBrush,
        style: &ID2D1StrokeStyle,
    ) -> Result<()> {
        unsafe {
            let geom = self.gfx.d2d.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(D2D_POINT_2F { x: x0, y: y0 }, D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: D2D_POINT_2F { x: x1, y: y1 },
                size: D2D_SIZE_F { width: r, height: r },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            });
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: D2D_POINT_2F { x: x0, y: y0 },
                size: D2D_SIZE_F { width: r, height: r },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_LARGE,
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.rt.DrawGeometry(&geom, brush, stroke, style);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn vb_draw_cloud(
        &self,
        base_x: f32,
        base_y: f32,
        base_w: f32,
        side_r: f32,
        top_r: f32,
        left_join: (f32, f32),
        stroke: f32,
        brush: &ID2D1SolidColorBrush,
        style: &ID2D1StrokeStyle,
    ) -> Result<()> {
        let right_x = base_x + base_w;
        let right_top = (right_x + 0.75, base_y - side_r * 2.0 + 0.05);
        unsafe {
            let geom = self.gfx.d2d.CreatePathGeometry()?;
            let sink = geom.Open()?;
            sink.BeginFigure(
                D2D_POINT_2F {
                    x: base_x,
                    y: base_y,
                },
                D2D1_FIGURE_BEGIN_HOLLOW,
            );
            sink.AddLine(D2D_POINT_2F {
                x: right_x,
                y: base_y,
            });
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: D2D_POINT_2F {
                    x: right_top.0,
                    y: right_top.1,
                },
                size: D2D_SIZE_F {
                    width: side_r,
                    height: side_r,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            });
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: D2D_POINT_2F {
                    x: left_join.0,
                    y: left_join.1,
                },
                size: D2D_SIZE_F {
                    width: top_r,
                    height: top_r,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            });
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: D2D_POINT_2F {
                    x: base_x,
                    y: base_y,
                },
                size: D2D_SIZE_F {
                    width: side_r,
                    height: side_r,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.rt.DrawGeometry(&geom, brush, stroke, style);
        }
        Ok(())
    }
}

fn icon_viewbox(icon: Icon) -> f32 {
    match icon {
        Icon::Prev | Icon::Play | Icon::Pause | Icon::Next | Icon::Reset | Icon::Search | Icon::Power | Icon::More => 16.0,
        Icon::Check | Icon::Close | Icon::Bolt | Icon::Plug => 12.0,
        Icon::DevicePc
        | Icon::DeviceHeadphones
        | Icon::DeviceSpeaker
        | Icon::DeviceMouse
        | Icon::DeviceKeyboard
        | Icon::DeviceGamepad
        | Icon::DevicePhone
        | Icon::DeviceBluetooth
        | Icon::Battery => 20.0,
        Icon::WeatherClearDay
        | Icon::WeatherClearNight
        | Icon::WeatherPartlyCloudyDay
        | Icon::WeatherPartlyCloudyNight
        | Icon::WeatherCloudy
        | Icon::WeatherFog
        | Icon::WeatherDrizzle
        | Icon::WeatherRain
        | Icon::WeatherSnow
        | Icon::WeatherThunderstorm => 40.0,
    }
}

fn mul_matrix(a: Matrix3x2, b: Matrix3x2) -> Matrix3x2 {
    Matrix3x2 {
        M11: a.M11 * b.M11 + a.M12 * b.M21,
        M12: a.M11 * b.M12 + a.M12 * b.M22,
        M21: a.M21 * b.M11 + a.M22 * b.M21,
        M22: a.M21 * b.M12 + a.M22 * b.M22,
        M31: a.M31 * b.M11 + a.M32 * b.M21 + b.M31,
        M32: a.M31 * b.M12 + a.M32 * b.M22 + b.M32,
    }
}

/// Returns `(grid_width, row_major_bits)` for 3x5 dot-matrix glyphs (`src/modules/dotDigits.tsx`).
fn dot_glyph(ch: char) -> Option<(usize, &'static str)> {
    match ch {
        '0' => Some((3, "111101101101111")),
        '1' => Some((3, "010110010010111")),
        '2' => Some((3, "111001111100111")),
        '3' => Some((3, "111001111001111")),
        '4' => Some((3, "101101111001001")),
        '5' => Some((3, "111100111001111")),
        '6' => Some((3, "111100111101111")),
        '7' => Some((3, "111001001001001")),
        '8' => Some((3, "111101111101111")),
        '9' => Some((3, "111101111001111")),
        ':' => Some((1, "01010")),
        _ => None,
    }
}

/// Returns `true` when every character of `text` can be rendered as 3x5 dot-matrix digits.
pub fn is_dot_digits_compatible(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| dot_glyph(c).is_some())
}

/// Computes the logical width of `text` rendered as 3x5 dot-matrix digits at `height` DIPs.
pub fn measure_dot_digits(text: &str, height: f32) -> Option<f32> {
    if !is_dot_digits_compatible(text) {
        return None;
    }
    let mut cols = 0usize;
    for ch in text.chars() {
        cols += dot_glyph(ch)?.0 + 1;
    }
    let total_cols = cols.saturating_sub(1).max(1) as f32;
    Some(total_cols * (height / 5.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::surface::{DibSurface, Graphics};
    use crate::ui::tokens::{rgb, Palette, TRANSPARENT};
    use crate::config::{ColorMode, Material};

    #[test]
    fn crisp_border_renders_single_physical_pixel_at_100_and_125_dpi() {
        let gfx = Graphics::new().unwrap();
        let border = rgb(255, 255, 255);
        for dpi in [96u32, 120] {
            let mut surf = DibSurface::new(gfx.clone(), 40.0, 20.0, dpi).unwrap();
            surf.render(TRANSPARENT, |p| {
                p.stroke_rounded_rect(Rect::new(0.0, 0.0, 40.0, 20.0), 0.0, 1.0, border)
            })
            .unwrap();
            let w = surf.width_px() as usize;
            let px = surf.pixels_pbgra();
            // Sample vertical column down the centre (x = w / 2): top edge row 0 should be bright
            // opaque white, and row 1 should be transparent (alpha == 0) — proving 1px crispness.
            let x = w / 2;
            let row0_a = px[x * 4 + 3];
            let row1_a = px[(w + x) * 4 + 3];
            assert_eq!(row0_a, 255, "dpi={dpi}: top border pixel should be opaque");
            assert_eq!(row1_a, 0, "dpi={dpi}: row 1 must stay crisp (not blurred to 2px)");
        }
    }

    #[test]
    fn all_icons_and_dot_digits_render_without_error() {
        let gfx = Graphics::new().unwrap();
        let pal = Palette::new(ColorMode::Dark, Material::Solid);
        let mut surf = DibSurface::new(gfx, 200.0, 60.0, 96).unwrap();
        let all_icons = [
            Icon::Prev,
            Icon::Play,
            Icon::Pause,
            Icon::Next,
            Icon::Reset,
            Icon::Search,
            Icon::Power,
            Icon::More,
            Icon::Check,
            Icon::Close,
            Icon::Bolt,
            Icon::DevicePc,
            Icon::DeviceHeadphones,
            Icon::DeviceSpeaker,
            Icon::DeviceMouse,
            Icon::DeviceKeyboard,
            Icon::DeviceGamepad,
            Icon::DevicePhone,
            Icon::DeviceBluetooth,
            Icon::Battery,
            Icon::Plug,
            Icon::WeatherClearDay,
            Icon::WeatherClearNight,
            Icon::WeatherPartlyCloudyDay,
            Icon::WeatherPartlyCloudyNight,
            Icon::WeatherCloudy,
            Icon::WeatherFog,
            Icon::WeatherDrizzle,
            Icon::WeatherRain,
            Icon::WeatherSnow,
            Icon::WeatherThunderstorm,
        ];
        surf.render(pal.solid, |p| {
            for (i, &icon) in all_icons.iter().enumerate() {
                let x = (i % 10) as f32 * 20.0;
                let y = (i / 10) as f32 * 20.0;
                p.draw_icon(icon, Rect::new(x, y, 16.0, 16.0), pal.ink)?;
            }
            assert!(is_dot_digits_compatible("12:34"));
            assert!(!is_dot_digits_compatible("12:34 PM"));
            assert!(measure_dot_digits("12:34", 13.0).unwrap() > 30.0);
            p.draw_dot_digits("12:34", Point::new(140.0, 42.0), 13.0, pal.ink)?;
            Ok(())
        })
        .unwrap();
    }
}
