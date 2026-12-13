//! Native Settings window: pure Rust and Win32, no web view.
//!
//! An ordinary focusable window with an opaque, warm surface. Every control is a real Win32 control, so Tab, Shift+Tab, Space, Enter and screen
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
    EnableWindow, GetFocus, GetKeyState, IsWindowEnabled, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowTextLengthW,
    GetWindowTextW, IsIconic, IsWindow, IsWindowVisible, LoadCursorW, MoveWindow, PostMessageW,
    RegisterClassExW, SendMessageW, SetForegroundWindow, SetWindowPos, SetWindowTextW, ShowWindow,
    BM_CLICK, BN_CLICKED, BS_OWNERDRAW, EN_KILLFOCUS, EN_SETFOCUS, ES_AUTOHSCROLL, HMENU, HWND_TOP,
    IDC_ARROW, MINMAXINFO, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNA,
    WA_INACTIVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CHAR, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLOREDIT, WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_GETMINMAXINFO,
    WM_KEYDOWN, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_SETFONT, WM_SIZE, WNDCLASSEXW, WS_CAPTION,
    WS_CHILD, WS_CLIPCHILDREN, WS_EX_CONTROLPARENT, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
    WS_TABSTOP, WS_THICKFRAME,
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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    #[default]
    Appearance,
    Widgets,
    Shortcuts,
    About,
}

impl Page {
    pub const ALL: [Self; 4] = [
        Self::Appearance,
        Self::Widgets,
        Self::Shortcuts,
        Self::About,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Widgets => "Widgets",
            Self::Shortcuts => "Shortcuts & Location",
            Self::About => "About",
        }
    }

    const fn description(self) -> &'static str {
        match self {
            Self::Appearance => "Choose how Margin looks and where it sits.",
            Self::Widgets => "Choose what appears on the desktop or in Zen Rail.",
            Self::Shortcuts => "Set your shortcuts, weather city, and startup preference.",
            Self::About => concat!("Margin ", env!("CARGO_PKG_VERSION"), " for Windows"),
        }
    }
}

/// Every interactive control, in Tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ctl {
    Page(Page),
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
    HideTaskbar,
    EditHotkey,
    LauncherHotkey,
    DockHotkey,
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

const CONTROLS: &[(Ctl, &str)] = &[
    (Ctl::Page(Page::Appearance), Page::Appearance.name()),
    (Ctl::Page(Page::Widgets), Page::Widgets.name()),
    (Ctl::Page(Page::Shortcuts), Page::Shortcuts.name()),
    (Ctl::Page(Page::About), Page::About.name()),
    (Ctl::Layout(LayoutMode::Canvas), "Canvas"),
    (Ctl::Layout(LayoutMode::ZenRail), "Zen Rail"),
    (Ctl::EditWidgets, "Edit widgets"),
    (Ctl::Rail("weather"), "Weather"),
    (Ctl::Rail("system"), "CPU / RAM"),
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
    (Ctl::HideTaskbar, "Hide Windows Taskbar while Margin runs"),
    (Ctl::EditHotkey, "Edit widgets"),
    (Ctl::LauncherHotkey, "App launcher"),
    (Ctl::DockHotkey, "Dock"),
    (Ctl::City, "Weather city"),
    (Ctl::Autostart, "Start with Windows"),
];

pub fn controls() -> &'static [(Ctl, &'static str)] {
    CONTROLS
}

pub const fn kind(ctl: Ctl) -> Kind {
    match ctl {
        Ctl::Layout(_) | Ctl::Material(_) | Ctl::Mode(_) | Ctl::Edge(_) | Ctl::DockVisibility(_) | Ctl::DockMonitor(_) => {
            Kind::Segment
        }
        Ctl::Page(_) | Ctl::EditWidgets => Kind::Button,
        Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::DockHotkey | Ctl::City => Kind::Text,
        Ctl::Rail(_) | Ctl::WidgetsMaster | Ctl::Widget(_) | Ctl::HideTaskbar | Ctl::Autostart => {
            Kind::Toggle
        }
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
        Ctl::Page(_) => (false, true),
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
        Ctl::HideTaskbar => (cfg.dock.hide_windows_taskbar, cfg.dock.enabled),
        Ctl::Autostart => (cfg.general.autostart, true),
        Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::DockHotkey | Ctl::City => (false, true),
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
        Ctl::WidgetsMaster | Ctl::HideTaskbar | Ctl::Autostart => {
            format!("{l}, {}", if state.on { "on" } else { "off" })
        }
        Ctl::Page(_) if state.on => format!("{l}, current page"),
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
        Ctl::HideTaskbar => edit("dock", "hide_windows_taskbar", EditValue::Bool(!st.on)),
        Ctl::Autostart => edit("general", "autostart", EditValue::Bool(!st.on)),
        Ctl::Page(_) | Ctl::EditWidgets | Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::DockHotkey | Ctl::City => None,
    }
}

