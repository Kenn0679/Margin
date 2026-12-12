//! Native Settings window: pure Rust and Win32, no web view.
//!
//! An ordinary focusable window, 480px wide, in Ink (always the solid fill: it is an opaque
//! window). Every control is a real Win32 control, so Tab, Shift+Tab, Space, Enter and screen
//! readers work: owner-drawn `BUTTON`s for segments, checkboxes and the Edit widgets button, and
//! `EDIT`s for the hotkeys and the city. Owner drawing and the window background are rendered
//! with the shared Direct2D painter into a DIB and copied onto the window DC.
//!
//! Changes are written to config.toml at once with [`config::update_config_key`]; the config
//! watcher then reloads and applies them everywhere, including back into this window.
//!
//! Main thread only. Window procedures never hold the `WIN` borrow across a Win32 call that can
//! send messages back (`SetWindowTextW`, `EnableWindow`, `SetFocus`, `DestroyWindow`, ...).

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Once, OnceLock};

use crate::app::AppHandle;
use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, InvalidateRect,
    SetBkColor, SetTextColor, HBRUSH, HDC, HFONT, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, IsWindowEnabled, SetFocus, VK_ESCAPE, VK_RETURN,
    VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowTextLengthW,
    GetWindowTextW, IsIconic, IsWindow, LoadCursorW, MoveWindow, PostMessageW, RegisterClassExW,
    SendMessageW, SetForegroundWindow, SetWindowPos, SetWindowTextW, ShowWindow, BM_CLICK,
    BN_CLICKED, BS_OWNERDRAW, EN_KILLFOCUS, EN_SETFOCUS, ES_AUTOHSCROLL, HMENU, HWND_TOP,
    IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE, SW_SHOW, WA_INACTIVE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_ACTIVATE, WM_CHAR, WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_DESTROY,
    WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_KEYDOWN, WM_NCDESTROY, WM_PAINT, WM_SETFONT,
    WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, WS_MINIMIZEBOX,
    WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

use crate::config::{
    self, parse_hotkey, BarEdge, ColorMode, ConfigPayload, DockMonitor, DockVisibility, LayoutMode, MarginConfig,
    Material,
    MAX_WEATHER_CITY_CHARS,
};
use crate::logger;
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::surface::{shared_graphics, DibSurface};
use crate::ui::tokens::{radii, with_alpha, FontWeight, Theme, TypeStyle};
use crate::ui::{DpiScale, Point, Rect};

// ---------------------------------------------------------------------------
// Pure model: controls, their state and the config edit each one makes
// ---------------------------------------------------------------------------

/// Every interactive control, in Tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ctl {
    Layout(LayoutMode),
    EditWidgets,
    Rail(&'static str),
    WidgetsMaster,
    Widget(&'static str),
    Material(Material),
    Mode(ColorMode),
    Edge(BarEdge),
    DockVisibility(DockVisibility),
    DockMonitor(DockMonitor),
    EditHotkey,
    LauncherHotkey,
    City,
    Autostart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Segment,
    Toggle,
    Button,
    Text,
}

pub const CONTROLS: [(Ctl, &str); 32] = [
    (Ctl::Layout(LayoutMode::Canvas), "Canvas"),
    (Ctl::Layout(LayoutMode::ZenRail), "Zen Rail"),
    (Ctl::EditWidgets, "Edit widgets"),
    (Ctl::Rail("weather"), "Weather"),
    (Ctl::Rail("system"), "CPU and RAM"),
    (Ctl::Rail("batteries"), "Battery"),
    (Ctl::WidgetsMaster, "Show desktop widgets"),
    (Ctl::Widget("clock"), "Clock"),
    (Ctl::Widget("weather"), "Weather"),
    (Ctl::Widget("now_playing"), "Now playing"),
    (Ctl::Widget("system"), "System monitor"),
    (Ctl::Widget("batteries"), "Batteries"),
    (Ctl::Widget("pomodoro"), "Focus timer"),
    (Ctl::Widget("notes"), "Notes"),
    (Ctl::Material(Material::Glass), "Glass"),
    (Ctl::Material(Material::Solid), "Solid"),
    (Ctl::Mode(ColorMode::Dark), "Dark"),
    (Ctl::Mode(ColorMode::Light), "Light"),
    (Ctl::Edge(BarEdge::Top), "Top"),
    (Ctl::Edge(BarEdge::Bottom), "Bottom"),
    (Ctl::Edge(BarEdge::Left), "Left"),
    (Ctl::Edge(BarEdge::Right), "Right"),
    (Ctl::DockVisibility(DockVisibility::AlwaysShow), "Always show"),
    (Ctl::DockVisibility(DockVisibility::SmartHide), "Smart hide"),
    (Ctl::DockVisibility(DockVisibility::AutoHide), "Auto hide"),
    (Ctl::DockMonitor(DockMonitor::Primary), "Primary"),
    (Ctl::DockMonitor(DockMonitor::BottomMost), "Bottom-most"),
    (Ctl::EditHotkey, "Edit widgets key"),
    (Ctl::LauncherHotkey, "Launcher key"),
    (Ctl::City, "Weather city"),
    (Ctl::Autostart, "Start with Windows"),
    (Ctl::Widget("__unused"), ""),
];

/// The real controls (the last `CONTROLS` slot is padding for the fixed-size array).
pub fn controls() -> &'static [(Ctl, &'static str)] {
    &CONTROLS[..CONTROLS.len() - 1]
}

pub const fn kind(ctl: Ctl) -> Kind {
    match ctl {
        Ctl::Layout(_) | Ctl::Material(_) | Ctl::Mode(_) | Ctl::Edge(_) | Ctl::DockVisibility(_) | Ctl::DockMonitor(_) => {
            Kind::Segment
        }
        Ctl::EditWidgets => Kind::Button,
        Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::City => Kind::Text,
        Ctl::Rail(_) | Ctl::WidgetsMaster | Ctl::Widget(_) | Ctl::Autostart => Kind::Toggle,
    }
}

pub fn label(ctl: Ctl) -> &'static str {
    controls().iter().find(|(c, _)| *c == ctl).map_or("", |(_, l)| l)
}

/// Win32 control id (`WM_COMMAND`, `WM_DRAWITEM`).
pub fn ctl_id(ctl: Ctl) -> u16 {
    100 + controls().iter().position(|(c, _)| *c == ctl).unwrap_or(0) as u16
}

