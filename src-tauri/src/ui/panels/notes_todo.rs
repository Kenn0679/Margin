// Adapted from PixelPerch (MIT, (c) Rover1218)
//! The Island Panel's Notes & Todo tab: a line to write on, and the list under it.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::Path;

use windows::core::Result;
use windows::Win32::Foundation::HWND;

use crate::island;
use crate::ui::draw::Painter;
use crate::ui::edit_host::{FieldHost, KeyAction};
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::panel::PanelId;
use crate::ui::tokens::{FontWeight, Theme, TypeStyle};
use crate::ui::window::{CursorKind, HitMap, PointerEvent};
use crate::ui::Rect;

const HIT_WRITE: u32 = 521;
const HIT_TODO: u32 = 522;
const HIT_NOTES: u32 = 523;
const HIT_DONE_LINE: u32 = 530;
const HIT_CLEAR_DONE: u32 = 531;
const HIT_TICK: u32 = 600;
const HIT_REMOVE: u32 = 800;

const PILL: Rect = Rect::new(16.0, 80.0, 508.0, 32.0);
const INPUT: Rect = Rect::new(47.0, 82.0, 463.0, 28.0);
const LIST: Rect = Rect::new(16.0, 120.0, 508.0, 336.0);
const ROW: f32 = 30.0;
const STEP: f32 = 33.0;

const GLYPH_ADD: char = '\u{E710}';
const GLYPH_OPEN: char = '\u{E739}';
const GLYPH_TICKED: char = '\u{E73A}';
const GLYPH_REMOVE: char = '\u{E711}';
const GLYPH_FOLDED: char = '\u{E76C}';
const GLYPH_UNFOLDED: char = '\u{E70D}';

#[derive(Default)]
struct State {
    field: Option<FieldHost>,
    notes_mode: bool,
    tasks: Option<Vec<crate::todo::Task>>,
    done_open: bool,
    error: Option<&'static str>,
}

impl State {
    fn open_tasks(&mut self, path: &Path) {
        match crate::kept::load(path) {
            Ok(tasks) => {
                self.tasks = Some(tasks);
                self.error = None;
            }
            Err(err) => {
                crate::logger::warn(format!("todo: {err}"));
                self.tasks = None;
                self.error = Some("Could not read");
            }
        }
    }

    fn add_task(&mut self, path: &Path, task: crate::todo::Task) -> bool {
        let Some(tasks) = self.tasks.as_mut() else {
            self.error = Some("Could not read");
            return false;
        };
        if tasks.len() >= 200 {
            self.error = Some("Could not save");
            return false;
        }
        tasks.push(task);
        if let Err(err) = crate::kept::save(path, tasks) {
            crate::logger::warn(format!("todo: {err}"));
            tasks.pop();
            self.error = Some("Could not save");
            false
        } else {
            self.error = None;
            true
        }
    }

    /// Applies a change to the tasks and keeps it only if it reaches the disk.
    fn change_tasks(&mut self, path: &Path, change: impl FnOnce(&mut Vec<crate::todo::Task>)) {
        let Some(tasks) = self.tasks.as_ref() else {
            self.error = Some("Could not read");
            return;
        };
        let mut next = tasks.clone();
        change(&mut next);
        if let Err(err) = crate::kept::save(path, &next) {
            crate::logger::warn(format!("todo: {err}"));
            self.error = Some("Could not save");
        } else {
            self.tasks = Some(next);
            self.error = None;
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    static OFFSET: Cell<usize> = const { Cell::new(0) };
    /// The keys of the rows on screen: a task's index or a note's.
    static SHOWN: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

pub fn open() {
    OFFSET.set(0);
    STATE.with(|state| state.borrow_mut().open_tasks(&crate::todo::path()));
}

pub fn close() {
    STATE.with(|state| *state.borrow_mut() = State::default());
    SHOWN.with(|shown| shown.borrow_mut().clear());
}

fn focus() {
    let Some((origin, dpi)) = island::tab_origin() else { return };
    let theme = Theme::from_config(&crate::config::current_payload().config);
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let placeholder = if state.notes_mode { "Add a note" } else { "Add a task, e.g. pay rent Friday" };
        let owner = HWND(island::hwnd() as *mut c_void);
        let field = FieldHost::create(owner, &theme, dpi, placeholder, 512, key, island::redraw_tab, || {});
        if let Some(field) = field {
            field.place(origin, dpi, INPUT);
            if field.shared.focus() {
                state.field = Some(field);
            }
        }
    });
}

fn key(action: KeyAction) {
    if island::tab_active() != Some(PanelId::NotesTodo) {
        return;
    }
    if action == KeyAction::Close {
        island::close_tab();
        return;
    }
    if action != KeyAction::Launch {
        return;
    }
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let Some(text) = state.field.as_ref().map(|field| field.shared.text()) else { return };
        let saved = if state.notes_mode {
            let ok = crate::notes::add_item(text).is_ok();
            state.error = (!ok).then_some("Could not save");
            ok
        } else {
            let Some(task) = crate::todo::parse(&text) else { return };
            state.add_task(&crate::todo::path(), task)
        };
        if let Some(field) = state.field.as_ref().filter(|_| saved) {
            field.shared.clear();
        }
    });
    island::redraw_tab();
}

