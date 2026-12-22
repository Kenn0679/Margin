// Adapted from PixelPerch (MIT, (c) Rover1218)
//! The Island Panel's Calendar tab: the picked day on the left, the month on the right.

use std::cell::RefCell;
use std::ffi::c_void;

use windows::core::Result;
use windows::Win32::Foundation::HWND;

use super::button;
use crate::ics::Event;
use crate::reminders::Reminder;
use crate::ui::draw::Painter;
use crate::ui::edit_host::{FieldHost, KeyAction};
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::panel::PanelId;
use crate::ui::tokens::{FontWeight, Theme, TypeStyle};
use crate::ui::window::{CursorKind, HitMap, PointerEvent};
use crate::ui::Rect;
use crate::{calendar, date_input, island, reminders};

const HIT_WRITE: u32 = 300;
const HIT_FEEDS: u32 = 301;
const HIT_BACK: u32 = 302;
const HIT_ON: u32 = 303;
const HIT_SAVE_FEED: u32 = 304;
const HIT_TODAY: u32 = 305;
const HIT_DAY: u32 = 320;
const HIT_REMOVE: u32 = 370;

const AREA: Rect = Rect::new(16.0, 76.0, 508.0, 348.0);
const DAY_W: f32 = 196.0;
const GAP: f32 = 18.0;
const ROW: f32 = 25.0;
const INPUT: Rect = Rect::new(AREA.x, AREA.y + AREA.height - 30.0, DAY_W - 36.0, 30.0);
const LIST: Rect = Rect::new(AREA.x, AREA.y + 72.0, DAY_W, 216.0);

const GLYPH_BELL: char = '\u{EA8F}';
const GLYPH_EVENT: char = '\u{E787}';
const GLYPH_REMOVE: char = '\u{E711}';
const GLYPH_ADD: char = '\u{E710}';
const GLYPH_BACK: char = '\u{E76B}';
const GLYPH_ON: char = '\u{E76C}';
const GLYPH_LINK: char = '\u{E71B}';

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July",
    "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

#[derive(Default)]
struct State {
    field: Option<FieldHost>,
    feed_mode: bool,
    year: u16,
    month: u16,
    /// Days since 1601-01-01; none is today.
    selected: Option<u64>,
    message: String,
}
thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    /// The reminders on screen, for the remove buttons.
    static SHOWN: RefCell<Vec<(u64, String)>> = const { RefCell::new(Vec::new()) };
}

/// (year, month, day) of a day number.
fn parts(day: u64) -> (u16, u16, u16) {
    let label = date_input::label(day);
    let mut fields = label.split('-').map(|field| field.parse().unwrap_or(1));
    (fields.next().unwrap_or(1601), fields.next().unwrap_or(1), fields.next().unwrap_or(1))
}

fn month_start(year: u16, month: u16) -> u64 {
    date_input::from_parts(year, month, 1, 0, 0).unwrap_or_default() / 86_400
}

fn shift_month(year: u16, month: u16, step: i32) -> (u16, u16) {
    let idx = (i32::from(year) * 12 + i32::from(month) - 1 + step).clamp(1601 * 12, 9999 * 12 + 11);
    ((idx / 12) as u16, (idx % 12 + 1) as u16)
}

/// ISO week number. Day 0 was a Monday.
fn week(day: u64) -> u64 {
    let thursday = day - day % 7 + 3;
    (thursday - month_start(parts(thursday).0, 1)) / 7 + 1
}

fn distance(day: u64, today: u64) -> String {
    match day as i64 - today as i64 {
        0 => "Today".into(),
        1 => "Tomorrow".into(),
        -1 => "Yesterday".into(),
        n if n > 0 => format!("In {n} days"),
        n => format!("{} days ago", -n),
    }
}

pub fn open() {
    let (year, month, _) = parts(date_input::today());
    STATE.with(|state| *state.borrow_mut() = State { year, month, ..State::default() });
    reminders::configure();
    calendar::open();
}

pub fn close() {
    STATE.with(|state| *state.borrow_mut() = State::default());
    SHOWN.with(|shown| shown.borrow_mut().clear());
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
    if action != KeyAction::Launch { return; }
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(text) = s.field.as_ref().map(|f| f.shared.text()) else { return };
        if s.feed_mode {
            calendar::validate(text);
            return;
        }
        s.message = match reminders::add(&text, s.selected) {
            Ok(()) => {
                if let Some(field) = &s.field { field.shared.clear(); }
                "Reminder saved".into()
            }
            Err(message) => message,
        };
    });
    island::redraw_tab();
}

