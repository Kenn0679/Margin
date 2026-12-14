use std::cell::RefCell;
use std::ffi::c_void;

use windows::core::Result;
use windows::Win32::Foundation::HWND;

use crate::island;
use crate::ui::{draw::Painter, edit_host::{FieldHost, KeyAction}, panel::PanelId, tokens::Theme,
    window::{HitMap, PointerEvent}, Rect};
use super::{button, line};

const INPUT: Rect = Rect { x: 14.0, y: 46.0, width: 512.0, height: 32.0 };
const MODE: u32 = 520;
const TASK: u32 = 530;
const NOTE: u32 = 550;

#[derive(Default)]
struct State {
    field: Option<FieldHost>,
    todo_mode: bool,
    tasks: Vec<crate::todo::Task>,
    done_open: bool,
    error: bool,
}

thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

pub fn open() {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.tasks = crate::kept::load(&crate::todo::path()).unwrap_or_default();
    });
}

pub fn close() {
    STATE.with(|state| *state.borrow_mut() = State::default());
}

fn focus() {
    if island::tab_active() != Some(PanelId::NotesTodo) {
        return;
    }
    let Some((origin, dpi)) = island::tab_origin() else { return };
    let theme = Theme::from_config(&crate::config::current_payload().config);
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let placeholder = if state.todo_mode { "Add a task, e.g. pay rent Friday" } else { "Add a note" };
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
    if action == KeyAction::Launch {
        STATE.with(|state| {
            let mut state = state.borrow_mut();
            let Some(text) = state.field.as_ref().map(|field| field.shared.text()) else { return };
            let saved = if state.todo_mode {
                let Some(task) = crate::todo::parse(&text) else { return };
                if state.tasks.len() >= 200 {
                    false
                } else {
                    state.tasks.push(task);
                    if crate::kept::save(&crate::todo::path(), &state.tasks).is_ok() {
                        true
                    } else {
                        state.tasks.pop();
                        false
                    }
                }
            } else {
                crate::notes::add_item(text).is_ok()
            };
            state.error = !saved;
            if let Some(field) = state.field.as_ref().filter(|_| saved) {
                field.shared.clear();
            }
        });
        island::redraw_tab();
    }
}

pub fn paint(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    STATE.with(|state| {
        let state = state.borrow();
        if state.field.is_none() {
            button(p, hits, theme, MODE + 1, INPUT, "Add a note or task")?;
        }
        button(p, hits, theme, MODE, Rect::new(14.0, 86.0, 164.0, 28.0),
            if state.todo_mode { "Show Notes" } else { "Show Todo" })?;
        if state.error {
            line(p, theme, Rect::new(188.0, 86.0, 330.0, 28.0), "Could not save", false)?;
        }
        if state.todo_mode {
            let mut rows = 0;
            let today = crate::date_input::today();
            for (index, task) in state.tasks.iter().enumerate().filter(|(_, task)| !task.done || state.done_open).take(9) {
                let row = Rect::new(14.0, 124.0 + rows as f32 * 32.0, 512.0, 28.0);
                let checked = if task.done { "☑" } else { "☐" };
                let due = task.due.map(crate::date_input::label).unwrap_or_default();
                let text = format!("{checked}  {}  {due}", task.text);
                button(p, hits, theme, 600 + index as u32, row, &text)?;
                if task.due.is_some_and(|due| due < today) && !task.done {
                    p.fill_rect(Rect::new(row.x, row.y + 4.0, 2.0, 20.0), theme.palette.accent)?;
                }
                rows += 1;
            }
            let complete = state.tasks.iter().filter(|task| task.done).count();
            if complete != 0 {
                button(p, hits, theme, TASK, Rect::new(14.0, 124.0 + rows as f32 * 32.0, 120.0, 28.0),
                    &format!("{complete} done"))?;
            }
        } else {
            for (index, note) in crate::notes::current_payload().items.iter().take(10).enumerate() {
                button(p, hits, theme, NOTE + index as u32, Rect::new(14.0, 124.0 + index as f32 * 32.0, 512.0, 28.0),
                    &note.text)?;
            }
        }
        Ok(())
    })
}

pub fn pointer(event: PointerEvent) {
    let PointerEvent::Click { id, .. } = event else { return };
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if island::tab_active() != Some(PanelId::NotesTodo) { return; }
        match id {
            MODE => STATE.with(|state| {
                let mut state = state.borrow_mut();
                state.field.take();
                state.todo_mode = !state.todo_mode;
            }),
            521 => focus(),
            TASK => STATE.with(|state| {
                let mut state = state.borrow_mut();
                state.done_open = !state.done_open;
            }),
            550..560 => {
                if let Some(note) = crate::notes::current_payload().items.get((id - NOTE) as usize) {
                    let _ = crate::notes::toggle_item(note.id.clone());
                }
            }
            600..800 => STATE.with(|state| {
                let mut state = state.borrow_mut();
                let index = (id - 600) as usize;
                if let Some(task) = state.tasks.get_mut(index) {
                    task.done = !task.done;
                    if crate::kept::save(&crate::todo::path(), &state.tasks).is_err() {
                        state.tasks[index].done = !state.tasks[index].done;
                        state.error = true;
                    }
                }
            }),
            _ => {}
        }
        island::redraw_tab();
    });
}