pub fn ctl_from_id(id: u16) -> Option<Ctl> {
    controls().get(id.checked_sub(100)? as usize).map(|(c, _)| *c)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CtlState {
    /// Selected segment, checked toggle, or Edit Widgets mode on.
    pub on: bool,
    pub enabled: bool,
}

pub fn ctl_state(ctl: Ctl, cfg: &MarginConfig, editing: bool) -> CtlState {
    let w = &cfg.widgets;
    let (on, enabled) = match ctl {
        Ctl::Layout(m) => (w.layout_mode == m, true),
        Ctl::EditWidgets => (editing, w.cards_shown()),
        Ctl::Rail(k) => (w.rail.chip_on(k), true),
        Ctl::WidgetsMaster => (w.enabled, true),
        Ctl::Widget(k) => (w.is_widget_enabled(k), w.enabled),
        Ctl::Material(m) => (cfg.appearance.material == m, true),
        Ctl::Mode(m) => (cfg.appearance.mode == m, true),
        Ctl::Edge(e) => (cfg.bar.edge == e, true),
        Ctl::DockVisibility(v) => (cfg.dock.visibility == v, cfg.dock.enabled),
        Ctl::DockMonitor(m) => (cfg.dock.monitor == m, cfg.dock.enabled),
        Ctl::Autostart => (cfg.general.autostart, true),
        Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::City => (false, true),
    };
    CtlState { on, enabled }
}

/// Name read by screen readers (the button's window text): label, group and state.
pub fn accessible_name(ctl: Ctl, state: CtlState) -> String {
    let l = label(ctl);
    match ctl {
        Ctl::Layout(_) | Ctl::Material(_) | Ctl::Mode(_) | Ctl::Edge(_) | Ctl::DockVisibility(_) | Ctl::DockMonitor(_) => {
            let group = match ctl {
                Ctl::DockVisibility(_) => "Dock visibility",
                Ctl::DockMonitor(_) => "Dock monitor",
                _ => row_label(ctl),
            };
            format!("{group}: {l}{}", if state.on { ", selected" } else { "" })
        }
        Ctl::Rail(_) => format!("{l} chip, {}", if state.on { "on" } else { "off" }),
        Ctl::Widget(_) => format!("{l} widget, {}", if state.on { "on" } else { "off" }),
        Ctl::WidgetsMaster | Ctl::Autostart => {
            format!("{l}, {}", if state.on { "on" } else { "off" })
        }
        _ => l.to_string(),
    }
}

/// A value written to config.toml.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditValue {
    Str(String),
    Bool(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigEdit {
    pub section: String,
    pub key: &'static str,
    pub value: EditValue,
}

fn edit(section: impl Into<String>, key: &'static str, value: EditValue) -> Option<ConfigEdit> {
    Some(ConfigEdit {
        section: section.into(),
        key,
        value,
    })
}

/// The config edit a click (or Space/Enter) on `ctl` makes; `None` when nothing changes.
pub fn click_edit(ctl: Ctl, cfg: &MarginConfig) -> Option<ConfigEdit> {
    let st = ctl_state(ctl, cfg, false);
    if !st.enabled {
        return None;
    }
    let s = |v: &str| EditValue::Str(v.to_string());
    match ctl {
        Ctl::Layout(_) | Ctl::Material(_) | Ctl::Mode(_) | Ctl::Edge(_) | Ctl::DockVisibility(_) | Ctl::DockMonitor(_)
            if st.on =>
        {
            None
        }
        Ctl::Layout(m) => edit("widgets", "layout_mode", s(m.as_str())),
        Ctl::Material(m) => edit("appearance", "material", s(m.as_str())),
        Ctl::Mode(m) => edit("appearance", "mode", s(m.as_str())),
        Ctl::Edge(e) => edit("bar", "edge", s(e.as_str())),
        Ctl::DockVisibility(v) => edit("dock", "visibility", s(v.as_str())),
        Ctl::DockMonitor(m) => edit("dock", "monitor", s(m.as_str())),
        Ctl::Rail(k) => edit("widgets.rail", k, EditValue::Bool(!st.on)),
        Ctl::WidgetsMaster => edit("widgets", "enabled", EditValue::Bool(!st.on)),
        Ctl::Widget(k) => edit(format!("widgets.{k}"), "enabled", EditValue::Bool(!st.on)),
        Ctl::Autostart => edit("general", "autostart", EditValue::Bool(!st.on)),
        Ctl::EditWidgets | Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::City => None,
    }
}

/// The value a text field shows for the current config.
pub fn text_value(ctl: Ctl, cfg: &MarginConfig) -> String {
    match ctl {
        Ctl::EditHotkey => cfg.widgets.edit_hotkey.clone(),
        Ctl::LauncherHotkey => cfg.launcher.hotkey.clone(),
        Ctl::City => cfg.widgets.weather.city.clone().unwrap_or_default(),
        _ => String::new(),
    }
}

/// Validates a text field and returns its edit; `Ok(None)` when it matches the config already.
/// Errors never contain the city text (errors are shown and may be logged).
pub fn text_edit(ctl: Ctl, text: &str, cfg: &MarginConfig) -> std::result::Result<Option<ConfigEdit>, String> {
    let text = text.trim();
    if text == text_value(ctl, cfg).trim() {
        return Ok(None);
    }
    match ctl {
        Ctl::EditHotkey | Ctl::LauncherHotkey => {
            parse_hotkey(text).map_err(|_| {
                "Use a modifier and a key, such as Alt+E (Space works for the launcher)".to_string()
            })?;
            let (section, key) = if ctl == Ctl::EditHotkey {
                ("widgets", "edit_hotkey")
            } else {
                ("launcher", "hotkey")
            };
            Ok(edit(section, key, EditValue::Str(text.to_string())))
        }
        Ctl::City => {
            if text.chars().any(char::is_control) || text.chars().count() > MAX_WEATHER_CITY_CHARS {
                return Err(format!("A city name is at most {MAX_WEATHER_CITY_CHARS} characters"));
            }
            Ok(edit("widgets.weather", "city", EditValue::Str(text.to_string())))
        }
        _ => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Pure layout (logical DIPs)
// ---------------------------------------------------------------------------

pub const WIDTH: f32 = 480.0;
pub const PAD: f32 = 24.0;
pub const TITLE_H: f32 = 24.0;
pub const STATUS_H: f32 = 18.0;
pub const HEADING_H: f32 = 22.0;
pub const ROW_H: f32 = 28.0;
pub const ROW_GAP: f32 = 4.0;
pub const SECTION_GAP: f32 = 12.0;
pub const LABEL_W: f32 = 136.0;
/// Room around each control's visual for the 2px focus ring at 2px offset.
pub const RING: f32 = 4.0;
pub const SEG_GAP: f32 = 6.0;
pub const BUTTON_W: f32 = 132.0;
const TOGGLE_COLUMNS: usize = 3;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SettingsLayout {
    /// Visual rect of each control (the Win32 control is this rect grown by [`RING`]).
    pub controls: Vec<(Ctl, Rect)>,
    pub headings: Vec<(&'static str, Rect)>,
    pub labels: Vec<(&'static str, Rect)>,
    pub title: Rect,
    pub status: Rect,
    pub height: f32,
}

impl SettingsLayout {
    pub fn rect_of(&self, ctl: Ctl) -> Option<Rect> {
        self.controls.iter().find(|(c, _)| *c == ctl).map(|(_, r)| *r)
    }
}

/// Row label of a labelled row (segments and text fields).
pub fn row_label(ctl: Ctl) -> &'static str {
    match ctl {
        Ctl::Layout(_) => "Layout mode",
        Ctl::EditWidgets => "Widgets",
        Ctl::Material(_) => "Material",
        Ctl::Mode(_) => "Mode",
        Ctl::Edge(_) => "Bar edge",
        Ctl::DockVisibility(_) => "Visibility",
        Ctl::DockMonitor(_) => "Monitor",
        Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::City => label(ctl),
        _ => "",
    }
}

pub fn layout_settings() -> SettingsLayout {
    let content_w = WIDTH - PAD * 2.0;
    let field_x = PAD + LABEL_W;
    let field_w = WIDTH - PAD - field_x;
    let mut out = SettingsLayout {
        title: Rect::new(PAD, PAD, content_w, TITLE_H),
        status: Rect::new(PAD, PAD + TITLE_H, content_w, STATUS_H),
        ..Default::default()
    };
    let mut y = PAD + TITLE_H + STATUS_H + 8.0;

    let heading = |out: &mut SettingsLayout, y: &mut f32, text: &'static str| {
        out.headings.push((text, Rect::new(PAD, *y, content_w, HEADING_H)));
        *y += HEADING_H;
    };
    // A labelled row of equal segments, a button or a text field.
    let row = |out: &mut SettingsLayout, y: &mut f32, ctls: &[Ctl]| {
        out.labels.push((row_label(ctls[0]), Rect::new(PAD, *y, LABEL_W, ROW_H)));
        let n = ctls.len() as f32;
        let w = match kind(ctls[0]) {
            Kind::Button => BUTTON_W,
            Kind::Text => field_w,
            _ => (field_w - SEG_GAP * (n - 1.0)) / n,
        };
        for (i, c) in ctls.iter().enumerate() {
            let x = field_x + i as f32 * (w + SEG_GAP);
            out.controls.push((*c, Rect::new(x, *y, w, ROW_H)));
        }
        *y += ROW_H + ROW_GAP;
    };
    // Full-width toggles in columns.
    let toggles = |out: &mut SettingsLayout, y: &mut f32, ctls: &[Ctl], columns: usize| {
        let col_w = content_w / columns as f32;
        for chunk in ctls.chunks(columns) {
            for (i, c) in chunk.iter().enumerate() {
                out.controls.push((*c, Rect::new(PAD + i as f32 * col_w, *y, col_w - SEG_GAP, ROW_H)));
            }
            *y += ROW_H + ROW_GAP;
        }
    };

    heading(&mut out, &mut y, "Layout");
    row(&mut out, &mut y, &[Ctl::Layout(LayoutMode::Canvas), Ctl::Layout(LayoutMode::ZenRail)]);
    row(&mut out, &mut y, &[Ctl::EditWidgets]);
    y += SECTION_GAP - ROW_GAP;

    heading(&mut out, &mut y, "Zen Rail chips");
    toggles(&mut out, &mut y, &[Ctl::Rail("weather"), Ctl::Rail("system"), Ctl::Rail("batteries")], TOGGLE_COLUMNS);
    y += SECTION_GAP - ROW_GAP;

    heading(&mut out, &mut y, "Desktop widgets");
    toggles(&mut out, &mut y, &[Ctl::WidgetsMaster], 1);
    let widget_toggles: Vec<Ctl> = controls()
        .iter()
        .map(|(c, _)| *c)
        .filter(|c| matches!(c, Ctl::Widget(_)))
        .collect();
    toggles(&mut out, &mut y, &widget_toggles, TOGGLE_COLUMNS);
    y += SECTION_GAP - ROW_GAP;

    heading(&mut out, &mut y, "Appearance");
    row(&mut out, &mut y, &[Ctl::Material(Material::Glass), Ctl::Material(Material::Solid)]);
    row(&mut out, &mut y, &[Ctl::Mode(ColorMode::Dark), Ctl::Mode(ColorMode::Light)]);
    row(
        &mut out,
        &mut y,
        &[Ctl::Edge(BarEdge::Top), Ctl::Edge(BarEdge::Bottom), Ctl::Edge(BarEdge::Left), Ctl::Edge(BarEdge::Right)],
    );
    y += SECTION_GAP - ROW_GAP;

    heading(&mut out, &mut y, "Dock");
    row(
        &mut out,
        &mut y,
        &[
            Ctl::DockVisibility(DockVisibility::AlwaysShow),
            Ctl::DockVisibility(DockVisibility::SmartHide),
            Ctl::DockVisibility(DockVisibility::AutoHide),
        ],
    );
    row(&mut out, &mut y, &[Ctl::DockMonitor(DockMonitor::Primary), Ctl::DockMonitor(DockMonitor::BottomMost)]);
    y += SECTION_GAP - ROW_GAP;

    heading(&mut out, &mut y, "Keys and places");
    row(&mut out, &mut y, &[Ctl::EditHotkey]);
    row(&mut out, &mut y, &[Ctl::LauncherHotkey]);
    row(&mut out, &mut y, &[Ctl::City]);
    toggles(&mut out, &mut y, &[Ctl::Autostart], 1);

    out.height = (y - ROW_GAP + PAD).ceil();
    out
}

// ---------------------------------------------------------------------------
// Painting (shared by the live window and the gallery)
// ---------------------------------------------------------------------------

/// Settings always use the solid fill: the window is opaque.
pub fn settings_theme(cfg: &MarginConfig) -> Theme {
    Theme::new(cfg.appearance.mode, Material::Solid, cfg.bar.height)
}

fn body() -> TypeStyle {
    TypeStyle::inter(FontWeight::Regular, 13.0, 1.3)
}

/// Window background: title, save status, section headings, row labels and the text-field boxes.
pub fn paint_backdrop(
    p: &Painter<'_>,
    theme: &Theme,
    layout: &SettingsLayout,
    status: &str,
    focused_field: Option<Ctl>,
) -> Result<()> {
    let pal = &theme.palette;
    let one = TextOptions {
        valign: VertAlign::Center,
        ..TextOptions::single_line()
    };
    p.draw_text("Settings", layout.title, TypeStyle::inter(FontWeight::SemiBold, 16.0, 1.2), pal.ink, one)?;
    p.draw_text(status, layout.status, TypeStyle::inter(FontWeight::Regular, 12.0, 1.2), pal.muted, one)?;
    for (text, r) in &layout.headings {
        p.draw_text(text, *r, TypeStyle::inter(FontWeight::Medium, 13.0, 1.2), pal.muted, one)?;
        p.draw_line(
            Point::new(r.x + 120.0, r.y + r.height * 0.5),
            Point::new(r.right(), r.y + r.height * 0.5),
            1.0,
            pal.line,
        )?;
    }
    for (text, r) in &layout.labels {
        p.draw_text(text, *r, body(), pal.ink, one)?;
    }
    for (ctl, r) in &layout.controls {
        if kind(*ctl) != Kind::Text {
            continue;
        }
        if focused_field == Some(*ctl) {
            p.stroke_rounded_rect(*r, radii::INPUT, 2.0, pal.accent)?;
        } else {
            p.stroke_rounded_rect(*r, radii::INPUT, 1.0, pal.line)?;
        }
    }
    Ok(())
}

/// Paints one owner-drawn control. `visual` is its rect inside the control window (the window
/// is [`RING`] larger on every side so the focus ring fits).
pub fn paint_control(
    p: &Painter<'_>,
    theme: &Theme,
    ctl: Ctl,
    visual: Rect,
    state: CtlState,
    focused: bool,
    pressed: bool,
) -> Result<()> {
    let pal = &theme.palette;
    let fade = |c: D2D1_COLOR_F| if state.enabled { c } else { with_alpha(c, c.a * 0.35) };
    let center = TextOptions {
        align: TextAlign::Center,
        valign: VertAlign::Center,
        ..TextOptions::single_line()
    };
    let radius = radii::MODULE_MAX;
    match kind(ctl) {
        Kind::Segment => {
            if state.on {
                p.fill_and_stroke_rounded_rect(visual, radius, pal.line, pal.line)?;
            } else {
                p.stroke_rounded_rect(visual, radius, 1.0, pal.line)?;
            }
            let (weight, color) = if state.on {
                (FontWeight::SemiBold, pal.ink)
            } else {
                (FontWeight::Medium, pal.muted)
            };
            p.draw_text(label(ctl), visual, TypeStyle::inter(weight, 13.0, 1.2), fade(color), center)?;
        }
        Kind::Button => {
            let fill = if pressed || state.on { pal.line } else { pal.solid };
            p.fill_and_stroke_rounded_rect(visual, radius, fill, fade(pal.line))?;
            let text = if state.on { "Editing…" } else { label(ctl) };
            p.draw_text(text, visual, TypeStyle::inter(FontWeight::Medium, 13.0, 1.2), fade(pal.ink), center)?;
        }
        Kind::Toggle => {
            let box_r = Rect::new(visual.x + 4.0, visual.y + (visual.height - 16.0) * 0.5, 16.0, 16.0);
            if state.on {
                p.fill_rounded_rect(box_r, radii::CHECKBOX, fade(pal.accent))?;
                p.draw_icon(Icon::Check, box_r.inset(2.0, 2.0), pal.on_accent)?;
            } else {
                p.stroke_rounded_rect(box_r, radii::CHECKBOX, 1.0, fade(with_alpha(pal.ink, 0.45)))?;
            }
            let text_r = Rect::new(box_r.right() + 10.0, visual.y, visual.right() - box_r.right() - 10.0, visual.height);
            p.draw_text(
                label(ctl),
                text_r,
                body(),
                fade(pal.ink),
                TextOptions {
                    valign: VertAlign::Center,
                    ..TextOptions::single_line()
                },
            )?;
        }
        Kind::Text => {}
    }
    if focused {
        p.draw_focus_ring(visual, radius, pal.accent)?;
    }
    Ok(())
}

/// Text field geometry: where the `EDIT` sits inside its box.
pub fn edit_rect(field: Rect) -> Rect {
    Rect::new(field.x + 10.0, field.y + (field.height - 18.0) * 0.5, field.width - 20.0, 18.0)
}

// ---------------------------------------------------------------------------
// Live window (main thread only)
// ---------------------------------------------------------------------------

static APP: OnceLock<AppHandle> = OnceLock::new();
static REGISTER: Once = Once::new();
const CLASS: PCWSTR = w!("MarginSettings");
const SUBCLASS_ID: usize = 0x5E77;
const EM_SETSEL: u32 = 0x00B1;
const EM_LIMITTEXT: u32 = 0x00C5;
const ODS_SELECTED: u32 = 0x0001;
const ODS_FOCUS: u32 = 0x0010;
const DWMWA_USE_IMMERSIVE_DARK_MODE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(20);
const STATUS_IDLE: &str = "Changes are saved to config.toml right away.";

/// `DRAWITEMSTRUCT` (kept local so the crate needs no extra `windows` feature; the dock's
/// owner-drawn menu uses it too).
#[repr(C)]
pub(crate) struct DrawItem {
    pub(crate) ctl_type: u32,
    pub(crate) ctl_id: u32,
    pub(crate) item_id: u32,
    pub(crate) item_action: u32,
    pub(crate) item_state: u32,
    pub(crate) hwnd_item: HWND,
    pub(crate) hdc: HDC,
    pub(crate) rc_item: RECT,
    pub(crate) item_data: usize,
}

struct Win {
    hwnd: HWND,
    dpi: u32,
    layout: SettingsLayout,
    children: Vec<(Ctl, HWND)>,
    font: HFONT,
    brush: HBRUSH,
    cfg: MarginConfig,
    status: String,
    focused_field: Option<Ctl>,
    last_focus: HWND,
}

thread_local! {
    static WIN: RefCell<Option<Win>> = const { RefCell::new(None) };
}

pub fn init(app: AppHandle) {
    let _ = APP.set(app);
}

/// Opens (or brings forward) the Settings window from any thread.
pub fn request_open() {
    if let Some(app) = APP.get() {
        let _ = app.run_on_main_thread(open);
    }
}

fn with_win<R>(f: impl FnOnce(&mut Win) -> R) -> Option<R> {
    WIN.with(|w| w.try_borrow_mut().ok()?.as_mut().map(f))
}

fn colorref(c: D2D1_COLOR_F) -> COLORREF {
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    COLORREF(ch(c.r) | (ch(c.g) << 8) | (ch(c.b) << 16))
}

fn px(dpi: u32, r: Rect) -> RECT {
    let s = DpiScale::from_dpi(dpi);
    let f = |v: f32| (v * s.factor()).round() as i32;
    RECT {
        left: f(r.x),
        top: f(r.y),
        right: f(r.right()),
        bottom: f(r.bottom()),
    }
}

/// Win32 rect of a control: the visual rect, grown by the focus-ring margin for buttons.
fn child_rect(ctl: Ctl, visual: Rect) -> Rect {
    if kind(ctl) == Kind::Text {
        edit_rect(visual)
    } else {
        visual.inset(-RING, -RING)
    }
}

fn open() {
    let existing = with_win(|w| w.hwnd);
    if let Some(hwnd) = existing {
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        return;
    }
    if let Err(e) = create() {
        logger::error(format!("settings: window failed: {e}"));
    }
}

fn create() -> Result<()> {
    let cfg = config::current_payload().config;
    let layout = layout_settings();
    let monitors = crate::monitor::enumerate_monitors();
    let mon = monitors.iter().find(|m| m.is_primary).or_else(|| monitors.first());
    let (dpi, work) = mon.map_or((96, RECT { left: 0, top: 0, right: 1280, bottom: 720 }), |m| {
        (m.dpi, crate::widgets::effective_work_area(m))
    });
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    let ex = WS_EX_CONTROLPARENT;
    let mut outer = px(dpi, Rect::from_size(WIDTH, layout.height));
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut outer, style, false, ex, dpi);
    }
    let (w, h) = (outer.right - outer.left, outer.bottom - outer.top);
    let x = work.left + ((work.right - work.left - w) / 2).max(0);
    let y = work.top + ((work.bottom - work.top - h) / 2).max(0);

    unsafe {
        let hinst = GetModuleHandleW(None)?;
        REGISTER.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                hIcon: windows::Win32::UI::WindowsAndMessaging::LoadIconW(hinst, PCWSTR(crate::tray::APP_ICON_ID as usize as *const u16))
                    .unwrap_or_default(),
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        let hwnd = CreateWindowExW(ex, CLASS, w!("Margin Settings"), style, x, y, w, h, None, None, hinst, None)?;
        let theme = settings_theme(&cfg);
        WIN.with(|slot| {
            *slot.borrow_mut() = Some(Win {
                hwnd,
                dpi,
                layout,
                children: Vec::new(),
                font: HFONT::default(),
                brush: HBRUSH::default(),
                cfg: cfg.clone(),
                status: STATUS_IDLE.to_string(),
                focused_field: None,
                last_focus: HWND::default(),
            })
        });
        let mut children = Vec::new();
        for (ctl, _) in controls() {
            let id = HMENU(ctl_id(*ctl) as usize as *mut c_void);
            let child = if kind(*ctl) == Kind::Text {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("EDIT"),
                    &HSTRING::from(text_value(*ctl, &cfg)),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    0, 0, 1, 1, hwnd, id, hinst, None,
                )
            } else {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("BUTTON"),
                    &HSTRING::from(label(*ctl)),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
                    0, 0, 1, 1, hwnd, id, hinst, None,
                )
            };
            match child {
                Ok(c) => {
                    let _ = SetWindowSubclass(c, Some(child_proc), SUBCLASS_ID, 0);
                    if *ctl == Ctl::City {
                        SendMessageW(c, EM_LIMITTEXT, WPARAM(MAX_WEATHER_CITY_CHARS), LPARAM(0));
                    }
                    children.push((*ctl, c));
                }
                Err(e) => logger::warn(format!("settings: control '{}' failed: {e}", label(*ctl))),
            }
        }
        with_win(|w| w.children = children);
        // The real DPI may differ from the monitor's guess (per-monitor awareness).
        let real = GetDpiForWindow(hwnd);
        if real != 0 && real != dpi {
            with_win(|w| w.dpi = real);
        }
        apply_theme(&theme);
        relayout();
        refresh_controls();
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        if let Some(first) = with_win(|w| w.children.first().map(|c| c.1)).flatten() {
            let _ = SetFocus(first);
        }
    }
    logger::info("settings: opened");
    Ok(())
}