pub struct Input<'a> {
    pub today: u64,
    pub selected: u64,
    pub year: u16,
    pub month: u16,
    pub events: &'a [Event],
    pub reminders: &'a [Reminder],
    pub field_open: bool,
    pub feed_mode: bool,
    pub note: &'a str,
    pub save_feed: bool,
}

pub fn paint_tab(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    let events = calendar::events();
    let reminders = reminders::items();
    let (status, save_feed) = calendar::status();
    let reminder_error = reminders::error();
    let calendar_error = calendar::has_error();
    STATE.with(|s| {
        let s = s.borrow();
        let preview = s.field.as_ref().filter(|_| !s.feed_mode)
            .and_then(|f| reminders::summarize(&f.shared.text(), date_input::local_seconds()))
            .map(|(_, due)| format!("{}  {:02}:{:02}  ·  Enter", date_input::label(due / 86_400), due / 3600 % 24, due / 60 % 60));
        let note = preview.as_deref().unwrap_or_else(|| {
            if s.feed_mode {
                &status
            } else if !s.message.is_empty() {
                &s.message
            } else if let Some(err) = reminder_error {
                err
            } else if calendar_error {
                &status
            } else {
                ""
            }
        });
        let today = date_input::today();
        paint(p, hits, theme, &Input {
            today,
            selected: s.selected.unwrap_or(today),
            year: s.year,
            month: s.month,
            events: &events,
            reminders: &reminders,
            field_open: s.field.is_some(),
            feed_mode: s.feed_mode,
            note,
            save_feed: save_feed && s.feed_mode,
        })
    })
}

fn inter(weight: FontWeight, size: f32) -> TypeStyle {
    TypeStyle::inter(weight, size, 1.25)
}

fn text(align: TextAlign) -> TextOptions {
    TextOptions { align, valign: VertAlign::Center, ellipsis: true, ..TextOptions::single_line() }
}

pub fn paint(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Input<'_>) -> Result<()> {
    paint_day(p, hits, theme, input)?;
    paint_month(p, hits, theme, input)
}

