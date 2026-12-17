use std::cell::Cell;
use std::f32::consts::FRAC_1_SQRT_2;
use std::time::{Duration, Instant};

use windows::core::{Interface, Result};
use windows::Foundation::Numerics::{Matrix3x2, Vector2, Vector3};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::UI::Composition::{
    CompositionDrawingSurface, CompositionGeometricClip, CompositionGraphicsDevice,
    CompositionStretch, Compositor, SpriteVisual,
};

const TRANSITION: Duration = Duration::from_millis(120);
const TRANSPARENT: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LensShape {
    pub width: u32,
    pub height: u32,
    pub radius: u32,
    pub dpi: u32,
    pub flat_top: bool,
}

impl LensShape {
    fn bezel(self) -> f32 {
        (14.0 * self.dpi as f32 / 96.0).min(self.height.min(self.width) as f32 / 3.0)
    }

    fn displacement(self) -> f32 {
        1.7 * self.bezel()
    }

    fn filters(self) -> (Vec<u8>, Vec<u8>) {
        let pixels = self.width as usize * self.height as usize;
        let mut map = Vec::with_capacity(pixels * 4);
        let mut light = Vec::with_capacity(pixels * 4);
        let radius = self.radius as f32;
        let width = self.width as f32;
        let height = self.height as f32;
        let top = if self.flat_top { -radius } else { 0.0 };
        let half_width = width * 0.5;
        let half_height = (height - top) * 0.5;
        let center_y = (height + top) * 0.5;
        let bezel = self.bezel().max(1.0);

        for y in 0..self.height {
            for x in 0..self.width {
                let dx = x as f32 + 0.5 - half_width;
                let dy = y as f32 + 0.5 - center_y;
                let qx = dx.abs() - (half_width - radius);
                let qy = dy.abs() - (half_height - radius);
                let ox = qx.max(0.0);
                let oy = qy.max(0.0);
                let corner = ox.hypot(oy);
                let depth = radius - corner - qx.max(qy).min(0.0);
                let (nx, ny) = if self.flat_top && dy < 0.0 && qy > qx {
                    (0.0, 0.0)
                } else if corner > 0.0 {
                    (dx.signum() * ox / corner, dy.signum() * oy / corner)
                } else if qx > qy {
                    (dx.signum(), 0.0)
                } else {
                    (0.0, dy.signum())
                };
                let edge = (1.0 - depth.max(0.0) / bezel).max(0.0);
                let offset = 0.5 * edge * edge;
                let encode = |axis: f32| ((0.5_f32 - axis * offset) * 255.0).round() as u8;
                map.extend_from_slice(&[0, encode(ny), encode(nx), 255]);

                let lighting = -(nx + ny) * FRAC_1_SQRT_2;
                let alpha = (edge.powi(5) * lighting.abs() * 71.0).round() as u8;
                let highlight = if lighting > 0.0 { alpha } else { 0 };
                light.extend_from_slice(&[highlight, highlight, highlight, alpha]);
            }
        }
        (map, light)
    }
}

pub(super) struct Lens {
    pub visual: SpriteVisual,
    output: CompositionDrawingSurface,
    draw: ICompositionDrawingSurfaceInterop,
    substrate: ID2D1Bitmap1,
    effects: ID2D1Effect,
    rim: ID2D1Bitmap1,
    shape: LensShape,
    shown_at: Option<Instant>,
    fully_visible: bool,
    position: Cell<Option<RECT>>,
}

pub(super) struct Layer<'a> {
    pub bitmap: &'a ID2D1Bitmap1,
    pub destination: D2D_RECT_F,
}

pub(super) fn bitmap(
    dc: &ID2D1DeviceContext,
    width: u32,
    height: u32,
    flags: D2D1_BITMAP_OPTIONS,
    bytes: Option<&[u8]>,
) -> Result<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: flags,
        ..Default::default()
    };
    unsafe {
        dc.CreateBitmap(
            D2D_SIZE_U { width, height },
            bytes.map(|b| b.as_ptr().cast()),
            width * 4,
            &props,
        )
    }
}

impl Lens {
    pub fn new(
        compositor: &Compositor,
        graphics: &CompositionGraphicsDevice,
        dc: &ID2D1DeviceContext,
        clip: &CompositionGeometricClip,
        shape: LensShape,
    ) -> Result<Self> {
        use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};

