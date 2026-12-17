use std::cell::RefCell;

use windows::core::Result;
use windows::Win32::Foundation::{POINT, RECT};

use crate::audio_devices::{self as audio, Device, Glyph, Snapshot};
use crate::bar;
use crate::rail::{ChipAnchor, DismissHooks};
use crate::ui::draw::Painter;
use crate::ui::fonts::{TextAlign, TextOptions};
use crate::ui::tokens::{FontWeight, Theme, TypeStyle};
use crate::ui::window::{
    CursorKind, HitMap, PointerEvent, SurfaceWindow, WindowConfig, WindowCtx, WindowHandler,
    WindowMode,
};
use crate::ui::{DpiScale, Point, Rect, Size};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

pub const WIDTH: f32 = 280.0;
const SLIDER: u32 = 2;
const MUTE: u32 = 3;
const FIRST_DEVICE: u32 = 4;
const ROW: f32 = 28.0;
const TRACK_LEFT: f32 = 16.0;
const TRACK_WIDTH: f32 = 166.0;
const HEADER_HEIGHT: f32 = 22.0;
const LIST_TOP: f32 = 51.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Bar,
    Island,
}

pub fn pill(
    p: &Painter<'_>,
    theme: &Theme,
    rect: Rect,
    vertical: bool,
    state: &Snapshot,
) -> Result<()> {
    let pal = &theme.palette;
    p.fill_rounded_rect(rect, 10.0, pal.surface())?;
    p.stroke_rounded_rect(rect, 10.0, 1.0, pal.line)?;
    let color = if state.muted { pal.accent } else { pal.ink };
    let icon = if vertical {
        Point::new(rect.x + rect.width / 2.0, rect.y + 18.0)
    } else {
        Point::new(rect.x + 16.0, rect.y + rect.height / 2.0)
    };
    glyph(p, icon, state.output_glyph(), color)?;
    let label = if vertical {
        Rect::new(rect.x, rect.y + 28.0, rect.width, 22.0)
    } else {
        Rect::new(rect.x + 27.0, rect.y, rect.width - 32.0, rect.height)
    };
    p.draw_text(
        &percent(state),
        label,
        theme.text.widget_mono_stat,
        color,
        centered(),
    )
}

fn percent(state: &Snapshot) -> String {
    state
        .volume
        .map_or_else(|| "–".into(), |v| format!("{:.0}%", v * 100.0))
}

fn centered() -> TextOptions {
    TextOptions {
        align: TextAlign::Center,
        ..TextOptions::single_line()
    }
}

fn glyph(p: &Painter<'_>, mid: Point, kind: Glyph, color: D2D1_COLOR_F) -> Result<()> {
    let point = |x, y| Point::new(mid.x + x, mid.y + y);
    let line = |x, y, x2, y2| p.draw_line(point(x, y), point(x2, y2), 1.2, color);
    match kind {
        Glyph::Headphones => {
            p.stroke_rounded_rect(
                Rect::new(mid.x - 6.0, mid.y - 6.0, 12.0, 12.0),
                5.0,
                1.2,
                color,
            )?;
            for x in [-7.0, 4.0] {
                p.fill_rounded_rect(Rect::new(mid.x + x, mid.y, 3.0, 6.0), 1.0, color)?;
            }
        }
        Glyph::Microphone => {
            p.stroke_rounded_rect(
                Rect::new(mid.x - 2.5, mid.y - 7.0, 5.0, 9.0),
                2.5,
                1.2,
                color,
            )?;
            line(-5.0, 0.0, -5.0, 2.0)?;
            line(-5.0, 2.0, -2.0, 5.0)?;
            line(-2.0, 5.0, 2.0, 5.0)?;
            line(2.0, 5.0, 5.0, 2.0)?;
            line(5.0, 2.0, 5.0, 0.0)?;
            line(0.0, 5.0, 0.0, 7.0)?;
        }
        Glyph::Speaker | Glyph::Muted => {
            p.fill_rect(Rect::new(mid.x - 7.0, mid.y - 2.5, 4.0, 5.0), color)?;
            line(-3.0, -2.5, 0.0, -5.5)?;
            line(0.0, -5.5, 0.0, 5.5)?;
            line(0.0, 5.5, -3.0, 2.5)?;
            if kind == Glyph::Muted {
                line(3.0, -2.0, 7.0, 2.0)?;
                line(7.0, -2.0, 3.0, 2.0)?;
            } else {
                line(3.0, -2.5, 5.0, 0.0)?;
                line(5.0, 0.0, 3.0, 2.5)?;
            }
        }
    }
    Ok(())
}

