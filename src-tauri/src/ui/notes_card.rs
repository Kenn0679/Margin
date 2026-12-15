//! Native Notes checklist card (Direct2D) and its "Add a task…" field.
//!
//! The field is a real Win32 `EDIT` control so selection, clipboard, UniKey and the Windows IME
//! stay native. Windows does not draw child controls inside a per-pixel `UpdateLayeredWindow`
//! window, so the `EDIT` lives in a small borderless popup owned by the card and placed exactly
//! over the field the card draws (fill, 1px border, focus ring and placeholder are card pixels).
//! The popup is the only Margin surface that takes keyboard focus; the card itself never activates.
//!
//! Re-entrancy: the popup's window procedures only touch `Cell`s in [`FieldShared`] and signal the
//! card with a one-shot timer ([`NOTES_FIELD_TIMER_ID`]), so no `RefCell` borrow or lock is ever
//! held across a Win32 call that could re-enter the card.

use std::cell::Cell;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::ffi::c_void;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::Once;

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, FillRect, GetDC, GetTextMetricsW, InvalidateRect,
    ReleaseDC, SelectObject, SetBkColor, SetTextColor, HBRUSH, HDC, HFONT, TEXTMETRICW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_RETURN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsIconic, IsWindow,
    IsWindowVisible, MoveWindow, RegisterClassExW, SendMessageW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, EN_CHANGE,
    GWLP_USERDATA, GW_HWNDPREV, GW_OWNER, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, USER_TIMER_MINIMUM, WA_INACTIVE,
    WM_ACTIVATE, WM_CHAR, WM_COMMAND, WM_CTLCOLOREDIT, WM_ERASEBKGND,
    WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_MOUSEACTIVATE, WM_NCDESTROY,
    WM_SETFOCUS, WM_SETFONT, WNDCLASSEXW, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::logger;
use crate::notes::{sanitize_note_text, NotesPayload, MAX_NOTES_ITEMS, MAX_NOTE_TEXT_CHARS};
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{TextOptions, VertAlign};
use crate::ui::tokens::{radii, spacing, with_alpha, FontWeight, Theme, TypeStyle};
use crate::ui::widgets::{paint_widget_header, CARD_RADIUS, CONTENT_LEFT, CONTENT_TOP};
use crate::ui::window::{CursorKind, HitMap};
use crate::ui::{Point, Rect, Size};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

// ---------------------------------------------------------------------------
// Metrics (DESIGN_FROZEN "Notes" bullet; matching the former web card)
// ---------------------------------------------------------------------------

pub const NOTES_VISIBLE_ROWS: usize = 6;
pub const NOTES_ROW_H: f32 = spacing::NOTES_ROW_H; // 28px
const CHECKBOX: f32 = spacing::NOTES_CHECKBOX_SIZE; // 16px
const HEAD_H: f32 = 16.0;
const SECTION_GAP: f32 = 10.0;
/// 1px border + 7px padding + 13px * 1.3 line + 7px padding + 1px border.
pub const NOTES_FIELD_H: f32 = 33.0;
const FIELD_PAD_X: f32 = 10.0;
const HINT_GAP: f32 = 6.0;
const HINT_H: f32 = 15.0;
/// 6px padding + 17px title + 2px gap + two 12px * 1.3 detail lines + 6px padding.
const UNAVAILABLE_H: f32 = 63.0;
const REMOVE_BTN: f32 = 22.0;
const REMOVE_ICON: f32 = 12.0;
const ROW_PAD_X: f32 = 2.0;
const ROW_GAP: f32 = 8.0;
const WHEEL_ROWS_PER_NOTCH: f32 = 3.0;

pub const HIT_NOTES_FIELD: u32 = 30;
const HIT_NOTES_TOGGLE_BASE: u32 = 1000;
const HIT_NOTES_REMOVE_BASE: u32 = 2000;

/// One-shot card timer the field popup arms to tell the card its focus, emptiness or hint changed.
pub const NOTES_FIELD_TIMER_ID: usize = 6305;

const FIELD_CLASS: PCWSTR = w!("MarginNotesFieldHost");
const FIELD_FONT_FACE: PCWSTR = w!("Segoe UI");
const EM_SETSEL: u32 = 0x00B1;
const EM_LIMITTEXT: u32 = 0x00C5;
const EM_SETMARGINS: u32 = 0x00D3;
const EC_LEFTRIGHTMARGIN: usize = 0x0003;
const FIELD_SUBCLASS_ID: usize = 6306;

static REGISTER_FIELD_CLASS: Once = Once::new();

// ---------------------------------------------------------------------------
// Pure helpers (ported from the former src/modules/notes.ts)
// ---------------------------------------------------------------------------

/// Open-count text at the right of the label: the count, or an em dash when unavailable.
pub fn format_notes_open_count(payload: &NotesPayload) -> String {
    if !payload.available {
        return "—".to_string();
    }
    payload.open_count.to_string()
}

#[cfg(test)]
pub fn count_open_notes(payload: &NotesPayload) -> usize {
    payload.items.iter().filter(|item| !item.done).count()
}

pub fn is_notes_at_limit(payload: &NotesPayload) -> bool {
    payload.available && payload.items.len() >= payload.max_items
}