/// Closes the window (main thread; also used at exit). An unsaved field is saved first.
pub fn close() {
    if let Some(hwnd) = with_win(|w| w.hwnd) {
        commit_focused_field();
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// Saves the text field that has focus. Destroying the window would otherwise drop it: the
/// field's EN_KILLFOCUS arrives after WM_DESTROY has already cleared the window state.
fn commit_focused_field() {
    let field = with_win(|w| {
        let ctl = w.focused_field?;
        w.children.iter().find(|(c, _)| *c == ctl).map(|(c, h)| (*c, *h))
    })
    .flatten();
    if let Some((ctl, hwnd)) = field {
        commit_text(ctl, hwnd);
    }
}

/// Font, edit brush and title-bar colour for the current theme.
fn apply_theme(theme: &Theme) {
    let Some((hwnd, dpi, children)) = with_win(|w| (w.hwnd, w.dpi, w.children.clone())) else {
        return;
    };
    let height = -((13.0 * dpi.max(96) as f32 / 96.0).round() as i32);
    // shortcut: GDI cannot use the bundled Inter files, so the EDITs use Segoe UI (as in Notes).
    let font = unsafe { CreateFontW(height, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI")) };
    let brush = unsafe { CreateSolidBrush(colorref(theme.palette.solid)) };
    let old = with_win(|w| {
        (
            std::mem::replace(&mut w.font, font),
            std::mem::replace(&mut w.brush, brush),
        )
    });
    unsafe {
        let dark = BOOL::from(theme.palette.mode == ColorMode::Dark);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const BOOL as *const c_void,
            size_of::<BOOL>() as u32,
        );
        for (ctl, c) in &children {
            if kind(*ctl) == Kind::Text {
                SendMessageW(*c, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
        }
        if let Some((f, b)) = old {
            if !f.0.is_null() {
                let _ = DeleteObject(f);
            }
            if !b.0.is_null() {
                let _ = DeleteObject(b);
            }
        }
        let _ = InvalidateRect(hwnd, None, BOOL(1));
    }
}

/// Moves every control to its layout rect at the window's DPI.
fn relayout() {
    let Some((dpi, layout, children)) = with_win(|w| (w.dpi, w.layout.clone(), w.children.clone())) else {
        return;
    };
    for (ctl, c) in children {
        if let Some(r) = layout.rect_of(ctl) {
            let rc = px(dpi, child_rect(ctl, r));
            unsafe {
                let _ = MoveWindow(c, rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top, true);
            }
        }
    }
}

/// Re-reads state into every control: enabled, accessible name, field text, repaint.
fn refresh_controls() {
    let Some((hwnd, cfg, children, focused)) =
        with_win(|w| (w.hwnd, w.cfg.clone(), w.children.clone(), w.focused_field))
    else {
        return;
    };
    let editing = crate::edit_mode::is_active();
    for (ctl, c) in children {
        let st = ctl_state(ctl, &cfg, editing);
        unsafe {
            if kind(ctl) == Kind::Text {
                if focused != Some(ctl) {
                    let _ = SetWindowTextW(c, &HSTRING::from(text_value(ctl, &cfg)));
                }
            } else {
                let _ = SetWindowTextW(c, &HSTRING::from(accessible_name(ctl, st)));
                let _ = EnableWindow(c, st.enabled);
                let _ = InvalidateRect(c, None, BOOL(0));
            }
        }
    }
    unsafe {
        let _ = InvalidateRect(hwnd, None, BOOL(0));
    }
}

/// Hot-reloaded config: refresh the window when it is open (main thread).
pub fn apply_config(payload: &ConfigPayload) {
    let Some(old_theme) = with_win(|w| {
        let t = settings_theme(&w.cfg);
        w.cfg = payload.config.clone();
        t
    }) else {
        return;
    };
    let theme = settings_theme(&payload.config);
    if theme != old_theme {
        apply_theme(&theme);
    }
    refresh_controls();
}

/// Edit Widgets mode turned on or off: the button shows it.
pub fn edit_mode_changed() {
    refresh_controls();
}

fn set_status(text: String) {
    if let Some(hwnd) = with_win(|w| {
        w.status = text;
        w.hwnd
    }) {
        unsafe {
            let _ = InvalidateRect(hwnd, None, BOOL(0));
        }
    }
}

fn write(edit: ConfigEdit) {
    let value: toml_edit::Value = match edit.value {
        EditValue::Str(s) => s.into(),
        EditValue::Bool(b) => b.into(),
    };
    match config::update_config_key(&edit.section, edit.key, value) {
        Ok(()) => set_status(STATUS_IDLE.to_string()),
        Err(e) => {
            // Never log or show the city itself: update errors carry key names only.
            logger::warn(format!("settings: could not save {}.{}: {e}", edit.section, edit.key));
            set_status("Not saved: config.toml has an error or could not be written.".to_string());
        }
    }
}

fn on_click(ctl: Ctl) {
    if ctl == Ctl::EditWidgets {
        crate::edit_mode::request_set(!crate::edit_mode::is_active());
        return;
    }
    let Some(cfg) = with_win(|w| w.cfg.clone()) else {
        return;
    };
    if let Some(edit) = click_edit(ctl, &cfg) {
        write(edit);
    }
}

fn read_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

fn commit_text(ctl: Ctl, hwnd: HWND) {
    let Some(cfg) = with_win(|w| w.cfg.clone()) else {
        return;
    };
    match text_edit(ctl, &read_text(hwnd), &cfg) {
        Ok(Some(edit)) => write(edit),
        Ok(None) => {}
        Err(msg) => set_status(msg),
    }
}

fn child_ctl(hwnd: HWND) -> Option<Ctl> {
    with_win(|w| w.children.iter().find(|(_, c)| *c == hwnd).map(|(ctl, _)| *ctl)).flatten()
}

/// Moves keyboard focus to the next (or previous) enabled control, wrapping around.
fn move_focus(from: HWND, back: bool) {
    let Some(children) = with_win(|w| w.children.clone()) else {
        return;
    };
    let order: Vec<HWND> = children
        .iter()
        .map(|(_, c)| *c)
        .filter(|c| unsafe { IsWindowEnabled(*c).as_bool() })
        .collect();
    if order.is_empty() {
        return;
    }
    let n = order.len();
    let next = match order.iter().position(|c| *c == from) {
        Some(i) if back => order[(i + n - 1) % n],
        Some(i) => order[(i + 1) % n],
        None => order[0],
    };
    unsafe {
        let _ = SetFocus(next);
    }
}

fn paint_window(hwnd: HWND) {
    let Some((dpi, layout, cfg, status, focused)) =
        with_win(|w| (w.dpi, w.layout.clone(), w.cfg.clone(), w.status.clone(), w.focused_field))
    else {
        return;
    };
    let theme = settings_theme(&cfg);
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        if let Some(gfx) = shared_graphics() {
            if let Ok(mut surf) = DibSurface::new_px(gfx, rc.right.max(1), rc.bottom.max(1), dpi) {
                let ok = surf.render(theme.palette.solid, |p| paint_backdrop(p, &theme, &layout, &status, focused));
                if ok.is_ok() {
                    let _ = surf.blit_to(hdc, 0, 0);
                }
            }
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

fn draw_item(di: &DrawItem) {
    let Some(ctl) = ctl_from_id(di.ctl_id as u16) else {
        return;
    };
    let Some((dpi, cfg)) = with_win(|w| (w.dpi, w.cfg.clone())) else {
        return;
    };
    let theme = settings_theme(&cfg);
    let mut st = ctl_state(ctl, &cfg, crate::edit_mode::is_active());
    st.enabled = unsafe { IsWindowEnabled(di.hwnd_item).as_bool() };
    // ODS_NOFOCUSRECT is ignored: without a dialog manager Windows may keep focus cues hidden,
    // and the 2px ring is the only focus indicator.
    let focused = di.item_state & ODS_FOCUS != 0;
    let pressed = di.item_state & ODS_SELECTED != 0;
    let (w, h) = (di.rc_item.right - di.rc_item.left, di.rc_item.bottom - di.rc_item.top);
    let Some(gfx) = shared_graphics() else {
        return;
    };
    let scale = DpiScale::from_dpi(dpi);
    let visual = Rect::new(RING, RING, scale.px_to_dip(w) - RING * 2.0, scale.px_to_dip(h) - RING * 2.0);
    if let Ok(mut surf) = DibSurface::new_px(gfx, w.max(1), h.max(1), dpi) {
        let ok = surf.render(theme.palette.solid, |p| paint_control(p, &theme, ctl, visual, st, focused, pressed));
        if ok.is_ok() {
            let _ = surf.blit_to(di.hdc, di.rc_item.left, di.rc_item.top);
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint_window(hwnd);
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_DRAWITEM => {
            if let Some(di) = (lparam.0 as *const DrawItem).as_ref() {
                draw_item(di);
            }
            return LRESULT(1);
        }
        WM_CTLCOLOREDIT => {
            let colors = with_win(|w| {
                let pal = settings_theme(&w.cfg).palette;
                (colorref(pal.ink), colorref(pal.solid), w.brush)
            });
            if let Some((ink, fill, brush)) = colors {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, ink);
                SetBkColor(hdc, fill);
                return LRESULT(brush.0 as isize);
            }
        }
        WM_COMMAND => {
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            let child = HWND(lparam.0 as *mut c_void);
            if let Some(ctl) = ctl_from_id((wparam.0 & 0xFFFF) as u16) {
                match code {
                    BN_CLICKED if kind(ctl) != Kind::Text => on_click(ctl),
                    EN_SETFOCUS => {
                        with_win(|w| w.focused_field = Some(ctl));
                        SendMessageW(child, EM_SETSEL, WPARAM(0), LPARAM(-1));
                        let _ = InvalidateRect(hwnd, None, BOOL(0));
                    }
                    EN_KILLFOCUS => {
                        with_win(|w| w.focused_field = None);
                        commit_text(ctl, child);
                        let _ = InvalidateRect(hwnd, None, BOOL(0));
                    }
                    _ => {}
                }
            }
            return LRESULT(0);
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                let focus = GetFocus();
                with_win(|w| w.last_focus = focus);
            } else {
                let target = with_win(|w| {
                    if w.last_focus.is_invalid() {
                        w.children.first().map(|c| c.1)
                    } else {
                        Some(w.last_focus)
                    }
                })
                .flatten();
                if let Some(t) = target {
                    if IsWindow(t).as_bool() {
                        let _ = SetFocus(t);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xFFFF) as u32;
            if let Some(r) = (lparam.0 as *const RECT).as_ref() {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let cfg = with_win(|w| {
                w.dpi = dpi;
                w.cfg.clone()
            });
            if let Some(cfg) = cfg {
                apply_theme(&settings_theme(&cfg));
                relayout();
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            // The X button, Alt+F4 and Esc all land here. Esc in a field has already put the
            // saved value back, so this commit is then a no-op.
            commit_focused_field();
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        WM_DESTROY => {
            let old = WIN.with(|w| w.borrow_mut().take());
            if let Some(win) = old {
                if !win.font.0.is_null() {
                    let _ = DeleteObject(win.font);
                }
                if !win.brush.0.is_null() {
                    let _ = DeleteObject(win.brush);
                }
            }
            logger::info("settings: closed");
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn child_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(child_proc), id);
        }
        WM_KEYDOWN => {
            let ctl = child_ctl(hwnd);
            let is_text = ctl.is_some_and(|c| kind(c) == Kind::Text);
            match wparam.0 as u16 {
                k if k == VK_TAB.0 => {
                    move_focus(hwnd, GetKeyState(VK_SHIFT.0 as i32) < 0);
                    return LRESULT(0);
                }
                k if k == VK_RETURN.0 => {
                    if is_text {
                        if let Some(c) = ctl {
                            commit_text(c, hwnd);
                        }
                    } else {
                        SendMessageW(hwnd, BM_CLICK, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(0);
                }
                k if k == VK_ESCAPE.0 => {
                    if let (true, Some(c)) = (is_text, ctl) {
                        // Esc drops an uncommitted edit before the window closes.
                        if let Some(cfg) = with_win(|w| w.cfg.clone()) {
                            let _ = SetWindowTextW(hwnd, &HSTRING::from(text_value(c, &cfg)));
                        }
                    }
                    if let Some(parent) = with_win(|w| w.hwnd) {
                        let _ = PostMessageW(parent, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        // Swallow the characters of the keys handled above so the EDIT does not beep.
        WM_CHAR if matches!(wparam.0, 0x09 | 0x0D | 0x1B) => return LRESULT(0),
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_control_has_a_unique_id_label_and_one_layout_slot() {
        let layout = layout_settings();
        assert_eq!(controls().len(), 31);
        for (ctl, l) in controls() {
            assert!(!l.is_empty());
            assert_eq!(ctl_from_id(ctl_id(*ctl)), Some(*ctl));
            assert_eq!(layout.controls.iter().filter(|(c, _)| c == ctl).count(), 1, "{ctl:?}");
        }
        assert_eq!(ctl_from_id(99), None);
        assert_eq!(ctl_from_id(100 + 31), None);
        // Tab order follows the visual order top to bottom, left to right.
        let order: Vec<Ctl> = controls().iter().map(|(c, _)| *c).collect();
        let visual: Vec<Ctl> = layout.controls.iter().map(|(c, _)| *c).collect();
        assert_eq!(order, visual);
    }

    #[test]
    fn layout_is_480_wide_fits_small_screens_and_never_overlaps() {
        let layout = layout_settings();
        // 1080p at 125% leaves about 816 logical px under a taskbar; keep room for the caption
        // (about 32px with borders).
        assert!(layout.height <= 780.0, "height {}", layout.height);
        let all: Vec<Rect> = layout
            .controls
            .iter()
            .map(|(_, r)| r.inset(-RING, -RING))
            .chain(layout.labels.iter().map(|(_, r)| *r))
            .chain(layout.headings.iter().map(|(_, r)| *r))
            .collect();
        for r in &all {
            assert!(r.x >= PAD - RING - 0.01 && r.right() <= WIDTH - PAD + RING + 0.01, "{r:?}");
            assert!(r.bottom() <= layout.height);
        }
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                let overlap = a.x < b.right() - 0.01
                    && b.x < a.right() - 0.01
                    && a.y < b.bottom() - 0.01
                    && b.y < a.bottom() - 0.01;
                // Focus-ring margins of neighbours may touch; the visuals themselves never do.
                let ring_only = (a.width - b.width).abs() >= 0.0 && overlap && {
                    let (va, vb) = (a.inset(RING, RING), b.inset(RING, RING));
                    !(va.x < vb.right() && vb.x < va.right() && va.y < vb.bottom() && vb.y < va.bottom())
                };
                assert!(!overlap || ring_only, "{a:?} overlaps {b:?}");
            }
        }
        let seg = layout.rect_of(Ctl::Edge(BarEdge::Right)).unwrap();
        assert!((seg.right() - (WIDTH - PAD)).abs() < 0.01);
        let field = layout.rect_of(Ctl::City).unwrap();
        assert_eq!(field.x, PAD + LABEL_W);
        assert!(edit_rect(field).height <= field.height);
    }

    #[test]
    fn control_state_follows_config_and_disables_what_cannot_apply() {
        let mut cfg = MarginConfig::default();
        let on = |c, cfg: &MarginConfig| ctl_state(c, cfg, false).on;
        assert!(on(Ctl::Layout(LayoutMode::Canvas), &cfg));
        assert!(!on(Ctl::Layout(LayoutMode::ZenRail), &cfg));
        assert!(on(Ctl::Material(Material::Glass), &cfg));
        assert!(on(Ctl::Edge(BarEdge::Top), &cfg));
        assert!(ctl_state(Ctl::EditWidgets, &cfg, false).enabled);
        assert!(ctl_state(Ctl::EditWidgets, &cfg, true).on);

        cfg.widgets.layout_mode = LayoutMode::ZenRail;
        assert!(!ctl_state(Ctl::EditWidgets, &cfg, false).enabled, "Edit widgets is Canvas only");
        cfg.widgets.enabled = false;
        assert!(!ctl_state(Ctl::Widget("clock"), &cfg, false).enabled);
        assert!(ctl_state(Ctl::WidgetsMaster, &cfg, false).enabled);
        assert_eq!(accessible_name(Ctl::Layout(LayoutMode::ZenRail), ctl_state(Ctl::Layout(LayoutMode::ZenRail), &cfg, false)), "Layout mode: Zen Rail, selected");
        assert_eq!(accessible_name(Ctl::Rail("system"), CtlState { on: false, enabled: true }), "CPU and RAM chip, off");
        assert_eq!(accessible_name(Ctl::Widget("notes"), CtlState { on: true, enabled: true }), "Notes widget, on");
    }

    #[test]
    fn clicks_and_text_fields_map_to_exact_config_edits() {
        let mut cfg = MarginConfig::default();
        assert_eq!(click_edit(Ctl::Layout(LayoutMode::Canvas), &cfg), None, "already selected");
        assert_eq!(
            click_edit(Ctl::Layout(LayoutMode::ZenRail), &cfg),
            edit("widgets", "layout_mode", EditValue::Str("zen_rail".into()))
        );
        assert_eq!(click_edit(Ctl::Rail("weather"), &cfg), edit("widgets.rail", "weather", EditValue::Bool(false)));
        assert_eq!(click_edit(Ctl::Widget("now_playing"), &cfg), edit("widgets.now_playing", "enabled", EditValue::Bool(false)));
        assert_eq!(click_edit(Ctl::Edge(BarEdge::Left), &cfg), edit("bar", "edge", EditValue::Str("left".into())));
        assert_eq!(click_edit(Ctl::Mode(ColorMode::Light), &cfg), edit("appearance", "mode", EditValue::Str("light".into())));
        assert_eq!(click_edit(Ctl::Autostart, &cfg), edit("general", "autostart", EditValue::Bool(true)));
        assert_eq!(click_edit(Ctl::DockVisibility(DockVisibility::SmartHide), &cfg), None, "default");
        assert_eq!(
            click_edit(Ctl::DockVisibility(DockVisibility::AutoHide), &cfg),
            edit("dock", "visibility", EditValue::Str("auto_hide".into()))
        );
        assert_eq!(
            click_edit(Ctl::DockMonitor(DockMonitor::BottomMost), &cfg),
            edit("dock", "monitor", EditValue::Str("bottom_most".into()))
        );
        let mut off = cfg.clone();
        off.dock.enabled = false;
        assert_eq!(click_edit(Ctl::DockMonitor(DockMonitor::BottomMost), &off), None, "dock off: greyed");
        assert_eq!(
            accessible_name(Ctl::DockVisibility(DockVisibility::SmartHide), ctl_state(Ctl::DockVisibility(DockVisibility::SmartHide), &cfg, false)),
            "Dock visibility: Smart hide, selected"
        );
        assert_eq!(click_edit(Ctl::EditWidgets, &cfg), None);
        cfg.widgets.enabled = false;
        assert_eq!(click_edit(Ctl::Widget("clock"), &cfg), None, "disabled toggles do nothing");

        // Every edit the model produces is accepted by the real config patcher.
        let mut raw = config::DEFAULT_CONFIG_TOML.to_string();
        let cfg = MarginConfig::default();
        for (ctl, _) in controls() {
            if let Some(e) = click_edit(*ctl, &cfg) {
                let v: toml_edit::Value = match e.value {
                    EditValue::Str(s) => s.into(),
                    EditValue::Bool(b) => b.into(),
                };
                raw = config::patch_toml_value(&raw, &e.section, e.key, v)
                    .unwrap_or_else(|err| panic!("{ctl:?}: {err}"));
            }
        }
        let back = config::parse_and_validate(&raw).expect("all edits valid");
        assert_eq!(back.bar.edge, BarEdge::Right, "last edge segment wins");
        assert!(back.general.autostart);

        assert_eq!(text_edit(Ctl::EditHotkey, " Alt+E ", &cfg), Ok(None));
        assert_eq!(
            text_edit(Ctl::EditHotkey, "Ctrl+Alt+W", &cfg),
            Ok(edit("widgets", "edit_hotkey", EditValue::Str("Ctrl+Alt+W".into())))
        );
        assert_eq!(
            text_edit(Ctl::LauncherHotkey, "Win+Space", &cfg),
            Ok(edit("launcher", "hotkey", EditValue::Str("Win+Space".into())))
        );
        assert!(text_edit(Ctl::EditHotkey, "E", &cfg).is_err());
        assert_eq!(
            text_edit(Ctl::City, "Hà Nội", &cfg),
            Ok(edit("widgets.weather", "city", EditValue::Str("Hà Nội".into())))
        );
        let long = "x".repeat(MAX_WEATHER_CITY_CHARS + 1);
        let err = text_edit(Ctl::City, &long, &cfg).unwrap_err();
        assert!(!err.contains("xxx"), "errors never echo the city");
    }
}
