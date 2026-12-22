// Adapted from PixelPerch (MIT, (c) Rover1218)
//! The Island Panel's Quick Controls, Task Manager, Screen Time and Tools tabs.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;

use windows::core::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::ui::draw::Painter;
use crate::ui::edit_host::{FieldHost, KeyAction};
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::panel::PanelId;
use crate::ui::tokens::{FontWeight, Theme, TypeStyle};
use crate::ui::window::{CursorKind, HitMap, PointerEvent};
use crate::ui::{Point, Rect};
use crate::{island, quick_controls as quick, task_manager};

const HIT_MUTE: u32 = 804;
const HIT_VOLUME: u32 = 805;
const HIT_BRIGHTNESS: u32 = 806;
const HIT_OUTPUT: u32 = 807;
const HIT_TILE: u32 = 808;
const HIT_WIFI_LIST: u32 = 814;
const HIT_BT_LIST: u32 = 815;
const HIT_SUB_BACK: u32 = 816;
const HIT_SUB_REFRESH: u32 = 817;
const HIT_SUB_TOGGLE: u32 = 818;
const HIT_OPEN_LOCATION: u32 = 819;
const HIT_OPEN_WIFI_SETTINGS: u32 = 820;
const HIT_OPEN_BT_SETTINGS: u32 = 821;
const HIT_WIFI_ROW: u32 = 830;
const HIT_CONFIRM: u32 = 850;
const HIT_CANCEL: u32 = 851;
const HIT_END: u32 = 860;
const HIT_TODAY: u32 = 880;
const HIT_WEEK: u32 = 881;
const HIT_SHOT: u32 = 890;
const HIT_HOTKEY: u32 = 893;
const HIT_CONVERT: u32 = 894;
const HIT_PREVIEW: u32 = 896;

const VOLUME_BAR: Rect = Rect::new(30.0, 118.0, 188.0, 16.0);
const BRIGHTNESS_BAR: Rect = Rect::new(30.0, 236.0, 188.0, 16.0);
const HOTKEY: Rect = Rect::new(30.0, 260.0, 216.0, 30.0);
const TASK_ROWS: usize = 10;
const SUB_ROWS: usize = 6;

