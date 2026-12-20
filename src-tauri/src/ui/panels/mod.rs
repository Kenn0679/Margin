pub mod music;
pub mod search;
pub mod tiles;
pub mod notes_todo;
pub mod calendar;
pub mod clipboard;
pub mod shelf;
pub mod system;
pub mod notifications;

use super::{draw::Painter, fonts::{TextOptions, VertAlign}, panel::PanelId,
    tokens::{FontWeight, Theme, TypeStyle}, window::{CursorKind, HitMap, PointerEvent}, Rect};
use windows::core::Result;

pub fn close(tab: Option<PanelId>) {
    if let Some(tab) = tab { system::close(tab); }
    if tab == Some(PanelId::Search) { search::stop(false); }
    if tab == Some(PanelId::Widgets) { tiles::watch(false); }
    if tab == Some(PanelId::Music) {
        crate::audio_devices::follow(String::new());
        music::reset_motion();
    }
    if tab == Some(PanelId::NotesTodo) { notes_todo::close(); }
    if tab == Some(PanelId::Calendar) { calendar::close(); }
    if tab == Some(PanelId::Clipboard) { clipboard::close(); }
    if tab == Some(PanelId::FileShelf) { crate::file_shelf::close(); }
    if tab == Some(PanelId::Notifications) { notifications::close_panel(); }
}

/// Panel height for what the tab shows right now.
pub fn height(tab: PanelId) -> f32 {
    match tab {
        PanelId::Search => search::height(),
        PanelId::QuickControls | PanelId::Tools => system::height(tab),
        tab => tab.height(),
    }
}

pub fn open(tab: PanelId) {
    system::open(tab);
    if tab == PanelId::Widgets { tiles::watch(true); }
    match tab {
        PanelId::Music => {
            let media = crate::media::current_native_snapshot().payload;
            crate::audio_devices::follow(media.source_app_id.clone());
            crate::lyrics::refresh(&media);
        }
        PanelId::NotesTodo => notes_todo::open(),
        PanelId::Calendar => calendar::open(),
        PanelId::Clipboard => clipboard::open(),
        PanelId::FileShelf => shelf::open(),
        PanelId::Notifications => notifications::open_panel(),
        _ => {}
    }
}

pub fn paint(tab: PanelId, painter: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    match tab {
        PanelId::Search => search::paint(painter, hits),
        PanelId::NotesTodo => notes_todo::paint_tab(painter, hits, theme),
        PanelId::Widgets => tiles::paint_tab(painter, hits, theme),
        // The island paints Music itself: it needs the live media state.
        PanelId::Music => Ok(()),
        PanelId::Calendar => calendar::paint_tab(painter, hits, theme),
        PanelId::Clipboard => clipboard::paint_tab(painter, hits, theme),
        PanelId::FileShelf => shelf::paint_tab(painter, hits, theme),
        PanelId::Notifications => notifications::paint_tab(painter, hits, theme),
        tab => system::paint(tab, painter, hits, theme),
    }
}

pub fn pointer(tab: PanelId, event: PointerEvent) {
    match tab {
        PanelId::Search => search::pointer(event),
        PanelId::NotesTodo => notes_todo::pointer(event),
        PanelId::Calendar => calendar::pointer(event),
        PanelId::Clipboard => clipboard::pointer(event),
        PanelId::FileShelf => shelf::pointer(event),
        PanelId::Widgets => tiles::pointer(event),
        PanelId::Notifications => notifications::pointer(event),
        PanelId::Music => music::pointer(event, unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }),
        tab => system::pointer(tab, event),
    }
}

pub fn line(p: &Painter<'_>, theme: &Theme, rect: Rect, text: &str, accent: bool) -> Result<()> {
    p.draw_text(text, rect, TypeStyle::inter(FontWeight::Medium, 13.0, 1.2),
        if accent { theme.palette.accent } else { theme.palette.ink },
        TextOptions { valign: VertAlign::Center, ellipsis: true, ..TextOptions::single_line() })
}

pub fn button(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, id: u32, rect: Rect, text: &str) -> Result<()> {
    p.fill_rounded_rect(rect, 6.0, theme.palette.line)?;
    hits.push_rounded(id, rect, 6.0, CursorKind::Hand);
    line(p, theme, rect.inset(9.0, 0.0), text, false)
}

pub fn wheel(tab: PanelId, delta: i32) {
    match tab {
        PanelId::Search => search::wheel(delta),
        PanelId::NotesTodo => notes_todo::wheel(delta),
        PanelId::Calendar => calendar::wheel(delta),
        PanelId::Clipboard => clipboard::wheel(delta),
        PanelId::FileShelf => shelf::wheel(delta),
        PanelId::Notifications => notifications::wheel(delta),
        tab => system::wheel(tab, delta)
    }
}
