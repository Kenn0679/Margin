use std::cell::RefCell;
use std::ffi::c_void;
use windows::core::Result;
use windows::Win32::Foundation::HWND;

use crate::{calendar, date_input, island, reminders};
use crate::ui::{draw::Painter, edit_host::{FieldHost, KeyAction}, panel::PanelId, tokens::Theme,
    window::{HitMap, PointerEvent}, Rect};
use super::{button, line};

const INPUT: Rect = Rect { x: 14.0, y: 45.0, width: 512.0, height: 30.0 };

#[derive(Default)]
struct State {
    field: Option<FieldHost>,
    feed_mode: bool,
    year: u16,
    month: u16,
    selected: Option<u64>,
    message: String,
}
thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

pub fn open() {
    let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    STATE.with(|state| *state.borrow_mut() = State { year: now.wYear, month: now.wMonth, ..State::default() });
    calendar::open();
}
pub fn close() {
    STATE.with(|state| *state.borrow_mut() = State::default());
    calendar::close();
}

fn focus() {
    let Some((position, dpi)) = island::tab_origin() else { return };
    let theme = Theme::from_config(&crate::config::current_payload().config);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let label = if s.feed_mode { "Paste a read-only HTTPS calendar URL" } else { "Add a reminder, e.g. tea in 5 min" };
        let owner = HWND(island::hwnd() as *mut c_void);
        let field = FieldHost::create(owner, &theme, dpi, label, 4096, key, island::redraw_tab, || {});
        if let Some(field) = field {
            field.place(position, dpi, INPUT);
            if field.shared.focus() { s.field = Some(field); }
        }
    });
}

fn key(action: KeyAction) {
    if island::tab_active() != Some(PanelId::Calendar) { return; }
    if action == KeyAction::Close { island::close_tab(); return; }
    if action == KeyAction::Launch {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let Some(text) = s.field.as_ref().map(|f| f.shared.text()) else { return };
            if s.feed_mode {
                calendar::validate(text);
            } else {
                s.message = match reminders::add(&text) {
                    Ok(()) => {
                        if let Some(field) = &s.field { field.shared.clear(); }
                        "Reminder saved".into()
                    }
                    Err(message) => message,
                };
            }
        });
        island::redraw_tab();
    }
}

fn month_start(year: u16, month: u16) -> u64 {
    date_input::from_parts(year, month, 1, 0, 0).unwrap_or_default() / 86_400
}
fn shift_month(year: u16, month: u16, step: i32) -> (u16, u16) {
    let idx = (i32::from(year) * 12 + i32::from(month) - 1 + step).clamp(1601 * 12, 9999 * 12 + 11);
    ((idx / 12) as u16, (idx % 12 + 1) as u16)
}

pub fn paint(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    STATE.with(|s| {
        let s = s.borrow();
        if s.field.is_none() {
            button(p, hits, theme, 300, INPUT, if s.feed_mode { "Paste calendar link" } else { "Add reminder" })?;
        }
        button(p, hits, theme, 301, Rect::new(14.0, 82.0, 140.0, 28.0), if s.feed_mode { "Reminders" } else { "Calendar feeds" })?;
        let (status, save_feed) = calendar::status();
        if save_feed && s.feed_mode {
            button(p, hits, theme, 304, Rect::new(420.0, 82.0, 106.0, 28.0), "Save feed")?;
        }
        let preview = s.field.as_ref().filter(|_| !s.feed_mode).and_then(|f|
            reminders::summarize(&f.shared.text(), date_input::local_seconds())).map(|(_, due)| {
                format!("Understood as {} {:02}:{:02}", date_input::label(due / 86_400), due / 3600 % 24, due / 60 % 60)
            });
        let feedback = preview.as_deref().unwrap_or(if s.feed_mode { &status } else { &s.message });
        line(p, theme, Rect::new(164.0, 82.0, 252.0, 28.0), feedback, false)?;
        for (id, x, label) in [(302, 14.0, "‹"), (303, 492.0, "›")] {
            button(p, hits, theme, id, Rect::new(x, 118.0, 34.0, 28.0), label)?;
        }
        line(p, theme, Rect::new(62.0, 118.0, 400.0, 28.0), &format!("{:04}-{:02}", s.year, s.month), false)?;
        let start = month_start(s.year, s.month);
        let next = shift_month(s.year, s.month, 1);
        let days = month_start(next.0, next.1).saturating_sub(start).min(31);
        let events = calendar::events();
        let reminders = reminders::items();
        for (index, name) in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].iter().enumerate() {
            line(p, theme, Rect::new(24.0 + 73.0 * index as f32, 150.0, 68.0, 24.0), name, false)?;
        }
        for day in 0..days {
            let cell = start % 7 + day;
            let y = 180.0 + (cell / 7) as f32 * 29.0;
            let x = 14.0 + (cell % 7) as f32 * 73.0;
            let exact = start + day;
            let marked = events.iter().any(|event| event.start / 86_400 == exact)
                || reminders.iter().any(|reminder| reminder.due / 86_400 == exact);
            let label = format!("{}{}", day + 1, if marked { " ·" } else { "" });
            button(p, hits, theme, 320 + day as u32, Rect::new(x, y, 68.0, 26.0), &label)?;
        }
        let selected = s.selected.unwrap_or_else(date_input::today);
        let titles = events.iter().filter(|event| event.start / 86_400 == selected).map(|event| event.title.as_str())
            .chain(reminders.iter().filter(|reminder| reminder.due / 86_400 == selected).map(|reminder| reminder.title.as_str()));
        for (index, title) in titles.take(4).enumerate() {
            line(p, theme, Rect::new(14.0, 365.0 + index as f32 * 23.0, 512.0, 21.0), title, false)?;
        }
        Ok(())
    })
}

pub fn pointer(event: PointerEvent) {
    let PointerEvent::Click { id, .. } = event else { return };
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if island::tab_active() != Some(PanelId::Calendar) { return; }
        match id {
            300 => focus(),
            301 => STATE.with(|s| { let mut s = s.borrow_mut(); s.feed_mode = !s.feed_mode; s.field.take(); }),
            302 | 303 => STATE.with(|s| {
                let mut s = s.borrow_mut();
                (s.year, s.month) = shift_month(s.year, s.month, if id == 302 { -1 } else { 1 });
            }),
            304 => calendar::save_candidate(),
            320..=350 => STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.selected = Some(month_start(s.year, s.month) + u64::from(id - 320));
            }),
            _ => {}
        }
        island::redraw_tab();
    });
}
