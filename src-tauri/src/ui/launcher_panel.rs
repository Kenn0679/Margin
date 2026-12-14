//! App Launcher panel (DESIGN_FROZEN "App launcher"): a 540px floating panel with a search field
//! and up to 8 visible result rows, centred on the monitor of the active window at 22% height.
//!
//! The panel is a never-activate layered window. The search field is a real Win32 `EDIT` in a
//! small borderless topmost popup owned by the panel and placed over the field (the Notes field
//! pattern), so selection, clipboard, UniKey and the Windows IME stay native. Unlike widgets,
//! that popup takes foreground focus as soon as the panel opens; clicking the panel keeps it
//! (the panel never activates). Esc, focus loss or a successful launch closes the panel; Esc
//! hands focus back to the window that had it. The panel is created on first open and then
//! hidden and reused.
//!
//! Re-entrancy: the popup's window procedures and the panel's pointer handler never touch the
//! panel state directly. They post the action through `run_on_main_thread`, so no `RefCell`
//! borrow is held across a Win32 call that could re-enter.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::{Arc, Once};

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, InvalidateRect, SetBkColor, SetTextColor, HBRUSH,
    HDC, HFONT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_UP,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetForegroundWindow,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, IsIconic, IsWindow,
    IsWindowVisible, MoveWindow, RegisterClassExW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, EN_CHANGE, ES_AUTOHSCROLL,
    GWLP_USERDATA, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, WA_INACTIVE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_ACTIVATE, WM_CHAR, WM_COMMAND, WM_CTLCOLOREDIT, WM_ERASEBKGND, WM_KEYDOWN,
    WM_NCDESTROY, WM_SETFOCUS, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use crate::app::AppHandle;
use crate::config;
use crate::launcher::{self, Entry, Index};
use crate::logger;
use crate::monitor;
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{TextOptions, VertAlign};
use crate::ui::notes_card::{colorref, dip_rect_to_screen, make_edit_font, next_composing};
use crate::ui::surface::{shared_graphics, ImageData};
use crate::config::{ColorMode, Material};
use crate::ui::tokens::{radii, spacing, FontWeight, Palette, Theme, TypeStyle};
use crate::ui::window::{
    CursorKind, HitMap, LayeredWindow, PointerEvent, WindowConfig, WindowCtx, WindowHandler,
    WindowMode,
};
use crate::ui::{Point, Rect, Size};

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

/// Rectangle of the visible row slot `slot` (0-based from the top of the list).
pub fn row_rect(slot: usize) -> Rect {
    Rect::new(
        ROW_INSET,
        HEADER_H + 1.0 + LIST_PAD + slot as f32 * ROW_H,
        PANEL_W - ROW_INSET * 2.0,
        ROW_H,
    )
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    Pass,
    Move(i32),
    Launch,
    Close,
    /// `WM_CHAR` echoes of handled keys (Enter, Esc, Ctrl+J/K/N/P) that would beep or insert.
    Swallow,
}

/// What the search field does with a keyboard message. Nothing acts while an IME composes
/// (Windows Vietnamese or CJK IME), so Enter never launches a half-composed query.
pub fn decide_key(msg: u32, wparam: usize, composing: bool, ctrl: bool, alt: bool) -> KeyAction {
    match msg {
        WM_KEYDOWN if composing || alt => KeyAction::Pass,
        WM_KEYDOWN => match wparam {
            k if k == VK_UP.0 as usize => KeyAction::Move(-1),
            k if k == VK_DOWN.0 as usize => KeyAction::Move(1),
            k if k == VK_PRIOR.0 as usize => KeyAction::Move(-(VISIBLE_ROWS as i32)),
            k if k == VK_NEXT.0 as usize => KeyAction::Move(VISIBLE_ROWS as i32),
            k if k == VK_RETURN.0 as usize && !ctrl => KeyAction::Launch,
            k if k == VK_ESCAPE.0 as usize => KeyAction::Close,
            0x4A | 0x4E if ctrl => KeyAction::Move(1),  // Ctrl+J, Ctrl+N
            0x4B | 0x50 if ctrl => KeyAction::Move(-1), // Ctrl+K, Ctrl+P
            _ => KeyAction::Pass,
        },
        // CR, LF (Ctrl+J), VT (Ctrl+K), SO (Ctrl+N), DLE (Ctrl+P), ESC.
        WM_CHAR if matches!(wparam, 0x0D | 0x0A | 0x0B | 0x0E | 0x10 | 0x1B) => KeyAction::Swallow,
        _ => KeyAction::Pass,
    }
}