pub struct Row {
    /// Index of the task or note in its list.
    pub key: usize,
    pub text: String,
    pub done: bool,
    /// The day it is due and whether that has passed.
    pub due: Option<(String, bool)>,
}

pub struct Input {
    pub notes_mode: bool,
    /// Open rows first, then the done ones.
    pub rows: Vec<Row>,
    pub done_open: bool,
    pub field_open: bool,
    pub error: Option<&'static str>,
    pub offset: usize,
}

fn due_text(due: u64, today: u64) -> String {
    match due as i64 - today as i64 {
        0 => "Today".into(),
        1 => "Tomorrow".into(),
        -1 => "Yesterday".into(),
        _ => crate::date_input::label(due),
    }
}

fn rows(state: &State) -> Vec<Row> {
    let mut rows: Vec<Row> = if state.notes_mode {
        crate::notes::current_payload().items.into_iter().enumerate()
            .map(|(key, note)| Row { key, text: note.text, done: note.done, due: None })
            .collect()
    } else {
        let today = crate::date_input::today();
        state.tasks.as_deref().unwrap_or_default().iter().enumerate()
            .map(|(key, task)| Row {
                key,
                text: task.text.clone(),
                done: task.done,
                due: task.due.filter(|_| !task.done).map(|due| (due_text(due, today), due < today)),
            })
            .collect()
    };
    rows.sort_by_key(|row| row.done);
    rows
}

pub fn paint_tab(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    let input = STATE.with(|state| {
        let state = state.borrow();
        let error = if state.notes_mode {
            state.error.or_else(|| (!crate::notes::current_payload().available).then_some("Could not read"))
        } else {
            state.error
        };
        Input {
            notes_mode: state.notes_mode,
            rows: rows(&state),
            done_open: state.done_open,
            field_open: state.field.is_some(),
            error,
            offset: OFFSET.get(),
        }
    });
    paint(p, hits, theme, &input)
}

fn inter(weight: FontWeight, size: f32) -> TypeStyle {
    TypeStyle::inter(weight, size, 1.25)
}

fn text(align: TextAlign) -> TextOptions {
    TextOptions { align, valign: VertAlign::Center, ellipsis: true, ..TextOptions::single_line() }
}

/// One line of the list: a row, or the fold over the done ones.
enum Line<'a> {
    Item(&'a Row),
    Fold(usize),
}