fn rows(devices: &[Device]) -> usize {
    devices.len().max(1)
}

fn content_height(state: &Snapshot) -> f32 {
    HEADER_HEIGHT * 2.0 + ROW * (rows(&state.output) + rows(&state.input)) as f32 + 1.0
}

fn available_rows(anchor: ChipAnchor) -> usize {
    let dpi = DpiScale::from_dpi(anchor.dpi);
    let y = anchor.monitor_bounds.bottom - anchor.monitor_bounds.top;
    let inward = match anchor.edge {
        crate::config::BarEdge::Top => anchor.monitor_bounds.bottom - anchor.chip_rect.bottom,
        crate::config::BarEdge::Bottom => anchor.chip_rect.top - anchor.monitor_bounds.top,
        _ => y,
    };
    ((dpi.px_to_dip(inward) - LIST_TOP - HEADER_HEIGHT * 2.0 - 22.0) / ROW)
        .floor()
        .clamp(2.0, 10.0) as usize
}

fn size(anchor: ChipAnchor, state: &Snapshot) -> Size {
    Size::new(
        WIDTH,
        LIST_TOP
            + 10.0
            + (content_height(state)
                .min(HEADER_HEIGHT * 2.0 + 1.0 + ROW * available_rows(anchor) as f32)),
    )
}

fn place(anchor: ChipAnchor, size: Size) -> RECT {
    let dpi = DpiScale::from_dpi(anchor.dpi);
    bar::compute_tooltip_rect(
        anchor.chip_rect,
        anchor.edge,
        (dpi.dip_to_px(size.width), dpi.dip_to_px(size.height)),
        anchor.monitor_bounds,
        dpi,
    )
}

struct Popup {
    theme: Theme,
    scroll: f32,
    drag: bool,
    hover: Option<u32>,
    devices: Vec<(u32, String)>,
}

impl Popup {
    fn set_slider(&self, x: f32) {
        audio::set_volume((x - TRACK_LEFT) / TRACK_WIDTH);
    }

