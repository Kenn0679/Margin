use std::cell::RefCell;
use std::ffi::c_void;
use windows::core::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};
use crate::{clipboard, island};
use crate::ui::{draw::Painter, edit_host::{FieldHost, KeyAction}, panel::PanelId, tokens::Theme,
    window::{HitMap, PointerEvent}, Rect};
use super::{button, line};

const INPUT: Rect = Rect { x: 14.0, y: 44.0, width: 512.0, height: 28.0 };

#[derive(Default)]
struct State {
    field: Option<FieldHost>,
    former: isize,
    confirm: bool,
    offset: usize,
}
thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

pub fn open() {
    STATE.with(|s| *s.borrow_mut() = State { former: unsafe { GetForegroundWindow() }.0 as isize, ..State::default() });
}
pub fn close() { STATE.with(|s| *s.borrow_mut() = State::default()); }

fn focus() {
    let Some((position, dpi)) = island::tab_origin() else { return };
    let theme = Theme::from_config(&crate::config::current_payload().config);
    let owner = HWND(island::hwnd() as *mut c_void);
    let field = FieldHost::create(owner, &theme, dpi, "Search clipboard history", 128, |key| {
        if key == KeyAction::Close { island::close_tab(); }
    }, || { STATE.with(|s| s.borrow_mut().offset = 0); island::redraw_tab(); }, || {});
    if let Some(field) = field {
        field.place(position, dpi, INPUT);
        if field.shared.focus() { STATE.with(|s| s.borrow_mut().field = Some(field)); }
    }
}

fn rows(state: &State) -> Vec<(usize, clipboard::Item)> {
    let query = state.field.as_ref().map(|f| f.shared.text().to_lowercase()).unwrap_or_default();
    clipboard::items().into_iter().enumerate()
        .filter(|(_, item)| item.caption.to_lowercase().contains(&query))
        .skip(state.offset).take(9).collect()
}

pub fn paint(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    STATE.with(|state| {
        let state = state.borrow();
        if state.field.is_none() { button(p, hits, theme, 400, INPUT, "Search clipboard history")?; }
        button(p, hits, theme, 401, Rect::new(14.0, 78.0, 156.0, 28.0),
            if state.confirm { "Confirm Delete all" } else { "Delete all" })?;
        if state.offset > 0 {
            line(p, theme, Rect::new(188.0, 78.0, 180.0, 28.0), &format!("From item {}", state.offset + 1), false)?;
        }
        for (slot, (_, item)) in rows(&state).into_iter().enumerate() {
            let y = 115.0 + slot as f32 * 36.0;
            line(p, theme, Rect::new(16.0, y, 280.0, 28.0), &item.caption, false)?;
            for (action, x, text) in [(0, 312.0, if item.pinned { "Unpin" } else { "Pin" }),
                (1, 382.0, "Paste"), (2, 452.0, "Drag")] {
                button(p, hits, theme, 410 + slot as u32 * 3 + action, Rect::new(x, y, 64.0, 28.0), text)?;
            }
        }
        Ok(())
    })
}

pub fn pointer(event: PointerEvent) {
    let (id, pressed) = match event {
        PointerEvent::Click { id, .. } => (id, false),
        PointerEvent::MouseDown { id, .. } => (id, true),
        _ => return,
    };
    if pressed != (id >= 410 && (id - 410) % 3 == 2) { return; }
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if island::tab_active() != Some(PanelId::Clipboard) { return; }
        match id {
            400 => focus(),
            401 => STATE.with(|s| {
                let mut s = s.borrow_mut();
                if s.confirm { clipboard::delete_all(); s.offset = 0; }
                s.confirm = !s.confirm;
            }),
            410..=436 => {
                let (slot, action) = ((id - 410) / 3, (id - 410) % 3);
                let row = STATE.with(|s| rows(&s.borrow()).get(slot as usize).map(|(index, _)| *index));
                if let Some(index) = row {
                    match action {
                        0 => clipboard::pin(index),
                        1 if clipboard::copy(index) => paste(),
                        2 => {
                            if let Some((kind, bytes)) = clipboard::payload(index) {
                                crate::file_shelf::drag_bytes(kind, bytes, false);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        island::redraw_tab();
    });
}

fn paste() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, KEYBD_EVENT_FLAGS};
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
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        state.offset = state.offset.saturating_add_signed(if delta < 0 { 1 } else { -1 })
            .min(clipboard::items().len().saturating_sub(1));
    });
    island::redraw_tab();
}
