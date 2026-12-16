//! Search tab of the shared Island window.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Arc;
use windows::core::Result;
use windows::Win32::Foundation::HWND;
#[cfg(test)]
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsIconic, IsWindow, IsWindowVisible, SetForegroundWindow,
};
use crate::app::AppHandle;
use crate::config;
use crate::launcher::{self, Entry, Index};
use crate::logger;
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{TextOptions, VertAlign};
use crate::ui::edit_host::{FieldHost, KeyAction};
use crate::ui::surface::ImageData;
use crate::config::{ColorMode, Material};
use crate::ui::tokens::{radii, spacing, FontWeight, Palette, Theme, TypeStyle};
use crate::ui::window::{
    CursorKind, HitMap, PointerEvent,
};
use crate::ui::{Point, Rect};

// ---------------------------------------------------------------------------
// Metrics
// ---------------------------------------------------------------------------

pub const PANEL_W: f32 = spacing::LAUNCHER_W; // 540
const HEADER_H: f32 = spacing::LAUNCHER_SEARCH_H; // 48
const ROW_H: f32 = spacing::LAUNCHER_ROW_H; // 40
pub const VISIBLE_ROWS: usize = 8;
const LIST_PAD: f32 = 6.0;
const ROW_INSET: f32 = 6.0;
const ROW_PAD_X: f32 = 12.0;
const ROW_ICON: f32 = 24.0;
const ROW_GAP: f32 = 12.0;
const SEARCH_ICON: f32 = 16.0;
const SEARCH_PAD_X: f32 = 16.0;
const FAIL_H: f32 = 32.0;
#[cfg(test)]
/// Top of the panel at this fraction of the monitor height.
const TOP_FRACTION: f64 = 0.22;
const WHEEL_ROWS_PER_NOTCH: i32 = 3;
const MAX_QUERY_CHARS: usize = 64;

pub const PLACEHOLDER: &str = "Search apps…";
pub const NO_MATCH: &str = "No apps match";
pub const INDEXING: &str = "Indexing apps…";

const HIT_PANEL: u32 = 1;
const HIT_ROW_BASE: u32 = 100;

/// The search text area (also where the `EDIT` popup sits), in panel DIPs.
pub fn field_rect() -> Rect {
    let x = SEARCH_PAD_X + SEARCH_ICON + ROW_GAP;
    Rect::new(x, 8.0, PANEL_W - x - SEARCH_PAD_X, HEADER_H - 16.0)
}

/// Panel height for `rows` visible rows (a state line when 0) and an optional failure line.
pub fn panel_height(rows: usize, failed: bool) -> f32 {
    let lines = rows.clamp(1, VISIBLE_ROWS) as f32;
    HEADER_H + 1.0 + LIST_PAD * 2.0 + lines * ROW_H + if failed { FAIL_H } else { 0.0 }
}

/// Island Panel height for the Search tab: the strip, then the rows on show. A full list before
/// the model exists, which is what recent apps usually fill.
pub fn height() -> f32 {
    let list = PANEL.with(|p| {
        let slot = p.try_borrow().ok()?;
        let model = slot.as_ref().filter(|p| p.open)?.model.try_borrow().ok()?;
        Some(panel_height(model.visible().len(), model.failed.is_some()))
    });
    crate::island::TAB_HEADER + list.unwrap_or_else(|| panel_height(VISIBLE_ROWS, false))
}

/// Rectangle of the visible row slot `slot` (0-based from the top of the list).
pub fn row_rect(slot: usize) -> Rect {
    Rect::new(
        ROW_INSET,
        HEADER_H + 1.0 + LIST_PAD + slot as f32 * ROW_H,
        PANEL_W - ROW_INSET * 2.0,
        ROW_H,
    )
}