    fn paint_panel(
        &mut self,
        p: &Painter<'_>,
        hits: &mut HitMap,
        size: Size,
        state: &Snapshot,
    ) -> Result<()> {
        let pal = &self.theme.palette;
        let panel = Rect::from_size(size.width, size.height);
        p.fill_rounded_rect(panel, 14.0, crate::ui::panels::search::launcher_fill(pal))?;
        p.stroke_rounded_rect(panel, 14.0, 1.0, pal.line)?;
        hits.push_rounded(1, panel, 14.0, CursorKind::Arrow);

        let volume = state.volume.unwrap_or_default();
        p.draw_progress_line(
            Rect::new(TRACK_LEFT, 24.0, TRACK_WIDTH, 3.0),
            volume,
            pal.line,
            pal.accent,
        )?;
        if state.volume.is_some() {
            p.fill_circle(
                Point::new(TRACK_LEFT + TRACK_WIDTH * volume, 25.5),
                5.0,
                pal.accent,
            )?;
            hits.push_rect(
                SLIDER,
                Rect::new(10.0, 10.0, TRACK_WIDTH + 12.0, 29.0),
                CursorKind::Hand,
            );
        }
        p.draw_text(
            &percent(state),
            Rect::new(188.0, 8.0, 43.0, 34.0),
            self.theme.text.widget_mono_stat,
            pal.ink,
            centered(),
        )?;
        let mute = Rect::new(237.0, 10.0, 30.0, 30.0);
        if self.hover == Some(MUTE) || state.muted {
            p.fill_rounded_rect(mute, 8.0, pal.line)?;
        }
        glyph(
            p,
            Point::new(252.0, 25.0),
            if state.muted {
                Glyph::Muted
            } else {
                Glyph::Speaker
            },
            if state.muted { pal.accent } else { pal.ink },
        )?;
        if state.volume.is_some() {
            hits.push_rounded(MUTE, mute, 8.0, CursorKind::Hand);
        }

        let viewport = Rect::new(8.0, LIST_TOP, WIDTH - 16.0, size.height - LIST_TOP - 9.0);
        self.scroll = self
            .scroll
            .clamp(0.0, (content_height(state) - viewport.height).max(0.0));
        self.devices.clear();
        p.with_rounded_clip(viewport, 0.0, |p| {
            let mut y = LIST_TOP - self.scroll;
            let mut hit_id = FIRST_DEVICE;
            for (index, (title, devices)) in [("OUTPUT", &state.output), ("INPUT", &state.input)]
                .into_iter()
                .enumerate()
            {
                if index == 1 {
                    p.draw_line(
                        Point::new(14.0, y),
                        Point::new(WIDTH - 14.0, y),
                        1.0,
                        pal.line,
                    )?;
                    y += 1.0;
                }
                p.draw_text(
                    title,
                    Rect::new(16.0, y, WIDTH - 32.0, HEADER_HEIGHT),
                    TypeStyle::inter(FontWeight::SemiBold, 11.0, 1.2),
                    pal.muted,
                    TextOptions {
                        tracking: 1.0,
                        ..TextOptions::single_line()
                    },
                )?;
                y += HEADER_HEIGHT;
                if devices.is_empty() {
                    p.draw_text(
                        "No active devices",
                        Rect::new(16.0, y, WIDTH - 32.0, ROW),
                        self.theme.text.bar_module,
                        pal.muted,
                        TextOptions::single_line(),
                    )?;
                    y += ROW;
                }
                for device in devices {
                    let rect = Rect::new(9.0, y, WIDTH - 18.0, ROW);
                    let top = y.max(viewport.y);
                    let bottom = (y + ROW).min(viewport.bottom());
                    if bottom > top {
                        if device.selected || self.hover == Some(hit_id) {
                            p.fill_rounded_rect(rect, 7.0, pal.line)?;
                        }
                        glyph(p, Point::new(25.0, y + ROW / 2.0), device.glyph, pal.ink)?;
                        p.draw_text(
                            &device.label,
                            Rect::new(40.0, y, WIDTH - 68.0, ROW),
                            self.theme.text.bar_module,
                            pal.ink,
                            TextOptions::single_line(),
                        )?;
                        if device.selected {
                            p.fill_circle(
                                Point::new(WIDTH - 19.0, y + ROW / 2.0),
                                2.0,
                                pal.accent,
                            )?;
                        }
                        hits.push_rect(
                            hit_id,
                            Rect::new(rect.x, top, rect.width, bottom - top),
                            CursorKind::Hand,
                        );
                        self.devices.push((hit_id, device.id.clone()));
                    }
                    hit_id += 1;
                    y += ROW;
                }
            }
            Ok(())
        })
    }
}

impl WindowHandler for Popup {
    fn supports_liquid_glass(&self) -> bool {
        true
    }

    fn paint(
        &mut self,
        p: &mut Painter<'_>,
        hits: &mut HitMap,
        ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        let state = audio::snapshot();
        if ctx.has_composition_backdrop() {
            let panel = Rect::from_size(ctx.logical_size.width, ctx.logical_size.height);
            if self.theme.palette.material == crate::config::Material::Glass {
                ctx.set_backdrop_shape(panel, 14.0);
            }
            ctx.set_region_spec(panel, 14.0, None);
        }
        self.paint_panel(p, hits, ctx.logical_size, &state)
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        match event {
            PointerEvent::MouseDown { id: SLIDER, pos } => {
                self.drag = true;
                self.set_slider(pos.x);
            }
            PointerEvent::MouseUp { pos, .. } if self.drag => {
                self.set_slider(pos.x);
                self.drag = false;
            }
            PointerEvent::HoverMove { id, .. } | PointerEvent::HoverEnter { id, .. } => {
                if self.hover != Some(id) {
                    self.hover = Some(id);
                    ctx.request_redraw();
                }
            }
            PointerEvent::HoverLeave { .. } => {
                self.hover = None;
                ctx.request_redraw();
            }
            PointerEvent::Click { id: MUTE, .. } => audio::toggle_mute(),
            PointerEvent::Click { id, .. } => {
                if let Some((_, device)) = self.devices.iter().find(|(hit, _)| *hit == id) {
                    audio::select(device.clone());
                }
            }
            _ => {}
        }
    }