/// The value a text field shows for the current config.
pub fn text_value(ctl: Ctl, cfg: &MarginConfig) -> String {
    match ctl {
        Ctl::EditHotkey => cfg.widgets.edit_hotkey.clone(),
        Ctl::LauncherHotkey => cfg.launcher.hotkey.clone(),
        Ctl::DockHotkey => cfg.dock.hotkey.clone(),
        Ctl::City => cfg.widgets.weather.city.clone().unwrap_or_default(),
        _ => String::new(),
    }
}

/// Validates a text field and returns its edit; `Ok(None)` when it matches the config already.
/// Errors never contain the city text (errors are shown and may be logged).
pub fn text_edit(
    ctl: Ctl,
    text: &str,
    cfg: &MarginConfig,
) -> std::result::Result<Option<ConfigEdit>, String> {
    let text = text.trim();
    if text == text_value(ctl, cfg).trim() {
        return Ok(None);
    }
    match ctl {
        Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::DockHotkey => {
            parse_hotkey(text).map_err(|_| {
                "Use a modifier and a key, such as Alt+E, Alt+Space or Alt+Grave.".to_string()
            })?;
            let (section, key) = match ctl {
                Ctl::DockHotkey => ("dock", "hotkey"),
                Ctl::LauncherHotkey => ("launcher", "hotkey"),
                _ => ("widgets", "edit_hotkey"),
            };
            Ok(edit(section, key, EditValue::Str(text.to_string())))
        }
        Ctl::City => {
            if text.chars().any(char::is_control) || text.chars().count() > MAX_WEATHER_CITY_CHARS {
                return Err(format!(
                    "A city name is at most {MAX_WEATHER_CITY_CHARS} characters"
                ));
            }
            Ok(edit(
                "widgets.weather",
                "city",
                EditValue::Str(text.to_string()),
            ))
        }
        _ => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Pure layout (logical DIPs)
// ---------------------------------------------------------------------------

pub const WIDTH: f32 = 636.0;
pub const HEIGHT: f32 = 420.0;
pub const MIN_WIDTH: f32 = 624.0;
const SIDEBAR_W: f32 = 192.0;
const PAD: f32 = 22.0;
const ROW_H: f32 = 32.0;
const ROW_STEP: f32 = 40.0;
const LABEL_W: f32 = 108.0;
const RING: f32 = 4.0;
const SEG_GAP: f32 = 8.0;

#[derive(Debug, Clone, PartialEq)]
pub struct SettingsLayout {
    pub page: Page,
    pub size: Rect,
    pub controls: Vec<(Ctl, Rect)>,
    headings: Vec<(&'static str, Rect)>,
    labels: Vec<(&'static str, Rect)>,
}

impl SettingsLayout {
    pub fn rect_of(&self, ctl: Ctl) -> Option<Rect> {
        self.controls.iter().find(|(c, _)| *c == ctl).map(|(_, r)| *r)
    }
}

pub fn row_label(ctl: Ctl) -> &'static str {
    match ctl {
        Ctl::Layout(_) => "Layout mode",
        Ctl::Material(_) => "Material",
        Ctl::Mode(_) => "Theme",
        Ctl::Edge(_) => "Bar position",
        Ctl::DockVisibility(_) => "Dock visibility",
        Ctl::DockMonitor(_) => "Dock monitor",
        Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::DockHotkey | Ctl::City => label(ctl),
        _ => "",
    }
}

pub fn layout_settings(page: Page, width: f32, height: f32) -> SettingsLayout {
    let left = SIDEBAR_W + PAD;
    let content_w = (width - left - PAD).max(1.0);
    let field_x = left + LABEL_W;
    let field_w = (content_w - LABEL_W).max(1.0);
    let mut out = SettingsLayout {
        page,
        size: Rect::from_size(width, height),
        controls: Page::ALL
            .iter()
            .enumerate()
            .map(|(i, page)| {
                (
                    Ctl::Page(*page),
                    Rect::new(12.0, 68.0 + i as f32 * 43.0, SIDEBAR_W - 24.0, 35.0),
                )
            })
            .collect(),
        headings: Vec::new(),
        labels: Vec::new(),
    };
    let mut y = 91.0;
    let heading = |out: &mut SettingsLayout, y: &mut f32, text| {
        out.headings
            .push((text, Rect::new(left, *y, content_w, 20.0)));
        *y += 25.0;
    };
    let row = |out: &mut SettingsLayout, y: &mut f32, ctls: &[Ctl]| {
        out.labels.push((
            row_label(ctls[0]),
            Rect::new(left, *y, LABEL_W - RING, ROW_H),
        ));
        let count = ctls.len() as f32;
        let w = (field_w - SEG_GAP * (count - 1.0)) / count;
        for (i, &ctl) in ctls.iter().enumerate() {
            out.controls.push((
                ctl,
                Rect::new(field_x + i as f32 * (w + SEG_GAP), *y, w, ROW_H),
            ));
        }
        *y += ROW_STEP;
    };
    let tiles = |out: &mut SettingsLayout, y: &mut f32, ctls: &[Ctl], columns: usize| {
        let col_w = (content_w - SEG_GAP * (columns - 1) as f32) / columns as f32;
        for chunk in ctls.chunks(columns) {
            for (i, &ctl) in chunk.iter().enumerate() {
                out.controls.push((
                    ctl,
                    Rect::new(left + i as f32 * (col_w + SEG_GAP), *y, col_w, ROW_H),
                ));
            }
            *y += ROW_STEP;
        }
    };

    match page {
        Page::Appearance => {
            row(
                &mut out,
                &mut y,
                &[
                    Ctl::Layout(LayoutMode::Canvas),
                    Ctl::Layout(LayoutMode::ZenRail),
                ],
            );
            row(
                &mut out,
                &mut y,
                &[
                    Ctl::Material(Material::Glass),
                    Ctl::Material(Material::Solid),
                ],
            );
            row(
                &mut out,
                &mut y,
                &[Ctl::Mode(ColorMode::Dark), Ctl::Mode(ColorMode::Light)],
            );
            row(
                &mut out,
                &mut y,
                &[
                    Ctl::Edge(BarEdge::Top),
                    Ctl::Edge(BarEdge::Bottom),
                    Ctl::Edge(BarEdge::Left),
                    Ctl::Edge(BarEdge::Right),
                ],
            );
            row(
                &mut out,
                &mut y,
                &[
                    Ctl::DockVisibility(DockVisibility::AlwaysShow),
                    Ctl::DockVisibility(DockVisibility::SmartHide),
                    Ctl::DockVisibility(DockVisibility::AutoHide),
                ],
            );
            row(
                &mut out,
                &mut y,
                &[
                    Ctl::DockMonitor(DockMonitor::Primary),
                    Ctl::DockMonitor(DockMonitor::BottomMost),
                ],
            );
            tiles(&mut out, &mut y, &[Ctl::HideTaskbar], 1);
        }
        Page::Widgets => {
            tiles(&mut out, &mut y, &[Ctl::WidgetsMaster, Ctl::EditWidgets], 2);
            let widget_toggles: Vec<Ctl> = controls()
                .iter()
                .map(|(ctl, _)| *ctl)
                .filter(|ctl| matches!(ctl, Ctl::Widget(_)))
                .collect();
            tiles(&mut out, &mut y, &widget_toggles, 2);
            heading(&mut out, &mut y, "Zen Rail chips");
            tiles(
                &mut out,
                &mut y,
                &[
                    Ctl::Rail("weather"),
                    Ctl::Rail("system"),
                    Ctl::Rail("batteries"),
                ],
                3,
            );
        }
        Page::Shortcuts => {
            row(&mut out, &mut y, &[Ctl::EditHotkey]);
            row(&mut out, &mut y, &[Ctl::LauncherHotkey]);
            row(&mut out, &mut y, &[Ctl::DockHotkey]);
            row(&mut out, &mut y, &[Ctl::City]);
            tiles(&mut out, &mut y, &[Ctl::Autostart], 1);
        }
        Page::About => {}
    }
    out
}

// ---------------------------------------------------------------------------
// Painting (shared by the live window and the gallery)
// ---------------------------------------------------------------------------

pub fn settings_theme(cfg: &MarginConfig) -> Theme {
    Theme::new(cfg.appearance.mode, Material::Solid, cfg.bar.height)
}

fn body() -> TypeStyle {
    TypeStyle::inter(FontWeight::Regular, 13.0, 1.3)
}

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
    let x = SIDEBAR_W + PAD;
    let width = layout.size.width - x - PAD;
    p.fill_rect(Rect::from_size(SIDEBAR_W, layout.size.height), pal.solid_layer())?;
    p.draw_line(
        Point::new(SIDEBAR_W, 0.0),
        Point::new(SIDEBAR_W, layout.size.height),
        1.0,
        pal.line,
    )?;
    p.draw_text(
        "Margin",
        Rect::new(22.0, 17.0, SIDEBAR_W - 44.0, 35.0),
        TypeStyle::inter(FontWeight::Medium, 23.0, 1.0),
        pal.accent,
        one,
    )?;
    p.draw_text(
        layout.page.name(),
        Rect::new(x, 17.0, width, 35.0),
        TypeStyle::inter(FontWeight::SemiBold, 24.0, 1.0),
        pal.ink,
        one,
    )?;
    p.draw_text(
        layout.page.description(),
        Rect::new(x, 54.0, width, 20.0),
        body(),
        pal.muted,
        one,
    )?;
    if layout.page == Page::About {
        let box_rect = Rect::new(x, 92.0, width, 76.0);
        p.fill_and_stroke_rounded_rect(box_rect, radii::INPUT, pal.solid_layer(), pal.line)?;
        p.draw_text(
            "Configuration file",
            Rect::new(x + 14.0, 105.0, width - 28.0, 18.0),
            TypeStyle::inter(FontWeight::SemiBold, 13.0, 1.2),
            pal.ink,
            one,
        )?;
        p.draw_text(
            r"%USERPROFILE%\.margin\config.toml",
            Rect::new(x + 14.0, 132.0, width - 28.0, 16.0),
            TypeStyle::mono(12.0, 1.2),
            pal.muted,
            one,
        )?;
    }
    if !status.is_empty() {
        p.draw_text(
            status,
            Rect::new(x, layout.size.height - 41.0, width, 36.0),
            TypeStyle::inter(FontWeight::Regular, 12.0, 1.2),
            pal.muted,
            TextOptions::default(),
        )?;
    }
    for (text, r) in &layout.headings {
        p.draw_text(
            text,
            *r,
            TypeStyle::inter(FontWeight::SemiBold, 13.0, 1.2),
            pal.ink,
            one,
        )?;
    }
    for (text, r) in &layout.labels {
        p.draw_text(text, *r, body(), pal.muted, one)?;
    }
    for (ctl, r) in &layout.controls {
        if kind(*ctl) == Kind::Text {
            p.fill_and_stroke_rounded_rect(*r, radii::INPUT, pal.solid_layer(), pal.line)?;
            if focused_field == Some(*ctl) {
                p.draw_focus_ring(*r, radii::INPUT, pal.accent)?;
            }
        }
    }
    Ok(())
}

pub fn control_background(theme: &Theme, ctl: Ctl) -> D2D1_COLOR_F {
    if matches!(ctl, Ctl::Page(_)) {
        theme.palette.solid_layer()
    } else {
        theme.palette.solid
    }
}

pub fn page_control_state(ctl: Ctl, cfg: &MarginConfig, editing: bool, page: Page) -> CtlState {
    match ctl {
        Ctl::Page(tab) => CtlState {
            on: page == tab,
            enabled: true,
        },
        _ => ctl_state(ctl, cfg, editing),
    }
}

pub fn paint_control(
    p: &Painter<'_>,
    theme: &Theme,
    ctl: Ctl,
    visual: Rect,
    state: CtlState,
    focused: bool,
    pressed_or_hovered: bool,
) -> Result<()> {
    let pal = &theme.palette;
    let fade = |c: D2D1_COLOR_F| {
        if state.enabled {
            c
        } else {
            with_alpha(c, c.a * 0.42)
        }
    };
    let left = TextOptions {
        valign: VertAlign::Center,
        ..TextOptions::single_line()
    };
    let center = TextOptions {
        align: TextAlign::Center,
        ..left
    };
    let radius = 8.0;
    let hover = pressed_or_hovered && state.enabled;
    let fill = if hover {
        with_alpha(pal.ink, 0.13)
    } else {
        with_alpha(pal.ink, 0.045)
    };
    match kind(ctl) {
        Kind::Segment | Kind::Button => {
            let nav = matches!(ctl, Ctl::Page(_));
            let selected = state.on && state.enabled;
            if selected {
                let active_fill = with_alpha(pal.ink, if hover { 0.17 } else { 0.11 });
                p.fill_and_stroke_rounded_rect(visual, radius, active_fill, pal.line)?;
                if nav {
                    let marker = Rect::new(visual.x + 2.0, visual.y + 8.0, 2.0, visual.height - 16.0);
                    p.fill_rounded_rect(marker, 1.0, pal.accent)?;
                } else {
                    let marker = Rect::new(visual.x + visual.width * 0.5 - 9.0, visual.bottom() - 3.0, 18.0, 2.0);
                    p.fill_rounded_rect(marker, 1.0, pal.accent)?;
                }
            } else if !nav || hover {
                p.fill_and_stroke_rounded_rect(visual, radius, fill, fade(pal.line))?;
            }
            let text = if ctl == Ctl::EditWidgets && state.on {
                "Editing widgets"
            } else {
                label(ctl)
            };
            let color = fade(pal.ink);
            let mut rect = visual.inset(3.0, 0.0);
            if let Ctl::Page(page) = ctl {
                let icon = Rect::new(
                    visual.x + 10.0,
                    visual.y + (visual.height - 15.0) * 0.5,
                    15.0,
                    15.0,
                );
                match page {
                    Page::Appearance => p.draw_icon(Icon::WeatherClearDay, icon, color)?,
                    Page::Shortcuts => p.draw_icon(Icon::DeviceKeyboard, icon, color)?,
                    Page::Widgets => {
                        for (dx, dy) in [(0.0, 0.0), (8.0, 0.0), (0.0, 8.0), (8.0, 8.0)] {
                            p.stroke_rounded_rect(
                                Rect::new(icon.x + dx, icon.y + dy, 6.0, 6.0),
                                1.5,
                                1.0,
                                color,
                            )?;
                        }
                    }
                    Page::About => {
                        p.stroke_rounded_rect(icon, 7.5, 1.0, color)?;
                        let x = icon.x + 7.5;
                        p.fill_circle(Point::new(x, icon.y + 4.5), 0.8, color)?;
                        p.draw_line(
                            Point::new(x, icon.y + 7.0),
                            Point::new(x, icon.y + 11.0),
                            1.2,
                            color,
                        )?;
                    }
                }
                rect = Rect::new(
                    visual.x + 34.0,
                    visual.y,
                    visual.width - 39.0,
                    visual.height,
                );
            }
            let weight = if selected {
                FontWeight::SemiBold
            } else {
                FontWeight::Medium
            };
            let size = if nav || matches!(ctl, Ctl::DockVisibility(_)) {
                12.0
            } else {
                13.0
            };
            p.draw_text(
                text,
                rect,
                TypeStyle::inter(weight, size, 1.2),
                color,
                if nav { left } else { center },
            )?;
        }
        Kind::Toggle => {
            p.fill_and_stroke_rounded_rect(visual, radius, fill, fade(pal.line))?;
            let track = Rect::new(
                visual.right() - 36.0,
                visual.y + (visual.height - 16.0) * 0.5,
                28.0,
                16.0,
            );
            let track_color = fade(if state.on {
                pal.accent
            } else {
                with_alpha(pal.ink, 0.35)
            });
            if state.on {
                p.fill_rounded_rect(track, 8.0, track_color)?;
            } else {
                p.stroke_rounded_rect(track, 8.0, 1.0, track_color)?;
            }
            let thumb_x = if state.on {
                track.right() - 8.0
            } else {
                track.x + 8.0
            };
            let thumb_color = fade(if state.on { pal.on_accent } else { pal.muted });
            p.fill_circle(Point::new(thumb_x, track.y + 8.0), 5.0, thumb_color)?;
            let text_r = Rect::new(visual.x + 8.0, visual.y, visual.width - 48.0, visual.height);
            p.draw_text(label(ctl), text_r, body(), fade(pal.ink), left)?;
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
const STATUS_IDLE: &str = "";
const WM_MOUSELEAVE: u32 = 0x02A3;
const STYLE: WINDOW_STYLE = WINDOW_STYLE(
    WS_OVERLAPPED.0
        | WS_CAPTION.0
        | WS_SYSMENU.0
        | WS_MINIMIZEBOX.0
        | WS_THICKFRAME.0
        | WS_CLIPCHILDREN.0,
);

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
    hovered: HWND,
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
    if let Err(e) = create(true) {
        logger::error(format!("settings: window failed: {e}"));
    }
}

fn create(visible: bool) -> Result<()> {
    let cfg = config::current_payload().config;
    let monitors = crate::monitor::enumerate_monitors();
    let mon = monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first());
    let (dpi, work) = mon.map_or(
        (
            96,
            RECT {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 720,
            },
        ),
        |m| (m.dpi, crate::widgets::effective_work_area(m)),
    );
    let width = DpiScale::from_dpi(dpi)
        .px_to_dip(work.right - work.left)
        .clamp(MIN_WIDTH + 16.0, WIDTH + 16.0)
        - 16.0;
    let layout = layout_settings(Page::Appearance, width, HEIGHT);
    let ex = WS_EX_CONTROLPARENT;
    let mut outer = px(dpi, layout.size);
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut outer, STYLE, false, ex, dpi);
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
        let hwnd = CreateWindowExW(
            ex,
            CLASS,
            w!("Margin Settings"),
            STYLE,
            x,
            y,
            w,
            h,
            None,
            None,
            hinst,
            None,
        )?;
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
                hovered: HWND::default(),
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
                    WS_CHILD | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    0, 0, 1, 1, hwnd, id, hinst, None,
                )
            } else {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("BUTTON"),
                    &HSTRING::from(label(*ctl)),
                    WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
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
        refresh_controls(false);
        if visible {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            if let Some(first) = with_win(|w| w.children.first().map(|c| c.1)).flatten() {
                let _ = SetFocus(first);
            }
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
    let brush = unsafe { CreateSolidBrush(colorref(theme.palette.solid_layer())) };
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
                let _ = ShowWindow(c, SW_SHOWNA);
            }
        } else {
            unsafe {
                let _ = ShowWindow(c, SW_HIDE);
            }
        }
    }
}

