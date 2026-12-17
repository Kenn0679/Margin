//! Rounded Ink flyout menu for the Dock (Power, App right-click, Window picker, More overflow,
//! and Dock menu). Replaces the square Win32 `TrackPopupMenuEx` popup with a shared
//! `LayeredWindow` + `DismissHooks` surface.
//!
//! Adapted from PixelPerch (MIT, (c) Rover1218) (`src/taskbar/flyout.rs`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::core::Result;
use windows::Win32::Foundation::{POINT, RECT};

use crate::app::AppHandle;
use crate::config::BarEdge;
use crate::logger;
use crate::rail::DismissHooks;
use crate::ui::draw::Painter;
use crate::ui::fonts::{TextOptions, VertAlign};
use crate::ui::surface::shared_graphics;
use crate::ui::tokens::{with_alpha, Theme};
use crate::ui::window::{
    CursorKind, HitMap, PointerEvent, SurfaceWindow, WindowConfig, WindowCtx, WindowHandler,
    WindowMode,
};
use crate::ui::{DpiScale, Point, Rect, Size};

pub const RADIUS: f32 = 12.0;
pub const PAD: f32 = 6.0;
pub const ROW_H: f32 = 32.0;
pub const SEP_H: f32 = 9.0;
pub const ROW_PAD_X: f32 = 10.0;
pub const GLYPH_SIZE: f32 = 14.0;
pub const GLYPH_BOX: f32 = 16.0;
pub const GLYPH_GAP: f32 = 10.0;
pub const HOVER_RADIUS: f32 = 8.0;
pub const MIN_W: f32 = 168.0;
pub const MAX_W: f32 = 320.0;
pub const EDGE_GAP: f32 = 8.0;
pub const SCREEN_MARGIN: f32 = 8.0;
pub const REOPEN_MS: u64 = 300;

const HIT_ROW_BASE: u32 = 100;

/// One interactive row inside a Dock flyout menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlyoutItem {
    pub label: String,
    pub glyph: char,
    /// Destructive or armed-confirmation action: tinted in Ink Red.
    pub danger: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlyoutRow {
    Item(FlyoutItem),
    Separator,
}

/// What a row click does to the open flyout.
pub enum PickOutcome {
    Close,
    /// Replaces the flyout's rows in place without closing (used by Power two-click confirm).
    KeepOpen(Vec<FlyoutRow>),
}