pub fn paint(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Input) -> Result<()> {
    let pal = &theme.palette;
    for (id, label, x, on) in [(HIT_TODO, "Todo", 16.0, !input.notes_mode), (HIT_NOTES, "Notes", 80.0, input.notes_mode)] {
        let tab = Rect::new(x, 46.0, 60.0, 26.0);
        if on {
            p.fill_rounded_rect(tab, 13.0, pal.line)?;
        }
        p.draw_text(label, tab, inter(FontWeight::SemiBold, 12.0), if on { pal.ink } else { pal.text_muted }, text(TextAlign::Center))?;
        hits.push_rounded(id, tab, 13.0, CursorKind::Hand);
    }
    if let Some(error) = input.error {
        p.draw_text(error, Rect::new(152.0, 46.0, 372.0, 26.0), inter(FontWeight::Regular, 12.0), pal.accent, text(TextAlign::End))?;
    }
    p.fill_rounded_rect(PILL, 16.0, pal.line)?;
    p.draw_glyph(GLYPH_ADD, Rect::new(PILL.x + 10.0, PILL.y, 14.0, PILL.height), 10.0, pal.accent)?;
    if !input.field_open {
        let hint = if input.notes_mode { "Add a note" } else { "Add a task, e.g. pay rent Friday" };
        p.draw_text(hint, INPUT, inter(FontWeight::Regular, 12.5), pal.text_muted, text(TextAlign::Start))?;
        hits.push_rounded(HIT_WRITE, PILL, 16.0, CursorKind::Hand);
    }

    let open = input.rows.iter().filter(|row| !row.done).count();
    let done = input.rows.len() - open;
    let lines: Vec<Line<'_>> = input.rows[..open].iter().map(Line::Item)
        .chain((done > 0).then_some(Line::Fold(done)))
        .chain(input.rows[open..].iter().filter(|_| input.done_open).map(Line::Item))
        .collect();
    if lines.is_empty() {
        let empty = match (input.error.is_some(), input.notes_mode) {
            (true, true) => "Could not read notes",
            (true, false) => "Could not read tasks",
            (false, true) => "No notes yet",
            (false, false) => "Nothing to do",
        };
        p.draw_text(empty, Rect::new(LIST.x, LIST.y + 8.0, LIST.width, ROW), inter(FontWeight::Regular, 12.5),
            if input.error.is_some() { pal.accent } else { pal.text_muted }, text(TextAlign::Center))?;
    }
    let fit = (LIST.height / STEP) as usize;
    let mut shown = Vec::new();
    for (slot, line) in lines.iter().skip(input.offset.min(lines.len().saturating_sub(1))).take(fit).enumerate() {
        let row = Rect::new(LIST.x, LIST.y + STEP * slot as f32, LIST.width, ROW);
        let tick = Rect::new(row.x, row.y, 30.0, ROW);
        match line {
            Line::Fold(done) => {
                p.draw_glyph(if input.done_open { GLYPH_UNFOLDED } else { GLYPH_FOLDED }, tick, 10.0, pal.text_muted)?;
                p.draw_text(&format!("{done} done"), Rect::new(row.x + 34.0, row.y, 120.0, ROW),
                    inter(FontWeight::SemiBold, 12.0), pal.text_muted, text(TextAlign::Start))?;
                hits.push_rect(HIT_DONE_LINE, Rect::new(row.x, row.y, row.width - 80.0, ROW), CursorKind::Hand);
                if input.done_open {
                    let clear = Rect::new(row.right() - 66.0, row.y + 3.0, 66.0, ROW - 6.0);
                    p.fill_rounded_rect(clear, clear.height / 2.0, pal.line)?;
                    p.draw_text("Clear", clear, inter(FontWeight::SemiBold, 11.5), pal.ink, text(TextAlign::Center))?;
                    hits.push_rounded(HIT_CLEAR_DONE, clear, clear.height / 2.0, CursorKind::Hand);
                }
            }
            Line::Item(item) => {
                p.draw_glyph(if item.done { GLYPH_TICKED } else { GLYPH_OPEN }, tick, 14.0, if item.done { pal.accent } else { pal.ink })?;
                let remove = Rect::new(row.right() - 26.0, row.y, 26.0, ROW);
                let due_width = item.due.as_ref().map_or(0.0, |_| 84.0);
                p.draw_text(&item.text, Rect::new(row.x + 34.0, row.y, remove.x - row.x - 40.0 - due_width, ROW),
                    inter(FontWeight::Regular, 13.0), if item.done { pal.text_muted } else { pal.ink }, text(TextAlign::Start))?;
                if let Some((due, late)) = &item.due {
                    p.draw_text(due, Rect::new(remove.x - due_width - 2.0, row.y, due_width, ROW),
                        inter(FontWeight::Regular, 11.5), if *late { pal.accent } else { pal.text_muted }, text(TextAlign::End))?;
                }
                p.draw_glyph(GLYPH_REMOVE, remove, 10.0, pal.text_muted)?;
                let id = shown.len() as u32;
                hits.push_rect(HIT_TICK + id, Rect::new(row.x, row.y, remove.x - row.x, ROW), CursorKind::Hand);
                hits.push_rect(HIT_REMOVE + id, remove, CursorKind::Hand);
                shown.push(item.key);
            }
        }
    }
    SHOWN.with(|s| *s.borrow_mut() = shown);
    Ok(())
}