#[cfg(test)]
/// Top-left of the panel on a monitor: centred horizontally, top at 22% of the height.
pub fn panel_origin(bounds: RECT, dpi: u32) -> POINT {
    let w_px = (PANEL_W as f64 * dpi.max(96) as f64 / 96.0).round() as i32;
    let h = bounds.bottom - bounds.top;
    POINT {
        x: bounds.left + (bounds.right - bounds.left - w_px) / 2,
        y: bounds.top + (h as f64 * TOP_FRACTION).round() as i32,
    }
}

/// Selection after moving by `delta` rows (clamped, no wrap) and the first visible row that
/// keeps it on screen.
pub fn move_selection(selected: usize, top: usize, total: usize, delta: i32) -> (usize, usize) {
    if total == 0 {
        return (0, 0);
    }
    let sel = (selected as i64 + delta as i64).clamp(0, total as i64 - 1) as usize;
    (sel, keep_visible(sel, top, total))
}

fn keep_visible(sel: usize, top: usize, total: usize) -> usize {
    let max_top = total.saturating_sub(VISIBLE_ROWS);
    let top = if sel < top {
        sel
    } else if sel >= top + VISIBLE_ROWS {
        sel + 1 - VISIBLE_ROWS
    } else {
        top
    };
    top.min(max_top)
}

/// First visible row after a wheel turn (`delta` in WHEEL_DELTA units, positive = up).
pub fn scroll_top(top: usize, total: usize, delta: i32) -> usize {
    let rows = -(delta / 120) * WHEEL_ROWS_PER_NOTCH;
    let max_top = total.saturating_sub(VISIBLE_ROWS) as i64;
    (top as i64 + rows as i64).clamp(0, max_top) as usize
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

pub struct RowView<'a> {
    pub name: &'a str,
    pub tag: &'a str,
    pub icon: Option<&'a ImageData>,
}

pub struct PanelView<'a> {
    /// Text in the field (the live `EDIT` covers it; the gallery shows it).
    pub query: &'a str,
    /// Visible rows only.
    pub rows: &'a [RowView<'a>],
    pub selected_slot: Option<usize>,
    /// Shown instead of rows when there are none ("No apps match", "Indexing apps…").
    pub state: &'a str,
    pub failed: Option<&'a str>,
}

impl PanelView<'_> {
    pub fn height(&self) -> f32 {
        panel_height(self.rows.len(), self.failed.is_some())
    }
}

fn muted_line_style() -> TypeStyle {
    TypeStyle::inter(FontWeight::Regular, 13.0, 1.25)
}

/// Panel fill. Glass is raised to about 0.92 (dark) / 0.94 (light) for this panel only: at the
/// token opacity the windows behind bleed through the result rows and tags (no blur; the layered
/// window gets no DWM backdrop).
pub fn launcher_fill(pal: &Palette) -> D2D1_COLOR_F {
    if crate::ui::tokens::in_composition_paint() {
        return pal.glass_panel_surface(true);
    }
    match (pal.material, pal.mode) {
        (Material::Glass, ColorMode::Dark) => D2D1_COLOR_F { a: 0.92, ..pal.glass },
        (Material::Glass, ColorMode::Light) => D2D1_COLOR_F { a: 0.94, ..pal.glass },
        (Material::Solid, _) => pal.surface(),
    }
}