// ---------------------------------------------------------------------------
// Painting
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

struct Model {
    theme: Theme,
    index: Option<Index>,
    results: Vec<usize>,
    query: String,
    selected: usize,
    top: usize,
    failed: Option<String>,
    launching: bool,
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
            Some(index) => launcher::with_history(|h| launcher::rank(index, &self.query, h)),
            None => Vec::new(),
        };
        let pos = keep_id.and_then(|id| {
            let index = self.index.as_ref()?;
            self.results.iter().position(|&i| index[i].id == id)
        });
        self.selected = pos.unwrap_or(0);
        self.top = keep_visible(self.selected, if pos.is_some() { self.top } else { 0 }, self.results.len());
    }

    fn visible(&self) -> std::ops::Range<usize> {
        self.top..(self.top + VISIBLE_ROWS).min(self.results.len())
    }

    fn size(&self) -> Size {
        Size::new(PANEL_W, panel_height(self.visible().len(), self.failed.is_some()))
    }

    fn paint(&self, p: &Painter<'_>, hits: &mut HitMap) -> Result<()> {
        let entries: Vec<Arc<Entry>> = self.visible().filter_map(|pos| self.entry(pos)).collect();
        let rows: Vec<RowView<'_>> = entries
            .iter()
            .map(|e| RowView {
                name: &e.name,
                tag: e.target.tag(),
                icon: e.icon.as_deref(),
            })
            .collect();
        let view = PanelView {
            query: "",
            rows: &rows,
            selected_slot: self.selected.checked_sub(self.top).filter(|s| *s < rows.len()),
            state: if self.index.is_some() { NO_MATCH } else { INDEXING },
            failed: self.failed.as_deref(),
        };
        paint_launcher_panel(p, &self.theme, &view)?;
        hits.push_rounded(HIT_PANEL, Rect::from_size(PANEL_W, view.height()), radii::LAUNCHER, CursorKind::Arrow);
        for slot in 0..rows.len() {
            hits.push_rounded(HIT_ROW_BASE + slot as u32, row_rect(slot), radii::LAUNCHER_ROW, CursorKind::Hand);
        }
        Ok(())
    }
}

struct PanelHandler {
    model: Rc<RefCell<Model>>,
}

impl WindowHandler for PanelHandler {
    fn paint(&mut self, painter: &mut Painter<'_>, hits: &mut HitMap, _ctx: &mut WindowCtx<'_>) -> Result<()> {
        self.model.borrow().paint(painter, hits)
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        let slot = match event {
            PointerEvent::HoverEnter { id, .. } | PointerEvent::HoverMove { id, .. } | PointerEvent::Click { id, .. }
                if id >= HIT_ROW_BASE =>
            {
                (id - HIT_ROW_BASE) as usize
            }
            _ => return,
        };
        let pos = {
            let mut m = self.model.borrow_mut();
            let pos = m.top + slot;
            if pos >= m.results.len() {
                return;
            }
            // Pointer hover selects.
            if m.selected != pos {
                m.selected = pos;
                ctx.request_redraw();
            }
            pos
        };
        if matches!(event, PointerEvent::Click { .. }) {
            post(move || activate(pos));
        }
    }

    fn on_wheel(&mut self, delta: i32, _hit: u32, ctx: &mut WindowCtx<'_>) {
        let mut m = self.model.borrow_mut();
        let top = scroll_top(m.top, m.results.len(), delta);
        if top != m.top {
            m.top = top;
            ctx.request_redraw();
        }
    }
}

fn post(f: impl FnOnce() + Send + 'static) {
    let _ = AppHandle.run_on_main_thread(f);
}

// ---------------------------------------------------------------------------
// Controller (main thread)
// ---------------------------------------------------------------------------