/// Screen anchor and styling context for opening a Dock flyout.
#[derive(Debug, Clone, Copy)]
pub struct MenuAnchor {
    pub anchor_px: RECT,
    pub monitor_px: RECT,
    pub edge: BarEdge,
    pub dpi: u32,
    pub theme: Theme,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowSlot {
    pub rect: Rect,
    /// Index into the `rows` slice passed to [`layout_menu`].
    pub row_index: usize,
    pub is_separator: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MenuLayout {
    pub size: Size,
    pub slots: Vec<RowSlot>,
}

// Adapted from PixelPerch (MIT, (c) Rover1218)
/// Computes the flyout's logical size and row rectangles from `rows` and a text width measurer.
pub fn layout_menu(rows: &[FlyoutRow], mut measure_text: impl FnMut(&str) -> f32) -> MenuLayout {
    let chrome_w = PAD * 2.0 + ROW_PAD_X * 2.0 + GLYPH_BOX + GLYPH_GAP;
    let mut width = MIN_W;
    for row in rows {
        if let FlyoutRow::Item(item) = row {
            let need = measure_text(&item.label).ceil() + chrome_w;
            if need > width {
                width = need;
            }
        }
    }
    width = width.clamp(MIN_W, MAX_W);

    let mut y = PAD;
    let mut slots = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        match row {
            FlyoutRow::Item(_) => {
                slots.push(RowSlot {
                    rect: Rect::new(PAD, y, width - PAD * 2.0, ROW_H),
                    row_index: i,
                    is_separator: false,
                });
                y += ROW_H;
            }
            FlyoutRow::Separator => {
                let ly = y + (SEP_H / 2.0).floor() + 0.5;
                let inset = PAD + ROW_PAD_X;
                slots.push(RowSlot {
                    rect: Rect::new(inset, ly, (width - inset * 2.0).max(0.0), 1.0),
                    row_index: i,
                    is_separator: true,
                });
                y += SEP_H;
            }
        }
    }
    let height = (y + PAD).max(PAD * 2.0 + ROW_H);
    MenuLayout {
        size: Size::new(width, height),
        slots,
    }
}

// Adapted from PixelPerch (MIT, (c) Rover1218)
/// Places a flyout of `size_dip` away from `edge` relative to `anchor_px`, clamped to `monitor_px`.
pub fn place_menu(
    anchor_px: RECT,
    edge: BarEdge,
    size_dip: Size,
    monitor_px: RECT,
    dpi: u32,
) -> RECT {
    let scale = DpiScale::from_dpi(dpi);
    let w = scale.dip_to_px(size_dip.width).max(1);
    let h = scale.dip_to_px(size_dip.height).max(1);
    let gap = scale.dip_to_px(EDGE_GAP);
    let margin = scale.dip_to_px(SCREEN_MARGIN);

    let cx = (anchor_px.left + anchor_px.right) / 2;
    let cy = (anchor_px.top + anchor_px.bottom) / 2;

    let (raw_left, raw_top) = match edge {
        BarEdge::Bottom => (cx - w / 2, anchor_px.top - gap - h),
        BarEdge::Top => (cx - w / 2, anchor_px.bottom + gap),
        BarEdge::Left => (anchor_px.right + gap, cy - h / 2),
        BarEdge::Right => (anchor_px.left - gap - w, cy - h / 2),
    };

    let min_x = monitor_px.left + margin;
    let max_x = (monitor_px.right - margin - w).max(min_x);
    let min_y = monitor_px.top + margin;
    let max_y = (monitor_px.bottom - margin - h).max(min_y);

    let left = raw_left.clamp(min_x, max_x);
    let top = raw_top.clamp(min_y, max_y);
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

// Adapted from PixelPerch (MIT, (c) Rover1218)
/// Prevents clicking a Dock trigger button to close a flyout from immediately reopening it on
/// button-up within [`REOPEN_MS`].
pub fn should_reopen(last_closed: Option<(&str, Instant)>, tag: &str, now: Instant) -> bool {
    match last_closed {
        Some((prev, at)) if prev == tag => {
            now.saturating_duration_since(at) >= Duration::from_millis(REOPEN_MS)
        }
        _ => true,
    }
}

fn measure_with_theme(rows: &[FlyoutRow], theme: Theme) -> MenuLayout {
    layout_menu(rows, |label| {
        shared_graphics()
            .and_then(|g| {
                g.fonts
                    .measure(
                        label,
                        theme.text.bar_module,
                        TextOptions::single_line(),
                        MAX_W,
                        ROW_H,
                    )
                    .ok()
            })
            .map_or(MIN_W, |(w, _)| w)
    })
}

struct FlyoutState {
    rows: Vec<FlyoutRow>,
    layout: MenuLayout,
    theme: Theme,
    hover: Option<usize>,
}

struct FlyoutHandler {
    state: Rc<RefCell<FlyoutState>>,
}

impl WindowHandler for FlyoutHandler {
    fn supports_liquid_glass(&self) -> bool {
        true
    }

    fn paint(&mut self, p: &mut Painter<'_>, hits: &mut HitMap, ctx: &mut WindowCtx<'_>) -> Result<()> {
        let st = self.state.borrow();
        let pal = &st.theme.palette;
        let bounds = Rect::new(0.0, 0.0, ctx.logical_size.width, ctx.logical_size.height);

        let comp = ctx.has_composition_backdrop();
        if comp {
            if pal.material == crate::config::Material::Glass {
                ctx.set_backdrop_shape(bounds, RADIUS);
            }
            ctx.set_region_spec(bounds, RADIUS, None);
        }
        p.fill_rounded_rect(bounds, RADIUS, pal.glass_panel_surface(comp))?;
        p.stroke_rounded_rect(bounds, RADIUS, 1.0, pal.line)?;

        let text_opts = TextOptions {
            valign: VertAlign::Center,
            ellipsis: true,
            ..TextOptions::single_line()
        };

        for slot in &st.layout.slots {
            match st.rows.get(slot.row_index) {
                Some(FlyoutRow::Separator) => {
                    p.draw_line(
                        Point::new(slot.rect.x, slot.rect.y),
                        Point::new(slot.rect.right(), slot.rect.y),
                        1.0,
                        pal.line,
                    )?;
                }
                Some(FlyoutRow::Item(item)) => {
                    let hovered = st.hover == Some(slot.row_index);
                    if hovered {
                        let fill = if item.danger {
                            with_alpha(pal.accent, 0.16)
                        } else {
                            pal.line
                        };
                        p.fill_rounded_rect(slot.rect, HOVER_RADIUS, fill)?;
                    }
                    let fg = if item.danger { pal.accent } else { pal.ink };
                    let glyph_rect = Rect::new(
                        slot.rect.x + ROW_PAD_X,
                        slot.rect.y,
                        GLYPH_BOX,
                        slot.rect.height,
                    );
                    p.draw_glyph(item.glyph, glyph_rect, GLYPH_SIZE, fg)?;
                    let label_x = slot.rect.x + ROW_PAD_X + GLYPH_BOX + GLYPH_GAP;
                    let label_w = (slot.rect.right() - ROW_PAD_X - label_x).max(0.0);
                    let label_rect = Rect::new(label_x, slot.rect.y, label_w, slot.rect.height);
                    p.draw_text(&item.label, label_rect, st.theme.text.bar_module, fg, text_opts)?;
                    hits.push_rounded(
                        HIT_ROW_BASE + slot.row_index as u32,
                        slot.rect,
                        HOVER_RADIUS,
                        CursorKind::Hand,
                    );
                }
                None => {}
            }
        }
        Ok(())
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        let row_of = |id: u32| id.checked_sub(HIT_ROW_BASE).map(|i| i as usize);
        match event {
            PointerEvent::HoverEnter { id, .. } | PointerEvent::HoverMove { id, .. } => {
                let next = row_of(id);
                let mut st = self.state.borrow_mut();
                if st.hover != next {
                    st.hover = next;
                    ctx.request_redraw();
                }
            }
            PointerEvent::HoverLeave { .. } => {
                let mut st = self.state.borrow_mut();
                if st.hover.take().is_some() {
                    ctx.request_redraw();
                }
            }
            PointerEvent::Click { id, .. } => {
                if let Some(row_index) = row_of(id) {
                    let _ = AppHandle.run_on_main_thread(move || handle_pick(row_index));
                }
            }
            _ => {}
        }
    }
}

struct OpenMenu {
    tag: String,
    anchor: MenuAnchor,
    window: SurfaceWindow,
    dismiss: DismissHooks,
    state: Rc<RefCell<FlyoutState>>,
    on_pick: Box<dyn FnMut(usize) -> PickOutcome>,
    on_close: fn(),
}

static OPEN_FLAG: AtomicBool = AtomicBool::new(false);

thread_local! {
    static OPEN: RefCell<Option<OpenMenu>> = const { RefCell::new(None) };
    static LAST_CLOSED: RefCell<Option<(String, Instant)>> = const { RefCell::new(None) };
}

/// Whether a Dock flyout menu is currently open (lock-free, safe from any thread).
pub fn is_open() -> bool {
    OPEN_FLAG.load(Ordering::SeqCst)
}

/// Requests a coalesced repaint for an open Dock flyout menu when using Glass (main thread).
pub(crate) fn redraw_glass() -> bool {
    OPEN.with(|slot| {
        let Ok(guard) = slot.try_borrow() else {
            return false;
        };
        let Some(open) = guard.as_ref() else {
            return false;
        };
        if open
            .state
            .try_borrow()
            .is_ok_and(|s| s.theme.palette.material == crate::config::Material::Glass)
        {
            open.window.request_redraw();
            true
        } else {
            false
        }
    })
}

/// Closes any open Dock flyout menu (main thread).
pub fn dismiss() {
    let prior = OPEN.with(|slot| slot.borrow_mut().take());
    if let Some(open) = prior {
        OPEN_FLAG.store(false, Ordering::SeqCst);
        LAST_CLOSED.with(|lc| *lc.borrow_mut() = Some((open.tag.clone(), Instant::now())));
        let on_close = open.on_close;
        drop(open);
        on_close();
    }
}

fn handle_pick(row_index: usize) {
    let mut open = match OPEN.with(|slot| slot.borrow_mut().take()) {
        Some(o) => o,
        None => return,
    };
    let outcome = (open.on_pick)(row_index);
    match outcome {
        PickOutcome::Close => {
            OPEN_FLAG.store(false, Ordering::SeqCst);
            LAST_CLOSED.with(|lc| *lc.borrow_mut() = Some((open.tag.clone(), Instant::now())));
            let on_close = open.on_close;
            drop(open);
            on_close();
        }
        PickOutcome::KeepOpen(new_rows) => {
            let layout = measure_with_theme(&new_rows, open.anchor.theme);
            let rect = place_menu(
                open.anchor.anchor_px,
                open.anchor.edge,
                layout.size,
                open.anchor.monitor_px,
                open.anchor.dpi,
            );
            {
                let mut st = open.state.borrow_mut();
                st.rows = new_rows;
                st.layout = layout;
            }
            open.window.set_bounds_px(rect, open.anchor.dpi);
            open.dismiss.set_card_rect(rect);
            open.window.request_redraw();
            OPEN.with(|slot| *slot.borrow_mut() = Some(open));
        }
    }
}

/// Opens a rounded Ink Dock flyout anchored to `anchor`. Clicking the same `tag` while open
/// toggles it closed.
pub fn open(
    tag: String,
    anchor: MenuAnchor,
    rows: Vec<FlyoutRow>,
    on_pick: Box<dyn FnMut(usize) -> PickOutcome>,
    on_close: fn(),
) {
    if rows.is_empty() {
        return;
    }
    let same_open = OPEN.with(|slot| slot.borrow().as_ref().is_some_and(|o| o.tag == tag));
    if same_open {
        dismiss();
        return;
    }
    if OPEN.with(|slot| slot.borrow().is_some()) {
        dismiss();
    } else {
        let allow = LAST_CLOSED.with(|lc| {
            let guard = lc.borrow();
            should_reopen(
                guard.as_ref().map(|(t, at)| (t.as_str(), *at)),
                &tag,
                Instant::now(),
            )
        });
        if !allow {
            return;
        }
    }

    crate::rail::dismiss_open_popovers();
    let Some(gfx) = shared_graphics() else {
        return;
    };

    let layout = measure_with_theme(&rows, anchor.theme);
    let rect = place_menu(
        anchor.anchor_px,
        anchor.edge,
        layout.size,
        anchor.monitor_px,
        anchor.dpi,
    );
    let state = Rc::new(RefCell::new(FlyoutState {
        rows,
        layout: layout.clone(),
        theme: anchor.theme,
        hover: None,
    }));
    let cfg = WindowConfig {
        title: "Margin Dock Menu".into(),
        mode: WindowMode::Topmost,
        position_px: POINT {
            x: rect.left,
            y: rect.top,
        },
        logical_size: layout.size,
        dpi: anchor.dpi,
        visible: true,
    };
    match SurfaceWindow::create_for_material(
        anchor.theme.palette.material,
        gfx,
        cfg,
        || FlyoutHandler {
            state: state.clone(),
        },
    ) {
        Ok(window) => {
            crate::overlay::refresh_z_order(window.hwnd());
            let dismiss_hooks = DismissHooks::new(rect, anchor.anchor_px, dismiss);
            OPEN_FLAG.store(true, Ordering::SeqCst);
            OPEN.with(|slot| {
                *slot.borrow_mut() = Some(OpenMenu {
                    tag,
                    anchor,
                    window,
                    dismiss: dismiss_hooks,
                    state,
                    on_pick,
                    on_close,
                });
            });
        }
        Err(e) => logger::warn(format!("dock_menu: flyout creation failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str) -> FlyoutRow {
        FlyoutRow::Item(FlyoutItem {
            label: label.to_owned(),
            glyph: '\u{E72E}',
            danger: false,
        })
    }

    #[test]
    fn layout_clamps_width_and_stacks_rows_and_separators() {
        let rows = vec![item("Lock"), item("Sleep"), FlyoutRow::Separator, item("Restart")];
        let narrow = layout_menu(&rows, |_| 40.0);
        assert_eq!(narrow.size.width, MIN_W);
        assert_eq!(narrow.size.height, PAD * 2.0 + ROW_H * 3.0 + SEP_H);
        assert_eq!(narrow.slots.len(), 4);
        assert!(!narrow.slots[0].is_separator);
        assert!(narrow.slots[2].is_separator);
        assert_eq!(narrow.slots[3].rect.y, PAD + ROW_H * 2.0 + SEP_H);

        let wide = layout_menu(&rows, |_| 600.0);
        assert_eq!(wide.size.width, MAX_W);
    }

    #[test]
    fn place_menu_opens_away_from_all_four_edges_and_clamps_to_monitor() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let sz = Size::new(200.0, 140.0);

        // Bottom dock: menu sits above anchor with 8px gap.
        let b = place_menu(RECT { left: 900, top: 1020, right: 940, bottom: 1072 }, BarEdge::Bottom, sz, mon, 96);
        assert_eq!(b.bottom, 1020 - 8);
        assert_eq!(b.right - b.left, 200);
        assert_eq!(b.bottom - b.top, 140);

        // Top dock: menu sits below anchor.
        let t = place_menu(RECT { left: 900, top: 8, right: 940, bottom: 60 }, BarEdge::Top, sz, mon, 96);
        assert_eq!(t.top, 60 + 8);

        // Left dock: menu sits to the right of anchor.
        let l = place_menu(RECT { left: 8, top: 500, right: 60, bottom: 540 }, BarEdge::Left, sz, mon, 96);
        assert_eq!(l.left, 60 + 8);

        // Right dock: menu sits to the left of anchor.
        let r = place_menu(RECT { left: 1860, top: 500, right: 1912, bottom: 540 }, BarEdge::Right, sz, mon, 96);
        assert_eq!(r.right, 1860 - 8);

        // Clamping near right monitor edge at 125% DPI (margin = 10px, width = 250px).
        let clamped = place_menu(RECT { left: 1890, top: 1020, right: 1915, bottom: 1072 }, BarEdge::Bottom, sz, mon, 120);
        assert_eq!(clamped.right, 1920 - 10);
        assert_eq!(clamped.left, 1920 - 10 - 250);
    }

    #[test]
    fn should_reopen_blocks_same_tag_within_guard_and_allows_different_tag() {
        let t0 = Instant::now();
        assert!(!should_reopen(Some(("power", t0)), "power", t0 + Duration::from_millis(120)));
        assert!(should_reopen(Some(("power", t0)), "power", t0 + Duration::from_millis(300)));
        assert!(should_reopen(Some(("power", t0)), "overflow", t0 + Duration::from_millis(50)));
        assert!(should_reopen(None, "power", t0));
    }
}