/// Paints the whole panel at the origin (live window and gallery).
pub fn paint_launcher_panel(p: &Painter<'_>, theme: &Theme, view: &PanelView<'_>) -> Result<()> {
    let pal = &theme.palette;
    let full = Rect::from_size(PANEL_W, view.height());
    p.fill_rounded_rect(full, radii::LAUNCHER, launcher_fill(pal))?;
    // The search band is opaque so the EDIT popup over it matches exactly (glass has no blur
    // and a Win32 EDIT cannot be translucent).
    p.with_rounded_clip(full, radii::LAUNCHER, |p| {
        p.fill_rect(Rect::new(0.0, 0.0, PANEL_W, HEADER_H), pal.solid)
    })?;
    p.draw_line(Point::new(0.0, HEADER_H + 0.5), Point::new(PANEL_W, HEADER_H + 0.5), 1.0, pal.line)?;
    let icon_y = (HEADER_H - SEARCH_ICON) * 0.5;
    p.draw_icon(Icon::Search, Rect::new(SEARCH_PAD_X, icon_y, SEARCH_ICON, SEARCH_ICON), pal.text_muted)?;
    let field = field_rect();
    let centre = TextOptions {
        valign: VertAlign::Center,
        ellipsis: true,
        ..TextOptions::single_line()
    };
    let (text, color) = if view.query.is_empty() {
        (PLACEHOLDER, pal.placeholder())
    } else {
        (view.query, pal.ink)
    };
    p.draw_text(text, field, theme.text.launcher_input, color, centre)?;

    if view.rows.is_empty() {
        let r = row_rect(0);
        let text_r = Rect::new(r.x + ROW_PAD_X, r.y, r.width - ROW_PAD_X * 2.0, r.height);
        p.draw_text(view.state, text_r, muted_line_style(), pal.text_muted, centre)?;
    }
    for (slot, row) in view.rows.iter().enumerate() {
        let r = row_rect(slot);
        if view.selected_slot == Some(slot) {
            p.fill_rounded_rect(r, radii::LAUNCHER_ROW, pal.line)?;
            let bar = Rect::new(r.x, r.y + 8.0, spacing::LAUNCHER_ACCENT_BAR_W, r.height - 16.0);
            p.fill_rounded_rect(bar, spacing::LAUNCHER_ACCENT_BAR_W * 0.5, pal.accent)?;
        }
        let icon_r = Rect::new(r.x + ROW_PAD_X, r.y + (ROW_H - ROW_ICON) * 0.5, ROW_ICON, ROW_ICON);
        match row.icon {
            Some(img) => p.draw_image(img, icon_r, 0.0)?,
            None => p.fill_rounded_rect(icon_r.inset(2.0, 2.0), 5.0, pal.line)?,
        }
        let tag_style = theme.text.launcher_row_tag;
        let (tag_w, _) = p.measure_text(row.tag, tag_style, TextOptions::single_line(), 200.0, ROW_H)?;
        let tag_w = tag_w.ceil();
        let tag_x = r.right() - ROW_PAD_X - tag_w;
        p.draw_text(row.tag, Rect::new(tag_x, r.y, tag_w + 1.0, ROW_H), tag_style, pal.text_muted, centre)?;
        let name_x = icon_r.right() + ROW_GAP;
        let name_r = Rect::new(name_x, r.y, (tag_x - ROW_GAP - name_x).max(0.0), ROW_H);
        p.draw_text(row.name, name_r, theme.text.launcher_row_title, pal.ink, centre)?;
    }
    if let Some(name) = view.failed {
        let y = view.height() - FAIL_H;
        let r = Rect::new(ROW_INSET + ROW_PAD_X, y, PANEL_W - (ROW_INSET + ROW_PAD_X) * 2.0, FAIL_H - LIST_PAD);
        p.draw_text(&format!("Could not open {name}"), r, muted_line_style(), pal.text_muted, centre)?;
    }
    p.stroke_rounded_rect(full, radii::LAUNCHER, spacing::BORDER_WIDTH, pal.line)
}

// ---------------------------------------------------------------------------
// Model (main thread)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Extra { Calculator, MarginSettings, Settings(usize), Web }

struct Model {
    theme: Theme,
    index: Option<Index>,
    results: Vec<usize>,
    query: String,
    selected: usize,
    top: usize,
    failed: Option<String>,
    launching: bool,
    extra: Vec<(String, Extra)>,
}

impl Model {
    fn entry(&self, pos: usize) -> Option<Arc<Entry>> {
        let idx = *self.results.get(pos)?;
        self.index.as_ref()?.get(idx).cloned()
    }

    /// Swaps in a new index, keeping the selected app selected when it is still a result.
    fn set_index(&mut self, index: Option<Index>) {
        let keep_id = self.entry(self.selected).map(|e| e.id.clone());
        self.index = index;
        self.refilter(keep_id);
    }

