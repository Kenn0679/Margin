use serde::{Deserialize, Serialize};

use super::draw::Painter;
use super::window::{HitMap, PointerEvent};
use windows::core::Result;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelId {
    Music,
    Search,
    Widgets,
    NotesTodo,
    Calendar,
    Clipboard,
    FileShelf,
    QuickControls,
    TaskManager,
    Notifications,
    ScreenTime,
    Tools,
}

impl PanelId {
    pub const ALL: &[Self] = &[Self::Music, Self::Search, Self::Widgets, Self::NotesTodo, Self::Calendar, Self::Clipboard, Self::FileShelf, Self::QuickControls, Self::TaskManager, Self::Notifications, Self::ScreenTime, Self::Tools];

    pub fn key(self) -> &'static str {
        match self {
            Self::Music => "music", Self::Search => "search", Self::Widgets => "widgets",
            Self::NotesTodo => "notes_todo", Self::Calendar => "calendar",
            Self::Clipboard => "clipboard", Self::FileShelf => "file_shelf", Self::QuickControls => "quick_controls",
            Self::TaskManager => "task_manager", Self::Notifications => "notifications", Self::ScreenTime => "screen_time", Self::Tools => "tools",
        }
    }

    /// Segoe Fluent Icons code point, as PixelPerch's tab row uses.
    pub fn glyph(self) -> char {
        match self {
            Self::Music => '\u{E8D6}', Self::Search => '\u{E721}', Self::Widgets => '\u{ECA5}',
            Self::NotesTodo => '\u{E70B}', Self::Calendar => '\u{E787}', Self::Clipboard => '\u{E77F}',
            Self::FileShelf => '\u{E7B8}', Self::QuickControls => '\u{E713}', Self::TaskManager => '\u{E9D9}',
            Self::Notifications => '\u{EA8F}', Self::ScreenTime => '\u{E823}', Self::Tools => '\u{E90F}',
        }
    }

    /// Base Island Panel height in DIPs. Search, Quick Controls and Tools fit what they show
    /// (`panels::height`).
    pub fn height(self) -> f32 {
        match self {
            Self::Music => 290.0,
            Self::Widgets => 312.0,
            _ => 470.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Music => "Music",
            Self::Search => "Search",
            Self::Widgets => "Widgets",
            Self::NotesTodo => "Notes & Todo",
            Self::Calendar => "Calendar", Self::Clipboard => "Clipboard", Self::FileShelf => "File Shelf", Self::QuickControls => "Quick Controls",
            Self::TaskManager => "Task Manager", Self::Notifications => "Notifications", Self::ScreenTime => "Screen Time", Self::Tools => "Tools",
        }
    }

}

pub trait Panel {
    type Scene<'a>;

    fn open(&mut self);
    fn close(&mut self);
    fn draw(
        &self,
        painter: &Painter<'_>,
        hits: Option<&mut HitMap>,
        scene: Self::Scene<'_>,
    ) -> Result<()>;
    fn action(&mut self, id: u32);
    fn event(&mut self, event: PointerEvent);
    fn holds_open(&self) -> bool {
        false
    }
}
