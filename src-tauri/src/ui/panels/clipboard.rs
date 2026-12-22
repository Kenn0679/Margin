// Adapted from PixelPerch (MIT, (c) Rover1218)
//! The Island Panel's Clipboard tab: kinds and search on top, the history as cards.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;

use windows::core::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};

use crate::ui::draw::Painter;
use crate::ui::edit_host::{FieldHost, KeyAction};
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::panel::PanelId;
use crate::ui::tokens::{FontWeight, Theme, TypeStyle};
use crate::ui::window::{CursorKind, HitMap, PointerEvent};
use crate::ui::Rect;
use crate::{clipboard, island};

const HIT_SEARCH: u32 = 400;
const HIT_CLEAR: u32 = 401;
const HIT_KIND: u32 = 402;
const HIT_CARD: u32 = 410;
/// Per card: copy and paste, pin, delete, drag.
const PER_CARD: u32 = 4;

const SEARCH: Rect = Rect::new(310.0, 46.0, 182.0, 26.0);
const INPUT: Rect = Rect::new(334.0, 47.0, 152.0, 24.0);
const AREA: Rect = Rect::new(16.0, 82.0, 508.0, 374.0);
const COLUMNS: usize = 4;
const CARDS: usize = 12;
const GAP: f32 = 8.0;

const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_DELETE: char = '\u{E74D}';
const GLYPH_PIN: char = '\u{E718}';
const GLYPH_PINNED: char = '\u{E840}';
const GLYPH_DRAG: char = '\u{E7C2}';
const GLYPH_TEXT: char = '\u{E8D2}';
const GLYPH_LINK: char = '\u{E71B}';
const GLYPH_IMAGE: char = '\u{EB9F}';

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Kind {
    #[default]
    All,
    Text,
    Link,
    Image,
}

const KINDS: [(Kind, &str); 4] = [(Kind::All, "All"), (Kind::Text, "Text"), (Kind::Link, "Links"), (Kind::Image, "Images")];

fn kind_of(caption: &str, image: bool) -> Kind {
    let trimmed = caption.trim();
    let link = ["http://", "https://"].iter().any(|scheme| trimmed.starts_with(scheme))
        && !trimmed.contains(char::is_whitespace);
    match (image, link) {
        (true, _) => Kind::Image,
        (false, true) => Kind::Link,
        _ => Kind::Text,
    }
}