pub fn notes_field_placeholder(payload: &NotesPayload) -> String {
    if !payload.available {
        "Notes unavailable".to_string()
    } else if is_notes_at_limit(payload) {
        format!("Limit reached ({})", payload.max_items)
    } else {
        "Add a task…".to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotesHint {
    LimitReached,
    SaveFailed,
}

impl NotesHint {
    /// Maps a `crate::notes::add_item` error code to the hint shown under the field.
    pub fn from_error_code(code: &str) -> Option<Self> {
        match code {
            "limit_reached" => Some(Self::LimitReached),
            "write_failed" => Some(Self::SaveFailed),
            _ => None,
        }
    }

    pub fn text(self) -> String {
        match self {
            Self::LimitReached => format!("Limit reached ({MAX_NOTES_ITEMS})"),
            Self::SaveFailed => "Could not save notes".to_string(),
        }
    }
}

pub fn visible_row_count(item_count: usize) -> usize {
    item_count.min(NOTES_VISIBLE_ROWS)
}

/// List viewport height of the automatic-height card (up to six rows).
fn auto_view_h(item_count: usize) -> f32 {
    visible_row_count(item_count) as f32 * NOTES_ROW_H
}

#[cfg(test)]
pub fn max_scroll(item_count: usize) -> f32 {
    max_scroll_in(item_count, auto_view_h(item_count))
}

/// Scroll limit for a list viewport `view_h` px tall (a resized card shows more or fewer rows).
pub fn max_scroll_in(item_count: usize, view_h: f32) -> f32 {
    (item_count as f32 * NOTES_ROW_H - view_h).max(0.0)
}

#[cfg(test)]
pub fn clamp_scroll(offset: f32, item_count: usize) -> f32 {
    clamp_scroll_in(offset, item_count, auto_view_h(item_count))
}

pub fn clamp_scroll_in(offset: f32, item_count: usize, view_h: f32) -> f32 {
    if offset.is_finite() {
        offset.clamp(0.0, max_scroll_in(item_count, view_h))
    } else {
        0.0
    }
}

#[cfg(test)]
/// Wheel scrolling: three rows per 120-unit notch, positive delta scrolls towards the top.
pub fn scroll_after_wheel(offset: f32, delta: i32, item_count: usize) -> f32 {
    scroll_after_wheel_in(offset, delta, item_count, auto_view_h(item_count))
}

pub fn scroll_after_wheel_in(offset: f32, delta: i32, item_count: usize, view_h: f32) -> f32 {
    let step = delta as f32 / 120.0 * WHEEL_ROWS_PER_NOTCH * NOTES_ROW_H;
    clamp_scroll_in(offset - step, item_count, view_h)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotesHit {
    Field,
    Toggle(usize),
    Remove(usize),
}

pub fn decode_notes_hit(id: u32) -> Option<NotesHit> {
    let max = MAX_NOTES_ITEMS as u32;
    match id {
        HIT_NOTES_FIELD => Some(NotesHit::Field),
        _ if (HIT_NOTES_TOGGLE_BASE..HIT_NOTES_TOGGLE_BASE + max).contains(&id) => {
            Some(NotesHit::Toggle((id - HIT_NOTES_TOGGLE_BASE) as usize))
        }
        _ if (HIT_NOTES_REMOVE_BASE..HIT_NOTES_REMOVE_BASE + max).contains(&id) => {
            Some(NotesHit::Remove((id - HIT_NOTES_REMOVE_BASE) as usize))
        }
        _ => None,
    }
}

/// What the field does with a keyboard message. Enter and Esc act only outside IME composition
/// (Vietnamese Telex IME, CJK IMEs) so half-composed text is never submitted or thrown away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKeyAction {
    Pass,
    Submit,
    Cancel,
    /// `WM_CHAR` for Enter / Ctrl+Enter / Esc: a single-line `EDIT` would only beep.
    Swallow,
}

pub fn decide_field_key(
    msg: u32,
    wparam: usize,
    composing: bool,
    modifier_down: bool,
) -> FieldKeyAction {
    match msg {
        WM_KEYDOWN if wparam == VK_RETURN.0 as usize => {
            if composing || modifier_down {
                FieldKeyAction::Pass
            } else {
                FieldKeyAction::Submit
            }
        }
        WM_KEYDOWN if wparam == VK_ESCAPE.0 as usize => {
            if composing {
                FieldKeyAction::Pass
            } else {
                FieldKeyAction::Cancel
            }
        }
        WM_CHAR if matches!(wparam, 0x0D | 0x0A | 0x1B) => FieldKeyAction::Swallow,
        _ => FieldKeyAction::Pass,
    }
}

/// Tracks IME composition from `WM_IME_STARTCOMPOSITION` / `WM_IME_ENDCOMPOSITION`.
pub fn next_composing(msg: u32, composing: bool) -> bool {
    match msg {
        WM_IME_STARTCOMPOSITION => true,
        WM_IME_ENDCOMPOSITION => false,
        _ => composing,
    }
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NotesCardLayout {
    pub card: Rect,
    pub label: Rect,
    pub count: Rect,
    pub unavailable: Option<Rect>,
    pub list: Option<Rect>,
    pub field: Rect,
    pub hint: Option<Rect>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NotesRowLayout {
    pub row: Rect,
    pub check: Rect,
    pub text: Rect,
    pub remove: Rect,
}

#[cfg(test)]
pub fn layout_notes_card(origin: Point, payload: &NotesPayload, has_hint: bool) -> NotesCardLayout {
    layout_notes_card_in(origin, payload, has_hint, None)
}

/// Card layout; `size` is the card's free size from Edit Widgets mode (`None`: 320px wide and as
/// tall as up to six rows need). A sized card keeps the field at the bottom and gives the list the
/// rest of the height.
pub fn layout_notes_card_in(
    origin: Point,
    payload: &NotesPayload,
    has_hint: bool,
    size: Option<Size>,
) -> NotesCardLayout {
    let card_w = size.map_or(crate::widgets::NOTES_LOGICAL_WIDTH as f32, |s| s.width);
    let content_w = card_w - CONTENT_LEFT * 2.0;
    let count_w = 78.0;
    let x = origin.x + CONTENT_LEFT;
    let mut y = origin.y + CONTENT_TOP;
    let label = Rect::new(x, y, content_w - count_w, HEAD_H);
    let count = Rect::new(x + content_w - count_w, y, count_w, HEAD_H);
    y += HEAD_H + SECTION_GAP;

    let hint_h = if has_hint { HINT_GAP + HINT_H } else { 0.0 };
    // Sized card: where the field starts so that it (and the hint) end at the bottom padding.
    let field_y = size.map(|s| origin.y + s.height - CONTENT_TOP - hint_h - NOTES_FIELD_H);

    let mut unavailable = None;
    let mut list = None;
    if !payload.available {
        unavailable = Some(Rect::new(x, y, content_w, UNAVAILABLE_H));
        y += UNAVAILABLE_H + SECTION_GAP;
    } else if !payload.items.is_empty() {
        let h = match field_y {
            Some(fy) => (fy - SECTION_GAP - y).clamp(NOTES_ROW_H, NOTES_ROW_H * NOTES_VISIBLE_ROWS as f32),
            None => auto_view_h(payload.items.len()),
        };
        list = Some(Rect::new(x, y, content_w, h));
        y += h + SECTION_GAP;
    }
    if let Some(fy) = field_y {
        y = y.max(fy);
    }

    let field = Rect::new(x, y, content_w, NOTES_FIELD_H);
    y += NOTES_FIELD_H;
    let hint = has_hint.then(|| {
        let r = Rect::new(x, y + HINT_GAP, content_w, HINT_H);
        y = r.bottom();
        r
    });

    let auto_h = y + CONTENT_TOP - origin.y;
    NotesCardLayout {
        card: Rect::new(
            origin.x,
            origin.y,
            card_w,
            size.map_or(auto_h, |s| s.height.max(auto_h)),
        ),
        label,
        count,
        unavailable,
        list,
        field,
        hint,
    }
}

#[cfg(test)]
pub fn notes_card_height(payload: &NotesPayload, has_hint: bool) -> f32 {
    layout_notes_card(Point::default(), payload, has_hint)
        .card
        .height
}

pub fn notes_row_layout(list: Rect, index: usize, scroll: f32) -> NotesRowLayout {
    let y = list.y + index as f32 * NOTES_ROW_H - scroll;
    let row = Rect::new(list.x, y, list.width, NOTES_ROW_H);
    let check = Rect::new(
        row.x + ROW_PAD_X,
        y + (NOTES_ROW_H - CHECKBOX) * 0.5,
        CHECKBOX,
        CHECKBOX,
    );
    let remove = Rect::new(
        row.right() - ROW_PAD_X - REMOVE_BTN,
        y + (NOTES_ROW_H - REMOVE_BTN) * 0.5,
        REMOVE_BTN,
        REMOVE_BTN,
    );
    let text_x = check.right() + ROW_GAP;
    let text = Rect::new(
        text_x,
        y,
        (remove.x - ROW_GAP - text_x).max(0.0),
        NOTES_ROW_H,
    );
    NotesRowLayout {
        row,
        check,
        text,
        remove,
    }
}

#[cfg(test)]
/// Indices of rows at least partly inside the list viewport at `scroll`.
pub fn visible_row_range(item_count: usize, scroll: f32) -> std::ops::Range<usize> {
    visible_row_range_in(item_count, scroll, auto_view_h(item_count))
}

pub fn visible_row_range_in(item_count: usize, scroll: f32, view_h: f32) -> std::ops::Range<usize> {
    let scroll = clamp_scroll_in(scroll, item_count, view_h);
    let first = (scroll / NOTES_ROW_H).floor() as usize;
    let last = ((scroll + view_h) / NOTES_ROW_H).ceil() as usize;
    first.min(item_count)..last.min(item_count)
}

/// The `EDIT` popup's rectangle inside the field: past the 1px border and 10px padding, which also
/// keeps it clear of the 10px rounded corners, and 1px inside the top and bottom border.
pub fn field_edit_rect(field: Rect) -> Rect {
    field.inset(
        spacing::BORDER_WIDTH + FIELD_PAD_X,
        spacing::BORDER_WIDTH * 2.0,
    )
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.right().min(b.right());
    let y1 = a.bottom().min(b.bottom());
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

// ---------------------------------------------------------------------------
// Painting and hit regions (used by the live card and the off-screen gallery)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct NotesCardView<'a> {
    pub payload: &'a NotesPayload,
    pub scroll: f32,
    pub hovered: Option<NotesHit>,
    pub field_focused: bool,
    pub field_empty: bool,
    pub hint: Option<NotesHint>,
    /// Free size from Edit Widgets mode; `None` is the automatic height.
    pub size: Option<Size>,
}

fn disabled(c: D2D1_COLOR_F) -> D2D1_COLOR_F {
    with_alpha(c, c.a * 0.45)
}

pub fn paint_notes_card(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    view: &NotesCardView<'_>,
) -> Result<Size> {
    paint_notes_content(painter, theme, origin, view, true)
}

pub(crate) fn paint_notes_content(
    painter: &Painter<'_>,
    theme: &Theme,
    origin: Point,
    view: &NotesCardView<'_>,
    framed: bool,
) -> Result<Size> {
    let pal = &theme.palette;
    let payload = view.payload;
    let layout = layout_notes_card_in(origin, payload, view.hint.is_some(), view.size);

    if framed {
        painter.fill_and_stroke_rounded_rect(layout.card, CARD_RADIUS, pal.surface(), pal.line)?;
    }

    let header = Rect::new(layout.label.x, layout.label.y, layout.label.width + layout.count.width, layout.label.height);
    let status = if payload.available { format!("{} OPEN", format_notes_open_count(payload)) } else { "UNAVAILABLE".to_owned() };
    paint_widget_header(painter, theme, header, "NOTES", &status)?;

    if let Some(r) = layout.unavailable {
        painter.draw_text(
            "Notes unavailable",
            Rect::new(r.x, r.y + 6.0, r.width, 17.0),
            TypeStyle::inter(FontWeight::Medium, 13.0, 1.3),
            pal.ink,
            TextOptions::single_line(),
        )?;
        painter.draw_text(
            "notes.json could not be read and was kept untouched",
            Rect::new(r.x, r.y + 25.0, r.width, 32.0),
            TypeStyle::inter(FontWeight::Regular, 12.0, 1.3),
            pal.text_muted,
            TextOptions {
                wrap: true,
                ..TextOptions::default()
            },
        )?;
    }

    if let Some(list) = layout.list {
        let scroll = clamp_scroll_in(view.scroll, payload.items.len(), list.height);
        painter.with_rounded_clip(list, 0.0, |p| {
            for i in visible_row_range_in(payload.items.len(), scroll, list.height) {
                let item = &payload.items[i];
                let r = notes_row_layout(list, i, scroll);
                if item.done {
                    p.fill_rounded_rect(r.check, radii::CHECKBOX, pal.accent)?;
                    p.draw_icon(Icon::Check, r.check.inset(3.0, 3.0), pal.on_accent)?;
                } else {
                    p.stroke_rounded_rect(r.check, radii::CHECKBOX, spacing::BORDER_WIDTH, pal.line)?;
                }
                p.draw_text(
                    &item.text,
                    r.text,
                    theme.text.widget_body,
                    if item.done { pal.text_muted } else { pal.ink },
                    TextOptions {
                        strikethrough: item.done,
                        ..TextOptions::single_line()
                    },
                )?;
                let row_hovered = matches!(view.hovered, Some(NotesHit::Toggle(h) | NotesHit::Remove(h)) if h == i);
                if row_hovered {
                    let on_button = view.hovered == Some(NotesHit::Remove(i));
                    if on_button {
                        p.fill_rounded_rect(r.remove, radii::NOTES_ROW, pal.line)?;
                    }
                    let icon = Rect::new(
                        r.remove.x + (REMOVE_BTN - REMOVE_ICON) * 0.5,
                        r.remove.y + (REMOVE_BTN - REMOVE_ICON) * 0.5,
                        REMOVE_ICON,
                        REMOVE_ICON,
                    );
                    p.draw_icon(Icon::Close, icon, if on_button { pal.ink } else { pal.text_muted })?;
                }
            }
            Ok(())
        })?;
    }

    // The field's fill is opaque (`solid`) so the EDIT popup painted over it matches exactly.
    let (fill, border) = if payload.available {
        (pal.solid, pal.line)
    } else {
        (disabled(pal.solid), disabled(pal.line))
    };
    painter.fill_rounded_rect(layout.field, radii::INPUT, fill)?;
    painter.stroke_rounded_rect(layout.field, radii::INPUT, spacing::BORDER_WIDTH, border)?;
    if view.field_empty && !view.field_focused {
        let color = if payload.available {
            pal.placeholder()
        } else {
            disabled(pal.placeholder())
        };
        painter.draw_text(
            &notes_field_placeholder(payload),
            field_edit_rect(layout.field),
            theme.text.widget_body,
            color,
            TextOptions {
                valign: VertAlign::Center,
                ..TextOptions::single_line()
            },
        )?;
    }
    if view.field_focused {
        painter.draw_focus_ring(layout.field, radii::INPUT, pal.accent)?;
    }

    if let (Some(r), Some(hint)) = (layout.hint, view.hint) {
        painter.draw_text(
            &hint.text(),
            r,
            TypeStyle::inter(FontWeight::Regular, 11.5, 1.25),
            pal.text_muted,
            TextOptions::single_line(),
        )?;
    }

    Ok(Size::new(layout.card.width, layout.card.height))
}

/// Unlocked: the whole card drags (`card_hit_id`), rows and the field sit on top.
/// Locked: only rows and the field take clicks; the rest passes through to the desktop.
#[allow(clippy::too_many_arguments)]
pub fn populate_notes_hits(
    hits: &mut HitMap,
    origin: Point,
    payload: &NotesPayload,
    scroll: f32,
    has_hint: bool,
    size: Option<Size>,
    locked: bool,
    card_hit_id: u32,
) {
    let layout = layout_notes_card_in(origin, payload, has_hint, size);
    if !locked {
        hits.push_rounded(card_hit_id, layout.card, CARD_RADIUS, CursorKind::Move);
    }
    if let Some(list) = layout.list {
        let scroll = clamp_scroll_in(scroll, payload.items.len(), list.height);
        for i in visible_row_range_in(payload.items.len(), scroll, list.height) {
            let r = notes_row_layout(list, i, scroll);
            let toggle = Rect::new(r.row.x, r.row.y, r.remove.x - r.row.x, NOTES_ROW_H);
            if let Some(t) = intersect(toggle, list) {
                hits.push_rect(HIT_NOTES_TOGGLE_BASE + i as u32, t, CursorKind::Hand);
            }
            if let Some(b) = intersect(r.remove, list) {
                hits.push_rounded(
                    HIT_NOTES_REMOVE_BASE + i as u32,
                    b,
                    radii::NOTES_ROW,
                    CursorKind::Hand,
                );
            }
        }
    }
    if payload.available {
        hits.push_rounded(
            HIT_NOTES_FIELD,
            layout.field,
            radii::INPUT,
            CursorKind::IBeam,
        );
    }
}

// ---------------------------------------------------------------------------
// Live card state
// ---------------------------------------------------------------------------

pub struct NotesCardState {
    pub payload: NotesPayload,
    pub scroll: f32,
    pub field: Option<NotesFieldHost>,
    /// Free size from Edit Widgets mode (`None`: automatic height).
    pub size: Option<Size>,
}

impl NotesCardState {
    pub fn new(payload: NotesPayload) -> Self {
        Self {
            payload,
            scroll: 0.0,
            field: None,
            size: None,
        }
    }

    pub fn layout(&self) -> NotesCardLayout {
        layout_notes_card_in(Point::default(), &self.payload, self.hint().is_some(), self.size)
    }

    /// Height of the list viewport (0 when the list is not shown).
    pub fn list_view_h(&self) -> f32 {
        self.layout().list.map_or(0.0, |l| l.height)
    }

    /// Applies a new free size and keeps the scroll offset inside the new viewport.
    pub fn set_size(&mut self, size: Option<Size>) {
        self.size = size;
        self.scroll = clamp_scroll_in(self.scroll, self.payload.items.len(), self.list_view_h());
    }

    pub fn hint(&self) -> Option<NotesHint> {
        self.field.as_ref().and_then(|f| f.shared.hint.get())
    }

    pub fn logical_size(&self) -> Size {
        let card = self.layout().card;
        Size::new(card.width, card.height)
    }

    pub fn field_focused(&self) -> bool {
        self.field.as_ref().is_some_and(|f| f.shared.focused.get())
    }

    pub fn field_empty(&self) -> bool {
        self.field.as_ref().is_none_or(|f| f.shared.empty.get())
    }

    pub fn view(&self, hovered_hit: Option<u32>) -> NotesCardView<'_> {
        NotesCardView {
            payload: &self.payload,
            scroll: self.scroll,
            hovered: hovered_hit.and_then(decode_notes_hit),
            field_focused: self.field_focused(),
            field_empty: self.field_empty(),
            hint: self.hint(),
            size: self.size,
        }
    }

    /// Applies a new store payload; jumps to the last row right after this card added one.
    pub fn set_payload(&mut self, payload: NotesPayload) {
        let jump = self
            .field
            .as_ref()
            .is_some_and(|f| f.shared.scroll_to_end.replace(false));
        self.payload = payload;
        let n = self.payload.items.len();
        let view_h = self.list_view_h();
        self.scroll = if jump {
            max_scroll_in(n, view_h)
        } else {
            clamp_scroll_in(self.scroll, n, view_h)
        };
    }

    /// Field popup rectangle in card DIPs, and whether it should be shown.
    pub fn field_placement(&self) -> (Rect, bool) {
        let layout = self.layout();
        let show = self.payload.available && (self.field_focused() || !self.field_empty());
        (field_edit_rect(layout.field), show)
    }
}

/// Converts a rectangle in card DIPs to screen pixels for a card whose top-left is `origin_px`.
pub fn dip_rect_to_screen(origin_x: i32, origin_y: i32, r: Rect, dpi: u32) -> RECT {
    let s = dpi.max(96) as f32 / 96.0;
    RECT {
        left: origin_x + (r.x * s).round() as i32,
        top: origin_y + (r.y * s).round() as i32,
        right: origin_x + (r.right() * s).round() as i32,
        bottom: origin_y + (r.bottom() * s).round() as i32,
    }
}

// ---------------------------------------------------------------------------
// EDIT field popup
// ---------------------------------------------------------------------------

pub type SubmitFn = Box<dyn Fn(String) -> std::result::Result<(), String>>;

pub struct FieldShared {
    alive: Cell<bool>,
    card: HWND,
    host: Cell<HWND>,
    edit: Cell<HWND>,
    pub focused: Cell<bool>,
    pub empty: Cell<bool>,
    composing: Cell<bool>,
    composition_flag: Option<Arc<AtomicBool>>,
    prev_foreground: Cell<isize>,
    pub hint: Cell<Option<NotesHint>>,
    pub scroll_to_end: Cell<bool>,
    font: Cell<HFONT>,
    brush: Cell<HBRUSH>,
    ink: Cell<COLORREF>,
    fill: Cell<COLORREF>,
    dpi: Cell<u32>,
    line_px: Cell<i32>,
    on_submit: SubmitFn,
}

impl FieldShared {
    fn set_composing(&self, composing: bool) {
        if self.composing.replace(composing) != composing {
            if let Some(flag) = &self.composition_flag {
                flag.store(composing, Ordering::Relaxed);
            }
        }
    }

    fn signal_card(&self) {
        unsafe {
            let _ = SetTimer(self.card, NOTES_FIELD_TIMER_ID, USER_TIMER_MINIMUM, None);
        }
    }

    fn text(&self) -> String {
        let edit = self.edit.get();
        unsafe {
            let len = GetWindowTextLengthW(edit).max(0) as usize;
            let mut buf = vec![0u16; len + 1];
            let n = GetWindowTextW(edit, &mut buf).max(0) as usize;
            String::from_utf16_lossy(&buf[..n.min(len)])
        }
    }

    fn clear_text(&self) {
        unsafe {
            let _ = SetWindowTextW(self.edit.get(), w!(""));
        }
    }

    /// Enter outside composition: add the task, clear the field and keep focus for the next one.
    /// Enter on an empty field hands focus back like Esc.
    fn submit(&self) {
        let text = self.text();
        if sanitize_note_text(&text).is_empty() {
            self.end_input();
            return;
        }
        self.scroll_to_end.set(true);
        match (self.on_submit)(text) {
            Ok(()) => {
                self.hint.set(None);
                self.clear_text();
            }
            Err(code) => {
                self.scroll_to_end.set(false);
                self.hint.set(NotesHint::from_error_code(&code));
            }
        }
        self.signal_card();
    }

    /// Gives keyboard focus back to the window that had it before the field (or the desktop).
    fn end_input(&self) {
        let host = self.host.get();
        let prev = HWND(self.prev_foreground.replace(0) as *mut c_void);
        unsafe {
            if GetForegroundWindow() != host {
                return;
            }
            let restored = !prev.0.is_null()
                && prev != host
                && IsWindow(prev).as_bool()
                && IsWindowVisible(prev).as_bool()
                && !IsIconic(prev).as_bool()
                && SetForegroundWindow(prev).as_bool();
            if !restored {
                if let Ok(desktop) = GetWindow(self.card, GW_OWNER) {
                    let _ = SetForegroundWindow(desktop);
                }
            }
        }
    }

    fn apply_font(&self, dpi: u32) {
        let (font, line) = make_edit_font(self.edit.get(), 13.0, dpi);
        let old = self.font.replace(font);
        self.line_px.set(line);
        if !old.0.is_null() {
            let _ = unsafe { DeleteObject(old) };
        }
        self.dpi.set(dpi);
    }

    fn set_colors(&self, theme: &Theme) {
        let pal = &theme.palette;
        self.ink.set(colorref(pal.ink));
        self.fill.set(colorref(pal.solid));
        let brush = unsafe { CreateSolidBrush(self.fill.get()) };
        let old = self.brush.replace(brush);
        unsafe {
            if !old.0.is_null() {
                let _ = DeleteObject(old);
            }
            let _ = InvalidateRect(self.host.get(), None, BOOL(1));
            let _ = InvalidateRect(self.edit.get(), None, BOOL(1));
        }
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

impl FieldShared {
    pub fn is_alive(&self) -> bool {
        self.alive.get()
    }

    pub fn set_theme(&self, theme: &Theme) {
        if self.is_alive() {
            self.set_colors(theme);
        }
    }

    /// Moves the popup over the field (`rect` in screen pixels), refreshes the font on DPI change
    /// and shows or hides it. While it does not have focus it is kept directly above the card,
    /// so it never covers app windows.
    pub fn place(&self, rect: RECT, dpi: u32, show: bool) {
        if !self.is_alive() {
            return;
        }
        let sh = self;
        if sh.dpi.get() != dpi {
            sh.apply_font(dpi);
        }
        let host = sh.host.get();
        let w = (rect.right - rect.left).max(1);
        let h = (rect.bottom - rect.top).max(1);
        let line = sh.line_px.get().min(h);
        unsafe {
            let _ = MoveWindow(sh.edit.get(), 0, (h - line) / 2, w, line, BOOL(1));
            if !show {
                let _ = ShowWindow(host, SW_HIDE);
                let _ = SetWindowPos(
                    host,
                    None,
                    rect.left,
                    rect.top,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                return;
            }
            let _ = SetWindowPos(
                host,
                None,
                rect.left,
                rect.top,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        if !sh.focused.get() {
            self.pin_above_card();
        }
    }

    /// Places the popup over `field_dip` (card DIPs) using the card's live screen position and
    /// DPI; hidden while the card itself is hidden.
    pub fn place_over_card(&self, field_dip: Rect, show: bool) {
        if !self.is_alive() {
            return;
        }
        let card = self.card;
        let mut wr = RECT::default();
        unsafe {
            if GetWindowRect(card, &mut wr).is_err() {
                return;
            }
            let dpi = GetDpiForWindow(card).max(96);
            let show = show && IsWindowVisible(card).as_bool();
            self.place(
                dip_rect_to_screen(wr.left, wr.top, field_dip, dpi),
                dpi,
                show,
            );
        }
    }

    pub fn pin_above_card(&self) {
        let host = self.host.get();
        unsafe {
            match GetWindow(self.card, GW_HWNDPREV) {
                Ok(prev) if prev == host => {}
                Ok(prev) if !prev.0.is_null() => {
                    let _ = SetWindowPos(
                        host,
                        prev,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                _ => {
                    let _ = SetWindowPos(
                        host,
                        HWND_TOP,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    /// Click on the card's field: show the popup and give it foreground keyboard focus so typing
    /// and IME composition work at once. Remembers the previous foreground window for Esc.
    pub fn begin_input(&self) {
        if !self.is_alive() {
            return;
        }
        let sh = self;
        let host = sh.host.get();
        unsafe {
            let fg = GetForegroundWindow();
            if !fg.0.is_null() && fg != host && fg != sh.card {
                sh.prev_foreground.set(fg.0 as isize);
            }
            let _ = SetWindowPos(
                host,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            if !SetForegroundWindow(host).as_bool() && GetForegroundWindow() != host {
                // Keep the typed draft visible; focus is retried on the next click.
                logger::warn("notes field: Windows refused keyboard focus for the field");
                sh.prev_foreground.set(0);
                sh.signal_card();
                return;
            }
            let _ = SetFocus(sh.edit.get());
            let len = GetWindowTextLengthW(sh.edit.get()).max(0) as usize;
            SendMessageW(sh.edit.get(), EM_SETSEL, WPARAM(len), LPARAM(len as isize));
        }
    }
}

/// Creates the Segoe UI font for an `EDIT` field at `size_dip` and `dpi`, sets it on `edit`
/// with no inner margins and returns it with its line height in pixels (the caller owns it).
pub(crate) fn make_edit_font(edit: HWND, size_dip: f32, dpi: u32) -> (HFONT, i32) {
    let height = -((size_dip * dpi.max(96) as f32 / 96.0).round() as i32);
    // shortcut: GDI cannot load the bundled WOFF2 Inter subsets, so the EDIT uses Segoe UI
    // (full Vietnamese coverage); switch if an Inter TTF is ever bundled.
    unsafe {
        let font = CreateFontW(height, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, FIELD_FONT_FACE);
        let hdc = GetDC(edit);
        let prev = SelectObject(hdc, font);
        let mut tm = TEXTMETRICW::default();
        let line = if GetTextMetricsW(hdc, &mut tm).as_bool() {
            tm.tmHeight
        } else {
            -height + 4
        };
        SelectObject(hdc, prev);
        ReleaseDC(edit, hdc);
        SendMessageW(edit, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        SendMessageW(edit, EM_SETMARGINS, WPARAM(EC_LEFTRIGHTMARGIN), LPARAM(0));
        (font, line.max(1))
    }
}

pub(crate) fn colorref(c: D2D1_COLOR_F) -> COLORREF {
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(ch(c.r) | (ch(c.g) << 8) | (ch(c.b) << 16))
}

fn modifier_down() -> bool {
    [VK_SHIFT, VK_CONTROL, VK_MENU]
        .iter()
        .any(|vk| unsafe { GetKeyState(vk.0 as i32) } < 0)
}

/// Owns the field popup; dropping it destroys the popup (Windows also destroys it with the card).
pub struct NotesFieldHost {
    pub shared: Rc<FieldShared>,
}

impl NotesFieldHost {
    pub fn create(card: HWND, theme: &Theme, dpi: u32, on_submit: SubmitFn) -> Option<Self> {
        Self::create_with_composition(card, theme, dpi, on_submit, None)
    }

    pub(crate) fn create_with_composition(
        card: HWND, theme: &Theme, dpi: u32, on_submit: SubmitFn, composition_flag: Option<Arc<AtomicBool>>,
    ) -> Option<Self> {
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
                alive: Cell::new(true),
                card,
                host: Cell::new(HWND::default()),
                edit: Cell::new(HWND::default()),
                focused: Cell::new(false),
                empty: Cell::new(true),
                composing: Cell::new(false),
                composition_flag,
                prev_foreground: Cell::new(0),
                hint: Cell::new(None),
                scroll_to_end: Cell::new(false),
                font: Cell::new(HFONT::default()),
                brush: Cell::new(HBRUSH::default()),
                ink: Cell::new(COLORREF(0)),
                fill: Cell::new(COLORREF(0)),
                dpi: Cell::new(0),
                line_px: Cell::new(17),
                on_submit,
            });

            // Owned by the card: always above it in Z-order and destroyed together with it.
            let host = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                FIELD_CLASS,
                w!("Margin Notes field"),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                1,
                1,
                card,
                None,
                hinst,
                None,
            )
            .map_err(|e| logger::error(format!("notes field: CreateWindowExW failed: {e}")))
            .ok()?;
            shared.host.set(host);
            SetWindowLongPtrW(host, GWLP_USERDATA, Rc::into_raw(shared.clone()) as isize);

            let edit = match crate::ui::edit_host::create_edit_control(host, hinst) {
                Ok(h) => h,
                Err(e) => {
                    logger::error(format!("notes field: EDIT creation failed: {e}"));
                    let _ = DestroyWindow(host);
                    return None;
                }
            };
            shared.edit.set(edit);
            SendMessageW(edit, EM_LIMITTEXT, WPARAM(MAX_NOTE_TEXT_CHARS), LPARAM(0));
            let _ = SetWindowSubclass(
                edit,
                Some(field_edit_proc),
                FIELD_SUBCLASS_ID,
                Rc::as_ptr(&shared) as usize,
            );
            shared.apply_font(dpi);
            shared.set_colors(theme);
            Some(Self { shared })
        }
    }

    #[cfg(test)]
    pub fn hwnd(&self) -> HWND {
        self.shared.host.get()
    }

    #[cfg(test)]
    pub fn edit_hwnd(&self) -> HWND {
        self.shared.edit.get()
    }
}

impl Drop for NotesFieldHost {
    fn drop(&mut self) {
        self.shared.set_composing(false);
        if self.shared.alive.get() {
            let host = self.shared.host.get();
            unsafe {
                if IsWindow(host).as_bool() {
                    let _ = DestroyWindow(host);
                }
            }
        }
    }
}

unsafe fn shared_from_host<'a>(hwnd: HWND) -> Option<&'a FieldShared> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const FieldShared;
    ptr.as_ref()
}

unsafe extern "system" fn field_host_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let Some(sh) = shared_from_host(hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match msg {
        WM_MOUSEACTIVATE => {
            // A click straight into the visible EDIT: remember who had focus before.
            let fg = GetForegroundWindow();
            if !fg.0.is_null() && fg != hwnd && fg != sh.card {
                sh.prev_foreground.set(fg.0 as isize);
            }
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE;
            if active {
                let _ = SetFocus(sh.edit.get());
            } else {
                sh.set_composing(false);
                sh.prev_foreground.set(0);
            }
            if sh.focused.replace(active) != active {
                sh.signal_card();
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
            if ((wparam.0 >> 16) & 0xFFFF) as u32 == EN_CHANGE
                && lparam.0 == sh.edit.get().0 as isize
            {
                let empty = GetWindowTextLengthW(sh.edit.get()) == 0;
                let had_hint = sh.hint.replace(None).is_some();
                if sh.empty.replace(empty) != empty || had_hint {
                    sh.signal_card();
                }
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const FieldShared;
            if !ptr.is_null() {
                let owned = Rc::from_raw(ptr);
                owned.alive.set(false);
                owned.focused.set(false);
                owned.release_gdi();
                drop(owned);
            }
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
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
    sh.set_composing(next_composing(msg, sh.composing.get()));
    let mods = matches!(msg, WM_KEYDOWN) && modifier_down();
    match decide_field_key(msg, wparam.0, sh.composing.get(), mods) {
        FieldKeyAction::Pass => DefSubclassProc(hwnd, msg, wparam, lparam),
        FieldKeyAction::Swallow => LRESULT(0),
        FieldKeyAction::Submit => {
            sh.submit();
            LRESULT(0)
        }
        FieldKeyAction::Cancel => {
            sh.clear_text();
            sh.end_input();
            LRESULT(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ColorMode, Material};
    use crate::notes::NoteItem;
    use std::cell::RefCell;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_PROCESSKEY;
    use windows::Win32::UI::WindowsAndMessaging::WM_KEYUP;

    fn payload(items: &[(&str, bool)], available: bool) -> NotesPayload {
        let items: Vec<NoteItem> = items
            .iter()
            .enumerate()
            .map(|(i, (text, done))| NoteItem {
                id: (i + 1).to_string(),
                text: text.to_string(),
                done: *done,
            })
            .collect();
        let open_count = items.iter().filter(|i| !i.done).count();
        NotesPayload {
            available,
            items: if available { items } else { Vec::new() },
            open_count: if available { open_count } else { 0 },
            max_items: MAX_NOTES_ITEMS,
            max_text_chars: MAX_NOTE_TEXT_CHARS,
        }
    }

    /// Port of tests/widgets.test.mjs "notes helpers enforce caps, open count, untrusted text,
    /// and IME-safe Enter/Escape".
    #[test]
    fn notes_helpers_enforce_caps_open_count_untrusted_text_and_ime_safe_enter_escape() {
        assert_eq!(MAX_NOTES_ITEMS, 200);
        assert_eq!(MAX_NOTE_TEXT_CHARS, 500);
        assert_eq!(NOTES_VISIBLE_ROWS, 6);
        assert_eq!(NOTES_ROW_H, 28.0);

        let p = payload(
            &[("Open 1", false), ("Done 1", true), ("Open 2", false)],
            true,
        );
        assert_eq!(count_open_notes(&p), 2);
        assert_eq!(format_notes_open_count(&p), "2");
        assert_eq!(format_notes_open_count(&payload(&[], false)), "—");

        let mut capped = p.clone();
        capped.max_items = 3;
        assert!(is_notes_at_limit(&capped));
        let mut unavailable = payload(&[], false);
        unavailable.max_items = 0;
        assert!(!is_notes_at_limit(&unavailable));

        // Draft normalization is the store's sanitizer: strips controls, keeps Vietnamese and
        // untrusted markup as plain text, caps at 500 Unicode scalar values.
        assert_eq!(sanitize_note_text("   \r\n\t\0  "), "");
        assert_eq!(
            sanitize_note_text("  Mua cà phê sữa đá  "),
            "Mua cà phê sữa đá"
        );
        assert_eq!(
            sanitize_note_text("<img src=x onerror=alert(1)>"),
            "<img src=x onerror=alert(1)>"
        );
        let long_text = "ệ".repeat(MAX_NOTE_TEXT_CHARS + 25);
        assert_eq!(
            sanitize_note_text(&long_text).chars().count(),
            MAX_NOTE_TEXT_CHARS
        );

        // Enter submits only outside IME composition and without modifiers.
        let enter = VK_RETURN.0 as usize;
        let esc = VK_ESCAPE.0 as usize;
        assert_eq!(
            decide_field_key(WM_KEYDOWN, enter, false, false),
            FieldKeyAction::Submit
        );
        assert_eq!(
            decide_field_key(WM_KEYDOWN, enter, true, false),
            FieldKeyAction::Pass
        );
        assert_eq!(
            decide_field_key(WM_KEYDOWN, VK_PROCESSKEY.0 as usize, false, false),
            FieldKeyAction::Pass
        );
        assert_eq!(
            decide_field_key(WM_KEYDOWN, enter, false, true),
            FieldKeyAction::Pass
        );
        assert_eq!(
            decide_field_key(WM_KEYDOWN, 'A' as usize, false, false),
            FieldKeyAction::Pass
        );

        // Escape cancels only outside IME composition.
        assert_eq!(
            decide_field_key(WM_KEYDOWN, esc, false, false),
            FieldKeyAction::Cancel
        );
        assert_eq!(
            decide_field_key(WM_KEYDOWN, esc, true, false),
            FieldKeyAction::Pass
        );
        assert_eq!(
            decide_field_key(WM_KEYDOWN, VK_PROCESSKEY.0 as usize, true, false),
            FieldKeyAction::Pass
        );

        // WM_CHAR for Enter / Ctrl+Enter / Esc never reaches the single-line EDIT (no beep).
        for ch in [0x0Dusize, 0x0A, 0x1B] {
            assert_eq!(
                decide_field_key(WM_CHAR, ch, false, false),
                FieldKeyAction::Swallow
            );
        }
    }

    #[test]
    fn telex_ime_composition_of_tieng_viet_never_submits_until_composition_ends() {
        // Microsoft Vietnamese Telex IME typing "Tieesng Vieejt" then Enter: keys arrive as
        // VK_PROCESSKEY inside composition, the committed text as WM_CHAR, then a real Enter.
        let mut composing = false;
        let mut submitted = 0;
        let mut typed = String::new();
        let mut feed = |msg: u32, wparam: usize| {
            composing = next_composing(msg, composing);
            let action = decide_field_key(msg, wparam, composing, false);
            if action == FieldKeyAction::Submit {
                submitted += 1;
            } else if action == FieldKeyAction::Pass && msg == WM_CHAR {
                typed.push(char::from_u32(wparam as u32).unwrap());
            }
            (submitted, typed.clone())
        };
        for word in ["Tiếng", " ", "Việt"] {
            if word == " " {
                feed(WM_CHAR, ' ' as usize);
                continue;
            }
            feed(WM_IME_STARTCOMPOSITION, 0);
            for _ in 0..7 {
                feed(WM_KEYDOWN, VK_PROCESSKEY.0 as usize);
            }
            // A raw Enter while composing (some IMEs pass it) must not submit either.
            feed(WM_KEYDOWN, VK_RETURN.0 as usize);
            feed(WM_IME_ENDCOMPOSITION, 0);
            for ch in word.chars() {
                feed(WM_CHAR, ch as usize);
            }
        }
        assert_eq!(feed(WM_KEYUP, 0), (0, "Tiếng Việt".to_string()));
        assert_eq!(feed(WM_KEYDOWN, VK_RETURN.0 as usize).0, 1);
    }

    #[test]
    fn sized_card_keeps_the_field_at_the_bottom_and_gives_the_list_the_rest() {
        let many: Vec<(String, bool)> = (0..9).map(|i| (format!("Task {i}"), false)).collect();
        let refs: Vec<(&str, bool)> = many.iter().map(|(s, d)| (s.as_str(), *d)).collect();
        let nine = payload(&refs, true);
        let size = Some(Size::new(400.0, 240.0));
        let l = layout_notes_card_in(Point::default(), &nine, false, size);
        assert_eq!((l.card.width, l.card.height), (400.0, 240.0));
        assert_eq!(l.field.bottom(), 240.0 - CONTENT_TOP);
        assert_eq!(l.field.width, 400.0 - CONTENT_LEFT * 2.0);
        let list = l.list.unwrap();
        // 19 top + 16 head + 10 gap = 45; field at 240-19-33 = 188; list ends 10 above it.
        assert_eq!((list.y, list.height), (45.0, 133.0));
        assert_eq!(l.count.right(), l.field.right());
        assert_eq!(max_scroll_in(9, list.height), 9.0 * 28.0 - 133.0);
        assert_eq!(visible_row_range_in(9, 0.0, list.height), 0..5);
        assert_eq!(scroll_after_wheel_in(0.0, -120, 9, list.height), 84.0);
        // With a hint the field moves up to keep the hint inside the card.
        let h = layout_notes_card_in(Point::default(), &nine, true, size);
        assert_eq!(h.hint.unwrap().bottom(), 240.0 - CONTENT_TOP);
        // Default (None) is unchanged.
        assert_eq!(
            layout_notes_card_in(Point::default(), &nine, false, None),
            layout_notes_card(Point::default(), &nine, false)
        );
        // Minimum size with an unavailable store still fits its content.
        let unavailable = payload(&[], false);
        let u = layout_notes_card_in(Point::default(), &unavailable, false, Some(Size::new(240.0, 160.0)));
        assert_eq!(u.card.height, 170.0);
    }

    #[test]
    fn layout_heights_rows_scroll_and_hits_match_the_web_card() {
        let empty = payload(&[], true);
        // 19 top + 16 head + 10 gap + 33 field + 19 bottom.
        assert_eq!(notes_card_height(&empty, false), 97.0);
        assert_eq!(notes_card_height(&empty, true), 97.0 + 6.0 + 15.0);

        let three = payload(&[("a", false), ("b", true), ("c", false)], true);
        assert_eq!(notes_card_height(&three, false), 97.0 + 3.0 * 28.0 + 10.0);
        let many: Vec<(String, bool)> = (0..9).map(|i| (format!("Task {i}"), i % 2 == 0)).collect();
        let many_refs: Vec<(&str, bool)> = many.iter().map(|(s, d)| (s.as_str(), *d)).collect();
        let nine = payload(&many_refs, true);
        // Up to 6 rows visible, then scroll.
        assert_eq!(notes_card_height(&nine, false), 97.0 + 6.0 * 28.0 + 10.0);
        assert_eq!(max_scroll(9), 3.0 * 28.0);
        assert_eq!(clamp_scroll(-5.0, 9), 0.0);
        assert_eq!(clamp_scroll(1e9, 9), 84.0);
        assert_eq!(clamp_scroll(f32::NAN, 9), 0.0);
        assert_eq!(scroll_after_wheel(0.0, -120, 9), 84.0);
        assert_eq!(scroll_after_wheel(84.0, 120, 9), 0.0);
        assert_eq!(scroll_after_wheel(0.0, -120, 3), 0.0);
        assert_eq!(visible_row_range(9, 0.0), 0..6);
        assert_eq!(visible_row_range(9, 14.0), 0..7);
        assert_eq!(visible_row_range(9, 84.0), 3..9);

        let unavailable = payload(&[], false);
        assert_eq!(notes_card_height(&unavailable, false), 97.0 + 63.0 + 10.0);
        assert_eq!(notes_field_placeholder(&unavailable), "Notes unavailable");
        assert_eq!(notes_field_placeholder(&empty), "Add a task…");
        let mut full = three.clone();
        full.max_items = 3;
        assert_eq!(notes_field_placeholder(&full), "Limit reached (3)");
        assert_eq!(
            NotesHint::from_error_code("limit_reached"),
            Some(NotesHint::LimitReached)
        );
        assert_eq!(
            NotesHint::from_error_code("write_failed"),
            Some(NotesHint::SaveFailed)
        );
        assert_eq!(NotesHint::from_error_code("empty_text"), None);
        assert_eq!(NotesHint::LimitReached.text(), "Limit reached (200)");

        // Rows: 16px checkbox, text, 22px remove button, all inside the 238px content width.
        let layout = layout_notes_card(Point::default(), &three, false);
        let list = layout.list.unwrap();
        let r = notes_row_layout(list, 1, 0.0);
        assert_eq!(r.row, Rect::new(21.0, 19.0 + 26.0 + 28.0, 238.0, 28.0));
        assert_eq!(r.check.width, 16.0);
        assert!(r.text.x >= r.check.right() + 8.0 && r.text.right() <= r.remove.x - 8.0);
        assert!(r.remove.right() <= list.right());

        // The EDIT popup sits inside the field and clear of its 10px rounded corners.
        let edit = field_edit_rect(layout.field);
        assert!(edit.x - layout.field.x >= radii::INPUT);
        assert!(edit.right() <= layout.field.right() - radii::INPUT);
        assert!(edit.y > layout.field.y && edit.bottom() < layout.field.bottom());
        let px = dip_rect_to_screen(1000, 500, edit, 120);
        assert_eq!(px.left, 1000 + (edit.x * 1.25).round() as i32);
        assert_eq!(px.bottom, 500 + (edit.bottom() * 1.25).round() as i32);

        // Hits: locked cards expose only rows and the field; scrolled-out rows have no hits.
        let s100 = crate::ui::DpiScale::from_dpi(96);
        let mut hits = HitMap::default();
        populate_notes_hits(&mut hits, Point::default(), &nine, 84.0, false, None, true, 1);
        let first = notes_row_layout(
            layout_notes_card(Point::default(), &nine, false)
                .list
                .unwrap(),
            3,
            84.0,
        );
        let toggle_hit =
            hits.hit_test_dip(Point::new(first.check.x + 4.0, first.check.y + 4.0), s100);
        assert_eq!(
            toggle_hit.map(|h| decode_notes_hit(h.id)),
            Some(Some(NotesHit::Toggle(3)))
        );
        let remove_hit = hits.hit_test_dip(
            Point::new(first.remove.x + 11.0, first.remove.y + 11.0),
            s100,
        );
        assert_eq!(
            remove_hit.map(|h| decode_notes_hit(h.id)),
            Some(Some(NotesHit::Remove(3)))
        );
        assert!(hits.hit_test_dip(Point::new(4.0, 4.0), s100).is_none());
        let field = layout_notes_card(Point::default(), &nine, false).field;
        let field_hit = hits
            .hit_test_dip(Point::new(field.x + 50.0, field.y + 10.0), s100)
            .unwrap();
        assert_eq!(field_hit.id, HIT_NOTES_FIELD);
        assert_eq!(field_hit.cursor, CursorKind::IBeam);

        let mut unlocked = HitMap::default();
        populate_notes_hits(
            &mut unlocked,
            Point::default(),
            &unavailable,
            0.0,
            false,
            None,
            false,
            1,
        );
        assert_eq!(
            unlocked
                .hit_test_dip(Point::new(4.0, 30.0), s100)
                .unwrap()
                .id,
            1
        );
        let ufield = layout_notes_card(Point::default(), &unavailable, false).field;
        // Unavailable: the field is disabled and only drags.
        assert_eq!(
            unlocked
                .hit_test_dip(Point::new(ufield.x + 50.0, ufield.y + 10.0), s100)
                .unwrap()
                .id,
            1
        );
        assert_eq!(decode_notes_hit(HIT_NOTES_TOGGLE_BASE + 200), None);
        assert_eq!(
            decode_notes_hit(HIT_NOTES_REMOVE_BASE + 199),
            Some(NotesHit::Remove(199))
        );
    }

    struct HwndGuard(HWND);
    impl Drop for HwndGuard {
        fn drop(&mut self) {
            unsafe {
                if IsWindow(self.0).as_bool() {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    /// Exercises the real EDIT control in a hidden popup (never shown): UniKey-style WM_CHAR input
    /// of "Tiếng Việt" with a backspace correction, IME-safe Enter, Esc, errors and teardown.
    #[test]
    fn hidden_edit_field_takes_vietnamese_wm_char_input_and_submits_outside_composition() {
        let card = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("margin-notes-field-test-card"),
                WS_POPUP,
                -32000,
                -32000,
                1,
                1,
                HWND::default(),
                None,
                None,
                None,
            )
        }
        .expect("create hidden card stand-in");
        let _card_guard = HwndGuard(card);

        let submitted: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let reply: Rc<RefCell<std::result::Result<(), String>>> = Rc::new(RefCell::new(Ok(())));
        let (sink, answer) = (submitted.clone(), reply.clone());
        let theme = Theme::new(ColorMode::Dark, Material::Glass, 38);
        let host = NotesFieldHost::create(
            card,
            &theme,
            120,
            Box::new(move |text| {
                sink.borrow_mut().push(text);
                answer.borrow().clone()
            }),
        )
        .expect("create field host");
        let edit = host.edit_hwnd();
        assert_eq!(unsafe { GetWindow(host.hwnd(), GW_OWNER) }.unwrap(), card);
        assert!(!unsafe { IsWindowVisible(host.hwnd()).as_bool() });
        assert!(host.shared.empty.get());

        let send = |msg: u32, wp: usize| unsafe {
            if msg == WM_KEYDOWN {
                // These synthetic keys have no modifiers. Isolate the test thread's input
                // state from keyboard activity on the interactive desktop.
                windows::Win32::UI::Input::KeyboardAndMouse::SetKeyboardState(&[0; 256])
                    .expect("reset synthetic keyboard state");
            }
            SendMessageW(edit, msg, WPARAM(wp), LPARAM(0));
        };
        let type_str = |s: &str| {
            for unit in s.encode_utf16() {
                send(WM_CHAR, unit as usize);
            }
        };

        // UniKey Telex: "Tie" then a backspace and the composed "ếng Việt".
        type_str("Tie");
        send(WM_CHAR, 0x08);
        type_str("ếng Việt");
        assert_eq!(host.shared.text(), "Tiếng Việt");
        assert!(!host.shared.empty.get());

        // WM_CHAR Enter is swallowed; Enter inside IME composition does not submit.
        send(WM_CHAR, 0x0D);
        send(WM_IME_STARTCOMPOSITION, 0);
        send(WM_KEYDOWN, VK_RETURN.0 as usize);
        assert!(submitted.borrow().is_empty());
        send(WM_IME_ENDCOMPOSITION, 0);
        send(WM_KEYDOWN, VK_RETURN.0 as usize);
        assert_eq!(submitted.borrow().as_slice(), ["Tiếng Việt".to_string()]);
        assert_eq!(host.shared.text(), "");
        assert!(host.shared.empty.get());
        assert!(host.shared.scroll_to_end.get());
        assert_eq!(host.shared.hint.get(), None);

        // A failed add keeps the text and shows the hint; typing clears the hint.
        *reply.borrow_mut() = Err("limit_reached".to_string());
        type_str("Mua cà phê");
        send(WM_KEYDOWN, VK_RETURN.0 as usize);
        assert_eq!(submitted.borrow().len(), 2);
        assert_eq!(host.shared.text(), "Mua cà phê");
        assert_eq!(host.shared.hint.get(), Some(NotesHint::LimitReached));
        assert!(!host.shared.scroll_to_end.get());
        type_str("!");
        assert_eq!(host.shared.hint.get(), None);

        // Esc clears; Enter on an empty field submits nothing.
        send(WM_KEYDOWN, VK_ESCAPE.0 as usize);
        assert_eq!(host.shared.text(), "");
        send(WM_KEYDOWN, VK_RETURN.0 as usize);
        assert_eq!(submitted.borrow().len(), 2);

        // Placing keeps it hidden when asked; the card's destruction takes the field with it.
        host.shared.place(
            RECT {
                left: -32000,
                top: -32000,
                right: -31744,
                bottom: -31971,
            },
            120,
            false,
        );
        assert!(!unsafe { IsWindowVisible(host.hwnd()).as_bool() });
        unsafe {
            let _ = DestroyWindow(card);
        }
        assert!(!host.shared.is_alive());
        drop(host);
    }
}