fn paint_day(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Input<'_>) -> Result<()> {
    let pal = &theme.palette;
    let (_, _, day) = parts(input.selected);
    let number = day.to_string();
    let big = inter(FontWeight::SemiBold, 48.0);
    let width = p.measure_text(&number, big, TextOptions::single_line(), 120.0, 64.0)?.0.ceil() + 2.0;
    p.draw_text(&number, Rect::new(AREA.x, AREA.y, width, 58.0), big, pal.ink, text(TextAlign::Start))?;
    let side = Rect::new(AREA.x + width + 10.0, AREA.y + 8.0, DAY_W - width - 10.0, 20.0);
    p.draw_text(DAYS[(input.selected % 7) as usize], side, inter(FontWeight::SemiBold, 14.0), pal.accent, text(TextAlign::Start))?;
    let when = format!("{}  ·  W{}", distance(input.selected, input.today), week(input.selected));
    p.draw_text(&when, Rect::new(side.x, side.y + 22.0, side.width, 17.0), inter(FontWeight::Regular, 12.0), pal.text_muted, text(TextAlign::Start))?;

    // (time of day, title, the reminder it is), events first when all day.
    let mut rows: Vec<(Option<u64>, &str, Option<u64>)> = input.events.iter()
        .filter(|e| e.start / 86_400 == input.selected)
        .map(|e| ((!e.all_day).then_some(e.start % 86_400), e.title.as_str(), None))
        .chain(input.reminders.iter().filter(|r| r.due / 86_400 == input.selected)
            .map(|r| (Some(r.due % 86_400), r.title.as_str(), Some(r.due))))
        .collect();
    rows.sort_by_key(|row| row.0);
    let muted = inter(FontWeight::Regular, 12.0);
    let mut shown = Vec::new();
    if rows.is_empty() {
        p.draw_text("Nothing on this day", Rect::new(LIST.x, LIST.y, LIST.width, 20.0), muted, pal.text_muted, text(TextAlign::Start))?;
        if let Some(next) = input.reminders.iter().filter(|r| !r.delivered).min_by_key(|r| r.due) {
            let at = format!("Next: {}  {:02}:{:02}", date_input::label(next.due / 86_400), next.due / 3600 % 24, next.due / 60 % 60);
            p.draw_text(&at, Rect::new(LIST.x, LIST.y + 26.0, LIST.width, 18.0), inter(FontWeight::SemiBold, 12.0), pal.text_muted, text(TextAlign::Start))?;
            p.draw_text(&next.title, Rect::new(LIST.x, LIST.y + 44.0, LIST.width, 18.0), muted, pal.ink, text(TextAlign::Start))?;
        }
    }
    let most = (LIST.height / ROW) as usize;
    let fit = if rows.len() > most { most - 1 } else { most };
    for (i, (time, title, mine)) in rows.iter().take(fit).enumerate() {
        let line = Rect::new(LIST.x, LIST.y + ROW * i as f32, LIST.width, ROW);
        p.draw_glyph(if mine.is_some() { GLYPH_BELL } else { GLYPH_EVENT }, Rect::new(line.x, line.y, 14.0, ROW), 11.0, pal.accent)?;
        let at = time.map_or_else(|| "All day".to_owned(), |t| format!("{:02}:{:02}", t / 3600, t / 60 % 60));
        p.draw_text(&at, Rect::new(line.x + 20.0, line.y, 44.0, ROW), inter(FontWeight::SemiBold, 12.0), pal.ink, text(TextAlign::Start))?;
        p.draw_text(title, Rect::new(line.x + 68.0, line.y, line.width - 68.0 - 22.0, ROW), muted, pal.ink, text(TextAlign::Start))?;
        if let Some(due) = mine {
            let x = Rect::new(line.right() - 22.0, line.y, 22.0, ROW);
            p.draw_glyph(GLYPH_REMOVE, x, 9.0, pal.text_muted)?;
            hits.push_rect(HIT_REMOVE + shown.len() as u32, x, CursorKind::Hand);
            shown.push((*due, (*title).to_owned()));
        }
    }
    if rows.len() > fit {
        let more = format!("{} more", rows.len() - fit);
        p.draw_text(&more, Rect::new(LIST.x + 20.0, LIST.y + ROW * fit as f32, LIST.width - 20.0, ROW), muted, pal.text_muted, text(TextAlign::Start))?;
    }
    SHOWN.with(|s| *s.borrow_mut() = shown);

    if !input.note.is_empty() {
        p.draw_text(input.note, Rect::new(AREA.x, INPUT.y - 22.0, DAY_W - if input.save_feed { 56.0 } else { 0.0 }, 18.0),
            inter(FontWeight::SemiBold, 11.0), pal.text_muted, text(TextAlign::Start))?;
    }
    if input.save_feed {
        button(p, hits, theme, HIT_SAVE_FEED, Rect::new(AREA.x + DAY_W - 52.0, INPUT.y - 26.0, 52.0, 22.0), "Save")?;
    }
    if !input.field_open {
        p.fill_rounded_rect(INPUT, 15.0, pal.line)?;
        p.draw_glyph(GLYPH_ADD, Rect::new(INPUT.x + 10.0, INPUT.y, 14.0, INPUT.height), 10.0, pal.accent)?;
        let hint = if input.feed_mode { "Paste calendar link" } else { "Add a reminder" };
        p.draw_text(hint, Rect::new(INPUT.x + 31.0, INPUT.y, INPUT.width - 40.0, INPUT.height), muted, pal.text_muted, text(TextAlign::Start))?;
        hits.push_rounded(HIT_WRITE, INPUT, 15.0, CursorKind::Hand);
    }
    let link = Rect::new(AREA.x + DAY_W - 30.0, INPUT.y, 30.0, 30.0);
    if input.feed_mode {
        p.fill_rounded_rect(link, 15.0, pal.line)?;
    }
    p.draw_glyph(GLYPH_LINK, link, 13.0, if input.feed_mode { pal.accent } else { pal.text_muted })?;
    hits.push_rounded(HIT_FEEDS, link, 15.0, CursorKind::Hand);
    Ok(())
}

