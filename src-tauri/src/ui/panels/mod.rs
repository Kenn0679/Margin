pub mod search;
mod notes_todo;
mod calendar;
mod clipboard;
mod shelf;
mod system;

use super::{draw::Painter, fonts::{TextOptions, VertAlign}, panel::PanelId,
    tokens::{FontWeight, Theme, TypeStyle}, window::{CursorKind, HitMap, PointerEvent}, Rect};
use windows::core::{PCWSTR, Result};

pub fn close(tab: Option<PanelId>) {
    if let Some(tab) = tab { system::close(tab); }
    if tab == Some(PanelId::Search) { search::stop(false); }
    if tab == Some(PanelId::NotesTodo) { notes_todo::close(); }
    if tab == Some(PanelId::Calendar) { calendar::close(); }
    if tab == Some(PanelId::Clipboard) { clipboard::close(); }
    if tab == Some(PanelId::FileShelf) { crate::file_shelf::close(); }
}

pub fn open(tab: PanelId) {
    system::open(tab);
    match tab {
        PanelId::Music => crate::lyrics::refresh(&crate::media::current_native_snapshot().payload),
        PanelId::NotesTodo => notes_todo::open(),
        PanelId::Calendar => calendar::open(),
        PanelId::Clipboard => clipboard::open(),
        PanelId::FileShelf => shelf::open(),
        _ => {}
    }
}

pub fn paint(tab: PanelId, painter: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    match tab {
        PanelId::Search => search::paint(painter, hits),
        PanelId::NotesTodo => notes_todo::paint(painter, hits, theme),
        PanelId::Widgets => paint_widgets(painter, hits, theme),
        PanelId::Music => paint_music_controls(painter, hits, theme),
        PanelId::Calendar => calendar::paint(painter, hits, theme),
        PanelId::Clipboard => clipboard::paint(painter, hits, theme),
        PanelId::FileShelf => shelf::paint(painter, hits, theme),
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
        PanelId::Widgets => {
            if let PointerEvent::Click { id: 505, .. } = event {
                crate::pomodoro::handle_action(crate::pomodoro::PomodoroAction::Start);
                crate::island::redraw_tab();
            }
        }
        PanelId::Music => {
            if let PointerEvent::Click { id: 506, pos } = event {
                crate::audio_devices::set_volume(((pos.x - 20.0) / 500.0).clamp(0.0, 1.0));
                crate::island::redraw_tab();
            }
        }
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

fn paint_widgets(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
    let weather = crate::weather::current_payload();
    let summary = weather.reading.map(|item| format!("{}  ·  {}°  ·  {}", item.city, item.temperature, item.condition))
        .unwrap_or_else(|| "Weather unavailable".into());
    line(p, theme, Rect::new(16.0, 44.0, 508.0, 28.0), &summary, false)?;
    let timer = crate::pomodoro::current_payload();
    let focus = format!("Focus Timer  ·  {}  ·  Start", crate::island::format_pomodoro_time(timer.remaining_ms));
    button(p, hits, theme, 505, Rect::new(16.0, 78.0, 250.0, 28.0), &focus)?;
    let mut y = 118.0;
    let mask = unsafe { GetLogicalDrives() };
    for drive in (0..26).filter(|n| mask & (1 << n) != 0) {
        let letter = b'A' + drive as u8;
        let root = [u16::from(letter), 58, 92, 0];
        let root = PCWSTR(root.as_ptr());
        if unsafe { GetDriveTypeW(root) } != 3 { continue; }
        let (mut total, mut free) = (0, 0);
        if unsafe { GetDiskFreeSpaceExW(root, None, Some(&mut total), Some(&mut free)) }.is_err() || total == 0 {
            continue;
        }
        let used = total.saturating_sub(free);
        let label = format!("{}:  {:.1} / {:.1} GB", char::from(letter), used as f64 / 1e9, total as f64 / 1e9);
        line(p, theme, Rect::new(16.0, y, 508.0, 22.0), &label, false)?;
        p.draw_progress_line(Rect::new(16.0, y + 24.0, 508.0, 3.0), used as f32 / total as f32, theme.palette.line, theme.palette.accent)?;
        y += 38.0;
        if y > 420.0 { break; }
    }
    Ok(())
}

fn paint_music_controls(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    let audio = crate::audio_devices::snapshot();
    let volume = audio.volume.unwrap_or_default();
    line(p, theme, Rect::new(20.0, 184.0, 500.0, 24.0), &format!("Volume  {:.0}%", volume * 100.0), false)?;
    p.draw_progress_line(Rect::new(20.0, 216.0, 500.0, 3.0), volume, theme.palette.line, theme.palette.accent)?;
    if audio.volume.is_some() {
        hits.push_rect(506, Rect::new(20.0, 208.0, 500.0, 21.0), CursorKind::Hand);
    }
    if let Some(lyrics) = crate::lyrics::current_line(crate::media::current_native_snapshot().payload.position_ms) {
        line(p, theme, Rect::new(20.0, 244.0, 500.0, 32.0), &lyrics, false)?;
    }
    Ok(())
}

pub fn wheel(tab: PanelId, delta: i32) {
    match tab {
        PanelId::Search => search::wheel(delta),
        PanelId::Clipboard => clipboard::wheel(delta),
        PanelId::FileShelf => shelf::wheel(delta),
        tab => system::wheel(tab, delta)
    }
}