struct Panel {
    window: LayeredWindow,
    field: FieldHost,
    model: Rc<RefCell<Model>>,
    origin: POINT,
    dpi: u32,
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

fn create_panel(theme: Theme, dpi: u32) -> Option<Panel> {
    let model = Rc::new(RefCell::new(Model {
        theme,
        index: None,
        results: Vec::new(),
        query: String::new(),
        selected: 0,
        top: 0,
        failed: None,
        launching: false,
    }));
    let size = model.borrow().size();
    let cfg = WindowConfig {
        title: "Margin App Launcher".to_string(),
        mode: WindowMode::Topmost,
        position_px: POINT::default(),
        logical_size: size,
        dpi,
        visible: false,
    };
    let window = LayeredWindow::create(shared_graphics()?, cfg, PanelHandler { model: model.clone() })
        .map_err(|e| logger::error(format!("launcher: panel window failed: {e}")))
        .ok()?;
    let field = FieldHost::create(window.hwnd(), &theme, dpi)?;
    Some(Panel {
        window,
        field,
        model,
        origin: POINT::default(),
        dpi,
        open: false,
        prev_foreground: 0,
    })
}

/// Opens the panel on the monitor of the active window and gives the search field focus.
pub fn open() {
    if is_open() {
        return;
    }
    let fg = unsafe { GetForegroundWindow() };
    let Some(mon) = monitor::monitor_for_window(fg) else {
        return;
    };
    let theme = Theme::from_config(&config::current_payload().config);
    let created = PANEL.with(|p| p.borrow().is_some());
    if !created {
        let Some(panel) = create_panel(theme, mon.dpi) else {
            return;
        };
        PANEL.with(|p| *p.borrow_mut() = Some(panel));
    }
    let focused = PANEL.with(|p| {
        let mut guard = p.borrow_mut();
        let Some(panel) = guard.as_mut() else {
            return false;
        };
        let size = {
            let mut m = panel.model.borrow_mut();
            m.theme = theme;
            m.query.clear();
            m.failed = None;
            m.launching = false;
            m.index = launcher::snapshot();
            m.refilter(None);
            m.size()
        };
        panel.prev_foreground = if fg.0.is_null() { 0 } else { fg.0 as isize };
        panel.origin = panel_origin(mon.bounds, mon.dpi);
        panel.dpi = mon.dpi;
        panel.open = true;
        panel.window.sync_bounds_dip(panel.origin, size, mon.dpi, true);
        panel.window.set_visible(true);
        panel.field.shared.set_theme(&theme);
        panel.field.shared.clear();
        panel.field.place(panel.origin, mon.dpi);
        panel.field.shared.focus()
    });
    if !focused {
        // Typing would go nowhere: do not leave a panel that cannot take keys.
        logger::warn("launcher: Windows refused keyboard focus; closing the panel");
        close(false);
        return;
    }
    launcher::set_esc_hotkey(true);
    launcher::reindex_if_stale();
}

/// Hides the panel. With `restore_focus`, the window that was active before gets focus back.
pub fn close(restore_focus: bool) {
    PANEL.with(|p| {
        let mut guard = p.borrow_mut();
        let Some(panel) = guard.as_mut().filter(|p| p.open) else {
            return;
        };
        panel.open = false;
        launcher::set_esc_hotkey(false);
        let prev = HWND(std::mem::take(&mut panel.prev_foreground) as *mut c_void);
        unsafe {
            if restore_focus
                && !prev.0.is_null()
                && IsWindow(prev).as_bool()
                && IsWindowVisible(prev).as_bool()
                && !IsIconic(prev).as_bool()
            {
                let _ = SetForegroundWindow(prev);
            }
            let _ = ShowWindow(panel.field.shared.host.get(), SW_HIDE);
        }
        panel.window.cancel_hover();
        panel.window.set_visible(false);
    });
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
    PANEL.with(|p| {
        let guard = p.borrow();
        let Some(panel) = guard.as_ref().filter(|p| p.open) else {
            return;
        };
        let size = panel.model.borrow().size();
        panel.window.sync_bounds_dip(panel.origin, size, panel.dpi, true);
    });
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
        (m.selected, m.top) = move_selection(m.selected, m.top, m.results.len(), delta);
    });
    refresh();
}