fn paint_month(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Input<'_>) -> Result<()> {
    let pal = &theme.palette;
    let right = Rect::new(AREA.x + DAY_W + GAP, AREA.y, AREA.width - DAY_W - GAP, AREA.height);
    let title = format!("{} {}", MONTHS[usize::from(input.month.clamp(1, 12) - 1)], input.year);
    p.draw_text(&title, Rect::new(right.x + 12.0, right.y, 160.0, 26.0), inter(FontWeight::SemiBold, 14.0), pal.ink, text(TextAlign::Start))?;
    for (id, glyph, x) in [(HIT_BACK, GLYPH_BACK, right.right() - 52.0), (HIT_ON, GLYPH_ON, right.right() - 26.0)] {
        let cell = Rect::new(x, right.y, 26.0, 26.0);
        p.draw_glyph(glyph, cell, 11.0, pal.ink)?;
        hits.push_rect(id, cell, CursorKind::Hand);
    }
    let (year, month, _) = parts(input.today);
    if (input.year, input.month) != (year, month) || input.selected != input.today {
        let pill = Rect::new(right.right() - 112.0, right.y + 2.0, 54.0, 22.0);
        p.fill_rounded_rect(pill, 11.0, pal.line)?;
        p.draw_text("Today", pill, inter(FontWeight::SemiBold, 11.0), pal.ink, text(TextAlign::Center))?;
        hits.push_rounded(HIT_TODAY, pill, 11.0, CursorKind::Hand);
    }

    let (column, names_y) = (right.width / 7.0, right.y + 28.0);
    let row = (right.height - 46.0) / 6.0;
    for (i, name) in DAYS.iter().enumerate() {
        p.draw_text(&name[..3], Rect::new(right.x + column * i as f32, names_y, column, 18.0),
            inter(FontWeight::SemiBold, 11.0), pal.text_muted, text(TextAlign::Center))?;
    }
    let first = month_start(input.year, input.month);
    let next = shift_month(input.year, input.month, 1);
    let end = month_start(next.0, next.1);
    let start = first - first % 7;
    for i in 0..42u64 {
        let day = start + i;
        let cell = Rect::new(right.x + column * (i % 7) as f32, names_y + 18.0 + row * (i / 7) as f32, column, row);
        let mark = Rect::new(cell.x + (column - 26.0) / 2.0, cell.y + (row - 26.0) / 2.0, 26.0, 26.0);
        let today = day == input.today;
        let color = if today {
            p.fill_rounded_rect(mark, 13.0, pal.accent)?;
            pal.solid
        } else {
            if day == input.selected {
                p.fill_rounded_rect(mark, 13.0, pal.line)?;
            }
            if (first..end).contains(&day) { pal.ink } else { pal.text_muted }
        };
        let weight = if today || day == input.selected { FontWeight::SemiBold } else { FontWeight::Regular };
        p.draw_text(&parts(day).2.to_string(), cell, inter(weight, 12.0), color, text(TextAlign::Center))?;
        let mine = input.reminders.iter().any(|r| !r.delivered && r.due / 86_400 == day).then_some(pal.accent);
        let dots: Vec<_> = mine.into_iter()
            .chain(input.events.iter().filter(|e| e.start / 86_400 == day).map(|_| pal.text_muted))
            .take(3)
            .collect();
        for (k, dot) in dots.iter().enumerate() {
            let x = cell.x + column / 2.0 + (k as f32 - (dots.len() as f32 - 1.0) / 2.0) * 5.0;
            p.fill_circle(crate::ui::Point::new(x, mark.bottom() + 3.0), 1.8, *dot)?;
        }
        hits.push_rect(HIT_DAY + i as u32, cell, CursorKind::Hand);
    }
    Ok(())
}

pub fn pointer(event: PointerEvent) {
    let PointerEvent::Click { id, .. } = event else { return };
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if island::tab_active() != Some(PanelId::Calendar) { return; }
        match id {
            HIT_WRITE => focus(),
            HIT_FEEDS => STATE.with(|s| {
                let mut s = s.borrow_mut();
                s.feed_mode = !s.feed_mode;
                s.field.take();
                s.message.clear();
            }),
            HIT_BACK => turn(-1),
            HIT_ON => turn(1),
            HIT_SAVE_FEED => calendar::save_candidate(),
            HIT_TODAY => go_to(date_input::today()),
            HIT_DAY..=361 => STATE.with(|s| {
                let mut s = s.borrow_mut();
                let first = month_start(s.year, s.month);
                let day = first - first % 7 + u64::from(id - HIT_DAY);
                s.selected = Some(day);
                (s.year, s.month, _) = parts(day);
            }),
            HIT_REMOVE.. => {
                let shown = SHOWN.with(|s| s.borrow().get((id - HIT_REMOVE) as usize).cloned());
                if let Some((due, title)) = shown {
                    if let Err(message) = reminders::remove(due, &title) {
                        STATE.with(|s| s.borrow_mut().message = message);
                    }
                }
            }
            _ => {}
        }
        island::redraw_tab();
    });
}

fn go_to(day: u64) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.selected = Some(day);
        (s.year, s.month, _) = parts(day);
    });
}

fn turn(step: i32) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        (s.year, s.month) = shift_month(s.year, s.month, step);
    });
}

pub fn wheel(delta: i32) {
    turn(if delta < 0 { 1 } else { -1 });
    island::redraw_tab();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_iso_weeks_from_the_thursday() {
        let day = |y, m, d| date_input::from_parts(y, m, d, 0, 0).unwrap() / 86_400;
        assert_eq!(week(day(2026, 1, 1)), 1);
        assert_eq!(week(day(2026, 12, 14)), 51);
        assert_eq!(week(day(2027, 1, 1)), 53);
        assert_eq!(day(2026, 12, 14) % 7, 0, "day 0 is a Monday");
    }
}