#[derive(Default)]
struct State {
    field: Option<FieldHost>,
    former: isize,
    confirm: bool,
    kind: Kind,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    static OFFSET: Cell<usize> = const { Cell::new(0) };
    /// The history index of each card on screen.
    static SHOWN: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

pub fn open() {
    OFFSET.set(0);
    clipboard::configure();
    STATE.with(|s| *s.borrow_mut() = State { former: unsafe { GetForegroundWindow() }.0 as isize, ..State::default() });
}

pub fn close() {
    STATE.with(|s| *s.borrow_mut() = State::default());
    SHOWN.with(|s| s.borrow_mut().clear());
}

fn focus() {
    let Some((position, dpi)) = island::tab_origin() else { return };
    let theme = Theme::from_config(&crate::config::current_payload().config);
    let owner = HWND(island::hwnd() as *mut c_void);
    let field = FieldHost::create(owner, &theme, dpi, "Search", 128, |key| {
        if key == KeyAction::Close { island::close_tab(); }
    }, || { OFFSET.set(0); island::redraw_tab(); }, || {});
    if let Some(field) = field {
        field.place(position, dpi, INPUT);
        if field.shared.focus() { STATE.with(|s| s.borrow_mut().field = Some(field)); }
    }
}

pub struct Card {
    /// Index in the history.
    pub index: usize,
    pub caption: String,
    pub kind: Kind,
    pub pinned: bool,
}

pub struct Input {
    /// Already narrowed to the picked kind and the search.
    pub cards: Vec<Card>,
    pub kind: Kind,
    pub searching: bool,
    pub confirm: bool,
    pub error: Option<&'static str>,
}

pub fn paint_tab(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    let input = STATE.with(|state| {
        let state = state.borrow();
        let query = state.field.as_ref().map(|f| f.shared.text().to_lowercase()).unwrap_or_default();
        let cards: Vec<Card> = clipboard::items().into_iter().enumerate()
            .map(|(index, item)| Card {
                index,
                kind: kind_of(&item.caption, item.is_image()),
                pinned: item.pinned,
                caption: item.caption,
            })
            .filter(|card| state.kind == Kind::All || card.kind == state.kind)
            .filter(|card| card.caption.to_lowercase().contains(&query))
            .collect();
        let offset = OFFSET.get().min(cards.len().saturating_sub(1) / COLUMNS * COLUMNS);
        Input {
            cards: cards.into_iter().skip(offset).take(CARDS).collect(),
            kind: state.kind,
            searching: state.field.is_some(),
            confirm: state.confirm,
            error: clipboard::error(),
        }
    });
    paint(p, hits, theme, &input)
}

fn inter(weight: FontWeight, size: f32) -> TypeStyle {
    TypeStyle::inter(weight, size, 1.25)
}

fn centred() -> TextOptions {
    TextOptions { align: TextAlign::Center, valign: VertAlign::Center, ..TextOptions::single_line() }
}

pub fn paint(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Input) -> Result<()> {
    let pal = &theme.palette;
    let mut x = AREA.x;
    for (i, (kind, label)) in KINDS.into_iter().enumerate() {
        let chip = Rect::new(x, 46.0, if kind == Kind::Image { 62.0 } else { 48.0 }, 26.0);
        if input.kind == kind {
            p.fill_rounded_rect(chip, 13.0, pal.line)?;
        }
        p.draw_text(label, chip, inter(FontWeight::SemiBold, 11.5), if input.kind == kind { pal.ink } else { pal.text_muted }, centred())?;
        hits.push_rounded(HIT_KIND + i as u32, chip, 13.0, CursorKind::Hand);
        x = chip.right() + 2.0;
    }
    p.fill_rounded_rect(SEARCH, 13.0, pal.line)?;
    p.draw_glyph(GLYPH_SEARCH, Rect::new(SEARCH.x + 6.0, SEARCH.y, 18.0, SEARCH.height), 11.0, pal.text_muted)?;
    if !input.searching {
        p.draw_text("Search", INPUT, inter(FontWeight::Regular, 12.0), pal.text_muted,
            TextOptions { valign: VertAlign::Center, ..TextOptions::single_line() })?;
        hits.push_rounded(HIT_SEARCH, SEARCH, 13.0, CursorKind::Hand);
    }
    let clear = Rect::new(AREA.right() - 26.0, 46.0, 26.0, 26.0);
    if input.confirm {
        p.fill_rounded_rect(clear, 13.0, pal.accent)?;
    }
    p.draw_glyph(GLYPH_DELETE, clear, 12.0, if input.confirm { pal.solid } else { pal.text_muted })?;
    hits.push_rounded(HIT_CLEAR, clear, 13.0, CursorKind::Hand);

    if input.cards.is_empty() {
        let (title, sub, color) = if let Some(err) = input.error {
            (err, "Close any program using history.bin and reopen this tab", pal.accent)
        } else if input.searching || input.kind != Kind::All {
            ("No matches", "Try another word, or another kind", pal.ink)
        } else {
            ("Nothing copied yet", "Copy text, links or pictures and they show up here", pal.ink)
        };
        p.draw_text(title, Rect::new(AREA.x, AREA.y + 160.0, AREA.width, 20.0), inter(FontWeight::SemiBold, 14.0), color, centred())?;
        p.draw_text(sub, Rect::new(AREA.x, AREA.y + 184.0, AREA.width, 18.0), inter(FontWeight::Regular, 12.0), pal.text_muted, centred())?;
    } else if let Some(err) = input.error {
        p.draw_text(err, Rect::new(228.0, 46.0, 80.0, 26.0), inter(FontWeight::Regular, 11.0), pal.accent,
            TextOptions { align: TextAlign::Center, valign: VertAlign::Center, ellipsis: true, ..TextOptions::single_line() })?;
    }
    let (w, h) = ((AREA.width - GAP * 3.0) / COLUMNS as f32, (AREA.height - GAP * 2.0) / 3.0);
    for (slot, card) in input.cards.iter().enumerate().take(CARDS) {
        let r = Rect::new(AREA.x + (w + GAP) * (slot % COLUMNS) as f32, AREA.y + (h + GAP) * (slot / COLUMNS) as f32, w, h);
        let base = HIT_CARD + slot as u32 * PER_CARD;
        p.fill_rounded_rect(r, 10.0, pal.line)?;
        hits.push_rounded(base, r, 10.0, CursorKind::Hand);
        let body = Rect::new(r.x + 9.0, r.y + 8.0, r.width - 18.0, r.height - 36.0);
        if card.kind == Kind::Image {
            p.draw_glyph(GLYPH_IMAGE, body, 26.0, pal.text_muted)?;
        } else {
            let shown: String = card.caption.trim().chars().take(160).collect();
            p.draw_text(&shown, body, inter(FontWeight::Regular, 11.5), if card.kind == Kind::Link { pal.accent } else { pal.ink },
                TextOptions { wrap: true, ellipsis: true, valign: VertAlign::Top, ..TextOptions::single_line() })?;
        }
        let foot = r.bottom() - 24.0;
        let glyph = match card.kind { Kind::Link => GLYPH_LINK, Kind::Image => GLYPH_IMAGE, _ => GLYPH_TEXT };
        p.draw_glyph(glyph, Rect::new(r.x + 8.0, foot, 14.0, 20.0), 10.0, pal.text_muted)?;
        for (action, glyph, back) in [(1, if card.pinned { GLYPH_PINNED } else { GLYPH_PIN }, 66.0),
            (3, GLYPH_DRAG, 44.0), (2, GLYPH_DELETE, 22.0)] {
            let cell = Rect::new(r.right() - back - 2.0, foot, 22.0, 20.0);
            p.draw_glyph(glyph, cell, 11.0, if action == 1 && card.pinned { pal.accent } else { pal.text_muted })?;
            hits.push_rect(base + action, cell, CursorKind::Hand);
        }
    }
    SHOWN.with(|s| *s.borrow_mut() = input.cards.iter().map(|card| card.index).collect());
    Ok(())
}

pub fn pointer(event: PointerEvent) {
    let (id, pressed) = match event {
        PointerEvent::Click { id, .. } => (id, false),
        PointerEvent::MouseDown { id, .. } => (id, true),
        _ => return,
    };
    // A drag starts on the press; everything else waits for the click.
    if pressed != (id >= HIT_CARD && (id - HIT_CARD) % PER_CARD == 3) { return; }
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if island::tab_active() != Some(PanelId::Clipboard) { return; }
        match id {
            HIT_SEARCH => focus(),
            HIT_CLEAR => {
                if STATE.with(|s| { let mut s = s.borrow_mut(); s.confirm = !s.confirm; !s.confirm }) {
                    clipboard::clear_unpinned();
                    OFFSET.set(0);
                }
            }
            HIT_CARD.. => {
                let (slot, action) = ((id - HIT_CARD) / PER_CARD, (id - HIT_CARD) % PER_CARD);
                if let Some(index) = SHOWN.with(|s| s.borrow().get(slot as usize).copied()) {
                    match action {
                        0 if clipboard::copy(index) => paste(),
                        1 => clipboard::pin(index),
                        2 => clipboard::delete(index),
                        3 => {
                            if let Some((format, bytes)) = clipboard::payload(index) {
                                crate::file_shelf::drag_bytes(format, bytes, false);
                            }
                        }
                        _ => {}
                    }
                }
            }
            HIT_KIND.. => {
                if let Some((kind, _)) = KINDS.get((id - HIT_KIND) as usize) {
                    OFFSET.set(0);
                    STATE.with(|s| s.borrow_mut().kind = *kind);
                }
            }
            _ => {}
        }
        island::redraw_tab();
    });
}

fn paste() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP};
    let previous = HWND(STATE.with(|s| s.borrow().former) as *mut c_void);
    island::close_tab();
    if previous.is_invalid() { return; }
    unsafe {
        let _ = SetForegroundWindow(previous);
        if GetForegroundWindow() != previous { return; }
        keybd_event(0x11, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(b'V', 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(b'V', 0, KEYEVENTF_KEYUP, 0);
        keybd_event(0x11, 0, KEYEVENTF_KEYUP, 0);
    }
}

pub fn wheel(delta: i32) {
    OFFSET.set(if delta < 0 {
        (OFFSET.get() + COLUMNS).min(clipboard::items().len().saturating_sub(1) / COLUMNS * COLUMNS)
    } else {
        OFFSET.get().saturating_sub(COLUMNS)
    });
    island::redraw_tab();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_links_from_text() {
        assert_eq!(kind_of(" https://example.com/a ", false), Kind::Link);
        assert_eq!(kind_of("see https://example.com", false), Kind::Text);
        assert_eq!(kind_of("Image", true), Kind::Image);
    }
}