fn resize_layout(hwnd: HWND) {
    let mut client = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut client) }.is_err()
        || client.right == 0
        || client.bottom == 0
    {
        return;
    }
    with_win(|w| {
        let scale = DpiScale::from_dpi(w.dpi);
        w.layout = layout_settings(
            w.layout.page,
            scale.px_to_dip(client.right),
            scale.px_to_dip(client.bottom),
        );
    });
    relayout();
    unsafe {
        let _ = InvalidateRect(hwnd, None, BOOL(0));
    }
}

/// Re-reads state into every control: enabled, accessible name, field text, repaint.
fn refresh_controls(reload_fields: bool) {
    let Some((hwnd, cfg, children, focused, page)) = with_win(|w| {
        (
            w.hwnd,
            w.cfg.clone(),
            w.children.clone(),
            w.focused_field,
            w.layout.page,
        )
    }) else {
        return;
    };
    let editing = crate::edit_mode::is_active();
    for (ctl, c) in children {
        let st = page_control_state(ctl, &cfg, editing, page);
        unsafe {
            if kind(ctl) == Kind::Text {
                if reload_fields && focused != Some(ctl) {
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
    refresh_controls(true);
}

/// Edit Widgets mode turned on or off: the button shows it.
pub fn edit_mode_changed() {
    refresh_controls(false);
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
    if let Ctl::Page(page) = ctl {
        if let Some((hwnd, button)) = with_win(|w| {
            w.layout = layout_settings(page, w.layout.size.width, w.layout.size.height);
            (
                w.hwnd,
                w.children.iter().find(|(c, _)| *c == ctl).map(|(_, h)| *h),
            )
        }) {
            if let Some(button) = button.filter(|_| unsafe { IsWindowVisible(hwnd).as_bool() }) {
                unsafe {
                    let _ = SetFocus(button);
                }
            }
            relayout();
            refresh_controls(false);
            unsafe {
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            }
        }
        return;
    }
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
        Err(msg) => {
            if ctl == Ctl::DockHotkey {
                logger::warn(format!("settings: invalid Dock shortcut: {msg}"));
            }
            set_status(msg);
        }
    }
}

fn child_ctl(hwnd: HWND) -> Option<Ctl> {
    with_win(|w| w.children.iter().find(|(_, c)| *c == hwnd).map(|(ctl, _)| *ctl)).flatten()
}

/// Moves keyboard focus to the next (or previous) enabled control, wrapping around.
fn move_focus(from: HWND, back: bool) {
    let Some(children) = with_win(|w| {
        w.layout
            .controls
            .iter()
            .filter_map(|(ctl, _)| w.children.iter().find(|(c, _)| *c == *ctl).map(|(_, h)| *h))
            .collect::<Vec<_>>()
    }) else {
        return;
    };
    let order: Vec<HWND> = children
        .into_iter()
        .filter(|c| unsafe { IsWindowEnabled(*c).as_bool() && IsWindowVisible(*c).as_bool() })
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
    let Some((dpi, cfg, page, hovered)) =
        with_win(|w| (w.dpi, w.cfg.clone(), w.layout.page, w.hovered))
    else {
        return;
    };
    let theme = settings_theme(&cfg);
    let mut st = page_control_state(ctl, &cfg, crate::edit_mode::is_active(), page);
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
        let ok = surf.render(control_background(&theme, ctl), |p| {
            paint_control(
                p,
                &theme,
                ctl,
                visual,
                st,
                focused,
                pressed || hovered == di.hwnd_item,
            )
        });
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
                (colorref(pal.ink), colorref(pal.solid_layer()), w.brush)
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
        WM_GETMINMAXINFO => {
            if let Some(info) = (lparam.0 as *mut MINMAXINFO).as_mut() {
                let dpi = GetDpiForWindow(hwnd).max(96);
                let mut min = px(dpi, Rect::from_size(MIN_WIDTH, HEIGHT));
                let _ = AdjustWindowRectExForDpi(&mut min, STYLE, false, WS_EX_CONTROLPARENT, dpi);
                info.ptMinTrackSize.x = min.right - min.left;
                info.ptMinTrackSize.y = min.bottom - min.top;
            }
            return LRESULT(0);
        }
        WM_SIZE if wparam.0 != 1 => {
            resize_layout(hwnd);
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xFFFF) as u32;
            with_win(|w| w.dpi = dpi);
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
            let cfg = with_win(|w| w.cfg.clone());
            if let Some(cfg) = cfg {
                apply_theme(&settings_theme(&cfg));
                resize_layout(hwnd);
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
        WM_MOUSEMOVE if child_ctl(hwnd).is_some_and(|ctl| kind(ctl) != Kind::Text) => {
            if with_win(|w| w.hovered != hwnd).unwrap_or(false) {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if TrackMouseEvent(&mut track).is_ok() {
                    let previous = with_win(|w| std::mem::replace(&mut w.hovered, hwnd));
                    if let Some(previous) = previous.filter(|h| !h.is_invalid()) {
                        let _ = InvalidateRect(previous, None, BOOL(0));
                    }
                    let _ = InvalidateRect(hwnd, None, BOOL(0));
                }
            }
        }
        WM_MOUSELEAVE => {
            with_win(|w| {
                if w.hovered == hwnd {
                    w.hovered = HWND::default();
                }
            });
            let _ = InvalidateRect(hwnd, None, BOOL(0));
        }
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
    fn all_settings_have_unique_ids_and_a_page() {
        assert_eq!(controls().len(), 37);
        for (ctl, label) in controls() {
            assert!(!label.is_empty());
            assert_eq!(ctl_from_id(ctl_id(*ctl)), Some(*ctl));
            let visible_pages = Page::ALL
                .into_iter()
                .filter(|&page| layout_settings(page, WIDTH, HEIGHT).rect_of(*ctl).is_some())
                .count();
            assert_eq!(
                visible_pages,
                if matches!(ctl, Ctl::Page(_)) { 4 } else { 1 },
                "{ctl:?}"
            );
        }
        assert_eq!(ctl_from_id(99), None);
        assert_eq!(ctl_from_id(137), None);
    }

    #[test]
    fn each_page_fits_at_the_minimum_and_preferred_window_sizes() {
        for page in Page::ALL {
            for width in [MIN_WIDTH, WIDTH, WIDTH + 240.0] {
                let layout = layout_settings(page, width, HEIGHT);
                let rects: Vec<_> = layout
                    .controls
                    .iter()
                    .map(|(_, r)| r.inset(-RING, -RING))
                    .chain(layout.labels.iter().map(|(_, r)| *r))
                    .chain(layout.headings.iter().map(|(_, r)| *r))
                    .collect();
                for (i, r) in rects.iter().enumerate() {
                    assert!(r.x >= 0.0 && r.right() <= width && r.bottom() <= HEIGHT - 41.0);
                    for other in &rects[i + 1..] {
                        assert!(
                            r.x >= other.right() - 0.01
                                || other.x >= r.right() - 0.01
                                || r.y >= other.bottom() - 0.01
                                || other.y >= r.bottom() - 0.01,
                            "{page:?} {r:?} overlaps {other:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn native_settings_switch_pages_and_relayout_children() {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE, WS_VISIBLE};
        create(false).unwrap();
        let hwnd = with_win(|w| w.hwnd).unwrap();
        let is_shown = |ctl| {
            let child =
                with_win(|w| w.children.iter().find(|(c, _)| *c == ctl).unwrap().1).unwrap();
            unsafe { GetWindowLongW(child, GWL_STYLE) & WS_VISIBLE.0 as i32 != 0 }
        };
        let material = Ctl::Material(Material::Glass);
        assert!(is_shown(material));
        assert!(!is_shown(Ctl::City));
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_COMMAND,
                WPARAM(ctl_id(Ctl::Page(Page::Shortcuts)) as usize),
                LPARAM(0),
            );
        }
        assert!(is_shown(Ctl::City));
        assert!(!is_shown(material));
        let before = with_win(|w| w.layout.rect_of(Ctl::City).unwrap().width).unwrap();
        let mut rect = RECT::default();
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rect).unwrap();
            SetWindowPos(
                hwnd,
                HWND_TOP,
                rect.left,
                rect.top,
                rect.right - rect.left + 80,
                rect.bottom - rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        let after = with_win(|w| w.layout.rect_of(Ctl::City).unwrap().width).unwrap();
        close();
        assert!(after > before);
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
        assert_eq!(
            accessible_name(
                Ctl::Layout(LayoutMode::ZenRail),
                ctl_state(Ctl::Layout(LayoutMode::ZenRail), &cfg, false)
            ),
            "Layout mode: Zen Rail, selected"
        );
        assert_eq!(
            accessible_name(
                Ctl::Rail("system"),
                CtlState {
                    on: false,
                    enabled: true
                }
            ),
            "CPU / RAM chip, off"
        );
        assert_eq!(
            accessible_name(
                Ctl::Widget("notes"),
                CtlState {
                    on: true,
                    enabled: true
                }
            ),
            "Notes widget, on"
        );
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
        assert_eq!(click_edit(Ctl::Widget("now_playing"), &cfg), edit("widgets.now_playing", "enabled", EditValue::Bool(true)));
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
        assert_eq!(text_edit(Ctl::DockHotkey, "Alt+Grave", &cfg),
            Ok(edit("dock", "hotkey", EditValue::Str("Alt+Grave".into()))));
        assert!(text_edit(Ctl::DockHotkey, "Grave", &cfg).is_err());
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