    fn on_mouse_move(&mut self, pos: Point) {
        if self.drag {
            self.set_slider(pos.x);
        }
    }

    fn on_capture_changed(&mut self, _: &mut WindowCtx<'_>) {
        self.drag = false;
    }

    fn on_wheel(&mut self, delta: i32, hit: u32, ctx: &mut WindowCtx<'_>) {
        if matches!(hit, SLIDER | MUTE) {
            audio::step(delta);
        } else {
            self.scroll = (self.scroll - delta as f32 / 120.0 * ROW).max(0.0);
            self.hover = None;
            ctx.request_redraw();
        }
    }
}

struct Open {
    source: Source,
    anchor: ChipAnchor,
    window: SurfaceWindow,
    dismiss: DismissHooks,
    bounds: RECT,
    material: crate::config::Material,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
}

pub(crate) fn any_open() -> bool {
    OPEN.with(|slot| slot.borrow().is_some())
}

/// Requests a coalesced repaint for an open Audio popover when using Glass (main thread).
pub(crate) fn redraw_glass() -> bool {
    OPEN.with(|slot| {
        let Ok(guard) = slot.try_borrow() else {
            return false;
        };
        let Some(open) = guard.as_ref() else {
            return false;
        };
        if open.material == crate::config::Material::Glass {
            open.window.request_redraw();
            true
        } else {
            false
        }
    })
}

pub fn is_open(source: Source) -> bool {
    OPEN.with(|slot| slot.borrow().as_ref().is_some_and(|o| o.source == source))
}

/// True while the popover from `source` is open on the monitor with these bounds.
pub(crate) fn open_on(source: Source, monitor_bounds: RECT) -> bool {
    OPEN.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|o| o.source == source && o.anchor.monitor_bounds == monitor_bounds)
    })
}

pub fn close() {
    let prior = OPEN.with(|slot| slot.borrow_mut().take());
    if let Some(open) = prior {
        let source = open.source;
        drop(open);
        if source == Source::Island {
            crate::island::audio_popup_closed();
        }
        crate::appbar::evaluate_bar_smart_hide();
    }
}

pub fn toggle(source: Source, anchor: ChipAnchor, theme: Theme) {
    let was_open = is_open(source);
    if was_open {
        close();
        return;
    }
    crate::rail::dismiss_open_popovers();
    let Some(gfx) = crate::ui::surface::shared_graphics() else {
        return;
    };
    let size = size(anchor, &audio::snapshot());
    let rect = place(anchor, size);
    let cfg = WindowConfig {
        title: "Margin Audio".into(),
        mode: WindowMode::Topmost,
        position_px: POINT {
            x: rect.left,
            y: rect.top,
        },
        logical_size: size,
        dpi: anchor.dpi,
        visible: true,
    };
    match SurfaceWindow::create_for_material(theme.palette.material, gfx, cfg, || Popup {
        theme,
        scroll: 0.0,
        drag: false,
        hover: None,
        devices: Vec::new(),
    }) {
        Ok(window) => {
            crate::overlay::refresh_z_order(window.hwnd());
            let dismiss = DismissHooks::new(rect, anchor.chip_rect, close);
            OPEN.with(|slot| {
                *slot.borrow_mut() = Some(Open {
                    source,
                    anchor,
                    window,
                    dismiss,
                    bounds: rect,
                    material: theme.palette.material,
                })
            });
            crate::appbar::evaluate_bar_smart_hide();
        }
        Err(error) => crate::logger::warn(format!("audio popover: {error}")),
    }
}

pub fn refresh() {
    crate::ui::visualizer::refresh();
    bar::redraw_all_bars();
    crate::island::redraw_audio();
    OPEN.with(|slot| {
        if let Some(open) = slot.borrow_mut().as_mut() {
            let size = size(open.anchor, &audio::snapshot());
            let rect = place(open.anchor, size);
            if rect == open.bounds {
                open.window.request_redraw();
            } else {
                open.window.set_bounds_px(rect, open.anchor.dpi);
                open.dismiss.set_card_rect(rect);
                open.bounds = rect;
            }
        }
    });
}