        let output = graphics.CreateDrawingSurface(
            windows::Foundation::Size {
                Width: shape.width as f32,
                Height: shape.height as f32,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let draw = output.cast()?;
        let brush = compositor.CreateSurfaceBrushWithSurface(&output)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        let visual = compositor.CreateSpriteVisual()?;
        visual.SetBrush(&brush)?;
        visual.SetClip(clip)?;
        visual.SetSize(Vector2 {
            X: shape.width as f32,
            Y: shape.height as f32,
        })?;
        visual.SetIsVisible(false)?;
        let (map, rim) = shape.filters();
        let size = (shape.width, shape.height);
        let map = bitmap(dc, size.0, size.1, D2D1_BITMAP_OPTIONS_NONE, Some(&map))?;
        let rim = bitmap(dc, size.0, size.1, D2D1_BITMAP_OPTIONS_NONE, Some(&rim))?;
        let substrate = bitmap(dc, size.0, size.1, D2D1_BITMAP_OPTIONS_TARGET, None)?;
        let effects = unsafe {
            let blur = dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
            blur.SetValue(
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                D2D1_PROPERTY_TYPE_FLOAT,
                &(0.85 * shape.dpi as f32 / 96.0).to_ne_bytes(),
            )?;
            blur.SetValue(
                D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
                D2D1_PROPERTY_TYPE_ENUM,
                &D2D1_BORDER_MODE_HARD.0.to_ne_bytes(),
            )?;
            blur.SetInput(0, &substrate, true);
            let displacement = dc.CreateEffect(&CLSID_D2D1DisplacementMap)?;
            for (property, channel) in [
                (
                    D2D1_DISPLACEMENTMAP_PROP_X_CHANNEL_SELECT,
                    D2D1_CHANNEL_SELECTOR_R,
                ),
                (
                    D2D1_DISPLACEMENTMAP_PROP_Y_CHANNEL_SELECT,
                    D2D1_CHANNEL_SELECTOR_G,
                ),
            ] {
                displacement.SetValue(
                    property.0 as u32,
                    D2D1_PROPERTY_TYPE_ENUM,
                    &channel.0.to_ne_bytes(),
                )?;
            }
            displacement.SetValue(
                D2D1_DISPLACEMENTMAP_PROP_SCALE.0 as u32,
                D2D1_PROPERTY_TYPE_FLOAT,
                &(shape.displacement() * 2.0).to_ne_bytes(),
            )?;
            displacement.SetInput(0, &blur.GetOutput()?, true);
            displacement.SetInput(1, &map, true);
            displacement
        };
        Ok(Self {
            visual,
            output,
            draw,
            substrate,
            effects,
            rim,
            shape,
            shown_at: None,
            fully_visible: false,
            position: Cell::new(None),
        })
    }

    pub fn shape(&self) -> LensShape {
        self.shape
    }

    pub fn place(&self, rect: RECT) -> Result<()> {
        if self.position.get() == Some(rect) {
            return Ok(());
        }
        self.visual.SetOffset(Vector3 {
            X: rect.left as f32,
            Y: rect.top as f32,
            Z: 0.0,
        })?;
        self.position.set(Some(rect));
        Ok(())
    }

    pub fn compose(
        &self,
        dc: &ID2D1DeviceContext,
        layers: &[Layer<'_>],
        base: D2D1_COLOR_F,
    ) -> Result<()> {
        unsafe {
            dc.SetDpi(96.0, 96.0);
            dc.SetTarget(&self.substrate);
            dc.BeginDraw();
            dc.Clear(Some(&base));
            for layer in layers {
                dc.DrawBitmap(
                    layer.bitmap,
                    Some(&layer.destination),
                    1.0,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    None,
                    None,
                );
            }
            let result = dc.EndDraw(None, None);
            dc.SetTarget(None);
            result?;

            let effect_image = self.effects.GetOutput()?;
            let mut offset = POINT::default();
            let target: ID2D1DeviceContext = self.draw.BeginDraw(None, &mut offset)?;
            target.SetDpi(96.0, 96.0);
            target.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            let bounds = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: self.shape.width as f32,
                bottom: self.shape.height as f32,
            };
            target.PushAxisAlignedClip(&bounds, D2D1_ANTIALIAS_MODE_ALIASED);
            target.Clear(Some(&TRANSPARENT));
            target.DrawImage(
                &effect_image,
                None,
                Some(&bounds),
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
            target.DrawBitmap(
                &self.rim,
                Some(&bounds),
                1.0,
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            );
            target.PopAxisAlignedClip();
            let flush = target.Flush(None, None);
            self.draw.EndDraw()?;
            flush
        }
    }

    pub fn hide(&mut self) -> Result<()> {
        if self.shown_at.take().is_none() {
            return Ok(());
        }
        self.fully_visible = false;
        self.visual.SetIsVisible(false)
    }

    pub fn reveal(&mut self, animate: bool) -> Result<bool> {
        if self.fully_visible {
            return Ok(false);
        }
        let first_frame = self.shown_at.is_none();
        let start = self.shown_at.get_or_insert_with(Instant::now);
        let progress = if animate {
            (start.elapsed().as_secs_f32() / TRANSITION.as_secs_f32()).min(1.0)
        } else {
            1.0
        };
        self.visual.SetOpacity(progress * (2.0 - progress))?;
        if first_frame {
            self.visual.SetIsVisible(true)?;
        }
        self.fully_visible = progress >= 1.0;
        Ok(first_frame)
    }
}

impl Drop for Lens {
    fn drop(&mut self) {
        let _ = self.output.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displacement_changes_the_rim_while_preserving_the_center() {
        let shape = LensShape {
            width: 80,
            height: 52,
            radius: 14,
            dpi: 96,
            flat_top: false,
        };
        let (map, _) = shape.filters();
        let at = |x: usize, y: usize, channel: usize| map[(80 * y + x) * 4 + channel];
        assert!(at(0, 26, 2) > 200);
        assert!(at(79, 26, 2) < 50);
        assert_eq!(at(40, 26, 2), 128);
        assert!(at(40, 0, 1) > 200);

        let (notch, _) = LensShape {
            flat_top: true,
            ..shape
        }
        .filters();
        assert_eq!(notch[40 * 4 + 1], 128);
    }
}