const GLYPH_VOLUME: char = '\u{E995}';
const GLYPH_MUTE: char = '\u{E74F}';
const GLYPH_SUN: char = '\u{E706}';
const GLYPH_SPEAKERS: char = '\u{E7F5}';
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_AREA: char = '\u{EF20}';
const GLYPH_WINDOW: char = '\u{E737}';
const GLYPH_SCREEN: char = '\u{E7F4}';
const GLYPH_CHEVRON_RIGHT: char = '\u{E76C}';
const GLYPH_BACK: char = '\u{E72B}';
const GLYPH_REFRESH: char = '\u{E72C}';
const GLYPH_LOCK: char = '\u{E72E}';
/// Wi-Fi, Bluetooth, microphone, airplane mode, Night light, display.
const TILES: [(char, &str); 6] = [
    ('\u{E701}', "Wi-Fi"), ('\u{E702}', "Bluetooth"), ('\u{E720}', "Microphone"),
    ('\u{E709}', "Airplane mode"), ('\u{E708}', "Night light"), ('\u{E7F4}', "Display"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ControlsView {
    #[default]
    Main,
    Wifi,
    Bluetooth,
}

thread_local! {
    static VISIBLE: RefCell<Vec<task_manager::Row>> = const { RefCell::new(Vec::new()) };
    static CONFIRM: RefCell<Option<task_manager::Row>> = const { RefCell::new(None) };
    static FIELD: RefCell<Option<FieldHost>> = const { RefCell::new(None) };
    static STATUS: RefCell<String> = const { RefCell::new(String::new()) };
    static WEEK: Cell<bool> = const { Cell::new(false) };
    static TASK_OFFSET: Cell<usize> = const { Cell::new(0) };
    static CONTROLS_VIEW: Cell<ControlsView> = const { Cell::new(ControlsView::Main) };
    static SUB_OFFSET: Cell<usize> = const { Cell::new(0) };
    static VISIBLE_WIFI: RefCell<Vec<quick::WifiNetwork>> = const { RefCell::new(Vec::new()) };
}

const PAD_BOTTOM: f32 = 16.0;
/// Quick Controls tile height; three rows of them set how tall the main view is.
const TILE_H: f32 = 92.0;
const PREVIEW_ROW: Rect = Rect::new(16.0, 318.0, 508.0, 40.0);
const TOOLS_STATUS: Rect = Rect::new(16.0, 368.0, 508.0, 24.0);

fn controls_height(view: ControlsView) -> f32 {
    match view {
        ControlsView::Main => 72.0 + 3.0 * TILE_H + 2.0 * 8.0 + PAD_BOTTOM,
        ControlsView::Wifi | ControlsView::Bluetooth => PanelId::QuickControls.height(),
    }
}

fn tools_height(status: bool) -> f32 {
    if status { TOOLS_STATUS.bottom() + PAD_BOTTOM } else { PREVIEW_ROW.bottom() + PAD_BOTTOM }
}

/// Island Panel height of a tab painted here.
pub fn height(tab: PanelId) -> f32 {
    match tab {
        PanelId::QuickControls => controls_height(CONTROLS_VIEW.get()),
        PanelId::Tools => tools_height(STATUS.with(|s| !s.borrow().is_empty())),
        _ => tab.height(),
    }
}

pub fn open(tab: PanelId) {
    STATUS.with(|status| status.borrow_mut().clear());
    match tab {
        PanelId::QuickControls => {
            CONTROLS_VIEW.set(ControlsView::Main);
            SUB_OFFSET.set(0);
            VISIBLE_WIFI.with(|v| v.borrow_mut().clear());
            quick::close_subview();
            quick::request(quick::Action::Read);
        }
        PanelId::TaskManager => { TASK_OFFSET.set(0); task_manager::open(); }
        PanelId::ScreenTime => { WEEK.set(false); crate::screen_time::configure(); }
        _ => {}
    }
}

pub fn close(tab: PanelId) {
    match tab {
        PanelId::QuickControls => {
            CONTROLS_VIEW.set(ControlsView::Main);
            SUB_OFFSET.set(0);
            VISIBLE_WIFI.with(|v| v.borrow_mut().clear());
            quick::close();
        }
        PanelId::TaskManager => {
            CONFIRM.with(|s| s.borrow_mut().take());
            VISIBLE.with(|s| s.borrow_mut().clear());
            task_manager::close();
        }
        PanelId::Tools => { FIELD.with(|s| s.borrow_mut().take()); }
        _ => {}
    }
}

fn inter(weight: FontWeight, size: f32) -> TypeStyle {
    TypeStyle::inter(weight, size, 1.25)
}

fn text(align: TextAlign) -> TextOptions {
    TextOptions { align, valign: VertAlign::Center, ellipsis: true, ..TextOptions::single_line() }
}

/// A filled, clickable pill with its label in the middle.
fn pill(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, id: u32, rect: Rect, label: &str) -> Result<()> {
    p.fill_rounded_rect(rect, rect.height / 2.0, theme.palette.line)?;
    p.draw_text(label, rect, inter(FontWeight::SemiBold, 12.0), theme.palette.ink, text(TextAlign::Center))?;
    hits.push_rounded(id, rect, rect.height / 2.0, CursorKind::Hand);
    Ok(())
}

pub struct Controls {
    pub volume: Option<f32>,
    pub muted: bool,
    pub output: String,
    pub brightness: Option<u32>,
    /// Wi-Fi, Bluetooth and the microphone; none when this PC cannot tell.
    pub radios: [Option<bool>; 3],
}

pub struct Task {
    pub name: String,
    pub cpu: f32,
    pub ram: usize,
    pub terminable: bool,
}

pub struct Tasks {
    pub cpu: f32,
    /// Bytes in use and installed.
    pub memory: (u64, u64),
    /// The rows on screen, busiest first.
    pub rows: Vec<Task>,
    /// The process waiting for "End task" to be confirmed, as "name (id)".
    pub confirm: Option<String>,
    pub status: String,
}

pub struct Usage {
    pub week: bool,
    /// Minutes per app, most used first.
    pub apps: Vec<(String, u32)>,
    /// Minutes on each of the last seven days, today last.
    pub days: [u32; 7],
    /// Day number of today; day 0 was a Monday.
    pub today: u64,
    pub error: Option<&'static str>,
}

pub struct Tools {
    pub hotkey: String,
    pub editing: bool,
    pub preview: bool,
    pub status: String,
}

pub fn paint(tab: PanelId, p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    match tab {
        PanelId::QuickControls => {
            let quick = quick::snapshot();
            match CONTROLS_VIEW.get() {
                ControlsView::Main => {
                    let audio = crate::audio_devices::snapshot();
                    paint_controls(p, hits, theme, &Controls {
                        volume: audio.volume,
                        muted: audio.muted,
                        output: audio.output.iter().find(|d| d.selected).map_or_else(|| "No output device".into(), |d| d.label.clone()),
                        brightness: quick.brightness,
                        radios: [quick.wifi, quick.bluetooth, quick.mic_muted.map(|muted| !muted)],
                    })
                }
                ControlsView::Wifi => {
                    let state = quick::wifi_list_state();
                    let offset = SUB_OFFSET.get();
                    if let quick::WifiListState::Ready { ref networks, .. } = state {
                        let visible: Vec<_> = networks.iter().skip(offset).take(SUB_ROWS).cloned().collect();
                        VISIBLE_WIFI.with(|v| *v.borrow_mut() = visible);
                    } else {
                        VISIBLE_WIFI.with(|v| v.borrow_mut().clear());
                    }
                    paint_wifi_subview(p, hits, theme, quick.wifi, &state, offset)
                }
                ControlsView::Bluetooth => {
                    let state = quick::bt_list_state();
                    paint_bt_subview(p, hits, theme, quick.bluetooth, &state, SUB_OFFSET.get())
                }
            }
        }
        PanelId::TaskManager => {
            let all = task_manager::rows();
            let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..MEMORYSTATUSEX::default() };
            let _ = unsafe { GlobalMemoryStatusEx(&mut memory) };
            let cpu = all.iter().map(|row| row.cpu).sum::<f32>().min(100.0);
            let rows: Vec<_> = all.into_iter().skip(TASK_OFFSET.get()).take(TASK_ROWS).collect();
            let input = Tasks {
                cpu,
                memory: (memory.ullTotalPhys - memory.ullAvailPhys.min(memory.ullTotalPhys), memory.ullTotalPhys),
                rows: rows.iter().map(|r| Task { name: r.name.clone(), cpu: r.cpu, ram: r.ram, terminable: r.terminable }).collect(),
                confirm: CONFIRM.with(|slot| slot.borrow().as_ref().map(|row| format!("{} ({})", row.name, row.pid))),
                status: STATUS.with(|s| s.borrow().clone()),
            };
            VISIBLE.with(|visible| *visible.borrow_mut() = rows);
            paint_tasks(p, hits, theme, &input)
        }
        PanelId::ScreenTime => paint_usage(p, hits, theme, &Usage {
            week: WEEK.get(),
            apps: crate::screen_time::rows(WEEK.get()),
            days: crate::screen_time::days(),
            today: crate::date_input::today(),
            error: crate::screen_time::error(),
        }),
        PanelId::Tools => {
            let config = crate::config::current_payload().config;
            paint_tools(p, hits, theme, &Tools {
                hotkey: config.tools.screenshot_hotkey,
                editing: FIELD.with(|field| field.borrow().is_some()),
                preview: config.tools.explorer_preview,
                status: STATUS.with(|s| s.borrow().clone()),
            })
        }
        _ => Ok(()),
    }
}

/// A card with a round icon, a name, a percentage and a bar to click.
#[allow(clippy::too_many_arguments)]
fn slider_card(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, card: Rect, bar: Rect, id: u32, glyph: char, name: &str, level: Option<f32>) -> Result<()> {
    let pal = &theme.palette;
    p.fill_rounded_rect(card, 14.0, pal.line)?;
    let button = Rect::new(card.x + 10.0, card.y + 10.0, 26.0, 26.0);
    p.fill_rounded_rect(button, 13.0, pal.line)?;
    p.draw_glyph(glyph, button, 12.0, pal.ink)?;
    let title = Rect::new(button.right() + 8.0, button.y, card.right() - button.right() - 22.0, 26.0);
    p.draw_text(name, title, inter(FontWeight::SemiBold, 12.5), pal.ink, text(TextAlign::Start))?;
    let value = level.map_or_else(|| "Unavailable".to_owned(), |v| format!("{:.0}%", v * 100.0));
    p.draw_text(&value, title, inter(FontWeight::Regular, 12.0), pal.text_muted, text(TextAlign::End))?;
    let track = Rect::new(bar.x, bar.y + 5.0, bar.width, 6.0);
    p.draw_progress_line(track, level.unwrap_or(0.0), pal.line, pal.accent)?;
    if level.is_some() {
        hits.push_rect(id, bar, CursorKind::Hand);
    }
    Ok(())
}

pub fn paint_controls(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Controls) -> Result<()> {
    let pal = &theme.palette;
    let volume = input.volume.map(|v| if input.muted { 0.0 } else { v });
    let glyph = if input.muted { GLYPH_MUTE } else { GLYPH_VOLUME };
    slider_card(p, hits, theme, Rect::new(16.0, 72.0, 216.0, 104.0), VOLUME_BAR, HIT_VOLUME, glyph, "Volume", volume)?;
    if input.volume.is_some() {
        hits.push_rect(HIT_MUTE, Rect::new(26.0, 82.0, 26.0, 26.0), CursorKind::Hand);
    }
    let output = Rect::new(26.0, 140.0, 196.0, 26.0);
    p.fill_rounded_rect(output, 13.0, pal.line)?;
    p.draw_glyph(GLYPH_SPEAKERS, Rect::new(output.x, output.y, 30.0, 26.0), 11.0, pal.text_muted)?;
    p.draw_text(&input.output, Rect::new(output.x + 30.0, output.y, output.width - 40.0, 26.0),
        inter(FontWeight::Regular, 11.5), pal.text_muted, text(TextAlign::Start))?;
    hits.push_rounded(HIT_OUTPUT, output, 13.0, CursorKind::Hand);
    let brightness = input.brightness.map(|v| v.min(100) as f32 / 100.0);
    slider_card(p, hits, theme, Rect::new(16.0, 190.0, 216.0, 76.0), BRIGHTNESS_BAR, HIT_BRIGHTNESS, GLYPH_SUN, "Brightness", brightness)?;

    let (w, h) = ((524.0 - 244.0 - 8.0) / 2.0, TILE_H);
    for (i, (glyph, name)) in TILES.into_iter().enumerate() {
        let tile = Rect::new(244.0 + (i % 2) as f32 * (w + 8.0), 72.0 + (i / 2) as f32 * (h + 8.0), w, h);
        // The first three switch something; the rest open Windows settings.
        let state = input.radios.get(i).copied();
        let on = state == Some(Some(true));
        let detail = match state {
            Some(Some(true)) => "On",
            Some(Some(false)) => "Off",
            Some(None) => "Unavailable",
            None => "Open settings",
        };
        p.fill_rounded_rect(tile, 10.0, pal.line)?;
        let icon = Rect::new(tile.x + 10.0, tile.y + 10.0, 30.0, 30.0);
        p.fill_rounded_rect(icon, 15.0, if on { pal.accent } else { pal.line })?;
        p.draw_glyph(glyph, icon, 13.0, if on { pal.solid } else { pal.ink })?;
        p.draw_text(name, Rect::new(tile.x + 10.0, tile.y + 48.0, tile.width - 16.0, 18.0),
            inter(FontWeight::SemiBold, 12.0), pal.ink, text(TextAlign::Start))?;
        p.draw_text(detail, Rect::new(tile.x + 10.0, tile.y + 66.0, tile.width - 16.0, 16.0),
            inter(FontWeight::Regular, 11.0), pal.text_muted, text(TextAlign::Start))?;
        if state != Some(None) {
            hits.push_rounded(HIT_TILE + i as u32, tile, 10.0, CursorKind::Hand);
        }
        if i == 0 || i == 1 {
            let arrow = Rect::new(tile.right() - 34.0, tile.y + 10.0, 24.0, 24.0);
            p.fill_rounded_rect(arrow, 12.0, pal.line)?;
            p.draw_glyph(GLYPH_CHEVRON_RIGHT, arrow, 10.0, pal.text_muted)?;
            let arrow_hit = if i == 0 { HIT_WIFI_LIST } else { HIT_BT_LIST };
            hits.push_rounded(arrow_hit, arrow, 12.0, CursorKind::Hand);
        }
    }
    Ok(())
}

fn wifi_signal_glyph(signal: u8) -> char {
    match signal {
        0..=25 => '\u{E872}',
        26..=50 => '\u{E873}',
        51..=75 => '\u{E874}',
        _ => '\u{E701}',
    }
}

fn bt_device_glyph(kind: crate::batteries::BatteryDeviceKind) -> char {
    use crate::batteries::BatteryDeviceKind;
    match kind {
        BatteryDeviceKind::Headphones => '\u{E7F6}',
        BatteryDeviceKind::Speaker => '\u{E7F5}',
        BatteryDeviceKind::Mouse => '\u{E962}',
        BatteryDeviceKind::Keyboard => '\u{E765}',
        BatteryDeviceKind::Gamepad => '\u{E7FC}',
        BatteryDeviceKind::Phone => '\u{E8EA}',
        BatteryDeviceKind::Pc | BatteryDeviceKind::Bluetooth => '\u{E702}',
    }
}

fn paint_subview_header(
    p: &Painter<'_>,
    hits: &mut HitMap,
    theme: &Theme,
    title: &str,
    subtitle: Option<&str>,
    radio_on: Option<bool>,
    show_refresh: bool,
) -> Result<()> {
    let pal = &theme.palette;
    let back = Rect::new(16.0, 72.0, 76.0, 30.0);
    p.fill_rounded_rect(back, 15.0, pal.line)?;
    p.draw_glyph(GLYPH_BACK, Rect::new(back.x + 6.0, back.y, 20.0, 30.0), 11.0, pal.ink)?;
    p.draw_text("Back", Rect::new(back.x + 26.0, back.y, 44.0, 30.0), inter(FontWeight::SemiBold, 12.0), pal.ink, text(TextAlign::Start))?;
    hits.push_rounded(HIT_SUB_BACK, back, 15.0, CursorKind::Hand);

    p.draw_text(title, Rect::new(104.0, 72.0, 140.0, 30.0), inter(FontWeight::SemiBold, 14.0), pal.ink, text(TextAlign::Start))?;
    if let Some(sub) = subtitle {
        p.draw_text(sub, Rect::new(188.0, 72.0, 200.0, 30.0), inter(FontWeight::Regular, 11.5), pal.text_muted, text(TextAlign::Start))?;
    }
    if show_refresh {
        let refresh = Rect::new(408.0, 72.0, 30.0, 30.0);
        p.fill_rounded_rect(refresh, 15.0, pal.line)?;
        p.draw_glyph(GLYPH_REFRESH, refresh, 12.0, pal.ink)?;
        hits.push_rounded(HIT_SUB_REFRESH, refresh, 15.0, CursorKind::Hand);
    }
    if let Some(on) = radio_on {
        let toggle = Rect::new(446.0, 72.0, 78.0, 30.0);
        p.fill_rounded_rect(toggle, 15.0, if on { pal.accent } else { pal.line })?;
        p.draw_text(
            if on { "On" } else { "Off" },
            toggle,
            inter(FontWeight::SemiBold, 12.0),
            if on { pal.solid } else { pal.ink },
            text(TextAlign::Center),
        )?;
        hits.push_rounded(HIT_SUB_TOGGLE, toggle, 15.0, CursorKind::Hand);
    }
    Ok(())
}

pub fn paint_wifi_subview(
    p: &Painter<'_>,
    hits: &mut HitMap,
    theme: &Theme,
    radio_on: Option<bool>,
    state: &quick::WifiListState,
    offset: usize,
) -> Result<()> {
    let pal = &theme.palette;
    let scanning = matches!(state, quick::WifiListState::Ready { scanning: true, .. });
    let header_radio = if matches!(state, quick::WifiListState::NoAdapter) { None } else { radio_on };
    let show_refresh = !matches!(state, quick::WifiListState::NoAdapter | quick::WifiListState::RadioOff);
    paint_subview_header(p, hits, theme, "Wi-Fi", scanning.then_some("Scanning…"), header_radio, show_refresh)?;

    match state {
        quick::WifiListState::Idle | quick::WifiListState::Loading => {
            p.draw_text("Scanning Wi-Fi networks…", Rect::new(16.0, 210.0, 508.0, 24.0), inter(FontWeight::Regular, 12.5), pal.text_muted, text(TextAlign::Center))?;
        }
        quick::WifiListState::NoAdapter => {
            p.draw_text("No Wi-Fi adapter found", Rect::new(16.0, 196.0, 508.0, 24.0), inter(FontWeight::SemiBold, 13.0), pal.ink, text(TextAlign::Center))?;
            p.draw_text("This PC does not have a Wi-Fi card.", Rect::new(16.0, 222.0, 508.0, 22.0), inter(FontWeight::Regular, 12.0), pal.text_muted, text(TextAlign::Center))?;
        }
        quick::WifiListState::RadioOff => {
            p.draw_text("Wi-Fi is turned off", Rect::new(16.0, 190.0, 508.0, 24.0), inter(FontWeight::SemiBold, 13.0), pal.ink, text(TextAlign::Center))?;
            pill(p, hits, theme, HIT_SUB_TOGGLE, Rect::new(204.0, 226.0, 132.0, 32.0), "Turn on Wi-Fi")?;
        }
        quick::WifiListState::LocationDenied => {
            p.draw_text("Location permission required", Rect::new(16.0, 174.0, 508.0, 24.0), inter(FontWeight::SemiBold, 13.0), pal.ink, text(TextAlign::Center))?;
            p.draw_text(
                "Windows 11 requires Location access to scan Wi-Fi networks.",
                Rect::new(32.0, 202.0, 476.0, 22.0),
                inter(FontWeight::Regular, 12.0),
                pal.text_muted,
                text(TextAlign::Center),
            )?;
            p.draw_text(
                "Enable Location services for desktop apps, then refresh.",
                Rect::new(32.0, 224.0, 476.0, 22.0),
                inter(FontWeight::Regular, 11.5),
                pal.text_muted,
                text(TextAlign::Center),
            )?;
            pill(p, hits, theme, HIT_OPEN_LOCATION, Rect::new(172.0, 260.0, 196.0, 32.0), "Open Location settings")?;
        }
        quick::WifiListState::Error(msg) => {
            p.draw_text(msg, Rect::new(16.0, 194.0, 508.0, 24.0), inter(FontWeight::Regular, 12.5), pal.text_muted, text(TextAlign::Center))?;
            pill(p, hits, theme, HIT_SUB_REFRESH, Rect::new(220.0, 228.0, 100.0, 32.0), "Retry")?;
        }
        quick::WifiListState::Ready { networks, connecting_profile, failed_profile, .. } => {
            if networks.is_empty() {
                p.draw_text("No Wi-Fi networks found", Rect::new(16.0, 194.0, 508.0, 24.0), inter(FontWeight::Regular, 12.5), pal.text_muted, text(TextAlign::Center))?;
                pill(p, hits, theme, HIT_SUB_REFRESH, Rect::new(220.0, 228.0, 100.0, 32.0), "Refresh")?;
            } else {
                for (i, net) in networks.iter().skip(offset).take(SUB_ROWS).enumerate() {
                    let row = Rect::new(16.0, 112.0 + i as f32 * 50.0, 508.0, 44.0);
                    p.fill_rounded_rect(row, 10.0, pal.line)?;
                    p.draw_glyph(
                        wifi_signal_glyph(net.signal),
                        Rect::new(row.x + 10.0, row.y, 26.0, 44.0),
                        14.0,
                        if net.connected { pal.accent } else { pal.ink },
                    )?;
                    if net.secured {
                        p.draw_glyph(GLYPH_LOCK, Rect::new(row.x + 34.0, row.y + 15.0, 14.0, 14.0), 9.0, pal.text_muted)?;
                    }
                    let text_x = row.x + if net.secured { 52.0 } else { 42.0 };
                    p.draw_text(&net.ssid, Rect::new(text_x, row.y + 5.0, 280.0, 18.0), inter(FontWeight::SemiBold, 12.5), pal.ink, text(TextAlign::Start))?;

                    let is_connecting = net.profile_name.is_some() && connecting_profile.as_ref() == net.profile_name.as_ref();
                    let is_failed = net.profile_name.is_some() && failed_profile.as_ref() == net.profile_name.as_ref();
                    let (sub, sub_color, action_label) = if is_failed {
                        ("Could not connect · Open Windows", pal.accent, "Windows")
                    } else if is_connecting {
                        ("Connecting…", pal.text_muted, "")
                    } else if net.connected {
                        ("Connected", pal.accent, "Disconnect")
                    } else if net.profile_name.is_some() {
                        ("Saved", pal.text_muted, "Connect")
                    } else if net.secured {
                        ("Secured · Connect in Windows", pal.text_muted, "Windows")
                    } else {
                        ("Open · Connect in Windows", pal.text_muted, "Windows")
                    };
                    p.draw_text(sub, Rect::new(text_x, row.y + 23.0, 280.0, 16.0), inter(FontWeight::Regular, 11.0), sub_color, text(TextAlign::Start))?;

                    p.draw_text(
                        &format!("{}%", net.signal),
                        Rect::new(row.right() - 140.0, row.y, 44.0, 44.0),
                        theme.text.island_mono,
                        pal.text_muted,
                        text(TextAlign::End),
                    )?;
                    if !action_label.is_empty() {
                        let badge = Rect::new(row.right() - 88.0, row.y + 9.0, 78.0, 26.0);
                        p.fill_rounded_rect(badge, 13.0, pal.line)?;
                        p.draw_text(
                            action_label,
                            badge,
                            inter(FontWeight::SemiBold, 11.0),
                            if is_failed || net.connected { pal.accent } else { pal.ink },
                            text(TextAlign::Center),
                        )?;
                    }
                    if !is_connecting {
                        hits.push_rounded(HIT_WIFI_ROW + i as u32, row, 10.0, CursorKind::Hand);
                    }
                }
            }
        }
    }

    pill(p, hits, theme, HIT_OPEN_WIFI_SETTINGS, Rect::new(16.0, 422.0, 508.0, 32.0), "Open Wi-Fi settings")?;
    Ok(())
}

pub fn paint_bt_subview(
    p: &Painter<'_>,
    hits: &mut HitMap,
    theme: &Theme,
    radio_on: Option<bool>,
    state: &quick::BtListState,
    offset: usize,
) -> Result<()> {
    let pal = &theme.palette;
    let show_refresh = !matches!(state, quick::BtListState::RadioOff);
    paint_subview_header(p, hits, theme, "Bluetooth", None, radio_on, show_refresh)?;

    match state {
        quick::BtListState::Idle | quick::BtListState::Loading => {
            p.draw_text("Loading Bluetooth devices…", Rect::new(16.0, 210.0, 508.0, 24.0), inter(FontWeight::Regular, 12.5), pal.text_muted, text(TextAlign::Center))?;
        }
        quick::BtListState::RadioOff => {
            p.draw_text("Bluetooth is turned off", Rect::new(16.0, 190.0, 508.0, 24.0), inter(FontWeight::SemiBold, 13.0), pal.ink, text(TextAlign::Center))?;
            pill(p, hits, theme, HIT_SUB_TOGGLE, Rect::new(192.0, 226.0, 156.0, 32.0), "Turn on Bluetooth")?;
        }
        quick::BtListState::Error(msg) => {
            p.draw_text(msg, Rect::new(16.0, 194.0, 508.0, 24.0), inter(FontWeight::Regular, 12.5), pal.text_muted, text(TextAlign::Center))?;
            pill(p, hits, theme, HIT_SUB_REFRESH, Rect::new(220.0, 228.0, 100.0, 32.0), "Retry")?;
        }
        quick::BtListState::Ready(devices) => {
            if devices.is_empty() {
                p.draw_text("No paired Bluetooth devices", Rect::new(16.0, 206.0, 508.0, 24.0), inter(FontWeight::Regular, 12.5), pal.text_muted, text(TextAlign::Center))?;
            } else {
                for (i, dev) in devices.iter().skip(offset).take(SUB_ROWS).enumerate() {
                    let row = Rect::new(16.0, 112.0 + i as f32 * 50.0, 508.0, 44.0);
                    p.fill_rounded_rect(row, 10.0, pal.line)?;
                    p.draw_glyph(
                        bt_device_glyph(dev.kind),
                        Rect::new(row.x + 10.0, row.y, 26.0, 44.0),
                        14.0,
                        if dev.connected { pal.ink } else { pal.text_muted },
                    )?;
                    p.draw_text(&dev.name, Rect::new(row.x + 42.0, row.y + 5.0, 340.0, 18.0), inter(FontWeight::SemiBold, 12.5), pal.ink, text(TextAlign::Start))?;
                    if dev.connected {
                        p.fill_circle(Point::new(row.x + 45.0, row.y + 31.0), 2.5, pal.accent)?;
                        p.draw_text("Connected", Rect::new(row.x + 53.0, row.y + 23.0, 180.0, 16.0), inter(FontWeight::Regular, 11.0), pal.ink, text(TextAlign::Start))?;
                    } else {
                        p.draw_text("Paired", Rect::new(row.x + 42.0, row.y + 23.0, 180.0, 16.0), inter(FontWeight::Regular, 11.0), pal.text_muted, text(TextAlign::Start))?;
                    }
                    if let Some(pct) = dev.battery_percent {
                        let bat_color = if pct <= 20 { pal.accent } else { pal.ink };
                        p.draw_text(
                            &format!("{pct}%"),
                            Rect::new(row.right() - 72.0, row.y, 60.0, 44.0),
                            theme.text.island_mono,
                            bat_color,
                            text(TextAlign::End),
                        )?;
                    }
                }
            }
        }
    }

    pill(p, hits, theme, HIT_OPEN_BT_SETTINGS, Rect::new(16.0, 422.0, 508.0, 32.0), "Open Bluetooth settings")?;
    Ok(())
}

fn memory_text(bytes: u64) -> String {
    let mib = bytes as f64 / 1_048_576.0;
    if mib >= 1024.0 { format!("{:.1} GB", mib / 1024.0) } else { format!("{mib:.0} MB") }
}

pub fn paint_tasks(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Tasks) -> Result<()> {
    let pal = &theme.palette;
    let (used, total) = input.memory;
    let tiles = [
        ("CPU", format!("{:.0}%", input.cpu), input.cpu / 100.0),
        ("Memory", format!("{} of {}", memory_text(used), memory_text(total)), used as f32 / total.max(1) as f32),
    ];
    for (i, (name, value, fraction)) in tiles.into_iter().enumerate() {
        let tile = Rect::new(16.0 + i as f32 * 258.0, 44.0, 250.0, 58.0);
        p.fill_rounded_rect(tile, 10.0, pal.line)?;
        let head = Rect::new(tile.x + 12.0, tile.y + 8.0, tile.width - 24.0, 18.0);
        p.draw_text(name, head, inter(FontWeight::Regular, 11.0), pal.text_muted, text(TextAlign::Start))?;
        p.draw_text(&value, head, inter(FontWeight::SemiBold, 12.0), pal.ink, text(TextAlign::End))?;
        p.draw_progress_line(Rect::new(tile.x + 12.0, tile.y + 38.0, tile.width - 24.0, 6.0), fraction, pal.line, pal.accent)?;
    }
    // The question takes the column heads' line, so it stays put while the rows re-sort.
    if let Some(process) = &input.confirm {
        p.draw_text(&format!("End {process}?"), Rect::new(20.0, 107.0, 320.0, 24.0),
            inter(FontWeight::SemiBold, 12.5), pal.accent, text(TextAlign::Start))?;
        pill(p, hits, theme, HIT_CONFIRM, Rect::new(356.0, 107.0, 88.0, 24.0), "End task")?;
        pill(p, hits, theme, HIT_CANCEL, Rect::new(454.0, 107.0, 70.0, 24.0), "Cancel")?;
    } else {
        let muted = inter(FontWeight::Regular, 11.0);
        let status = if input.status.is_empty() { "App" } else { &input.status };
        p.draw_text(status, Rect::new(20.0, 110.0, 280.0, 18.0), muted, pal.text_muted, text(TextAlign::Start))?;
        p.draw_text("CPU", Rect::new(320.0, 110.0, 60.0, 18.0), muted, pal.text_muted, text(TextAlign::End))?;
        p.draw_text("Memory", Rect::new(390.0, 110.0, 80.0, 18.0), muted, pal.text_muted, text(TextAlign::End))?;
    }
    if input.rows.is_empty() {
        p.draw_text("Measuring…", Rect::new(16.0, 150.0, 508.0, 30.0), inter(FontWeight::Regular, 13.0), pal.text_muted, text(TextAlign::Center))?;
    }
    for (i, row) in input.rows.iter().enumerate().take(TASK_ROWS) {
        let line = Rect::new(16.0, 132.0 + i as f32 * 32.0, 508.0, 30.0);
        p.draw_text(&row.name, Rect::new(line.x + 8.0, line.y, 290.0, 30.0), inter(FontWeight::Regular, 12.5), pal.ink, text(TextAlign::Start))?;
        p.draw_text(&format!("{:.1}%", row.cpu), Rect::new(320.0, line.y, 60.0, 30.0), inter(FontWeight::Regular, 12.0),
            if row.cpu >= 50.0 { pal.accent } else { pal.ink }, text(TextAlign::End))?;
        p.draw_text(&memory_text(row.ram as u64), Rect::new(390.0, line.y, 80.0, 30.0), inter(FontWeight::Regular, 12.0),
            pal.text_muted, text(TextAlign::End))?;
        if row.terminable {
            let end = Rect::new(line.right() - 34.0, line.y + 3.0, 30.0, 24.0);
            p.fill_rounded_rect(end, 7.0, pal.line)?;
            p.draw_glyph(GLYPH_CLOSE, end, 9.0, pal.ink)?;
            hits.push_rounded(HIT_END + i as u32, end, 7.0, CursorKind::Hand);
        }
    }
    Ok(())
}

fn time_text(minutes: u32) -> String {
    if minutes >= 60 { format!("{}h {}m", minutes / 60, minutes % 60) } else { format!("{minutes}m") }
}

pub fn paint_usage(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Usage) -> Result<()> {
    let pal = &theme.palette;
    for (id, label, x, on) in [(HIT_TODAY, "Today", 16.0, !input.week), (HIT_WEEK, "7 days", 84.0, input.week)] {
        let chip = Rect::new(x, 46.0, 64.0, 26.0);
        if on {
            p.fill_rounded_rect(chip, 13.0, pal.line)?;
        }
        p.draw_text(label, chip, inter(FontWeight::SemiBold, 12.0), if on { pal.ink } else { pal.text_muted }, text(TextAlign::Center))?;
        hits.push_rounded(id, chip, 13.0, CursorKind::Hand);
    }
    let total = input.apps.iter().fold(0u32, |sum, app| sum.saturating_add(app.1));
    p.draw_text(&time_text(total), Rect::new(18.0, 82.0, 200.0, 46.0), inter(FontWeight::SemiBold, 34.0), pal.ink, text(TextAlign::Start))?;

    let most = input.days.iter().copied().max().unwrap_or(0).max(1);
    for (i, minutes) in input.days.into_iter().enumerate() {
        let x = 16.0 + i as f32 * 29.0;
        let height = (130.0 * minutes as f32 / most as f32).max(3.0);
        let shown = input.week || i == 6;
        p.fill_rounded_rect(Rect::new(x + 5.0, 290.0 - height, 18.0, height), 5.0, if shown { pal.accent } else { pal.line })?;
        let day = (input.today + i as u64).saturating_sub(6) % 7;
        p.draw_text(["M", "T", "W", "T", "F", "S", "S"][day as usize], Rect::new(x, 296.0, 28.0, 16.0),
            inter(FontWeight::SemiBold, 11.0), pal.text_muted, text(TextAlign::Center))?;
    }

    if input.apps.is_empty() {
        let (title, sub) = if let Some(err) = input.error {
            (err, "Close any program using screentime.json and reopen this tab")
        } else {
            ("Nothing counted here yet", "It stays on your PC.")
        };
        p.draw_text(title, Rect::new(240.0, 200.0, 284.0, 20.0), inter(FontWeight::SemiBold, 13.5),
            if input.error.is_some() { pal.accent } else { pal.ink }, text(TextAlign::Center))?;
        p.draw_text(sub, Rect::new(240.0, 222.0, 284.0, 18.0), inter(FontWeight::Regular, 12.0), pal.text_muted, text(TextAlign::Center))?;
    } else if let Some(err) = input.error {
        p.draw_text(err, Rect::new(16.0, 326.0, 210.0, 20.0), inter(FontWeight::Regular, 11.5), pal.accent, text(TextAlign::Start))?;
    }
    let first = input.apps.first().map_or(1, |app| app.1.max(1));
    for (i, (name, minutes)) in input.apps.iter().take(10).enumerate() {
        let row = Rect::new(240.0, 46.0 + i as f32 * 40.0, 284.0, 36.0);
        let line = Rect::new(row.x, row.y + 2.0, row.width, 18.0);
        p.draw_text(name, Rect::new(line.x, line.y, line.width - 70.0, 18.0), inter(FontWeight::Regular, 12.5), pal.ink, text(TextAlign::Start))?;
        p.draw_text(&time_text(*minutes), line, inter(FontWeight::Regular, 12.0), pal.text_muted, text(TextAlign::End))?;
        p.draw_progress_line(Rect::new(row.x, row.y + 26.0, row.width, 4.0), *minutes as f32 / first as f32, pal.line, pal.accent)?;
    }
    Ok(())
}

pub fn paint_tools(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, input: &Tools) -> Result<()> {
    let pal = &theme.palette;
    for (card, title) in [(Rect::new(16.0, 72.0, 244.0, 236.0), "Screenshot"), (Rect::new(268.0, 72.0, 256.0, 236.0), "Convert image")] {
        p.fill_rounded_rect(card, 16.0, pal.line)?;
        p.draw_text(title, Rect::new(card.x + 14.0, card.y + 10.0, card.width - 28.0, 20.0),
            inter(FontWeight::SemiBold, 13.0), pal.ink, text(TextAlign::Start))?;
    }
    let shots = [(GLYPH_AREA, "Region"), (GLYPH_WINDOW, "Window"), (GLYPH_SCREEN, "Screen")];
    for (i, (glyph, label)) in shots.into_iter().enumerate() {
        let button = Rect::new(30.0 + i as f32 * 74.0, 110.0, 68.0, 76.0);
        p.fill_rounded_rect(button, 10.0, pal.line)?;
        p.draw_glyph(glyph, Rect::new(button.x, button.y + 14.0, button.width, 28.0), 22.0, pal.ink)?;
        p.draw_text(label, Rect::new(button.x, button.y + 48.0, button.width, 18.0),
            inter(FontWeight::SemiBold, 11.5), pal.ink, text(TextAlign::Center))?;
        hits.push_rounded(HIT_SHOT + i as u32, button, 10.0, CursorKind::Hand);
    }
    p.draw_text("Shortcut", Rect::new(HOTKEY.x, HOTKEY.y - 24.0, HOTKEY.width, 18.0),
        inter(FontWeight::Regular, 11.0), pal.text_muted, text(TextAlign::Start))?;
    if !input.editing {
        pill(p, hits, theme, HIT_HOTKEY, HOTKEY, &input.hotkey)?;
    }
    for (i, label) in ["To PNG", "To JPEG"].into_iter().enumerate() {
        pill(p, hits, theme, HIT_CONVERT + i as u32, Rect::new(282.0, 110.0 + i as f32 * 42.0, 228.0, 34.0), label)?;
    }
    p.draw_text("Pick a picture, then where to save the copy.", Rect::new(282.0, 196.0, 228.0, 18.0),
        inter(FontWeight::Regular, 11.0), pal.text_muted, text(TextAlign::Start))?;

    let row = PREVIEW_ROW;
    p.fill_rounded_rect(row, 12.0, pal.line)?;
    p.draw_text("Press Space in Explorer to preview a file", Rect::new(row.x + 14.0, row.y, 380.0, 40.0),
        inter(FontWeight::Regular, 12.5), pal.ink, text(TextAlign::Start))?;
    let switch = Rect::new(row.right() - 54.0, row.y + 10.0, 40.0, 20.0);
    p.fill_rounded_rect(switch, 10.0, if input.preview { pal.accent } else { pal.line })?;
    let knob = if input.preview { switch.right() - 10.0 } else { switch.x + 10.0 };
    p.fill_circle(Point::new(knob, switch.y + 10.0), 7.0, if input.preview { pal.solid } else { pal.ink })?;
    hits.push_rounded(HIT_PREVIEW, row, 12.0, CursorKind::Hand);

    p.draw_text(&input.status, TOOLS_STATUS, inter(FontWeight::Regular, 12.0), pal.text_muted, text(TextAlign::Center))?;
    Ok(())
}

/// Where along `bar` a click fell, 0 to 1.
fn along(bar: Rect, x: f32) -> f32 {
    ((x - bar.x) / bar.width).clamp(0.0, 1.0)
}

pub fn pointer(tab: PanelId, event: PointerEvent) {
    let PointerEvent::Click { id, pos } = event else { return };
    let _ = crate::app::AppHandle.run_on_main_thread(move || {
        if island::tab_active() != Some(tab) { return; }
        match id {
            HIT_MUTE => crate::audio_devices::toggle_mute(),
            HIT_VOLUME => crate::audio_devices::set_volume(along(VOLUME_BAR, pos.x)),
            HIT_BRIGHTNESS => {
                if let Some(now) = quick::snapshot().brightness {
                    let target = (along(BRIGHTNESS_BAR, pos.x) * 100.0).round() as i32;
                    quick::request(quick::Action::Brightness(target - now as i32));
                }
            }
            HIT_OUTPUT => next_output(),
            HIT_TILE => quick::request(quick::Action::Wifi),
            809 => quick::request(quick::Action::Bluetooth),
            810 => quick::request(quick::Action::Microphone),
            811 => open_settings("ms-settings:network-airplanemode"),
            812 => open_settings("ms-settings:nightlight"),
            813 => open_settings("ms-settings:display"),
            HIT_WIFI_LIST => {
                CONTROLS_VIEW.set(ControlsView::Wifi);
                SUB_OFFSET.set(0);
                quick::request_wifi_list();
            }
            HIT_BT_LIST => {
                CONTROLS_VIEW.set(ControlsView::Bluetooth);
                SUB_OFFSET.set(0);
                quick::request_bt_list();
            }
            HIT_SUB_BACK => {
                CONTROLS_VIEW.set(ControlsView::Main);
                SUB_OFFSET.set(0);
                VISIBLE_WIFI.with(|v| v.borrow_mut().clear());
                quick::close_subview();
            }
            HIT_SUB_REFRESH => match CONTROLS_VIEW.get() {
                ControlsView::Wifi => quick::request_wifi_list(),
                ControlsView::Bluetooth => quick::request_bt_list(),
                ControlsView::Main => {}
            },
            HIT_SUB_TOGGLE => match CONTROLS_VIEW.get() {
                ControlsView::Wifi => quick::request(quick::Action::Wifi),
                ControlsView::Bluetooth => quick::request(quick::Action::Bluetooth),
                ControlsView::Main => {}
            },
            HIT_OPEN_LOCATION => open_settings("ms-settings:privacy-location"),
            HIT_OPEN_WIFI_SETTINGS => open_settings("ms-settings:network-wifi"),
            HIT_OPEN_BT_SETTINGS => open_settings("ms-settings:bluetooth"),
            HIT_WIFI_ROW..=839 => {
                let idx = (id - HIT_WIFI_ROW) as usize;
                let clicked = VISIBLE_WIFI.with(|v| v.borrow().get(idx).cloned());
                if let Some(net) = clicked {
                    let failed = matches!(
                        quick::wifi_list_state(),
                        quick::WifiListState::Ready { ref failed_profile, .. }
                            if failed_profile.is_some() && failed_profile.as_ref() == net.profile_name.as_ref()
                    );
                    if failed || net.profile_name.is_none() {
                        open_windows_wifi_list();
                    } else if net.connected {
                        quick::request_wifi_disconnect();
                    } else if let Some(profile) = net.profile_name {
                        quick::request_wifi_connect(profile);
                    }
                }
            }
            HIT_CONFIRM => {
                if let Some(selected) = CONFIRM.with(|slot| slot.borrow_mut().take()) {
                    STATUS.with(|s| *s.borrow_mut() = if task_manager::end(&selected) { "Task ended" } else { "Unable to end this task" }.into());
                    task_manager::sample();
                }
            }
            HIT_CANCEL => { CONFIRM.with(|s| s.borrow_mut().take()); }
            HIT_END..=869 => {
                let selected = VISIBLE.with(|s| s.borrow().get((id - HIT_END) as usize).cloned());
                STATUS.with(|s| s.borrow_mut().clear());
                CONFIRM.with(|s| *s.borrow_mut() = selected);
            }
            HIT_TODAY => WEEK.set(false),
            HIT_WEEK => WEEK.set(true),
            HIT_SHOT => crate::screen_capture::start_region(),
            891 => crate::screen_capture::window(),
            892 => crate::screen_capture::screen(),
            HIT_HOTKEY => edit_hotkey(),
            HIT_CONVERT => crate::image_conversion::pick(false),
            895 => crate::image_conversion::pick(true),
            HIT_PREVIEW => {
                let config = crate::config::current_payload().config;
                if let Err(error) = crate::config::update_config_key("tools", "explorer_preview", !config.tools.explorer_preview) {
                    crate::logger::warn(error);
                }
            }
            _ => {}
        }
        island::redraw_tab();
    });
}

fn open_settings(uri: &'static str) {
    crate::launcher::open_settings_uri(uri);
}

fn open_windows_wifi_list() {
    if !crate::launcher::open_uri("ms-availablenetworks:") {
        open_settings("ms-settings:network-wifi");
    }
}

/// Sends sound to the output after the current one.
fn next_output() {
    let outputs = crate::audio_devices::snapshot().output;
    let current = outputs.iter().position(|d| d.selected).unwrap_or(0);
    if let Some(next) = outputs.get((current + 1) % outputs.len().max(1)) {
        crate::audio_devices::select(next.id.clone());
    }
}

pub fn wheel(tab: PanelId, delta: i32) {
    if tab == PanelId::TaskManager {
        TASK_OFFSET.set(TASK_OFFSET.get().saturating_add_signed(if delta < 0 { 3 } else { -3 })
            .min(task_manager::rows().len().saturating_sub(TASK_ROWS)));
        island::redraw_tab();
    } else if tab == PanelId::QuickControls {
        let max_offset = match CONTROLS_VIEW.get() {
            ControlsView::Wifi => match quick::wifi_list_state() {
                quick::WifiListState::Ready { networks, .. } => networks.len().saturating_sub(SUB_ROWS),
                _ => 0,
            },
            ControlsView::Bluetooth => match quick::bt_list_state() {
                quick::BtListState::Ready(devices) => devices.len().saturating_sub(SUB_ROWS),
                _ => 0,
            },
            ControlsView::Main => return,
        };
        SUB_OFFSET.set(SUB_OFFSET.get().saturating_add_signed(if delta < 0 { 1 } else { -1 }).min(max_offset));
        island::redraw_tab();
    }
}

fn edit_hotkey() {
    let Some((origin, dpi)) = island::tab_origin() else { return };
    let theme = Theme::from_config(&crate::config::current_payload().config);
    let owner = HWND(island::hwnd() as *mut c_void);
    let field = FieldHost::create(owner, &theme, dpi, "Type a shortcut, e.g. Ctrl+Alt+F9", 32, |key| {
        if key == KeyAction::Close { FIELD.with(|f| f.borrow_mut().take()); }
        if key == KeyAction::Launch {
            if let Some(value) = FIELD.with(|field| field.borrow().as_ref().map(|f| f.shared.text())) {
                let saved = crate::config::parse_hotkey(&value).is_ok()
                    && crate::config::update_config_key("tools", "screenshot_hotkey", value.as_str()).is_ok();
                STATUS.with(|s| *s.borrow_mut() = if saved { "Shortcut saved" } else { "Shortcut was not saved" }.into());
                if saved { FIELD.with(|field| field.borrow_mut().take()); }
            }
        }
        island::redraw_tab();
    }, || {}, || {});
    if let Some(field) = field {
        field.place(origin, dpi, HOTKEY);
        if field.shared.focus() { FIELD.with(|f| *f.borrow_mut() = Some(field)); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batteries::{BatteryDeviceKind, PairedBluetoothDevice};
    use crate::config::{ColorMode, Material};
    use crate::ui::surface::{DibSurface, Graphics};
    use crate::ui::tokens::TRANSPARENT;
    use crate::ui::DpiScale;

    #[test]
    fn short_tabs_end_right_after_their_content() {
        assert_eq!(controls_height(ControlsView::Main), 380.0);
        assert_eq!(controls_height(ControlsView::Wifi), 470.0);
        assert_eq!(tools_height(false), 374.0);
        assert_eq!(tools_height(true), 408.0);
    }

    #[test]
    fn quick_controls_chevrons_and_subviews_hit_test_cleanly() {
        let gfx = Graphics::new().expect("graphics");
        let theme = Theme::new(ColorMode::Dark, Material::Solid, 38);
        let mut surf = DibSurface::new(gfx, 540.0, 470.0, 96).expect("dib");

        // 1. Main view: Wi-Fi and Bluetooth chevrons sit above tile hit-boxes without stealing tile body.
        let mut hits = HitMap::default();
        let controls = Controls {
            volume: Some(0.6),
            muted: false,
            output: "Headphones".into(),
            brightness: Some(80),
            radios: [Some(true), Some(true), Some(true)],
        };
        surf.render(TRANSPARENT, |p| paint_controls(p, &mut hits, &theme, &controls)).unwrap();
        assert_eq!(hits.hit_test_dip(Point::new(260.0, 120.0), DpiScale::STANDARD).map(|r| r.id), Some(HIT_TILE));
        assert_eq!(hits.hit_test_dip(Point::new(358.0, 92.0), DpiScale::STANDARD).map(|r| r.id), Some(HIT_WIFI_LIST));
        assert_eq!(hits.hit_test_dip(Point::new(502.0, 92.0), DpiScale::STANDARD).map(|r| r.id), Some(HIT_BT_LIST));

        // 2. Wi-Fi LocationDenied state exposes Back and Open Location settings.
        let mut wifi_hits = HitMap::default();
        surf.render(TRANSPARENT, |p| {
            paint_wifi_subview(p, &mut wifi_hits, &theme, Some(true), &quick::WifiListState::LocationDenied, 0)
        }).unwrap();
        assert_eq!(wifi_hits.hit_test_dip(Point::new(40.0, 86.0), DpiScale::STANDARD).map(|r| r.id), Some(HIT_SUB_BACK));
        assert_eq!(wifi_hits.hit_test_dip(Point::new(270.0, 276.0), DpiScale::STANDARD).map(|r| r.id), Some(HIT_OPEN_LOCATION));

        // 3. Bluetooth Ready state is read-only (no hit on device rows) with Back + Open Bluetooth settings.
        let mut bt_hits = HitMap::default();
        let bt_state = quick::BtListState::Ready(vec![
            PairedBluetoothDevice {
                id: "bt:1".into(),
                name: "MX Master 3S".into(),
                kind: BatteryDeviceKind::Mouse,
                connected: true,
                battery_percent: Some(82),
            },
        ]);
        surf.render(TRANSPARENT, |p| {
            paint_bt_subview(p, &mut bt_hits, &theme, Some(true), &bt_state, 0)
        }).unwrap();
        assert_eq!(bt_hits.hit_test_dip(Point::new(40.0, 86.0), DpiScale::STANDARD).map(|r| r.id), Some(HIT_SUB_BACK));
        assert_eq!(bt_hits.hit_test_dip(Point::new(200.0, 134.0), DpiScale::STANDARD), None, "Bluetooth rows must be read-only");
        assert_eq!(bt_hits.hit_test_dip(Point::new(270.0, 438.0), DpiScale::STANDARD).map(|r| r.id), Some(HIT_OPEN_BT_SETTINGS));
    }
}