#[cfg(test)]
pub fn paint_preview(p: &Painter<'_>, theme: &Theme, size: Size) -> Result<()> {
    let state = preview();
    Popup {
        theme: *theme,
        scroll: 0.0,
        drag: false,
        hover: None,
        devices: Vec::new(),
    }
    .paint_panel(p, &mut HitMap::default(), size, &state)
}

#[cfg(test)]
pub fn preview() -> Snapshot {
    let device = |name: &str, glyph, selected| audio::Device {
        id: name.into(),
        label: name.into(),
        glyph,
        selected,
    };
    Snapshot {
        app: None,
        output: vec![
            device("Headphones", Glyph::Headphones, true),
            device("Speakers", Glyph::Speaker, false),
        ],
        input: vec![
            device("Microphone array", Glyph::Microphone, true),
            device(
                "USB microphone with a longer endpoint name",
                Glyph::Microphone,
                false,
            ),
        ],
        volume: Some(0.65),
        muted: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BarEdge;

    struct Fixture(Popup);

    impl WindowHandler for Fixture {
        fn paint(
            &mut self,
            p: &mut Painter<'_>,
            hits: &mut HitMap,
            ctx: &mut WindowCtx<'_>,
        ) -> Result<()> {
            self.0.paint_panel(p, hits, ctx.logical_size, &preview())
        }

        fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
            self.0.on_pointer(event, ctx);
        }
    }

    #[test]
    fn output_and_input_clicks_dispatch_selection_and_keep_the_same_popover() {
        use crate::config::{ColorMode, Material};
        let theme = Theme::new(ColorMode::Dark, Material::Glass, 38);
        let anchor = ChipAnchor {
            chip_rect: RECT {
                left: 200,
                top: 4,
                right: 267,
                bottom: 32,
            },
            edge: BarEdge::Top,
            monitor_bounds: RECT {
                left: 0,
                top: 0,
                right: 1024,
                bottom: 800,
            },
            dpi: 96,
        };
        let bounds = place(anchor, size(anchor, &preview()));
        let (window, dismiss) = crate::rail::test_popover(
            bounds,
            anchor.chip_rect,
            Fixture(Popup {
                theme,
                scroll: 0.0,
                drag: false,
                hover: None,
                devices: Vec::new(),
            }),
        );
        let hwnd = window.hwnd();
        OPEN.with(|slot| {
            *slot.borrow_mut() = Some(Open {
                source: Source::Bar,
                anchor,
                window,
                dismiss,
                bounds,
                material: theme.palette.material,
            })
        });
        crate::rail::click_test_popover(hwnd, 60, 109);
        assert!(is_open(Source::Bar));
        crate::rail::click_test_popover(hwnd, 60, 183);
        assert!(is_open(Source::Bar));
        assert_eq!(
            audio::take_test_selections(),
            ["Speakers", "USB microphone with a longer endpoint name"]
        );
        assert!(!crate::rail::press_dismisses(
            POINT {
                x: bounds.left + 60,
                y: bounds.top + 183
            },
            bounds,
            anchor.chip_rect
        ));
        assert!(crate::rail::press_dismisses(
            POINT { x: 1, y: 1 },
            bounds,
            anchor.chip_rect
        ));
        toggle(Source::Bar, anchor, theme);
        assert!(!is_open(Source::Bar));
    }

    #[test]
    fn placement_opens_inward_and_clamps_at_125_percent() {
        let monitor_bounds = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let chip_rect = RECT {
            left: -95,
            top: 8,
            right: -10,
            bottom: 43,
        };
        let anchor = ChipAnchor {
            monitor_bounds,
            chip_rect,
            edge: BarEdge::Top,
            dpi: 120,
        };
        let rect = place(anchor, size(anchor, &preview()));
        assert_eq!(rect.right - rect.left, 350);
        assert!(rect.right < 0 && rect.top > chip_rect.bottom && rect.bottom < 1080);
    }
}