/// Launches the result at `pos` (Enter or click). The entry comes from the index only.
fn activate(pos: usize) {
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
        if panel.open {
            panel.window.request_redraw();
        }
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

const FIELD_CLASS: PCWSTR = w!("MarginLauncherFieldHost");
const FIELD_SUBCLASS_ID: usize = 6401;
const EM_LIMITTEXT: u32 = 0x00C5;
const EM_SETCUEBANNER: u32 = 0x1501;
static REGISTER_FIELD_CLASS: Once = Once::new();

struct FieldShared {
    host: Cell<HWND>,
    edit: Cell<HWND>,
    composing: Cell<bool>,
    font: Cell<HFONT>,
    brush: Cell<HBRUSH>,
    ink: Cell<COLORREF>,
    fill: Cell<COLORREF>,
    dpi: Cell<u32>,
    line_px: Cell<i32>,
}

impl FieldShared {
    fn text(&self) -> String {
        let edit = self.edit.get();
        unsafe {
            let len = GetWindowTextLengthW(edit).max(0) as usize;
            let mut buf = vec![0u16; len + 1];
            let n = GetWindowTextW(edit, &mut buf).max(0) as usize;
            String::from_utf16_lossy(&buf[..n.min(len)])
        }
    }

    fn clear(&self) {
        self.composing.set(false);
        unsafe {
            let _ = SetWindowTextW(self.edit.get(), w!(""));
        }
    }

    fn set_theme(&self, theme: &Theme) {
        let pal = &theme.palette;
        self.ink.set(colorref(pal.ink));
        // Matches the opaque search band the panel paints.
        self.fill.set(colorref(pal.solid));
        let old = self.brush.replace(unsafe { CreateSolidBrush(self.fill.get()) });
        unsafe {
            if !old.0.is_null() {
                let _ = DeleteObject(old);
            }
            let _ = InvalidateRect(self.host.get(), None, BOOL(1));
            let _ = InvalidateRect(self.edit.get(), None, BOOL(1));
        }
    }

    fn set_dpi(&self, dpi: u32) {
        if self.dpi.replace(dpi) == dpi {
            return;
        }
        let size = TypeStyle::inter(FontWeight::Medium, 15.0, 1.25).size;
        let (font, line) = make_edit_font(self.edit.get(), size, dpi);
        self.line_px.set(line);
        let old = self.font.replace(font);
        if !old.0.is_null() {
            let _ = unsafe { DeleteObject(old) };
        }
    }

    /// Shows the popup on top and gives it foreground focus; false if Windows refused.
    fn focus(&self) -> bool {
        let host = self.host.get();
        unsafe {
            let _ = SetWindowPos(host, HWND_TOPMOST, 0, 0, 0, 0, SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE);
            if !SetForegroundWindow(host).as_bool() && GetForegroundWindow() != host {
                return false;
            }
            let _ = SetFocus(self.edit.get());
        }
        true
    }

    fn release_gdi(&self) {
        unsafe {
            let font = self.font.replace(HFONT::default());
            if !font.0.is_null() {
                let _ = DeleteObject(font);
            }
            let brush = self.brush.replace(HBRUSH::default());
            if !brush.0.is_null() {
                let _ = DeleteObject(brush);
            }
        }
    }
}

struct FieldHost {
    shared: Rc<FieldShared>,
}

impl FieldHost {
    fn create(panel: HWND, theme: &Theme, dpi: u32) -> Option<Self> {
        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;
            REGISTER_FIELD_CLASS.call_once(|| {
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(field_host_proc),
                    hInstance: hinst.into(),
                    lpszClassName: FIELD_CLASS,
                    ..Default::default()
                };
                RegisterClassExW(&wc);
            });
            let shared = Rc::new(FieldShared {
                host: Cell::new(HWND::default()),
                edit: Cell::new(HWND::default()),
                composing: Cell::new(false),
                font: Cell::new(HFONT::default()),
                brush: Cell::new(HBRUSH::default()),
                ink: Cell::new(COLORREF(0)),
                fill: Cell::new(COLORREF(0)),
                dpi: Cell::new(0),
                line_px: Cell::new(20),
            });
            // Owned by the panel (always above it, destroyed with it); a tool window stays out of
            // Alt+Tab and the taskbar.
            let host = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                FIELD_CLASS,
                w!("Margin App Launcher search"),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                1,
                1,
                panel,
                None,
                hinst,
                None,
            )
            .map_err(|e| logger::error(format!("launcher: field popup failed: {e}")))
            .ok()?;
            shared.host.set(host);
            SetWindowLongPtrW(host, GWLP_USERDATA, Rc::into_raw(shared.clone()) as isize);
            let edit = match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                0,
                0,
                1,
                1,
                host,
                None,
                hinst,
                None,
            ) {
                Ok(h) => h,
                Err(e) => {
                    logger::error(format!("launcher: search EDIT failed: {e}"));
                    let _ = DestroyWindow(host);
                    return None;
                }
            };
            shared.edit.set(edit);
            SendMessageW(edit, EM_LIMITTEXT, WPARAM(MAX_QUERY_CHARS), LPARAM(0));
            let cue: Vec<u16> = PLACEHOLDER.encode_utf16().chain(std::iter::once(0)).collect();
            // wParam TRUE: the placeholder stays visible while the field has focus.
            SendMessageW(edit, EM_SETCUEBANNER, WPARAM(1), LPARAM(cue.as_ptr() as isize));
            let _ = SetWindowSubclass(edit, Some(field_edit_proc), FIELD_SUBCLASS_ID, Rc::as_ptr(&shared) as usize);
            shared.set_dpi(dpi);
            shared.set_theme(theme);
            Some(Self { shared })
        }
    }

    /// Moves the popup over the field of a panel at `origin` (screen px) and `dpi`.
    fn place(&self, origin: POINT, dpi: u32) {
        let sh = &self.shared;
        sh.set_dpi(dpi);
        let rect = dip_rect_to_screen(origin.x, origin.y, field_rect(), dpi);
        let w = (rect.right - rect.left).max(1);
        let h = (rect.bottom - rect.top).max(1);
        let line = sh.line_px.get().min(h);
        unsafe {
            let _ = MoveWindow(sh.edit.get(), 0, (h - line) / 2, w, line, BOOL(1));
            let _ = MoveWindow(sh.host.get(), rect.left, rect.top, w, h, BOOL(1));
        }
    }
}