    /// Re-ranks; selects `keep_id` when it is still in the results, else the first row.
    fn refilter(&mut self, keep_id: Option<String>) {
        self.results = match &self.index {
            Some(index) => launcher::with_history(|history| {
                if self.query.trim().is_empty() { launcher::recent(index, history) }
                else { launcher::rank(index, &self.query, history) }
            }),
            None => Vec::new(),
        };
        self.extra.clear();
        let query = self.query.trim();
        if let Some(value) = crate::calculator::evaluate(query) {
            self.extra.push((format!("= {value}"), Extra::Calculator));
        }
        if !query.is_empty() {
            let normalized = query.to_lowercase();
            if normalized == "margin settings" {
                self.results.clear();
                self.extra.push(("Margin Settings".into(), Extra::MarginSettings));
            } else if normalized.starts_with("margin ") && "margin settings".starts_with(&normalized) {
                self.extra.push(("Margin Settings".into(), Extra::MarginSettings));
            }
            for (index, (label, _)) in launcher::SETTINGS_PAGES.iter().enumerate() {
                if label.to_lowercase().contains(&normalized) {
                    self.extra.push(((*label).to_owned(), Extra::Settings(index)));
                }
            }
            if self.results.is_empty() && self.extra.is_empty() {
                self.extra.push((format!("Search the web for {query}"), Extra::Web));
            }
        }
        let pos = keep_id.and_then(|id| {
            let index = self.index.as_ref()?;
            self.results.iter().position(|&i| index[i].id == id)
        });
        self.selected = pos.unwrap_or(0);
        self.top = keep_visible(self.selected, if pos.is_some() { self.top } else { 0 }, self.len());
    }

    fn len(&self) -> usize { self.results.len() + self.extra.len() }

    fn visible(&self) -> std::ops::Range<usize> {
        self.top..(self.top + VISIBLE_ROWS).min(self.len())
    }


    fn paint(&self, p: &Painter<'_>, hits: &mut HitMap) -> Result<()> {
        let rows: Vec<RowView<'_>> = self.visible().filter_map(|pos| {
            if let Some(index) = self.results.get(pos) {
                let e = &self.index.as_ref()?[*index];
                Some(RowView { name: &e.name, tag: e.target.tag(), icon: e.icon.as_deref() })
            } else {
                let (name, extra) = self.extra.get(pos - self.results.len())?;
                let tag = match extra { Extra::Calculator => "Calculator", Extra::MarginSettings | Extra::Settings(_) => "Settings", Extra::Web => "Web" };
                Some(RowView { name, tag, icon: None })
            }
        }).collect();
        let view = PanelView {
            query: "",
            rows: &rows,
            selected_slot: self.selected.checked_sub(self.top).filter(|s| *s < rows.len()),
            state: if self.index.is_some() { NO_MATCH } else { INDEXING },
            failed: self.failed.as_deref(),
        };
        let top = crate::island::TAB_HEADER;
        p.with_offset_scale(Point::new(0.0, top), 1.0, |p| paint_launcher_panel(p, &self.theme, &view))?;
        hits.push_rounded(HIT_PANEL, Rect::new(0.0, top, PANEL_W, view.height()), radii::LAUNCHER, CursorKind::Arrow);
        for slot in 0..rows.len() {
            hits.push_rounded(HIT_ROW_BASE + slot as u32, { let mut row = row_rect(slot); row.y += top; row }, radii::LAUNCHER_ROW, CursorKind::Hand);
        }
        Ok(())
    }
}

fn post(f: impl FnOnce() + Send + 'static) {
    let _ = AppHandle.run_on_main_thread(f);
}

// ---------------------------------------------------------------------------
// Controller (main thread)
// ---------------------------------------------------------------------------

struct Panel {
    field: FieldHost,
    model: RefCell<Model>,
    open: bool,
    prev_foreground: isize,
}

thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
}

pub fn is_open() -> bool {
    PANEL.with(|p| p.borrow().as_ref().is_some_and(|p| p.open))
}

/// Hotkey: opens, or closes when already open (focus goes back).
pub fn toggle() {
    if is_open() {
        close(true);
    } else {
        open();
    }
}

/// Opens the panel on the monitor of the active window and gives the search field focus.
pub fn open() {
    if is_open() {
        return;
    }
    let fg = unsafe { GetForegroundWindow() };
    let Some(mon) = crate::edit_mode::target_monitor() else { return };
    crate::island::show_tab(crate::ui::panel::PanelId::Search, &mon);
    start(fg);
}

pub(crate) fn start(fg: HWND) {
    if is_open() { return; }
    let Some((origin, dpi)) = crate::island::tab_origin() else { return };
    let theme = Theme::from_config(&config::current_payload().config);
    let owner = HWND(crate::island::hwnd() as *mut c_void);
    let Some(field) = FieldHost::create(owner, &theme, dpi, PLACEHOLDER, MAX_QUERY_CHARS,
        on_key, query_changed, close_if_inactive) else {
        crate::island::close_tab();
        return;
    };
    let mut model = Model {
        theme, index: launcher::snapshot(), results: Vec::new(), query: String::new(),
        selected: 0, top: 0, failed: None, launching: false, extra: Vec::new(),
    };
    model.refilter(None);
    let field_rect = field_rect();
    field.place(origin, dpi, Rect::new(field_rect.x, field_rect.y + crate::island::TAB_HEADER,
        field_rect.width, field_rect.height));
    let focused = field.shared.focus();
    if !focused {
        crate::island::close_tab();
        return;
    }
    PANEL.with(|slot| *slot.borrow_mut() = Some(Panel {
        field, model: RefCell::new(model), open: true, prev_foreground: fg.0 as isize,
    }));
    refresh();
    launcher::reindex_if_stale();
}

fn on_key(key: KeyAction) {
    match key {
        KeyAction::Move(delta) => move_by(delta),
        KeyAction::Launch => {
            let selected = PANEL.with(|p| p.borrow().as_ref().map(|p| p.model.borrow().selected));
            if let Some(selected) = selected { activate(selected); }
        }
        KeyAction::Close => close(true),
        _ => {}
    }
}

/// Hides the panel. With `restore_focus`, the window that was active before gets focus back.
pub fn close(restore_focus: bool) {
    if stop(restore_focus) {
        crate::island::close_tab();
    }
}

pub(crate) fn stop(restore_focus: bool) -> bool {
    let Some(panel) = PANEL.with(|p| p.borrow_mut().take()) else { return false };
    let prev = HWND(panel.prev_foreground as *mut c_void);
    unsafe {
        if restore_focus && !prev.0.is_null() && IsWindow(prev).as_bool()
            && IsWindowVisible(prev).as_bool() && !IsIconic(prev).as_bool()
        {
            let _ = SetForegroundWindow(prev);
        }
    }
    drop(panel);
    true
}

/// The field lost activation: close unless it already has it back (reopened meanwhile).
fn close_if_inactive() {
    let still_active = PANEL.with(|p| {
        p.borrow()
            .as_ref()
            .is_some_and(|p| unsafe { GetForegroundWindow() } == p.field.shared.host.get())
    });
    if !still_active {
        close(false);
    }
}

/// Resizes to the row count and repaints (main thread, outside any model borrow).
fn refresh() {
    crate::island::redraw_tab();
}

pub(crate) fn paint(p: &Painter<'_>, hits: &mut HitMap) -> Result<()> {
    PANEL.with(|slot| {
        let slot = slot.borrow();
        if let Some(panel) = slot.as_ref() {
            panel.model.borrow().paint(p, hits)
        } else {
            Ok(())
        }
    })
}

