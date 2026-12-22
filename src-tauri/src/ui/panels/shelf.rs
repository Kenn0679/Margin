// Adapted from PixelPerch (MIT, (c) Rover1218)
//! The Island Panel's File Shelf tab: files kept as tiles, to drag out again.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::Path;

use windows::core::Result;
use windows::Win32::Foundation::HWND;

use crate::ui::draw::Painter;
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::panel::PanelId;
use crate::ui::tokens::{FontWeight, Theme, TypeStyle};
use crate::ui::window::{CursorKind, HitMap, PointerEvent};
use crate::ui::Rect;
use crate::{file_shelf, island};

const HIT_COPY: u32 = 440;
const HIT_MOVE: u32 = 441;
const HIT_ALL: u32 = 442;
const HIT_CLEAR: u32 = 443;
const HIT_TILE: u32 = 450;
/// Per tile: drag, show in folder, remove.
const PER_TILE: u32 = 3;

const AREA: Rect = Rect::new(16.0, 82.0, 508.0, 374.0);
const COLUMNS: usize = 4;
const TILES: usize = 12;
const GAP: f32 = 8.0;

const GLYPH_FILE: char = '\u{E8A5}';
const GLYPH_FOLDER: char = '\u{E8B7}';
const GLYPH_OPEN: char = '\u{E838}';
const GLYPH_REMOVE: char = '\u{E711}';
const GLYPH_SHELF: char = '\u{E7B8}';

thread_local! {
    static MOVE: Cell<bool> = const { Cell::new(false) };
    static OFFSET: Cell<usize> = const { Cell::new(0) };
    /// The files on screen, in tile order.
    static SHOWN: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

pub fn open() {
    MOVE.set(false);
    OFFSET.set(0);
    file_shelf::open(HWND(island::hwnd() as *mut c_void));
}

pub struct Tile {
    pub name: String,
    pub folder: bool,
    pub gone: bool,
}

pub struct Input {
    /// The tiles on screen.
    pub tiles: Vec<Tile>,
    pub offset: usize,
    pub count: usize,
    pub moving: bool,
    pub error: Option<&'static str>,
}

pub fn paint_tab(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    let files = file_shelf::items();
    let offset = OFFSET.get().min(files.len().saturating_sub(1) / COLUMNS * COLUMNS);
    let tiles = files.iter().skip(offset).take(TILES)
        .map(|file| Tile {
            name: file.file_name().unwrap_or(file.as_os_str()).to_string_lossy().into_owned(),
            folder: file.is_dir(),
            gone: !file.exists(),
        })
        .collect();
    paint(p, hits, theme, &Input { tiles, offset, count: files.len(), moving: MOVE.get(), error: file_shelf::error() })
}

fn inter(weight: FontWeight, size: f32) -> TypeStyle {
    TypeStyle::inter(weight, size, 1.25)
}

fn text(align: TextAlign) -> TextOptions {
    TextOptions { align, valign: VertAlign::Center, ellipsis: true, ..TextOptions::single_line() }
}

pub fn paint(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Input) -> Result<()> {
    let pal = &theme.palette;
    SHOWN.with(|s| *s.borrow_mut() = (input.offset..input.offset + input.tiles.len()).collect());
    if input.count == 0 {
        p.fill_rounded_rect(AREA, 14.0, pal.line)?;
        p.draw_glyph(GLYPH_SHELF, Rect::new(AREA.x, AREA.y + 130.0, AREA.width, 40.0), 30.0, pal.text_muted)?;
        if let Some(err) = input.error {
            p.draw_text(err, Rect::new(AREA.x, AREA.y + 184.0, AREA.width, 20.0), inter(FontWeight::SemiBold, 14.0), pal.accent, text(TextAlign::Center))?;
            p.draw_text("Close any program using shelf.json and reopen this tab", Rect::new(AREA.x, AREA.y + 208.0, AREA.width, 18.0),
                inter(FontWeight::Regular, 12.0), pal.text_muted, text(TextAlign::Center))?;
        } else {
            p.draw_text("Drop files here", Rect::new(AREA.x, AREA.y + 184.0, AREA.width, 20.0), inter(FontWeight::SemiBold, 14.0), pal.ink, text(TextAlign::Center))?;
            p.draw_text("Then go to another folder or app and drag them out again", Rect::new(AREA.x, AREA.y + 208.0, AREA.width, 18.0),
                inter(FontWeight::Regular, 12.0), pal.text_muted, text(TextAlign::Center))?;
        }
        return Ok(());
    }

    let button = |p: &Painter<'_>, hits: &mut HitMap, id, rect: Rect, label: &str, on: bool| -> Result<()> {
        if on {
            p.fill_rounded_rect(rect, 13.0, pal.line)?;
        }
        p.draw_text(label, rect, inter(FontWeight::SemiBold, 11.5), if on { pal.ink } else { pal.text_muted }, text(TextAlign::Center))?;
        hits.push_rounded(id, rect, 13.0, CursorKind::Hand);
        Ok(())
    };
    if let Some(err) = input.error {
        p.draw_text(err, Rect::new(AREA.x + 2.0, 46.0, 232.0, 26.0),
            inter(FontWeight::SemiBold, 12.0), pal.accent, text(TextAlign::Start))?;
    } else {
        p.draw_text(&format!("{} on the shelf", input.count), Rect::new(AREA.x + 2.0, 46.0, 180.0, 26.0),
            inter(FontWeight::SemiBold, 12.5), pal.ink, text(TextAlign::Start))?;
    }
    let right = AREA.right();
    button(p, hits, HIT_COPY, Rect::new(right - 254.0, 46.0, 52.0, 26.0), "Copy", !input.moving)?;
    button(p, hits, HIT_MOVE, Rect::new(right - 200.0, 46.0, 52.0, 26.0), "Move", input.moving)?;
    if input.count > 1 {
        button(p, hits, HIT_ALL, Rect::new(right - 136.0, 46.0, 72.0, 26.0), "Drag all", true)?;
    }
    button(p, hits, HIT_CLEAR, Rect::new(right - 56.0, 46.0, 56.0, 26.0), "Clear", true)?;

    let (w, h) = ((AREA.width - GAP * 3.0) / COLUMNS as f32, (AREA.height - GAP * 2.0) / 3.0);
    for (slot, tile) in input.tiles.iter().enumerate().take(TILES) {
        let r = Rect::new(AREA.x + (w + GAP) * (slot % COLUMNS) as f32, AREA.y + (h + GAP) * (slot / COLUMNS) as f32, w, h);
        let base = HIT_TILE + slot as u32 * PER_TILE;
        p.fill_rounded_rect(r, 10.0, pal.line)?;
        p.draw_glyph(if tile.folder { GLYPH_FOLDER } else { GLYPH_FILE }, Rect::new(r.x, r.y + 24.0, r.width, 40.0), 30.0,
            if tile.gone { pal.text_muted } else { pal.ink })?;
        let name = if tile.gone { "Not there now" } else { &tile.name };
        p.draw_text(name, Rect::new(r.x + 6.0, r.bottom() - 30.0, r.width - 12.0, 18.0),
            inter(FontWeight::Regular, 11.0), if tile.gone { pal.text_muted } else { pal.ink }, text(TextAlign::Center))?;
        if !tile.gone {
            hits.push_rounded(base, r, 10.0, CursorKind::Hand);
            let show = Rect::new(r.x + 2.0, r.y + 2.0, 22.0, 22.0);
            p.draw_glyph(GLYPH_OPEN, show, 10.0, pal.text_muted)?;
            hits.push_rect(base + 1, show, CursorKind::Hand);
        }
        let remove = Rect::new(r.right() - 24.0, r.y + 2.0, 22.0, 22.0);
        p.draw_glyph(GLYPH_REMOVE, remove, 8.0, pal.text_muted)?;
        hits.push_rect(base + 2, remove, CursorKind::Hand);
    }
    Ok(())
}

