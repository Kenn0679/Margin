use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Task {
    pub text: String,
    pub due: Option<u64>,
    pub done: bool,
}

pub fn path() -> PathBuf {
    crate::config::config_dir().join("todo.json")
}

pub fn parse(raw: &str) -> Option<Task> {
    let (text, due) = crate::date_input::todo_due(raw, crate::date_input::today());
    let text = crate::notes::sanitize_note_text(text);
    (!text.is_empty()).then_some(Task { text, due, done: false })
}