impl Drop for FieldHost {
    fn drop(&mut self) {
        let host = self.shared.host.get();
        unsafe {
            if IsWindow(host).as_bool() {
                let _ = DestroyWindow(host);
            }
        }
    }
}

unsafe extern "system" fn field_host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const FieldShared;
    let Some(sh) = ptr.as_ref() else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match msg {
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                sh.composing.set(false);
                post(close_if_inactive);
            } else {
                let _ = SetFocus(sh.edit.get());
            }
            return LRESULT(0);
        }
        WM_SETFOCUS => {
            let _ = SetFocus(sh.edit.get());
            return LRESULT(0);
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut c_void);
            SetTextColor(hdc, sh.ink.get());
            SetBkColor(hdc, sh.fill.get());
            return LRESULT(sh.brush.get().0 as isize);
        }
        WM_ERASEBKGND => {
            let mut rc = RECT::default();
            if GetClientRect(hwnd, &mut rc).is_ok() {
                FillRect(HDC(wparam.0 as *mut c_void), &rc, sh.brush.get());
            }
            return LRESULT(1);
        }
        WM_COMMAND => {
            if ((wparam.0 >> 16) & 0xFFFF) as u32 == EN_CHANGE && lparam.0 == sh.edit.get().0 as isize {
                post(query_changed);
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const FieldShared;
            if !ptr.is_null() {
                let owned = Rc::from_raw(ptr);
                owned.release_gdi();
                drop(owned);
            }
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

unsafe extern "system" fn field_edit_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    dwrefdata: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(field_edit_proc), uidsubclass);
        return DefSubclassProc(hwnd, msg, wparam, lparam);
    }
    let Some(sh) = (dwrefdata as *const FieldShared).as_ref() else {
        return DefSubclassProc(hwnd, msg, wparam, lparam);
    };
    sh.composing.set(next_composing(msg, sh.composing.get()));
    let (ctrl, alt) = if msg == WM_KEYDOWN { (key_down(VK_CONTROL), key_down(VK_MENU)) } else { (false, false) };
    match decide_key(msg, wparam.0, sh.composing.get(), ctrl, alt) {
        KeyAction::Pass => DefSubclassProc(hwnd, msg, wparam, lparam),
        KeyAction::Swallow => LRESULT(0),
        KeyAction::Move(d) => {
            post(move || move_by(d));
            LRESULT(0)
        }
        KeyAction::Launch => {
            post(|| {
                let pos = PANEL.with(|p| p.borrow().as_ref().map(|p| p.model.borrow().selected));
                if let Some(pos) = pos {
                    activate(pos);
                }
            });
            LRESULT(0)
        }
        KeyAction::Close => {
            post(|| close(true));
            LRESULT(0)
        }
    }
}

#[cfg(test)]
mod tests {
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
            query: String::new(),
            selected: 0,
            top: 0,
            failed: None,
            launching: false,
        };
        m.refilter(None);
        assert!(m.results.is_empty());
        assert_eq!(m.size().height, panel_height(0, false));
        m.set_index(Some(mk(&["Alpha", "Beta", "Gamma"])));
        assert_eq!(m.selected, 0);
        m.selected = 2;
        m.set_index(Some(mk(&["Aardvark", "Alpha", "Beta", "Gamma"])));
        assert_eq!(m.entry(m.selected).unwrap().name, "Gamma");
        // An app that disappeared falls back to the first row.
        m.set_index(Some(mk(&["Alpha", "Beta"])));
        assert_eq!(m.selected, 0);
        m.query = "zzz".into();
        m.refilter(None);
        assert_eq!((m.results.len(), m.selected), (0, 0));
        assert!(m.entry(0).is_none());
    }
}