pub(crate) fn pointer(event: PointerEvent) {
    let id = match event {
        PointerEvent::HoverEnter { id, .. } | PointerEvent::HoverMove { id, .. }
        | PointerEvent::Click { id, .. } => id,
        _ => return,
    };
    let Some(slot) = id.checked_sub(HIT_ROW_BASE).map(|slot| slot as usize) else { return };
    let mut pos = None;
    with_model(|m| {
        let index = m.top + slot;
        if index < m.len() {
            if m.selected != index { m.selected = index; }
            pos = Some(index);
        }
    });
    if let Some(pos) = pos {
        if matches!(event, PointerEvent::Click { .. }) { post(move || activate(pos)); }
        else { refresh(); }
    }
}

pub(crate) fn wheel(delta: i32) {
    with_model(|m| m.top = scroll_top(m.top, m.len(), delta));
    refresh();
}

fn with_model(f: impl FnOnce(&mut Model)) {
    PANEL.with(|p| {
        if let Some(panel) = p.borrow().as_ref().filter(|p| p.open) {
            f(&mut panel.model.borrow_mut());
        }
    });
}

fn query_changed() {
    let text = PANEL.with(|p| p.borrow().as_ref().filter(|p| p.open).map(|p| p.field.shared.text()));
    let Some(text) = text else {
        return;
    };
    with_model(|m| {
        m.query = text.chars().take(MAX_QUERY_CHARS).collect();
        m.failed = None;
        m.refilter(None);
    });
    refresh();
}

fn move_by(delta: i32) {
    with_model(|m| {
        (m.selected, m.top) = move_selection(m.selected, m.top, m.len(), delta);
    });
    refresh();
}

/// Launches the result at `pos` (Enter or click). The entry comes from the index only.
fn activate(pos: usize) {
    let extra = PANEL.with(|slot| {
        let slot = slot.borrow();
        let model = slot.as_ref()?.model.borrow();
        let (name, extra) = model.extra.get(pos.checked_sub(model.results.len())?)?;
        Some((name.clone(), *extra, model.query.clone()))
    });
    if let Some((name, extra, query)) = extra {
        let success = match extra {
            Extra::Calculator => return,
            Extra::MarginSettings => {
                close(false);
                crate::settings::request_open();
                return;
            }
            Extra::Settings(index) => launcher::open_settings_page(index),
            Extra::Web => launcher::search_web(&query),
        };
        launch_finished(success, name);
        return;
    }
    let mut target = None;
    with_model(|m| {
        if m.launching {
            return;
        }
        if let Some(e) = m.entry(pos) {
            m.launching = true;
            target = Some(e);
        }
    });
    let Some(entry) = target else {
        return;
    };
    let name = entry.name.clone();
    launcher::open(entry, move |opened| {
        post(move || match opened {
            launcher::Opened::Running(hwnd) => {
                // Close first so the panel's field does not take the foreground back.
                close(false);
                if !crate::dock::focus_window(hwnd) {
                    logger::warn("launcher: Windows refused to bring the running app forward");
                }
            }
            launcher::Opened::Launched(ok) => launch_finished(ok, name),
        })
    });
}

fn launch_finished(ok: bool, name: String) {
    if ok {
        close(false);
        return;
    }
    with_model(|m| {
        m.launching = false;
        m.failed = Some(name);
    });
    refresh();
}

/// A new index was published (indexer thread posts this).
pub fn index_updated() {
    with_model(|m| {
        m.set_index(launcher::snapshot());
    });
    refresh();
}

/// Theme changes from config (main thread).
pub fn apply_config(payload: &config::ConfigPayload) {
    let theme = Theme::from_config(&payload.config);
    PANEL.with(|p| {
        let guard = p.borrow();
        let Some(panel) = guard.as_ref() else {
            return;
        };
        panel.model.borrow_mut().theme = theme;
        panel.field.shared.set_theme(&theme);

    });
}