/// Applies a change to the tasks and keeps it only if it reaches the disk.
fn change_tasks(change: impl FnOnce(&mut Vec<crate::todo::Task>)) {
    STATE.with(|state| state.borrow_mut().change_tasks(&crate::todo::path(), change));
}

fn shown_key(row: u32) -> Option<usize> {
    SHOWN.with(|shown| shown.borrow().get(row as usize).copied())
}

fn note_id(row: u32) -> Option<String> {
    let key = shown_key(row)?;
    crate::notes::current_payload().items.get(key).map(|note| note.id.clone())
}

fn switch(notes_mode: bool) {
    OFFSET.set(0);
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.field.take();
        state.notes_mode = notes_mode;
        state.error = if !notes_mode && state.tasks.is_none() { Some("Could not read") } else { None };
    });
}

pub fn pointer(event: PointerEvent) {
    let PointerEvent::Click { id, .. } = event else { return };
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if island::tab_active() != Some(PanelId::NotesTodo) { return; }
        let notes_mode = STATE.with(|state| state.borrow().notes_mode);
        match id {
            HIT_WRITE => focus(),
            HIT_TODO => switch(false),
            HIT_NOTES => switch(true),
            HIT_DONE_LINE => STATE.with(|state| {
                let mut state = state.borrow_mut();
                state.done_open = !state.done_open;
            }),
            HIT_CLEAR_DONE if notes_mode => {
                for note in crate::notes::current_payload().items.into_iter().filter(|note| note.done) {
                    let failed = crate::notes::remove_item(note.id).is_err();
                    STATE.with(|state| state.borrow_mut().error = failed.then_some("Could not save"));
                }
            }
            HIT_CLEAR_DONE => change_tasks(|tasks| tasks.retain(|task| !task.done)),
            HIT_TICK..HIT_REMOVE if notes_mode => {
                if let Some(note) = note_id(id - HIT_TICK) {
                    let failed = crate::notes::toggle_item(note).is_err();
                    STATE.with(|state| state.borrow_mut().error = failed.then_some("Could not save"));
                }
            }
            HIT_TICK..HIT_REMOVE => {
                if let Some(key) = shown_key(id - HIT_TICK) {
                    change_tasks(|tasks| if let Some(task) = tasks.get_mut(key) { task.done = !task.done });
                }
            }
            HIT_REMOVE.. if notes_mode => {
                if let Some(note) = note_id(id - HIT_REMOVE) {
                    let failed = crate::notes::remove_item(note).is_err();
                    STATE.with(|state| state.borrow_mut().error = failed.then_some("Could not save"));
                }
            }
            HIT_REMOVE.. => {
                if let Some(key) = shown_key(id - HIT_REMOVE) {
                    change_tasks(|tasks| if key < tasks.len() { tasks.remove(key); });
                }
            }
            _ => {}
        }
        island::redraw_tab();
    });
}

pub fn wheel(delta: i32) {
    let count = STATE.with(|state| rows(&state.borrow()).len());
    OFFSET.set(OFFSET.get().saturating_add_signed(if delta < 0 { 1 } else { -1 }).min(count.saturating_sub(1)));
    island::redraw_tab();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn locked_tasks_are_not_overwritten_and_reload_when_unlocked() {
        let dir = std::env::temp_dir().join(format!("margin-todo-a1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("todo.json");
        let existing = vec![crate::todo::Task { text: "keep".into(), due: None, done: false }];
        crate::kept::save(&path, &existing).unwrap();

        let lock = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&path).unwrap();
        let mut state = State::default();
        state.open_tasks(&path);
        assert!(state.tasks.is_none());
        assert_eq!(state.error, Some("Could not read"));
        assert!(!state.add_task(&path, crate::todo::Task { text: "new".into(), due: None, done: false }));
        state.change_tasks(&path, |tasks| tasks.clear());
        drop(lock);

        assert_eq!(crate::kept::load::<Vec<crate::todo::Task>>(&path).unwrap(), existing);
        state.open_tasks(&path);
        assert_eq!(state.error, None);
        assert_eq!(state.tasks.as_ref(), Some(&existing));

        let lock = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&path).unwrap();
        state.change_tasks(&path, |tasks| tasks[0].done = true);
        assert_eq!(state.error, Some("Could not save"));
        assert_eq!(state.tasks.as_ref(), Some(&existing));
        drop(lock);
        assert_eq!(crate::kept::load::<Vec<crate::todo::Task>>(&path).unwrap(), existing);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
