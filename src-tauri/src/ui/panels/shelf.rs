use std::cell::Cell;
use std::ffi::c_void;
use windows::core::Result;
use windows::Win32::Foundation::HWND;
use crate::{file_shelf, island};
use crate::ui::{draw::Painter, panel::PanelId, tokens::Theme, window::{HitMap, PointerEvent}, Rect};
use super::{button, line};

thread_local! {
    static MOVE: Cell<bool> = const { Cell::new(false) };
    static OFFSET: Cell<usize> = const { Cell::new(0) };
}

pub fn open() {
    MOVE.set(false);
    OFFSET.set(0);
    file_shelf::open(HWND(island::hwnd() as *mut c_void));
}

pub fn paint(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    line(p, theme, Rect::new(14.0, 42.0, 512.0, 28.0), "Drop files here to keep them on the shelf", false)?;
    button(p, hits, theme, 440, Rect::new(14.0, 76.0, 120.0, 26.0),
        if MOVE.get() { "Drag: Move" } else { "Drag: Copy" })?;
    for (slot, file) in file_shelf::items().iter().skip(OFFSET.get()).take(10).enumerate() {
        let y = 112.0 + slot as f32 * 33.0;
        let title = file.file_name().unwrap_or(file.as_os_str()).to_string_lossy();
        line(p, theme, Rect::new(14.0, y, 350.0, 28.0), &title, !file.exists())?;
        if file.exists() {
            button(p, hits, theme, 450 + slot as u32, Rect::new(370.0, y, 68.0, 28.0), "Drag")?;
        }
        button(p, hits, theme, 460 + slot as u32, Rect::new(446.0, y, 80.0, 28.0), "Remove")?;
    }
    Ok(())
}

pub fn pointer(event: PointerEvent) {
    let id = match event {
        PointerEvent::Click { id, .. } if matches!(id, 440 | 460..=469) => id,
        PointerEvent::MouseDown { id, .. } if (450..460).contains(&id) => id,
        _ => return,
    };
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if island::tab_active() != Some(PanelId::FileShelf) { return; }
        match id {
            440 => MOVE.set(!MOVE.get()),
            450..=459 => file_shelf::drag_file(OFFSET.get() + (id - 450) as usize, MOVE.get()),
            460..=469 => file_shelf::remove(OFFSET.get() + (id - 460) as usize),
            _ => {}
        }
        island::redraw_tab();
    });
}

pub fn wheel(delta: i32) {
    OFFSET.set(OFFSET.get().saturating_add_signed(if delta < 0 { 1 } else { -1 })
        .min(file_shelf::items().len().saturating_sub(1)));
    island::redraw_tab();
}