fn show_in_folder(file: &Path) {
    // Explorer reads its own command line, so the quotes must reach it as written.
    let spawned = std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", file.display()))
        .spawn();
    if let Err(error) = spawned {
        crate::logger::warn(format!("File Shelf: could not open the folder: {error}"));
    }
}

pub fn pointer(event: PointerEvent) {
    let (id, pressed) = match event {
        PointerEvent::Click { id, .. } => (id, false),
        PointerEvent::MouseDown { id, .. } => (id, true),
        _ => return,
    };
    // Dragging starts on the press; the buttons wait for the click.
    let drags = id == HIT_ALL || (id >= HIT_TILE && (id - HIT_TILE).is_multiple_of(PER_TILE));
    if pressed != drags { return; }
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if island::tab_active() != Some(PanelId::FileShelf) { return; }
        match id {
            HIT_COPY => MOVE.set(false),
            HIT_MOVE => MOVE.set(true),
            HIT_ALL => file_shelf::drag_files(&file_shelf::items(), MOVE.get()),
            HIT_CLEAR => file_shelf::clear(),
            HIT_TILE.. => {
                let (slot, action) = ((id - HIT_TILE) / PER_TILE, (id - HIT_TILE) % PER_TILE);
                let Some(index) = SHOWN.with(|s| s.borrow().get(slot as usize).copied()) else { return };
                let Some(file) = file_shelf::items().get(index).cloned() else { return };
                match action {
                    0 => file_shelf::drag_files(&[file], MOVE.get()),
                    1 => show_in_folder(&file),
                    _ => file_shelf::remove(index),
                }
            }
            _ => {}
        }
        island::redraw_tab();
    });
}

pub fn wheel(delta: i32) {
    OFFSET.set(if delta < 0 {
        (OFFSET.get() + COLUMNS).min(file_shelf::items().len().saturating_sub(1) / COLUMNS * COLUMNS)
    } else {
        OFFSET.get().saturating_sub(COLUMNS)
    });
    island::redraw_tab();
}