/// Exit cleanup.
pub fn destroy() {
    launcher::set_esc_hotkey(false);
    let panel = PANEL.with(|p| p.borrow_mut().take());
    drop(panel);
}

// ---------------------------------------------------------------------------
// Search field popup
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use crate::ui::edit_host::decide_key;
    use crate::ui::notes_card::next_composing;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_RETURN, VK_ESCAPE, VK_DOWN, VK_UP, VK_NEXT, VK_PRIOR};
    use windows::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WM_CHAR};
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION};

    #[test]
    fn keys_move_launch_close_and_respect_ime_composition() {
        let down = |vk: u16, ctrl: bool| decide_key(WM_KEYDOWN, vk as usize, false, ctrl, false);
        assert_eq!(down(VK_DOWN.0, false), KeyAction::Move(1));
        assert_eq!(down(VK_UP.0, false), KeyAction::Move(-1));
        assert_eq!(down(VK_NEXT.0, false), KeyAction::Move(8));
        assert_eq!(down(VK_PRIOR.0, false), KeyAction::Move(-8));
        assert_eq!(down(b'J' as u16, true), KeyAction::Move(1));
        assert_eq!(down(b'N' as u16, true), KeyAction::Move(1));
        assert_eq!(down(b'K' as u16, true), KeyAction::Move(-1));
        assert_eq!(down(b'P' as u16, true), KeyAction::Move(-1));
        // Plain letters are typed.
        assert_eq!(down(b'J' as u16, false), KeyAction::Pass);
        assert_eq!(down(VK_RETURN.0, false), KeyAction::Launch);
        assert_eq!(down(VK_ESCAPE.0, false), KeyAction::Close);
        // While an IME composes, Enter commits the composition instead of launching.
        assert_eq!(decide_key(WM_KEYDOWN, VK_RETURN.0 as usize, true, false, false), KeyAction::Pass);
        assert_eq!(decide_key(WM_KEYDOWN, VK_ESCAPE.0 as usize, true, false, false), KeyAction::Pass);
        assert_eq!(decide_key(WM_KEYDOWN, VK_DOWN.0 as usize, true, false, false), KeyAction::Pass);
        // The IME's own key code during composition (VK_PROCESSKEY) is never Enter.
        assert_eq!(decide_key(WM_KEYDOWN, 0xE5, false, false, false), KeyAction::Pass);
        assert_eq!(decide_key(WM_KEYDOWN, VK_RETURN.0 as usize, false, false, true), KeyAction::Pass);
        for ch in [0x0D, 0x0A, 0x0B, 0x0E, 0x10, 0x1B] {
            assert_eq!(decide_key(WM_CHAR, ch, false, false, false), KeyAction::Swallow);
        }
        assert_eq!(decide_key(WM_CHAR, 'ệ' as usize, false, false, false), KeyAction::Pass);
        // Composition tracking (shared with Notes).
        let mut composing = next_composing(WM_IME_STARTCOMPOSITION, false);
        assert!(composing);
        assert_eq!(decide_key(WM_KEYDOWN, VK_RETURN.0 as usize, composing, false, false), KeyAction::Pass);
        composing = next_composing(WM_IME_ENDCOMPOSITION, composing);
        assert_eq!(decide_key(WM_KEYDOWN, VK_RETURN.0 as usize, composing, false, false), KeyAction::Launch);
    }

    #[test]
    fn selection_clamps_scrolls_and_panel_geometry_matches_the_design() {
        assert_eq!(move_selection(0, 0, 0, 1), (0, 0));
        assert_eq!(move_selection(0, 0, 20, -1), (0, 0));
        assert_eq!(move_selection(7, 0, 20, 1), (8, 1));
        assert_eq!(move_selection(19, 12, 20, 1), (19, 12));
        assert_eq!(move_selection(1, 1, 20, -1), (0, 0));
        assert_eq!(move_selection(0, 0, 20, 8), (8, 1));
        assert_eq!(move_selection(5, 0, 3, 0), (2, 0));
        assert_eq!(scroll_top(0, 20, -120), 3);
        assert_eq!(scroll_top(10, 20, -240), 12);
        assert_eq!(scroll_top(2, 20, 120), 0);
        assert_eq!(scroll_top(0, 5, -120), 0);

        assert_eq!(panel_height(0, false), 48.0 + 1.0 + 12.0 + 40.0);
        assert_eq!(panel_height(8, false), 48.0 + 1.0 + 12.0 + 320.0);
        assert_eq!(panel_height(30, true), panel_height(8, false) + 32.0);
        assert_eq!(row_rect(0), Rect::new(6.0, 55.0, 528.0, 40.0));
        assert_eq!(row_rect(7).bottom(), panel_height(8, false) - 6.0);
        let f = field_rect();
        assert!(f.x > SEARCH_PAD_X + SEARCH_ICON && f.right() == PANEL_W - SEARCH_PAD_X);
        // 1920x1080 at 100%: 540 wide, centred, top at 22%.
        let b = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert_eq!(panel_origin(b, 96), POINT { x: 690, y: 238 });
        // Second monitor at 125%: 675px wide.
        let b2 = RECT { left: 1920, top: -200, right: 1920 + 2560, bottom: 1240 };
        assert_eq!(panel_origin(b2, 120), POINT { x: 1920 + (2560 - 675) / 2, y: -200 + 317 });
    }

    #[test]
    fn glass_fill_is_raised_for_the_launcher_only() {
        let dg = Palette::new(ColorMode::Dark, Material::Glass);
        assert_eq!(launcher_fill(&dg).a, 0.92);
        assert_eq!((launcher_fill(&dg).r, dg.surface.a), (dg.glass.r, 0.84), "same colour; shared token untouched");
        assert_eq!(launcher_fill(&Palette::new(ColorMode::Light, Material::Glass)).a, 0.94);
        assert_eq!(launcher_fill(&Palette::new(ColorMode::Dark, Material::Solid)).a, 1.0);
    }

    #[test]
    fn model_keeps_the_selected_app_when_the_index_is_republished() {
        use crate::launcher::Target;
        let mk = |names: &[&str]| -> Index {
            Arc::new(
                names
                    .iter()
                    .map(|n| Arc::new(Entry::new(n, Target::Store(format!("Pub.{n}_x!App")))))
                    .collect(),
            )
        };
        let mut m = Model {
            theme: Theme::new(ColorMode::Dark, Material::Glass, 38),
            index: None,
            results: Vec::new(),
            query: "a".into(),
            selected: 0,
            top: 0,
            failed: None,
            launching: false,
            extra: Vec::new(),
        };
        m.refilter(None);
        assert!(m.results.is_empty());
        // "a" matches Settings pages, so the web fallback row is not offered.
        assert!(!m.extra.is_empty() && m.extra.iter().all(|(_, extra)| matches!(extra, Extra::Settings(_))));
        m.set_index(Some(mk(&["Alpha", "Beta", "Gamma"])));
        assert_eq!(m.selected, 0);
        // Rank order is not the point of this test: select Gamma wherever it sits.
        m.selected = (0..m.len()).find(|&row| m.entry(row).is_some_and(|e| e.name == "Gamma")).unwrap();
        m.set_index(Some(mk(&["Aardvark", "Alpha", "Beta", "Gamma"])));
        assert_eq!(m.entry(m.selected).unwrap().name, "Gamma");
        // An app that disappeared falls back to the first row.
        m.set_index(Some(mk(&["Alpha", "Beta"])));
        assert_eq!(m.selected, 0);
        m.query = "zzz".into();
        m.refilter(None);
        assert_eq!((m.results.len(), m.selected), (0, 0));
        assert!(m.entry(0).is_none());
        m.query = "Margin Settings".into();
        m.refilter(None);
        assert!(m.results.is_empty());
        assert!(matches!(m.extra.as_slice(), [(_, Extra::MarginSettings)]));
    }
}
