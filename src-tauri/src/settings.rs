//! Native Settings window: pure Rust and Win32, no web view.
//!
//! An ordinary focusable window with the opaque Ink surface. Every control is a real Win32 control, so Tab, Shift+Tab, Space, Enter and screen
//! readers work: owner-drawn `BUTTON`s for segments, checkboxes, the Edit widgets button and the
//! click-to-record shortcut pills, and an `EDIT` (with an owner-drawn `LISTBOX` dropdown) for the
//! city. Owner drawing and the window background are rendered
//! with the shared Direct2D painter into a DIB and copied onto the window DC.
//!
//! The config watcher applies immediate settings and committed Wallpaper drafts from config.toml.
//!
//! Main thread only. Window procedures never hold the `WIN` borrow across a Win32 call that can
//! send messages back (`SetWindowTextW`, `EnableWindow`, `SetFocus`, `DestroyWindow`, ...).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use crate::app::AppHandle;
use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, InvalidateRect,
    SetBkColor, SetTextColor, HBRUSH, HDC, HFONT, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, IsWindowEnabled, RegisterHotKey, ReleaseCapture,
    SetCapture, SetFocus, TrackMouseEvent, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
    TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect,
    GetForegroundWindow, GetWindowTextLengthW, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK,
    KBDLLHOOKSTRUCT, SWP_SHOWWINDOW, WH_KEYBOARD_LL, WM_APP, WM_CAPTURECHANGED, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_SYSKEYDOWN,
    GetWindowTextW, IsIconic, IsWindow, IsWindowVisible, KillTimer, LoadCursorW, MoveWindow, PostMessageW,
    RegisterClassExW, SendMessageW, SetForegroundWindow, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow,
    BM_CLICK, BN_CLICKED, BS_OWNERDRAW, EN_KILLFOCUS, EN_SETFOCUS, ES_AUTOHSCROLL, HMENU, HWND_TOP,
    IDC_ARROW, MINMAXINFO, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOWNA,
    WA_INACTIVE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CHAR, WM_CLOSE, WM_COMMAND,
    WM_CTLCOLOREDIT, WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_GETMINMAXINFO,
    WM_KEYDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_SETFONT, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CAPTION,
    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_CONTROLPARENT, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
    WS_TABSTOP, WS_THICKFRAME,
};

use crate::config::{
    WallpaperConfig, WallpaperMode, WallpaperPreset, WallpaperSection, WallpaperSource,
    self, parse_hotkey, BarEdge, BarMonitorsMode, ClockDigits, ColorMode, ConfigPayload,
    BarHover, DashboardPlacement, DashboardTab, DesktopMode, DockHover, DockMonitor, DockSpeed, DockVisibility,
    DockWidth, GlassEffect, MarginConfig, Material, WidgetPosition,
    MAX_WEATHER_CITY_CHARS, format_hotkey,
};
use crate::logger;
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::surface::{shared_graphics, DibSurface, ImageData};
use crate::ui::tokens::{radii, with_alpha, FontWeight, Theme, TypeStyle};
use crate::ui::{DpiScale, Point, Rect};
use crate::wallpaper::VideoStatus;

// ---------------------------------------------------------------------------
// Pure model: controls, their state and the config edit each one makes
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    #[default]
    Appearance,
    Wallpaper,
    Dock,
    Widgets,
    Shortcuts,
    About,
}

impl Page {
    pub const ALL: [Self; 6] = [
        Self::Appearance,
        Self::Wallpaper,
        Self::Dock,
        Self::Widgets,
        Self::Shortcuts,
        Self::About,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Wallpaper => "Wallpaper",
            Self::Dock => "Dock",
            Self::Widgets => "Desktop",
            Self::Shortcuts => "Shortcuts & Location",
            Self::About => "About",
        }
    }

    const fn description(self) -> &'static str {
        match self {
            Self::Appearance => "Choose how Margin looks and where it sits.",
            Self::Wallpaper => "Preview a background, then apply it to the desktop.",
            Self::Dock => "Choose how the app Dock shows, hides and behaves.",
            Self::Widgets => "Choose Dashboard, Zen Rail or Off, and customize desktop sections.",
            Self::Shortcuts => "Set your shortcuts, weather city, and startup preference.",
            Self::About => concat!("Margin ", env!("CARGO_PKG_VERSION"), " for Windows"),
        }
    }
}

/// Every interactive control, in Tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ctl {
    Page(Page),
    Section(Section),
    ClockDigits(ClockDigits),
    OpenConfig,
    OpenLogs,
    OpenUserCss,
    ReloadConfig,
    DesktopMode(DesktopMode),
    DashboardDisplay,
    DashboardTab(DashboardTab),
    DashboardSection(&'static str),
    EditWidgets,
    Rail(&'static str),
    AudioVisualizer,
    Material(Material),
    GlassEffect(GlassEffect),
    GlassClarity,
    SettingsAnimations,
    Mode(ColorMode),
    Edge(BarEdge),
    DockVisibility(DockVisibility),
    DockMonitor(DockMonitor),
    BarMonitors(BarMonitorsMode),
    DockEdge(BarEdge),
    DockWidth(DockWidth),
    DockHeight(u32),
    DockIcons(u32),
    DockGap(u32),
    DockSpeed(DockSpeed),
    DockHover(DockHover),
    TopbarHover(BarHover),
    DockReserve,
    DockThisScreen,
    DockImportPins,
    HideTaskbar,
    DockPowerButton,
    DockNumberKeys,
    DockWheel,
    WallpaperMode(WallpaperMode),
    WallpaperDisplay,
    WallpaperPreset(WallpaperPreset),
    WallpaperVideo,
    WallpaperAudio,
    WallpaperVolume,
    WallpaperSource(WallpaperSource),
    WallpaperSection(WallpaperSection),
    WallpaperDaily,
    WallpaperRefresh,
    WallpaperApply,
    WallpaperDiscard,
    WallpaperWindowsSettings,
    EditHotkey,
    LauncherHotkey,
    DockHotkey,
    SettingsHotkey,
    IslandTab(crate::ui::panel::PanelId),
    NotificationAccess,
    NotificationToastInDnd,
    NotificationHideBanners,
    IslandLyrics,
    CalendarAlerts,
    KeyboardChip,
    IslandOsd,
    City,
    AutoLocation,
    Autostart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    DockStyle,
    DockWindows,
    IslandTabs,
}

impl Section {
    fn is_open(self, sections: u8) -> bool { sections & (1 << self as u8) != 0 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Segment,
    Toggle,
    Button,
    Text,
    /// A click-to-record shortcut pill (owner-drawn `BUTTON`).
    Shortcut,
    /// A live horizontal slider pill (owner-drawn `BUTTON`).
    Slider,
}

const CONTROLS: &[(Ctl, &str)] = &[
    (Ctl::Page(Page::Appearance), Page::Appearance.name()),
    (Ctl::Page(Page::Wallpaper), Page::Wallpaper.name()),
    (Ctl::Page(Page::Dock), Page::Dock.name()),
    (Ctl::Page(Page::Widgets), Page::Widgets.name()),
    (Ctl::Page(Page::Shortcuts), Page::Shortcuts.name()),
    (Ctl::Page(Page::About), Page::About.name()),
    (Ctl::Section(Section::DockStyle), "Size and motion"),
    (Ctl::Section(Section::DockWindows), "Windows integration and shortcuts"),
    (Ctl::Section(Section::IslandTabs), "Island tabs and popups"),
    (Ctl::ClockDigits(ClockDigits::Inter), "Inter"),
    (Ctl::ClockDigits(ClockDigits::Dot), "Dot matrix"),
    (Ctl::OpenConfig, "Open config folder"),
    (Ctl::OpenLogs, "Open logs folder"),
    (Ctl::OpenUserCss, "Open user.css"),
    (Ctl::ReloadConfig, "Reload config"),
    (Ctl::SettingsHotkey, "Open Settings"),
    (Ctl::DesktopMode(DesktopMode::Dashboard), "Dashboard"),
    (Ctl::DesktopMode(DesktopMode::ZenRail), "Zen Rail"),
    (Ctl::DesktopMode(DesktopMode::Off), "Off"),
    (Ctl::DashboardDisplay, "Display"),
    (Ctl::DashboardTab(DashboardTab::Overview), "Overview"),
    (Ctl::DashboardTab(DashboardTab::Focus), "Focus"),
    (Ctl::DashboardTab(DashboardTab::System), "System"),
    (Ctl::DashboardSection("clock"), "Clock"),
    (Ctl::DashboardSection("weather"), "Weather"),
    (Ctl::DashboardSection("now_playing"), "Now Playing"),
    (Ctl::DashboardSection("focus_timer"), "Focus Timer"),
    (Ctl::DashboardSection("notes"), "Notes"),
    (Ctl::DashboardSection("system"), "System"),
    (Ctl::DashboardSection("batteries"), "Power"),
    (Ctl::EditWidgets, "Edit Dashboard"),
    (Ctl::Rail("weather"), "Weather"),
    (Ctl::Rail("system"), "CPU / RAM"),
    (Ctl::Rail("batteries"), "Power"),
    (Ctl::AudioVisualizer, "Audio visualizer"),
    (Ctl::Material(Material::Glass), "Glass"),
    (Ctl::Material(Material::Solid), "Solid"),
    (Ctl::GlassEffect(GlassEffect::Frosted), "Frosted"),
    (Ctl::GlassEffect(GlassEffect::Liquid), "Liquid Glass"),
    (Ctl::GlassClarity, "Glass clarity"),
    (Ctl::SettingsAnimations, "Settings animations"),
    (Ctl::Mode(ColorMode::Dark), "Dark"),
    (Ctl::Mode(ColorMode::Light), "Light"),
    (Ctl::Edge(BarEdge::Top), "Top"),
    (Ctl::Edge(BarEdge::Bottom), "Bottom"),
    (Ctl::Edge(BarEdge::Left), "Left"),
    (Ctl::Edge(BarEdge::Right), "Right"),
    (Ctl::DockVisibility(DockVisibility::AlwaysShow), "Always show"),
    (Ctl::DockVisibility(DockVisibility::SmartHide), "Smart hide"),
    (Ctl::DockMonitor(DockMonitor::Primary), "Primary"),
    (Ctl::DockMonitor(DockMonitor::Secondary), "Secondary"),
    (Ctl::DockMonitor(DockMonitor::BottomMost), "Bottom-most"),
    (Ctl::DockMonitor(DockMonitor::Active), "Active"),
    (Ctl::DockMonitor(DockMonitor::All), "Both"),
    (Ctl::BarMonitors(BarMonitorsMode::Primary), "Primary"),
    (Ctl::BarMonitors(BarMonitorsMode::Secondary), "Secondary"),
    (Ctl::BarMonitors(BarMonitorsMode::Both), "Both"),
    (Ctl::DockEdge(BarEdge::Bottom), "Bottom"),
    (Ctl::DockEdge(BarEdge::Top), "Top"),
    (Ctl::DockEdge(BarEdge::Left), "Left"),
    (Ctl::DockEdge(BarEdge::Right), "Right"),
    (Ctl::DockWidth(DockWidth::Fit), "Fit"),
    (Ctl::DockWidth(DockWidth::Full), "Full"),
    (Ctl::DockHeight(40), "40 px"),
    (Ctl::DockHeight(52), "52 px"),
    (Ctl::DockHeight(60), "60 px"),
    (Ctl::DockHeight(72), "72 px"),
    (Ctl::DockIcons(100), "100%"),
    (Ctl::DockIcons(125), "125%"),
    (Ctl::DockIcons(150), "150%"),
    (Ctl::DockGap(0), "0 px"),
    (Ctl::DockGap(8), "8 px"),
    (Ctl::DockGap(16), "16 px"),
    (Ctl::DockGap(24), "24 px"),
    (Ctl::DockSpeed(DockSpeed::Calm), "Calm"),
    (Ctl::DockSpeed(DockSpeed::Normal), "Normal"),
    (Ctl::DockSpeed(DockSpeed::Quick), "Quick"),
    (Ctl::DockHover(DockHover::Default), "Default"),
    (Ctl::DockHover(DockHover::Magnify), "Magnify"),
    (Ctl::TopbarHover(BarHover::Default), "Default"),
    (Ctl::TopbarHover(BarHover::Fade), "Fade"),
    (Ctl::DockReserve, "Reserve screen space"),
    (Ctl::DockThisScreen, "Apps on this screen only"),
    (Ctl::DockImportPins, "Import Windows taskbar pins"),
    (Ctl::HideTaskbar, "Hide Windows Taskbar while Margin runs"),
    (Ctl::DockPowerButton, "Power button on the Dock"),
    (Ctl::DockNumberKeys, "Ctrl+Alt+1..9 open Dock apps"),
    (Ctl::DockWheel, "Mouse wheel changes volume"),
    (Ctl::WallpaperMode(WallpaperMode::Static), "Static"),
    (Ctl::WallpaperDisplay, "Wallpaper display"),
    (Ctl::WallpaperMode(WallpaperMode::InkShader), "Ink Shader"),
    (Ctl::WallpaperMode(WallpaperMode::Video), "Local Video"),
    (Ctl::WallpaperPreset(WallpaperPreset::Topographic), "Topographic"),
    (Ctl::WallpaperPreset(WallpaperPreset::InkEmbers), "Ink Embers"),
    (Ctl::WallpaperPreset(WallpaperPreset::AudioWaves), "Audio Waves"),
    (Ctl::WallpaperVideo, "Choose local video…"),
    (Ctl::WallpaperAudio, "Video sound"),
    (Ctl::WallpaperVolume, "Volume"),
    (Ctl::WallpaperSource(WallpaperSource::Local), "Windows"),
    (Ctl::WallpaperSource(WallpaperSource::Wallhaven), "Wallhaven"),
    (Ctl::WallpaperSource(WallpaperSource::BingDaily), "Bing Daily"),
    (Ctl::WallpaperSource(WallpaperSource::Picsum), "Picsum"),
    (Ctl::WallpaperSection(WallpaperSection::Daily), "Top"),
    (Ctl::WallpaperSection(WallpaperSection::Calm), "Calm"),
    (Ctl::WallpaperSection(WallpaperSection::Nature), "Nature"),
    (Ctl::WallpaperSection(WallpaperSection::Space), "Space"),
    (Ctl::WallpaperDaily, "Change daily"),
    (Ctl::WallpaperRefresh, "Refresh now"),
    (Ctl::WallpaperApply, "Apply"),
    (Ctl::WallpaperDiscard, "Discard"),
    (Ctl::WallpaperWindowsSettings, "Open Windows Background settings"),
    (Ctl::EditHotkey, "Edit widgets"),
    (Ctl::LauncherHotkey, "Search"),
    (Ctl::DockHotkey, "Show Dock & Topbar"),
    (Ctl::IslandTab(crate::ui::panel::PanelId::Music), "Music"),
    (Ctl::IslandTab(crate::ui::panel::PanelId::Widgets), "Widgets"),
    (Ctl::IslandTab(crate::ui::panel::PanelId::NotesTodo), "Notes & Todo"),
    (Ctl::IslandTab(crate::ui::panel::PanelId::Calendar), "Calendar"),
    (Ctl::IslandTab(crate::ui::panel::PanelId::Clipboard), "Clipboard"),
    (Ctl::IslandTab(crate::ui::panel::PanelId::FileShelf), "File Shelf"),
    (Ctl::IslandLyrics, "Music lyrics"),
    (Ctl::CalendarAlerts, "Calendar alerts"),
    (Ctl::KeyboardChip, "Keyboard layout chip"),
    (Ctl::IslandTab(crate::ui::panel::PanelId::QuickControls), "Quick Controls"),
    (Ctl::IslandTab(crate::ui::panel::PanelId::Notifications), "Notifications"),
    (Ctl::NotificationAccess, "Open Windows settings"),
    (Ctl::NotificationToastInDnd, "Show during Do Not Disturb"),
    (Ctl::NotificationHideBanners, "Hide Windows banners"),
    (Ctl::IslandTab(crate::ui::panel::PanelId::ScreenTime), "Screen Time"),
    (Ctl::IslandTab(crate::ui::panel::PanelId::Tools), "Tools"),
    (Ctl::IslandOsd, "Island popups"),
    (Ctl::City, "Weather city"),
    (Ctl::AutoLocation, "Auto"),
    (Ctl::Autostart, "Start with Windows"),
];

pub fn controls() -> &'static [(Ctl, &'static str)] {
    CONTROLS
}

pub const fn kind(ctl: Ctl) -> Kind {
    match ctl {
        Ctl::ClockDigits(_) => Kind::Segment,
        Ctl::Section(_) | Ctl::OpenConfig | Ctl::OpenLogs | Ctl::OpenUserCss | Ctl::ReloadConfig | Ctl::NotificationAccess => Kind::Button,
        Ctl::DesktopMode(_) | Ctl::DashboardTab(_) | Ctl::Material(_) | Ctl::GlassEffect(_) | Ctl::Mode(_) | Ctl::Edge(_) | Ctl::DockVisibility(_) | Ctl::DockMonitor(_) | Ctl::BarMonitors(_) | Ctl::DockEdge(_) | Ctl::DockWidth(_) | Ctl::DockHeight(_) | Ctl::DockIcons(_) | Ctl::DockGap(_) | Ctl::DockSpeed(_) | Ctl::DockHover(_) | Ctl::TopbarHover(_) | Ctl::WallpaperMode(_) | Ctl::WallpaperPreset(_) | Ctl::WallpaperSource(_) | Ctl::WallpaperSection(_) => {
            Kind::Segment
        }
        Ctl::Page(_) | Ctl::EditWidgets | Ctl::DashboardDisplay | Ctl::WallpaperDisplay | Ctl::WallpaperVideo | Ctl::WallpaperRefresh | Ctl::WallpaperApply | Ctl::WallpaperDiscard | Ctl::WallpaperWindowsSettings | Ctl::DockImportPins => Kind::Button,
        Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::DockHotkey | Ctl::SettingsHotkey => Kind::Shortcut,
        Ctl::GlassClarity | Ctl::WallpaperVolume => Kind::Slider,
        Ctl::City => Kind::Text,
        Ctl::Rail(_)
        | Ctl::DashboardSection(_)
        | Ctl::IslandTab(_)
        | Ctl::IslandLyrics
        | Ctl::CalendarAlerts
        | Ctl::KeyboardChip
        | Ctl::IslandOsd
        | Ctl::NotificationToastInDnd
        | Ctl::NotificationHideBanners
        | Ctl::AudioVisualizer
        | Ctl::SettingsAnimations
        | Ctl::HideTaskbar
        | Ctl::DockPowerButton
        | Ctl::DockNumberKeys
        | Ctl::DockWheel
        | Ctl::DockReserve
        | Ctl::DockThisScreen
        | Ctl::WallpaperDaily
        | Ctl::WallpaperAudio
        | Ctl::AutoLocation
        | Ctl::Autostart => {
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

/// An online wallpaper source is selected, and the mode can show it.
fn online_wallpaper(w: &crate::config::WallpaperConfig) -> bool {
    w.mode == WallpaperMode::Static && w.source != WallpaperSource::Local
}

pub fn ctl_state(ctl: Ctl, cfg: &MarginConfig, editing: bool) -> CtlState {
    let w = &cfg.widgets;
    let (on, enabled) = match ctl {
        Ctl::Section(_) | Ctl::OpenConfig | Ctl::OpenLogs | Ctl::OpenUserCss | Ctl::ReloadConfig | Ctl::NotificationAccess => (false, true),
        Ctl::ClockDigits(digits) => (cfg.modules.clock.digits == digits, true),
        Ctl::Page(_) => (false, true),
        Ctl::DesktopMode(m) => (w.mode == m, true),
        Ctl::DashboardDisplay => (false, w.mode == DesktopMode::Dashboard),
        Ctl::DashboardTab(tab) => (w.dashboard.default_tab == tab, w.mode == DesktopMode::Dashboard),
        Ctl::DashboardSection(k) => {
            let s = w.dashboard.sections;
            let on = match k {
                "clock" => s.clock,
                "weather" => s.weather,
                "now_playing" => s.now_playing,
                "focus_timer" => s.focus_timer,
                "notes" => s.notes,
                "system" => s.system,
                "batteries" => s.batteries,
                _ => false,
            };
            (on, w.mode == DesktopMode::Dashboard)
        }
        Ctl::EditWidgets => (editing, w.mode == DesktopMode::Dashboard),
        Ctl::Rail(k) => (w.rail.chip_on(k), true),
        Ctl::IslandTab(tab) => (cfg.island.tabs.contains(&tab), true),
        Ctl::IslandLyrics => (cfg.island.lyrics, true),
        Ctl::CalendarAlerts => (cfg.island.calendar_alerts, true),
        Ctl::KeyboardChip => (cfg.bar.keyboard_indicator, true),
        Ctl::IslandOsd => (cfg.island.osd, true),
        Ctl::NotificationToastInDnd => (cfg.notifications.island_toast_in_dnd,
            cfg.island.tabs.contains(&crate::ui::panel::PanelId::Notifications) && cfg.notifications.island_toast),
        Ctl::NotificationHideBanners => (cfg.notifications.hide_windows_banners,
            cfg.island.tabs.contains(&crate::ui::panel::PanelId::Notifications) && cfg.notifications.island_toast),
        Ctl::AudioVisualizer => (w.audio_visualizer, w.mode != DesktopMode::Off),
        Ctl::Material(m) => (cfg.appearance.material == m, true),
        Ctl::GlassEffect(effect) => (
            cfg.appearance.glass_effect == effect,
            cfg.appearance.material == Material::Glass,
        ),
        Ctl::GlassClarity => (false, cfg.appearance.material == Material::Glass),
        Ctl::SettingsAnimations => (cfg.settings.animations, true),
        Ctl::Mode(m) => (cfg.appearance.mode == m, true),
        Ctl::Edge(e) => (cfg.bar.edge == e, true),
        Ctl::DockVisibility(v) => (cfg.dock.visibility == v, true),
        Ctl::DockMonitor(m) => (cfg.dock.monitor == m, cfg.dock.enabled),
        Ctl::BarMonitors(mode) => (cfg.bar.monitors == mode, true),
        Ctl::DockEdge(e) => (cfg.dock.edge == e, cfg.dock.enabled),
        Ctl::DockWidth(v) => (cfg.dock.width == v, cfg.dock.enabled),
        Ctl::DockHeight(v) => (cfg.dock.height == v, cfg.dock.enabled),
        Ctl::DockIcons(v) => (cfg.dock.icons == v, cfg.dock.enabled),
        Ctl::DockGap(v) => (cfg.dock.gap == v, cfg.dock.enabled && cfg.dock.width == DockWidth::Fit),
        Ctl::DockSpeed(v) => (cfg.dock.speed == v, cfg.dock.enabled),
        Ctl::DockHover(v) => (cfg.dock.hover_effect == v, cfg.dock.enabled),
        Ctl::TopbarHover(v) => (cfg.bar.hover_effect == v, true),
        Ctl::DockReserve => (cfg.dock.reserve_space, cfg.dock.enabled && cfg.dock.visibility == DockVisibility::AlwaysShow),
        Ctl::DockThisScreen => (cfg.dock.current_monitor_only, cfg.dock.enabled),
        Ctl::DockImportPins => (false, cfg.dock.enabled),
        Ctl::HideTaskbar => (cfg.dock.hide_windows_taskbar, cfg.dock.enabled),
        Ctl::DockPowerButton => (cfg.dock.show_power_button, cfg.dock.enabled),
        Ctl::DockNumberKeys => (cfg.dock.number_hotkeys, cfg.dock.enabled),
        Ctl::DockWheel => (cfg.dock.wheel_volume, cfg.dock.enabled),
        Ctl::WallpaperMode(mode) => (cfg.wallpaper.mode == mode, true),
        Ctl::WallpaperPreset(preset) => (cfg.wallpaper.shader_preset == preset, cfg.wallpaper.mode == WallpaperMode::InkShader),
        Ctl::WallpaperVideo => (false, cfg.wallpaper.mode == WallpaperMode::Video),
        Ctl::WallpaperAudio => (cfg.wallpaper.video_volume > 0, true),
        Ctl::WallpaperVolume => (false, true),
        Ctl::WallpaperSource(source) => (cfg.wallpaper.source == source, cfg.wallpaper.mode == WallpaperMode::Static),
        Ctl::WallpaperSection(section) => (
            cfg.wallpaper.section == section,
            cfg.wallpaper.mode == WallpaperMode::Static && cfg.wallpaper.source == WallpaperSource::Wallhaven,
        ),
        Ctl::WallpaperDaily => (cfg.wallpaper.daily, online_wallpaper(&cfg.wallpaper)),
        Ctl::WallpaperRefresh => (false, online_wallpaper(&cfg.wallpaper)),
        Ctl::WallpaperApply | Ctl::WallpaperDiscard => (false, false),
        Ctl::WallpaperDisplay | Ctl::WallpaperWindowsSettings => (false, true),
        Ctl::Autostart => (cfg.general.autostart, true),
        Ctl::AutoLocation => (cfg.weather.auto_location, true),
        Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::DockHotkey | Ctl::SettingsHotkey | Ctl::City => (false, true),
    };
    CtlState { on, enabled }
}

/// Name read by screen readers (the button's window text): label, group and state.
pub fn accessible_name(ctl: Ctl, state: CtlState) -> String {
    let l = label(ctl);
    match ctl {
        Ctl::DesktopMode(_) | Ctl::DashboardTab(_) | Ctl::Material(_) | Ctl::GlassEffect(_) | Ctl::Mode(_) | Ctl::Edge(_) | Ctl::DockVisibility(_) | Ctl::DockMonitor(_) | Ctl::BarMonitors(_) | Ctl::DockEdge(_) | Ctl::DockWidth(_) | Ctl::DockHeight(_) | Ctl::DockIcons(_) | Ctl::DockGap(_) | Ctl::DockSpeed(_) | Ctl::DockHover(_) | Ctl::TopbarHover(_) | Ctl::WallpaperMode(_) | Ctl::WallpaperPreset(_) | Ctl::WallpaperSource(_) | Ctl::WallpaperSection(_) => {
            let group = match ctl {
                Ctl::DockVisibility(_) => "Topbar, Dock & Island visibility",
                Ctl::DockMonitor(_) => "Dock monitor",
                Ctl::BarMonitors(_) => "Topbar display",
                Ctl::DockEdge(_) => "Dock position",
                Ctl::DockWidth(_) => "Dock width",
                Ctl::DockHeight(_) => "Dock height",
                Ctl::DockIcons(_) => "Dock icons",
                Ctl::DockGap(_) => "Dock edge gap",
                Ctl::DockSpeed(_) => "Dock speed",
                _ => row_label(ctl),
            };
            format!("{group}: {l}{}", if state.on { ", selected" } else { "" })
        }
        Ctl::Rail(_) => format!("{l} chip, {}", if state.on { "on" } else { "off" }),
        Ctl::DashboardSection(_) => format!("{l} section, {}", if state.on { "on" } else { "off" }),
        Ctl::IslandTab(_) => format!("{l} Island tab, {}", if state.on { "on" } else { "off" }),
        Ctl::SettingsAnimations | Ctl::AudioVisualizer | Ctl::HideTaskbar | Ctl::DockPowerButton | Ctl::DockNumberKeys | Ctl::DockWheel | Ctl::DockReserve | Ctl::DockThisScreen | Ctl::WallpaperDaily | Ctl::Autostart => {
            format!("{l}, {}", if state.on { "on" } else { "off" })
        }
        Ctl::AutoLocation => format!(
            "Weather city from location (Auto), {}",
            if state.on { "on" } else { "off" }
        ),
        Ctl::Page(_) if state.on => format!("{l}, current page"),
        Ctl::Section(_) => format!("{l}, {}", if state.on { "expanded" } else { "collapsed" }),
        Ctl::ClockDigits(_) => format!("Clock digits: {l}{}", if state.on { ", selected" } else { "" }),
        _ => l.to_string(),
    }
}

/// A value written to config.toml.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditValue {
    Str(String),
    Bool(bool),
    Int(i64),
    IslandTabs(Vec<crate::ui::panel::PanelId>),
}

impl From<EditValue> for toml_edit::Value {
    fn from(value: EditValue) -> Self {
        match value {
            EditValue::Str(s) => s.into(),
            EditValue::Bool(b) => b.into(),
            EditValue::Int(n) => n.into(),
            EditValue::IslandTabs(enabled) => {
                let mut tabs = toml_edit::Array::new();
                for tab in enabled { tabs.push(tab.key()); }
                toml_edit::Value::Array(tabs)
            }
        }
    }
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
        Ctl::DesktopMode(_) | Ctl::DashboardTab(_) | Ctl::Material(_) | Ctl::GlassEffect(_) | Ctl::Mode(_) | Ctl::Edge(_) | Ctl::DockVisibility(_) | Ctl::DockMonitor(_) | Ctl::BarMonitors(_) | Ctl::DockEdge(_) | Ctl::DockWidth(_) | Ctl::DockHeight(_) | Ctl::DockIcons(_) | Ctl::DockGap(_) | Ctl::DockSpeed(_) | Ctl::DockHover(_) | Ctl::TopbarHover(_) | Ctl::WallpaperMode(_) | Ctl::WallpaperPreset(_) | Ctl::WallpaperSource(_) | Ctl::WallpaperSection(_)
            if st.on =>
        {
            None
        }
        Ctl::DesktopMode(m) => edit("widgets", "mode", s(m.as_str())),
        Ctl::DashboardTab(tab) => edit("widgets.dashboard", "default_tab", s(tab.as_str())),
        Ctl::DashboardSection(k) => edit("widgets.dashboard.sections", k, EditValue::Bool(!st.on)),
        Ctl::Material(m) => edit("appearance", "material", s(m.as_str())),
        Ctl::GlassEffect(effect) => edit("appearance", "glass_effect", s(effect.as_str())),
        Ctl::Mode(m) => edit("appearance", "mode", s(m.as_str())),
        Ctl::Edge(e) => edit("bar", "edge", s(e.as_str())),
        Ctl::DockVisibility(v) => edit("dock", "visibility", s(v.as_str())),
        Ctl::DockMonitor(m) => edit("dock", "monitor", s(m.as_str())),
        Ctl::BarMonitors(mode) => edit("bar", "monitors", s(mode.as_str())),
        Ctl::DockEdge(e) => edit("dock", "edge", s(e.as_str())),
        Ctl::DockWidth(v) => edit("dock", "width", s(v.as_str())),
        Ctl::DockHeight(v) => edit("dock", "height", EditValue::Int(i64::from(v))),
        Ctl::DockIcons(v) => edit("dock", "icons", EditValue::Int(i64::from(v))),
        Ctl::DockGap(v) => edit("dock", "gap", EditValue::Int(i64::from(v))),
        Ctl::DockSpeed(v) => edit("dock", "speed", s(v.as_str())),
        Ctl::DockHover(v) => edit("dock", "hover_effect", s(v.as_str())),
        Ctl::TopbarHover(v) => edit("bar", "hover_effect", s(v.as_str())),
        Ctl::DockReserve => edit("dock", "reserve_space", EditValue::Bool(!st.on)),
        Ctl::DockThisScreen => edit("dock", "current_monitor_only", EditValue::Bool(!st.on)),
        Ctl::WallpaperMode(_) | Ctl::WallpaperPreset(_) | Ctl::WallpaperSource(_)
        | Ctl::WallpaperSection(_) | Ctl::WallpaperDaily => None,
        Ctl::Rail(k) => edit("widgets.rail", k, EditValue::Bool(!st.on)),
        Ctl::IslandTab(tab) => {
            let mut tabs = cfg.island.tabs.clone();
            if st.on { tabs.retain(|current| *current != tab); }
            else { tabs.push(tab); }
            edit("island", "tabs", EditValue::IslandTabs(tabs))
        }
        Ctl::IslandLyrics => edit("island", "lyrics", EditValue::Bool(!st.on)),
        Ctl::CalendarAlerts => edit("island", "calendar_alerts", EditValue::Bool(!st.on)),
        Ctl::KeyboardChip => edit("bar", "keyboard_indicator", EditValue::Bool(!st.on)),
        Ctl::IslandOsd => edit("island", "osd", EditValue::Bool(!st.on)),
        Ctl::NotificationToastInDnd => edit("notifications", "island_toast_in_dnd", EditValue::Bool(!st.on)),
        Ctl::NotificationHideBanners => edit("notifications", "hide_windows_banners", EditValue::Bool(!st.on)),
        Ctl::AudioVisualizer => edit("widgets", "audio_visualizer", EditValue::Bool(!st.on)),
        Ctl::SettingsAnimations => edit("settings", "animations", EditValue::Bool(!st.on)),
        Ctl::HideTaskbar => edit("dock", "hide_windows_taskbar", EditValue::Bool(!st.on)),
        Ctl::DockPowerButton => edit("dock", "show_power_button", EditValue::Bool(!st.on)),
        Ctl::DockNumberKeys => edit("dock", "number_hotkeys", EditValue::Bool(!st.on)),
        Ctl::DockWheel => edit("dock", "wheel_volume", EditValue::Bool(!st.on)),
        Ctl::Autostart => edit("general", "autostart", EditValue::Bool(!st.on)),
        Ctl::AutoLocation => edit("weather", "auto_location", EditValue::Bool(!st.on)),
        Ctl::ClockDigits(ClockDigits::Inter) => edit("modules.clock", "digits", s("inter")),
        Ctl::ClockDigits(ClockDigits::Dot) => edit("modules.clock", "digits", s("dot")),
        Ctl::Section(_) | Ctl::OpenConfig | Ctl::OpenLogs | Ctl::OpenUserCss | Ctl::ReloadConfig | Ctl::NotificationAccess => None,
        Ctl::Page(_) | Ctl::EditWidgets | Ctl::DashboardDisplay | Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::DockHotkey | Ctl::SettingsHotkey | Ctl::GlassClarity | Ctl::City | Ctl::WallpaperDisplay | Ctl::WallpaperVideo | Ctl::WallpaperAudio | Ctl::WallpaperVolume | Ctl::WallpaperRefresh | Ctl::WallpaperApply | Ctl::WallpaperDiscard | Ctl::WallpaperWindowsSettings | Ctl::DockImportPins => None,
    }
}

/// The value a text field shows for the current config.
pub fn text_value(ctl: Ctl, cfg: &MarginConfig) -> String {
    match ctl {
        Ctl::EditHotkey => cfg.widgets.edit_hotkey.clone(),
        Ctl::LauncherHotkey => cfg.launcher.hotkey.clone(),
        Ctl::DockHotkey => cfg.summon_hotkey().to_owned(),
        Ctl::SettingsHotkey => cfg.general.settings_hotkey.clone(),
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
        Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::DockHotkey | Ctl::SettingsHotkey => {
            parse_hotkey(text).map_err(|_| {
                "Use a modifier and a key, such as Alt+E, Alt+Space or Alt+Grave.".to_string()
            })?;
            let (section, key) = match ctl {
                Ctl::DockHotkey => ("overlay", "summon_hotkey"),
                Ctl::LauncherHotkey => ("launcher", "hotkey"),
                Ctl::SettingsHotkey => ("general", "settings_hotkey"),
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

const SHORTCUT_HINT: &str =
    "Use Ctrl, Alt, Shift or Win with a letter, a digit, Space, Grave or F1-F12. Esc cancels.";

/// Screen-reader name of a shortcut pill.
pub fn shortcut_name(ctl: Ctl, value: &str, recording: bool) -> String {
    if recording {
        format!("{} shortcut, recording. Press the new shortcut, or Esc to cancel", label(ctl))
    } else {
        format!("{} shortcut, {value}. Press Space to change", label(ctl))
    }
}

/// The edit a recorded key combination makes for a shortcut pill: `Ok(None)` when it is the
/// current one, an error when it is not a valid shortcut or another Margin shortcut has it.
pub fn shortcut_edit(
    ctl: Ctl,
    mods: u32,
    vk: u32,
    cfg: &MarginConfig,
) -> std::result::Result<Option<ConfigEdit>, String> {
    let spec = format_hotkey(mods, vk).ok_or_else(|| SHORTCUT_HINT.to_string())?;
    let keys = Ok((mods, vk));
    if parse_hotkey(&text_value(ctl, cfg)) == keys {
        return Ok(None);
    }
    for other in [Ctl::EditHotkey, Ctl::LauncherHotkey, Ctl::DockHotkey, Ctl::SettingsHotkey] {
        if other != ctl && parse_hotkey(&text_value(other, cfg)) == keys {
            return Err(format!("{spec} is already the {} shortcut.", label(other)));
        }
    }
    text_edit(ctl, &spec, cfg)
}

/// Cities in the dropdown for what is typed: name starts first, then other matches. Accents and
/// spaces are ignored ("sao paulo" finds "São Paulo").
pub fn city_matches(query: &str) -> Vec<&'static str> {
    let q = crate::launcher::fold_query(query);
    let folded = |c: &str| crate::launcher::fold_query(c);
    let all = crate::weather::MAJOR_CITIES.iter().map(|(_, c)| *c);
    let starts = all.clone().filter(|c| folded(c).starts_with(&q));
    let within = all.filter(|c| !folded(c).starts_with(&q) && folded(c).windows(q.len().max(1)).any(|w| w == q.as_slice()));
    starts.chain(within).take(CITY_ROWS).collect()
}

pub const CITY_ROWS: usize = 6;
const CITY_ROW_H: f32 = 28.0;

/// Where the city dropdown opens for `rows` matches: under the city field.
pub fn city_list_rect(field: Rect, rows: usize) -> Rect {
    Rect::new(field.x, field.bottom() + 4.0, field.width, rows as f32 * CITY_ROW_H)
}

// ---------------------------------------------------------------------------
// Pure layout (logical DIPs)
// ---------------------------------------------------------------------------

pub const WIDTH: f32 = 800.0;
pub const HEIGHT: f32 = 700.0;
pub const MIN_WIDTH: f32 = 600.0;
const MIN_HEIGHT: f32 = 320.0;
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
    descriptions: Vec<(&'static str, Rect)>,
    preview: Option<Rect>,
    footer: Option<Rect>,
    scroll_max: f32,
    scroll_offset: f32,
}

impl SettingsLayout {
    pub fn rect_of(&self, ctl: Ctl) -> Option<Rect> {
        self.controls.iter().find(|(c, _)| *c == ctl).map(|(_, r)| *r)
    }

    fn body_bottom(&self) -> f32 {
        self.footer.map_or(self.size.height - 35.0, |footer| footer.y - 7.0)
    }

    fn body_fits(&self, rect: Rect) -> bool {
        rect.y >= 85.0 && rect.bottom() <= self.body_bottom()
    }
}

pub fn row_label(ctl: Ctl) -> &'static str {
    match ctl {
        Ctl::DesktopMode(_) => "Desktop mode",
        Ctl::DashboardDisplay => "Display",
        Ctl::DashboardTab(_) => "Default tab",
        Ctl::Material(_) => "Material",
        Ctl::GlassEffect(_) => "Glass effect",
        Ctl::GlassClarity => "Glass clarity",
        Ctl::Mode(_) => "Theme",
        Ctl::ClockDigits(_) => "Clock digits",
        Ctl::Edge(_) => "Bar position",
        Ctl::DockVisibility(_) => "Topbar, Dock & Island visibility",
        Ctl::DockMonitor(_) => "Dock monitor",
        Ctl::BarMonitors(_) => "Topbar display",
        Ctl::DockEdge(_) => "Position",
        Ctl::DockWidth(_) => "Width",
        Ctl::DockHeight(_) => "Height",
        Ctl::DockIcons(_) => "Icons",
        Ctl::DockGap(_) => "Edge gap",
        Ctl::DockSpeed(_) => "Dock speed",
        Ctl::DockHover(_) => "Dock hover",
        Ctl::TopbarHover(_) => "Topbar hover",
        Ctl::WallpaperMode(_) => "Mode",
        Ctl::WallpaperDisplay => "Apply to display",
        Ctl::WallpaperPreset(_) => "Shader preset",
        Ctl::WallpaperVideo => "Video file",
        Ctl::WallpaperAudio => "Video sound",
        Ctl::WallpaperVolume => "Volume",
        Ctl::WallpaperSource(_) => "Source",
        Ctl::WallpaperSection(_) => "Wallhaven section",
        Ctl::EditHotkey | Ctl::LauncherHotkey | Ctl::DockHotkey | Ctl::SettingsHotkey | Ctl::City => label(ctl),
        _ => "",
    }
}

const AUTO_W: f32 = 88.0;

pub fn layout_settings(page: Page, width: f32, height: f32) -> SettingsLayout {
    layout_page(page, width, height, &WallpaperConfig::default(), 0.0)
}

fn layout_page(page: Page, width: f32, height: f32, wallpaper: &WallpaperConfig, scroll: f32) -> SettingsLayout {
    layout_with_sections(page, width, height, wallpaper, scroll, 0, DesktopMode::Dashboard)
}

fn layout_with_sections(
    page: Page,
    width: f32,
    height: f32,
    wallpaper: &WallpaperConfig,
    scroll: f32,
    sections: u8,
    desktop_mode: DesktopMode,
) -> SettingsLayout {
    let left = SIDEBAR_W + PAD;
    let content_w = (width - left - PAD).max(1.0);
    let label_w = match page {
        Page::Shortcuts => 144.0,
        Page::Dock if width < 700.0 => 112.0,
        Page::Dock => 156.0,
        _ => LABEL_W,
    };
    let field_x = left + label_w;
    let field_w = (content_w - label_w).max(1.0);
    let nav_step = ((height - 85.0) / Page::ALL.len() as f32).clamp(28.0, 43.0);
    let mut out = SettingsLayout {
        page,
        size: Rect::from_size(width, height),
        controls: Page::ALL
            .iter()
            .enumerate()
            .map(|(i, page)| {
                (
                    Ctl::Page(*page),
                    Rect::new(12.0, 68.0 + i as f32 * nav_step, SIDEBAR_W - 24.0, (nav_step - 4.0).min(35.0)),
                )
            })
            .collect(),
        headings: Vec::new(),
        labels: Vec::new(),
        descriptions: Vec::new(),
        preview: None,
        footer: None,
        scroll_max: 0.0,
        scroll_offset: 0.0,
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
            Rect::new(left, *y, label_w - RING, ROW_H),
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
        let columns = if width < 700.0 && columns == 5 { 3 } else { columns };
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
    let section = |out: &mut SettingsLayout, y: &mut f32, section| {
        *y += 10.0;
        tiles(out, y, &[Ctl::Section(section)], 1);
    };

    match page {
        Page::Appearance => {
            heading(&mut out, &mut y, "Look");
            row(
                &mut out,
                &mut y,
                &[
                    Ctl::Material(Material::Glass),
                    Ctl::Material(Material::Solid),
                ],
            );
            row(&mut out, &mut y, &[
                Ctl::GlassEffect(GlassEffect::Frosted),
                Ctl::GlassEffect(GlassEffect::Liquid),
            ]);
            row(&mut out, &mut y, &[Ctl::GlassClarity]);
            row(
                &mut out,
                &mut y,
                &[Ctl::Mode(ColorMode::Dark), Ctl::Mode(ColorMode::Light)],
            );
            row(&mut out, &mut y, &[Ctl::ClockDigits(ClockDigits::Inter), Ctl::ClockDigits(ClockDigits::Dot)]);
            y += 10.0;
            heading(&mut out, &mut y, "Topbar");
            row(&mut out, &mut y, &[
                Ctl::BarMonitors(BarMonitorsMode::Primary), Ctl::BarMonitors(BarMonitorsMode::Secondary),
                Ctl::BarMonitors(BarMonitorsMode::Both),
            ]);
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
            tiles(&mut out, &mut y, &[Ctl::KeyboardChip], 1);
            y += 10.0;
            heading(&mut out, &mut y, "Motion");
            tiles(&mut out, &mut y, &[Ctl::SettingsAnimations], 1);
            out.descriptions.push(("Animate controls only in the Settings window.",
                Rect::new(left, y, content_w, 18.0)));
            y += 26.0;
            row(&mut out, &mut y, &[Ctl::DockHover(DockHover::Default), Ctl::DockHover(DockHover::Magnify)]);
            row(&mut out, &mut y, &[Ctl::TopbarHover(BarHover::Default), Ctl::TopbarHover(BarHover::Fade)]);
            out.descriptions.push(("Hover effects follow Windows Animation effects.",
                Rect::new(left, y, content_w, 18.0)));
            y += 40.0;
        }
        Page::Wallpaper => {
            row(&mut out, &mut y, &[Ctl::WallpaperDisplay]);
            let preview_h = (height - 425.0).clamp(64.0, 163.0);
            out.preview = Some(Rect::new(left, y, content_w, preview_h));
            y += preview_h + 12.0;
            tiles(&mut out, &mut y, &[
                Ctl::WallpaperMode(WallpaperMode::Static),
                Ctl::WallpaperMode(WallpaperMode::InkShader),
                Ctl::WallpaperMode(WallpaperMode::Video),
            ], 3);
            let cards = out.controls.len() - 3;
            for (_, r) in &mut out.controls[cards..] { r.height = 54.0; }
            y += 22.0;
            if wallpaper.mode == WallpaperMode::Static {
                heading(&mut out, &mut y, "Source");
                tiles(&mut out, &mut y, &[
                    Ctl::WallpaperSource(WallpaperSource::Local), Ctl::WallpaperSource(WallpaperSource::Wallhaven),
                    Ctl::WallpaperSource(WallpaperSource::BingDaily), Ctl::WallpaperSource(WallpaperSource::Picsum),
                ], 4);
                if wallpaper.source == WallpaperSource::Wallhaven {
                    tiles(&mut out, &mut y, &[
                        Ctl::WallpaperSection(WallpaperSection::Daily), Ctl::WallpaperSection(WallpaperSection::Calm),
                        Ctl::WallpaperSection(WallpaperSection::Nature), Ctl::WallpaperSection(WallpaperSection::Space),
                    ], 4);
                }
                if wallpaper.source != WallpaperSource::Local {
                    tiles(&mut out, &mut y, &[Ctl::WallpaperDaily, Ctl::WallpaperRefresh], 2);
                } else {
                    tiles(&mut out, &mut y, &[Ctl::WallpaperWindowsSettings], 1);
                }
            }
            if wallpaper.mode == WallpaperMode::InkShader {
                tiles(&mut out, &mut y, &[
                    Ctl::WallpaperPreset(WallpaperPreset::Topographic), Ctl::WallpaperPreset(WallpaperPreset::InkEmbers),
                    Ctl::WallpaperPreset(WallpaperPreset::AudioWaves),
                ], 3);
            }
            if wallpaper.mode == WallpaperMode::Video {
                tiles(&mut out, &mut y, &[Ctl::WallpaperVideo], 1);
                tiles(&mut out, &mut y, &[Ctl::WallpaperAudio], 1);
                row(&mut out, &mut y, &[Ctl::WallpaperVolume]);
            }
            let footer_y = height - 78.0;
            let right = width - PAD;
            out.footer = Some(Rect::new(left, footer_y, content_w, ROW_H));
            out.controls.extend([
                (Ctl::WallpaperDiscard, Rect::new(right - 156.0, footer_y, 74.0, ROW_H)),
                (Ctl::WallpaperApply, Rect::new(right - 74.0, footer_y, 74.0, ROW_H)),
            ]);
        }
        Page::Dock => {
            heading(&mut out, &mut y, "Placement and visibility");
            heading(&mut out, &mut y, "Topbar, Dock & Island visibility");
            tiles(&mut out, &mut y, &[
                Ctl::DockVisibility(DockVisibility::AlwaysShow),
                Ctl::DockVisibility(DockVisibility::SmartHide),
            ], 2);
            out.descriptions.push((
                "Topbar, Dock & Island hide when a window covers or is maximized. Move the pointer to the edge to reveal.",
                Rect::new(left, y, content_w, 38.0),
            ));
            y += 42.0;
            heading(&mut out, &mut y, "Display");
            tiles(&mut out, &mut y, &[
                Ctl::DockMonitor(DockMonitor::Primary),
                Ctl::DockMonitor(DockMonitor::Secondary),
                Ctl::DockMonitor(DockMonitor::All),
                Ctl::DockMonitor(DockMonitor::BottomMost),
                Ctl::DockMonitor(DockMonitor::Active),
            ], 5);
            row(
                &mut out,
                &mut y,
                &[
                    Ctl::DockEdge(BarEdge::Bottom),
                    Ctl::DockEdge(BarEdge::Top),
                    Ctl::DockEdge(BarEdge::Left),
                    Ctl::DockEdge(BarEdge::Right),
                ],
            );
            row(&mut out, &mut y, &[
                Ctl::DockWidth(DockWidth::Fit),
                Ctl::DockWidth(DockWidth::Full),
            ]);
            section(&mut out, &mut y, Section::DockStyle);
            if Section::DockStyle.is_open(sections) {
            row(&mut out, &mut y, &[
                Ctl::DockHeight(40),
                Ctl::DockHeight(52),
                Ctl::DockHeight(60),
                Ctl::DockHeight(72),
            ]);
            row(&mut out, &mut y, &[
                Ctl::DockIcons(100),
                Ctl::DockIcons(125),
                Ctl::DockIcons(150),
            ]);
            row(&mut out, &mut y, &[
                Ctl::DockGap(0),
                Ctl::DockGap(8),
                Ctl::DockGap(16),
                Ctl::DockGap(24),
            ]);
            row(&mut out, &mut y, &[
                Ctl::DockSpeed(DockSpeed::Calm),
                Ctl::DockSpeed(DockSpeed::Normal),
                Ctl::DockSpeed(DockSpeed::Quick),
            ]);
            }
            section(&mut out, &mut y, Section::DockWindows);
            if Section::DockWindows.is_open(sections) {
                tiles(&mut out, &mut y, &[Ctl::HideTaskbar, Ctl::DockPowerButton, Ctl::DockNumberKeys,
                    Ctl::DockReserve, Ctl::DockThisScreen, Ctl::DockWheel, Ctl::DockImportPins], 1);
            }
        }
        Page::Widgets => {
            row(
                &mut out,
                &mut y,
                &[
                    Ctl::DesktopMode(DesktopMode::Dashboard),
                    Ctl::DesktopMode(DesktopMode::ZenRail),
                    Ctl::DesktopMode(DesktopMode::Off),
                ],
            );
            let preview_h = 84.0f32;
            out.preview = Some(Rect::new(left, y, content_w, preview_h));
            y += preview_h + 14.0;
            match desktop_mode {
                DesktopMode::Dashboard => {
                    row(&mut out, &mut y, &[Ctl::DashboardDisplay]);
                    row(
                        &mut out,
                        &mut y,
                        &[
                            Ctl::DashboardTab(DashboardTab::Overview),
                            Ctl::DashboardTab(DashboardTab::Focus),
                            Ctl::DashboardTab(DashboardTab::System),
                        ],
                    );
                    heading(&mut out, &mut y, "Dashboard sections");
                    tiles(&mut out, &mut y, &[Ctl::EditWidgets], 2);
                    tiles(
                        &mut out,
                        &mut y,
                        &[
                            Ctl::DashboardSection("clock"),
                            Ctl::DashboardSection("weather"),
                            Ctl::DashboardSection("now_playing"),
                            Ctl::DashboardSection("focus_timer"),
                            Ctl::DashboardSection("notes"),
                            Ctl::DashboardSection("system"),
                            Ctl::DashboardSection("batteries"),
                        ],
                        2,
                    );
                    tiles(&mut out, &mut y, &[Ctl::AudioVisualizer], 2);
                }
                DesktopMode::ZenRail => {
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
                    tiles(&mut out, &mut y, &[Ctl::AudioVisualizer], 2);
                }
                DesktopMode::Off => {
                    out.labels.push((
                        "Dashboard, Zen Rail chips, and Audio Visualizer are hidden.",
                        Rect::new(left, y, content_w, 22.0),
                    ));
                    y += 28.0;
                }
            }
            section(&mut out, &mut y, Section::IslandTabs);
            if Section::IslandTabs.is_open(sections) {
                let tab_switches: Vec<_> = controls().iter().map(|(ctl, _)| *ctl)
                .filter(|ctl| matches!(ctl, Ctl::IslandTab(_) | Ctl::IslandLyrics | Ctl::CalendarAlerts | Ctl::IslandOsd)).collect();
                tiles(&mut out, &mut y, &tab_switches, if width < 700.0 { 2 } else { 3 });
                tiles(&mut out, &mut y, &[Ctl::NotificationToastInDnd, Ctl::NotificationHideBanners], if width < 700.0 { 1 } else { 2 });
                let button_width = 150.0_f32.min(content_w * 0.46);
                out.labels.push(("Windows notification access", Rect::new(left, y, (content_w - button_width - 6.0).max(0.0), ROW_H)));
                out.controls.push((Ctl::NotificationAccess, Rect::new(left + content_w - button_width, y, button_width, ROW_H)));
                y += ROW_H + 6.0;
            }
        }
        Page::Shortcuts => {
            row(&mut out, &mut y, &[Ctl::SettingsHotkey]);
            row(&mut out, &mut y, &[Ctl::EditHotkey]);
            row(&mut out, &mut y, &[Ctl::LauncherHotkey]);
            row(&mut out, &mut y, &[Ctl::DockHotkey]);
            row(&mut out, &mut y, &[Ctl::City]);
            // The Auto toggle shares the city row, at its right end.
            if let Some((_, city)) = out.controls.last_mut() {
                city.width -= AUTO_W + SEG_GAP;
                let auto = Rect::new(city.right() + SEG_GAP, city.y, AUTO_W, ROW_H);
                out.controls.push((Ctl::AutoLocation, auto));
            }
            tiles(&mut out, &mut y, &[Ctl::Autostart], 1);
        }
        Page::About => {
            y = 188.0;
            heading(&mut out, &mut y, "Diagnostics");
            tiles(&mut out, &mut y, &[Ctl::OpenConfig, Ctl::OpenLogs, Ctl::OpenUserCss, Ctl::ReloadConfig], 2);
        }
    }
    let bottom = out.footer.map_or(height - 37.0, |r| r.y - 10.0);
    out.scroll_max = (y - bottom).max(0.0);
    let offset = scroll.clamp(0.0, out.scroll_max);
    out.scroll_offset = offset;
    for (ctl, r) in &mut out.controls {
        if !fixed(*ctl) { r.y -= offset; }
    }
    for (_, r) in out.headings.iter_mut().chain(&mut out.labels).chain(&mut out.descriptions) {
        r.y -= offset;
    }
    if let Some(preview) = &mut out.preview { preview.y -= offset; }
    out
}

fn fixed(ctl: Ctl) -> bool {
    matches!(ctl, Ctl::Page(_) | Ctl::WallpaperApply | Ctl::WallpaperDiscard)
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
    for (text, r) in layout.headings.iter().filter(|(_, r)| layout.body_fits(*r)) {
        p.draw_text(
            text,
            *r,
            TypeStyle::inter(FontWeight::SemiBold, 13.0, 1.2),
            pal.ink,
            one,
        )?;
    }
    for (text, r) in layout.labels.iter().filter(|(_, r)| layout.body_fits(*r)) {
        let text = if *text == "Windows notification access" {
            crate::ui::panels::notifications::settings_status()
        } else { text };
        p.draw_text(text, *r, body(), pal.muted, one)?;
    }
    for (text, r) in layout.descriptions.iter().filter(|(_, r)| layout.body_fits(*r)) {
        p.draw_text(text, *r, body(), pal.muted, TextOptions { wrap: true, ..TextOptions::default() })?;
    }
    for (ctl, r) in &layout.controls {
        if kind(*ctl) == Kind::Text && layout.body_fits(*r) {
            p.fill_and_stroke_rounded_rect(*r, radii::INPUT, pal.solid_layer(), pal.line)?;
            if focused_field == Some(*ctl) {
                p.draw_focus_ring(*r, radii::INPUT, pal.accent)?;
            }
        }
    }
    if layout.scroll_max > 0.0 {
        let track = Rect::new(layout.size.width - 10.0, 85.0, 3.0, (layout.body_bottom() - 85.0).max(1.0));
        let thumb_height = track.height * track.height / (track.height + layout.scroll_max);
        let thumb_y = track.y + (track.height - thumb_height) * layout.scroll_offset / layout.scroll_max;
        p.fill_rounded_rect(track, 1.5, pal.line)?;
        p.fill_rounded_rect(Rect::new(track.x, thumb_y, track.width, thumb_height), 1.5, pal.muted)?;
    }
    Ok(())
}

const CONTROL_MOTION_TIMER: usize = 0x5751;
const CONTROL_MOTION_FRAME_MS: u32 = 16;
const CONTROL_MOTION_DURATION: Duration = Duration::from_millis(120);
const WINDOWS_MOTION_OFF: &str = "Animation effects are off in Windows.";

const WALLPAPER_LOADER_TIMER: usize = 0x5750;
const WALLPAPER_LOADER_MS: u32 = 33;

/// 2px Ink Red indeterminate progress bar along the bottom edge of `preview`.
fn loader_bar_rect(preview: Rect, elapsed_s: f32, animated: bool) -> Rect {
    let h = 2.0_f32.min(preview.height.max(0.0));
    let y = preview.bottom() - h;
    let bar_w = (preview.width * 0.36).max(1.0);
    if !animated {
        return Rect::new(preview.x + (preview.width - bar_w) * 0.5, y, bar_w, h);
    }
    let t = (elapsed_s / 1.1).rem_euclid(1.0);
    let ease = if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 };
    let raw_left = (preview.x - bar_w) + ease * (preview.width + bar_w);
    let left = raw_left.max(preview.x);
    let right = (raw_left + bar_w).min(preview.right());
    Rect::new(left, y, (right - left).max(0.0), h)
}

/// Neutral skeleton pulse alpha in `0.35..=0.75` (`0.50` when reduced motion is active).
fn skeleton_alpha(elapsed_s: f32, animated: bool) -> f32 {
    if !animated {
        return 0.50;
    }
    0.55 + 0.20 * (elapsed_s * std::f32::consts::TAU / 1.2).sin()
}

fn paint_wallpaper(
    p: &Painter<'_>, theme: &Theme, layout: &SettingsLayout, view: &WallpaperView,
) -> Result<()> {
    if layout.page != Page::Wallpaper {
        return Ok(());
    }
    let Some(preview) = layout.preview else { return Ok(()); };
    let colors = &theme.palette;
    let body_bounds = Rect::new(preview.x, 83.0, preview.width, (layout.body_bottom() - 83.0).max(1.0));
    p.with_rounded_clip(body_bounds, 0.0, |p| {
        p.fill_and_stroke_rounded_rect(preview, 8.0, colors.solid_layer(), colors.line)?;
        if let Some(image) = &view.image {
            p.draw_image(image, preview.inset(1.0, 1.0), 7.0)?;
        } else {
            let message = match (view.mode, view.source, view.checking, view.video) {
                (WallpaperMode::Video, _, true, _) => "Checking the video…",
                (WallpaperMode::Video, _, _, VideoStatus::Missing) => "Video file not found",
                (WallpaperMode::Video, _, _, VideoStatus::Undecodable) => "Could not decode the video. Try MP4 (H.264).",
                (WallpaperMode::Video, _, _, _) => "Choose an MP4 or WebM video",
                (WallpaperMode::Static, WallpaperSource::Local, _, _) => "Windows desktop background",
                (WallpaperMode::Static, _, true, _) => "Checking for a cached image…",
                (WallpaperMode::Static, _, _, _) => "Apply to download",
                (WallpaperMode::InkShader, _, _, _) => "Ink Shader",
            };
            if view.checking {
                let alpha = skeleton_alpha(view.loader_elapsed_s, view.animated);
                let fill = with_alpha(colors.muted, alpha);
                let w1 = (preview.width * 0.54).min(240.0);
                let w2 = (preview.width * 0.32).min(148.0);
                let mid_y = preview.y + preview.height * 0.5;
                p.fill_rounded_rect(Rect::new(preview.x + (preview.width - w1) * 0.5, mid_y - 22.0, w1, 9.0), 4.5, fill)?;
                p.fill_rounded_rect(Rect::new(preview.x + (preview.width - w2) * 0.5, mid_y - 7.0, w2, 7.0), 3.5, with_alpha(colors.muted, alpha * 0.72))?;
                p.draw_text(message, Rect::new(preview.x + 10.0, mid_y + 8.0, (preview.width - 20.0).max(1.0), 20.0), body(), colors.muted,
                    TextOptions { align: TextAlign::Center, valign: VertAlign::Center, ..TextOptions::single_line() })?;
            } else {
                p.draw_text(message, preview.inset(10.0, 0.0), body(), colors.muted,
                    TextOptions { align: TextAlign::Center, valign: VertAlign::Center, ..TextOptions::single_line() })?;
            }
        }
        if view.mode == WallpaperMode::Video {
            if let Some(filename) = &view.filename {
                let pill = Rect::new(preview.x + 7.0, preview.bottom() - 27.0, preview.width - 14.0, 20.0);
                p.fill_rounded_rect(pill, 5.0, colors.solid)?;
                let caption = if view.video == VideoStatus::Ready { format!("{filename} · Ready") } else { filename.clone() };
                p.draw_text(&caption, pill.inset(6.0, 0.0), body(), colors.muted,
                    TextOptions { valign: VertAlign::Center, ..TextOptions::single_line() })?;
            }
        }
        if view.checking || view.saving {
            let inner = preview.inset(1.0, 1.0);
            p.with_rounded_clip(inner, 7.0, |p| {
                let track = Rect::new(inner.x, inner.bottom() - 2.0, inner.width, 2.0);
                p.fill_rect(track, colors.line)?;
                let bar = loader_bar_rect(inner, view.loader_elapsed_s, view.animated);
                if bar.width > 0.0 {
                    p.fill_rect(bar, colors.accent)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    })?;
    if let Some(footer) = layout.footer {
        p.draw_line(Point::new(footer.x, footer.y - 7.0), Point::new(footer.right(), footer.y - 7.0), 1.0, colors.line)?;
        let downloading = view.mode == WallpaperMode::Static && view.source != WallpaperSource::Local && view.image.is_none();
        let message = if view.saving {
            if downloading { "Downloading wallpaper…" } else { "Applying wallpaper…" }
        } else if view.dirty { "Unapplied changes" }
            else { "Wallpaper applied" };
        p.draw_text(message, Rect::new(footer.x, footer.y, (footer.width - 172.0).max(1.0), footer.height),
            body(), colors.muted, TextOptions { valign: VertAlign::Center, ..TextOptions::single_line() })?;
    }
    Ok(())
}

pub(crate) fn paint_desktop_preview(
    p: &Painter<'_>,
    theme: &Theme,
    layout: &SettingsLayout,
    cfg: &MarginConfig,
) -> Result<()> {
    if layout.page != Page::Widgets {
        return Ok(());
    }
    let Some(rect) = layout.preview.filter(|r| layout.body_fits(*r)) else {
        return Ok(());
    };
    let pal = &theme.palette;
    p.fill_and_stroke_rounded_rect(rect, radii::INPUT, pal.solid_layer(), pal.line)?;
    let one = TextOptions {
        valign: VertAlign::Center,
        ..TextOptions::single_line()
    };
    match cfg.widgets.mode {
        DesktopMode::Dashboard => {
            let card = Rect::new(rect.x + 14.0, rect.y + 10.0, 152.0, rect.height - 20.0);
            p.fill_and_stroke_rounded_rect(card, 8.0, pal.solid, pal.line)?;
            p.fill_rect(Rect::new(card.x + 8.0, card.y + 18.0, 32.0, 2.0), pal.accent)?;
            p.draw_text(
                "Overview · Focus · System",
                Rect::new(card.x + 8.0, card.y + 4.0, card.width - 16.0, 14.0),
                TypeStyle::inter(FontWeight::Medium, 9.5, 1.1),
                pal.ink,
                one,
            )?;
            p.draw_text(
                "09:41   23°",
                Rect::new(card.x + 8.0, card.y + 24.0, card.width - 16.0, 18.0),
                TypeStyle::mono(11.0, 1.1),
                pal.ink,
                one,
            )?;
            p.draw_text(
                "CPU 12% · RAM 41% · 74%",
                Rect::new(card.x + 8.0, card.y + 44.0, card.width - 16.0, 14.0),
                TypeStyle::mono(9.0, 1.1),
                pal.muted,
                one,
            )?;
            let tx = card.right() + 14.0;
            p.draw_text(
                "Dashboard",
                Rect::new(tx, rect.y + 18.0, (rect.right() - tx - 10.0).max(1.0), 20.0),
                TypeStyle::inter(FontWeight::SemiBold, 13.0, 1.2),
                pal.ink,
                one,
            )?;
            p.draw_text(
                "Single tabbed surface pinned on your desktop.",
                Rect::new(tx, rect.y + 40.0, (rect.right() - tx - 10.0).max(1.0), 18.0),
                body(),
                pal.muted,
                one,
            )?;
        }
        DesktopMode::ZenRail => {
            let bar = Rect::new(rect.x + 14.0, rect.y + 16.0, 152.0, 24.0);
            p.fill_and_stroke_rounded_rect(bar, 6.0, pal.solid, pal.line)?;
            p.draw_text(
                "23° · CPU 12% · Power",
                bar.inset(8.0, 0.0),
                TypeStyle::mono(9.5, 1.1),
                pal.ink,
                one,
            )?;
            let tx = bar.right() + 14.0;
            p.draw_text(
                "Zen Rail",
                Rect::new(tx, rect.y + 18.0, (rect.right() - tx - 10.0).max(1.0), 20.0),
                TypeStyle::inter(FontWeight::SemiBold, 13.0, 1.2),
                pal.ink,
                one,
            )?;
            p.draw_text(
                "Compact chips in the Topbar with click-to-expand popovers.",
                Rect::new(tx, rect.y + 40.0, (rect.right() - tx - 10.0).max(1.0), 18.0),
                body(),
                pal.muted,
                one,
            )?;
        }
        DesktopMode::Off => {
            p.draw_text(
                "Off — clean desktop with no Dashboard, Zen Rail chips, or Visualizer.",
                rect.inset(14.0, 0.0),
                body(),
                pal.muted,
                one,
            )?;
        }
    }
    Ok(())
}

fn display_label(display: &str) -> String {
    display.strip_prefix("DISPLAY").map_or_else(|| display.to_owned(), |number| format!("Display {number}"))
}

fn paint_display_button(p: &Painter<'_>, theme: &Theme, rect: Rect, display: &str, state: CtlState, focused: bool) -> Result<()> {
    paint_picker_button(p, theme, rect, &display_label(display), state, focused)
}

fn paint_picker_button(p: &Painter<'_>, theme: &Theme, rect: Rect, label: &str, state: CtlState, focused: bool) -> Result<()> {
    let palette = &theme.palette;
    p.fill_and_stroke_rounded_rect(rect, radii::INPUT, palette.solid_layer(), palette.line)?;
    p.draw_text(label, Rect::new(rect.x + 12.0, rect.y, (rect.width - 40.0).max(1.0), rect.height), body(), palette.ink,
        TextOptions { valign: VertAlign::Center, ..TextOptions::single_line() })?;
    if state.enabled {
        let mid_y = rect.y + rect.height / 2.0;
        let x = rect.right() - 16.0;
        p.draw_line(Point::new(x - 4.0, mid_y - 2.0), Point::new(x, mid_y + 2.0), 1.0, palette.muted)?;
        p.draw_line(Point::new(x, mid_y + 2.0), Point::new(x + 4.0, mid_y - 2.0), 1.0, palette.muted)?;
    }
    if focused && state.enabled { p.draw_focus_ring(rect, radii::INPUT, palette.accent)?; }
    Ok(())
}

struct WallpaperView {
    mode: WallpaperMode,
    source: WallpaperSource,
    video: VideoStatus,
    image: Option<std::sync::Arc<ImageData>>,
    checking: bool,
    dirty: bool,
    saving: bool,
    animated: bool,
    loader_elapsed_s: f32,
    filename: Option<String>,
}

impl From<&WallpaperDraft> for WallpaperView {
    fn from(draft: &WallpaperDraft) -> Self {
        Self { mode: draft.next.mode, source: draft.next.source, video: draft.video, image: draft.image.clone(),
            checking: draft.checking, dirty: draft.dirty(), saving: draft.saving,
            animated: draft.loader_started.is_some(),
            loader_elapsed_s: draft.loader_started.map_or(0.0, |t| t.elapsed().as_secs_f32()),
            filename: std::path::Path::new(&draft.next.video_path).file_name().map(|name| name.to_string_lossy().into_owned()) }
    }
}

#[cfg(test)]
pub(crate) fn paint_wallpaper_sample(
    p: &Painter<'_>, cfg: &MarginConfig, selected: WallpaperConfig, video: VideoStatus, height: f32,
) -> Result<()> {
    let mut draft = WallpaperDraft::new(&cfg.wallpaper);
    draft.next = selected;
    draft.video = video;
    if draft.next.mode == WallpaperMode::InkShader || video == VideoStatus::Ready {
        let preset = if video == VideoStatus::Ready { WallpaperPreset::InkEmbers } else { draft.next.shader_preset };
        draft.image = Some(std::sync::Arc::new(crate::wallpaper::shader_still(preset)));
    }
    let theme = settings_theme(cfg);
    let layout = layout_page(Page::Wallpaper, WIDTH, height, &draft.next, 0.0);
    p.fill_rect(layout.size, theme.palette.solid)?;
    paint_backdrop(p, &theme, &layout, "", None)?;
    paint_wallpaper(p, &theme, &layout, &WallpaperView::from(&draft))?;
    for &(ctl, rect) in &layout.controls {
        if fixed(ctl) || layout.body_fits(rect) {
            let state = draft.state(ctl, cfg, false, layout.page);
            if ctl == Ctl::WallpaperDisplay {
                paint_display_button(p, &theme, rect, "DISPLAY1", state, false)?;
            } else if ctl == Ctl::WallpaperVolume {
                let vol = cfg.wallpaper.video_volume.min(100) as u8;
                paint_slider(p, &theme, rect, vol, &wallpaper_volume_label(vol), &[], state.enabled, false, false)?;
            } else { paint_control(p, &theme, ctl, rect, state, false, false)?; }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn paint_compact_dock_sample(
    p: &Painter<'_>, cfg: &MarginConfig, width: f32, height: f32, expanded: bool,
) -> Result<()> {
    let sections = if expanded { 1 << Section::DockWindows as u8 } else { 0 };
    let scroll = if expanded { 140.0 } else { 0.0 };
    let layout = layout_with_sections(Page::Dock, width, height, &cfg.wallpaper, scroll, sections, cfg.widgets.mode);
    let theme = settings_theme(cfg);
    p.fill_rect(layout.size, theme.palette.solid)?;
    paint_backdrop(p, &theme, &layout, "", None)?;
    for &(ctl, rect) in &layout.controls {
        if !fixed(ctl) && !layout.body_fits(rect) { continue; }
        let mut state = page_control_state(ctl, cfg, false, Page::Dock);
        if let Ctl::Section(section) = ctl { state.on = section.is_open(sections); }
        paint_control(p, &theme, ctl, rect, state, false, false)?;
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

#[cfg(test)]
pub fn paint_control(
    p: &Painter<'_>,
    theme: &Theme,
    ctl: Ctl,
    visual: Rect,
    state: CtlState,
    focused: bool,
    pressed_or_hovered: bool,
) -> Result<()> {
    paint_control_motion(p, theme, ctl, visual, state, (focused, pressed_or_hovered), None)
}

fn paint_control_motion(
    p: &Painter<'_>,
    theme: &Theme,
    ctl: Ctl,
    visual: Rect,
    state: CtlState,
    (focused, pressed_or_hovered): (bool, bool),
    motion: Option<f32>,
) -> Result<()> {
    let position = motion.unwrap_or(u8::from(state.on) as f32);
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
    if let Ctl::Section(_) = ctl {
        p.fill_and_stroke_rounded_rect(visual, radius, fill, pal.line)?;
        p.draw_text(label(ctl), visual.inset(12.0, 0.0),
            TypeStyle::inter(FontWeight::SemiBold, 13.0, 1.2), pal.ink, left)?;
        let x = visual.right() - 16.0;
        let y = visual.y + visual.height / 2.0;
        let (sin, cos) = (std::f32::consts::PI * position).sin_cos();
        let rotate = |dx: f32, dy: f32| Point::new(x + dx * cos - dy * sin, y + dx * sin + dy * cos);
        let tip = rotate(0.0, 2.0);
        p.draw_line(rotate(-4.0, -2.0), tip, 1.0, pal.muted)?;
        p.draw_line(tip, rotate(4.0, -2.0), 1.0, pal.muted)?;
        if focused { p.draw_focus_ring(visual, radius, pal.accent)?; }
        return Ok(());
    }
    if let Ctl::WallpaperMode(mode) = ctl {
        let description = match mode {
            WallpaperMode::Static => "Windows or online",
            WallpaperMode::InkShader => "Animated presets",
            WallpaperMode::Video => "MP4 or WebM",
        };
        let (background, border) = if state.on {
            (with_alpha(pal.accent, 0.12), pal.accent)
        } else { (fill, pal.line) };
        p.fill_and_stroke_rounded_rect(visual, radius, background, border)?;
        let inset = visual.inset(9.0, 0.0);
        p.draw_text(label(ctl), Rect::new(inset.x, inset.y + 8.0, inset.width, 18.0),
            TypeStyle::inter(FontWeight::SemiBold, 13.0, 1.0), fade(pal.ink), left)?;
        p.draw_text(description, Rect::new(inset.x, inset.y + 28.0, inset.width, 16.0),
            TypeStyle::inter(FontWeight::Regular, 11.0, 1.0), fade(pal.muted), left)?;
        if focused && state.enabled { p.draw_focus_ring(visual, radius, pal.accent)?; }
        return Ok(());
    }
    if ctl == Ctl::WallpaperApply && state.enabled {
        p.fill_rounded_rect(visual, radius, pal.accent)?;
        p.draw_text(label(ctl), visual, body(), pal.on_accent, center)?;
        if focused { p.draw_focus_ring(visual, radius, pal.accent)?; }
        return Ok(());
    }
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
                    Page::Wallpaper => p.stroke_rounded_rect(icon.inset(0.0, 2.0), 2.0, 1.0, color)?,
                    Page::Shortcuts => p.draw_icon(Icon::DeviceKeyboard, icon, color)?,
                    Page::Dock => p.stroke_rounded_rect(Rect::new(icon.x, icon.y + 4.0, 15.0, 8.0), 3.0, 1.0, color)?,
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
            let size = if matches!(ctl, Ctl::DockMonitor(_)) { 11.5 } else if nav || matches!(ctl, Ctl::DockVisibility(_)) {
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
            let tight = visual.width < 142.0 && visual.height < ROW_H;
            let track_w = if tight { 22.0 } else { 28.0 };
            let track = Rect::new(
                visual.right() - track_w - 8.0,
                visual.y + (visual.height - 16.0) * 0.5,
                track_w,
                16.0,
            );
            if position > 0.0 {
                p.fill_rounded_rect(track, 8.0, fade(with_alpha(pal.accent, position)))?;
            }
            if position < 1.0 {
                p.stroke_rounded_rect(track, 8.0, 1.0, fade(with_alpha(pal.ink, 0.35 * (1.0 - position))))?;
            }
            let thumb_x = track.x + 8.0 + position * (track.width - 16.0);
            let blend = |from: f32, to: f32| from + (to - from) * position;
            let thumb_color = fade(D2D1_COLOR_F {
                r: blend(pal.muted.r, pal.on_accent.r),
                g: blend(pal.muted.g, pal.on_accent.g),
                b: blend(pal.muted.b, pal.on_accent.b),
                a: blend(pal.muted.a, pal.on_accent.a),
            });
            p.fill_circle(Point::new(thumb_x, track.y + 8.0), 5.0, thumb_color)?;
            let text_r = Rect::new(visual.x + 8.0, visual.y, visual.width - track_w - 17.0, visual.height);
            let style = if tight { TypeStyle::inter(FontWeight::Regular, 11.5, 1.2) } else { body() };
            p.draw_text(label(ctl), text_r, style, fade(pal.ink), left)?;
        }
        Kind::Text | Kind::Shortcut | Kind::Slider => {}
    }
    if focused {
        p.draw_focus_ring(visual, radius, pal.accent)?;
    }
    Ok(())
}

fn clarity_label(clarity: u8) -> String {
    match clarity {
        50 => "50% · Balanced".to_string(),
        85 => "85% · Clear".to_string(),
        v => format!("{v}%"),
    }
}

fn slider_track_bounds(visual: Rect) -> (f32, f32) {
    let left = visual.x + 14.0;
    let right = (visual.right() - 124.0).max(left + 40.0);
    (left, right)
}

fn slider_value_from_x(visual: Rect, x_dip: f32) -> u8 {
    let (left, right) = slider_track_bounds(visual);
    let frac = ((x_dip - left) / (right - left).max(1.0)).clamp(0.0, 1.0);
    (frac * 100.0).round() as u8
}

fn slider_value_from_client_x(hwnd: HWND, x_px: f32) -> u8 {
    let dpi = with_win(|w| w.dpi).unwrap_or(96);
    let scale = DpiScale::from_dpi(dpi);
    let mut rc = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    let visual = Rect::new(
        RING,
        RING,
        scale.px_to_dip(rc.right - rc.left) - RING * 2.0,
        scale.px_to_dip(rc.bottom - rc.top) - RING * 2.0,
    );
    slider_value_from_x(visual, x_px / scale.factor())
}

fn slider_key_step(current: u8, vk: u16) -> Option<u8> {
    if vk == VK_LEFT.0 || vk == VK_DOWN.0 {
        Some(current.saturating_sub(5))
    } else if vk == VK_RIGHT.0 || vk == VK_UP.0 {
        Some((current + 5).min(100))
    } else if vk == VK_HOME.0 {
        Some(0)
    } else if vk == VK_END.0 {
        Some(100)
    } else {
        None
    }
}

fn redraw_glass_surfaces_live() {
    let _ = crate::ui::redraw_all_glass_surfaces();
}

fn preview_glass_clarity(hwnd: HWND, value: u8) {
    let clamped = value.min(100);
    let changed = with_win(|w| {
        let prev = w.clarity_drag.replace(clamped);
        prev != Some(clamped)
    })
    .unwrap_or(false);
    if changed {
        crate::ui::tokens::set_glass_clarity(clamped);
        unsafe {
            let _ = InvalidateRect(hwnd, None, BOOL(0));
        }
        redraw_glass_surfaces_live();
    }
}

fn commit_glass_clarity(hwnd: HWND, value: u8) {
    let clamped = value.min(100);
    crate::ui::tokens::set_glass_clarity(clamped);
    let current = with_win(|w| w.cfg.appearance.glass_clarity);
    unsafe {
        let _ = InvalidateRect(hwnd, None, BOOL(0));
    }
    if current != Some(clamped) {
        if let Some(e) = edit("appearance", "glass_clarity", EditValue::Int(i64::from(clamped))) {
            write(e);
        }
    }
}

fn wallpaper_volume_label(volume: u8) -> String {
    if volume == 0 {
        "Muted".to_string()
    } else {
        format!("{volume}%")
    }
}

fn preview_wallpaper_volume(hwnd: HWND, value: u8) {
    let clamped = value.min(100);
    let (changed, audio_btn) = with_win(|w| {
        let prev = w.volume_drag.replace(clamped);
        if clamped > 0 {
            w.last_wallpaper_volume = clamped;
        }
        let audio_btn = w.children.iter().find(|(c, _)| *c == Ctl::WallpaperAudio).map(|(_, h)| *h);
        (prev != Some(clamped), audio_btn)
    })
    .unwrap_or((false, None));
    if changed {
        crate::wallpaper::set_live_video_volume(u32::from(clamped));
        unsafe {
            let _ = InvalidateRect(hwnd, None, BOOL(0));
            if let Some(btn) = audio_btn {
                let _ = InvalidateRect(btn, None, BOOL(0));
            }
        }
    }
}

fn commit_wallpaper_volume(hwnd: HWND, value: u8) {
    let clamped = value.min(100);
    crate::wallpaper::set_live_video_volume(u32::from(clamped));
    let (current, audio_btn) = with_win(|w| {
        if clamped > 0 {
            w.last_wallpaper_volume = clamped;
        }
        let cur = w.cfg.wallpaper.video_volume.min(100) as u8;
        // Update in-memory config immediately so releasing the slider never snaps back to the
        // old value while config.toml is writing and hot-reloading.
        w.cfg.wallpaper.video_volume = u32::from(clamped);
        let audio_btn = w.children.iter().find(|(c, _)| *c == Ctl::WallpaperAudio).map(|(_, h)| *h);
        (cur, audio_btn)
    })
    .unwrap_or((0, None));
    unsafe {
        let _ = InvalidateRect(hwnd, None, BOOL(0));
        if let Some(btn) = audio_btn {
            let _ = InvalidateRect(btn, None, BOOL(0));
        }
    }
    if current != clamped {
        if let Some(e) = edit("wallpaper", "video_volume", EditValue::Int(i64::from(clamped))) {
            write(e);
        }
    }
}

fn toggle_wallpaper_audio() {
    let Some((next, vol_hwnd)) = with_win(|w| {
        let cur = w.volume_drag.unwrap_or(w.cfg.wallpaper.video_volume.min(100) as u8);
        let next = if cur > 0 {
            w.last_wallpaper_volume = cur;
            0
        } else {
            w.last_wallpaper_volume.clamp(1, 100)
        };
        w.volume_drag = None;
        let vol_hwnd = w
            .children
            .iter()
            .find(|(c, _)| *c == Ctl::WallpaperVolume)
            .map(|(_, h)| *h)
            .unwrap_or_default();
        (next, vol_hwnd)
    }) else {
        return;
    };
    commit_wallpaper_volume(vol_hwnd, next);
}

pub(crate) fn paint_clarity_slider(
    p: &Painter<'_>,
    theme: &Theme,
    visual: Rect,
    clarity: u8,
    enabled: bool,
    focused: bool,
    hovered: bool,
) -> Result<()> {
    paint_slider(p, theme, visual, clarity, &clarity_label(clarity), &[0.50, 0.85], enabled, focused, hovered)
}

#[allow(clippy::too_many_arguments)]
fn paint_slider(
    p: &Painter<'_>,
    theme: &Theme,
    visual: Rect,
    value: u8,
    value_label: &str,
    ticks: &[f32],
    enabled: bool,
    focused: bool,
    hovered: bool,
) -> Result<()> {
    let pal = &theme.palette;
    let fade = |c: D2D1_COLOR_F| if enabled { c } else { with_alpha(c, c.a * 0.4) };
    let radius = 8.0;
    let fill = with_alpha(pal.ink, if enabled && hovered { 0.11 } else { 0.045 });
    p.fill_rounded_rect(visual, radius, fill)?;
    p.stroke_rounded_rect(visual, radius, 1.0, fade(pal.line))?;

    let (left, right) = slider_track_bounds(visual);
    let track_w = (right - left).max(1.0);
    let cy = visual.y + visual.height * 0.5;
    let track = Rect::new(left, cy - 2.0, track_w, 4.0);
    p.fill_rounded_rect(track, 2.0, fade(pal.line))?;

    let frac = (value.min(100) as f32) / 100.0;
    let fill_w = (track_w * frac).max(0.0);
    if fill_w > 0.5 {
        p.fill_rounded_rect(Rect::new(left, cy - 2.0, fill_w, 4.0), 2.0, fade(pal.accent))?;
    }

    for &mark in ticks {
        let mx = left + track_w * mark;
        p.draw_line(
            Point::new(mx, cy + 5.0),
            Point::new(mx, cy + 8.0),
            1.0,
            fade(pal.metadata),
        )?;
    }

    let thumb_x = left + track_w * frac;
    p.fill_circle(Point::new(thumb_x, cy), 6.0, fade(pal.ink))?;
    p.stroke_circle(Point::new(thumb_x, cy), 6.0, 1.0, fade(pal.solid))?;

    let text_rect = Rect::new(right + 10.0, visual.y, (visual.right() - right - 20.0).max(20.0), visual.height);
    let right_opts = TextOptions {
        align: TextAlign::End,
        valign: VertAlign::Center,
        ..TextOptions::single_line()
    };
    p.draw_text(
        value_label,
        text_rect,
        TypeStyle::mono(11.5, 1.2),
        fade(pal.muted),
        right_opts,
    )?;

    if focused && enabled {
        p.draw_focus_ring(visual, radius, pal.accent)?;
    }
    Ok(())
}

/// A shortcut pill: the combination in JetBrains Mono, or "Press shortcut…" with a 2px Ink Red
/// border while recording.
pub fn paint_shortcut_pill(
    p: &Painter<'_>,
    theme: &Theme,
    visual: Rect,
    value: &str,
    recording: bool,
    focused: bool,
    hovered: bool,
) -> Result<()> {
    let pal = &theme.palette;
    let radius = 8.0;
    let fill = with_alpha(pal.ink, if hovered && !recording { 0.13 } else { 0.045 });
    p.fill_rounded_rect(visual, radius, fill)?;
    if recording {
        p.stroke_rounded_rect(visual.inset(1.0, 1.0), radius - 1.0, 2.0, pal.accent)?;
    } else {
        p.stroke_rounded_rect(visual, radius, 1.0, pal.line)?;
    }
    let one = TextOptions {
        valign: VertAlign::Center,
        ..TextOptions::single_line()
    };
    let hint_w = 96.0;
    let text_r = Rect::new(visual.x + 12.0, visual.y, visual.width - 24.0 - hint_w, visual.height);
    if recording {
        p.draw_text("Press shortcut\u{2026}", text_r, body(), pal.ink, one)?;
    } else {
        p.draw_text(value, text_r, TypeStyle::mono(12.0, 1.2), pal.ink, one)?;
    }
    let hint_r = Rect::new(visual.right() - 12.0 - hint_w, visual.y, hint_w, visual.height);
    p.draw_text(
        if recording { "Esc cancels" } else { "Change" },
        hint_r,
        TypeStyle::inter(FontWeight::Regular, 12.0, 1.2),
        pal.muted,
        TextOptions {
            align: TextAlign::End,
            ..one
        },
    )?;
    if focused && !recording {
        p.draw_focus_ring(visual, radius, pal.accent)?;
    }
    Ok(())
}

/// One row of the city dropdown (`index` of `count`), drawn into `row`.
pub fn paint_city_row(
    p: &Painter<'_>,
    theme: &Theme,
    row: Rect,
    city: &str,
    selected: bool,
    index: usize,
    count: usize,
) -> Result<()> {
    let pal = &theme.palette;
    p.fill_rect(row, pal.solid_layer())?;
    if selected {
        p.fill_rect(row, with_alpha(pal.ink, 0.11))?;
        p.fill_rounded_rect(Rect::new(row.x + 3.0, row.y + 7.0, 2.0, row.height - 14.0), 1.0, pal.accent)?;
    }
    p.draw_text(
        city,
        Rect::new(row.x + 12.0, row.y, row.width - 24.0, row.height),
        body(),
        pal.ink,
        TextOptions {
            valign: VertAlign::Center,
            ..TextOptions::single_line()
        },
    )?;
    let (l, r) = (row.x + 0.5, row.right() - 0.5);
    p.draw_line(Point::new(l, row.y), Point::new(l, row.bottom()), 1.0, pal.line)?;
    p.draw_line(Point::new(r, row.y), Point::new(r, row.bottom()), 1.0, pal.line)?;
    if index == 0 {
        p.draw_line(Point::new(row.x, row.y + 0.5), Point::new(row.right(), row.y + 0.5), 1.0, pal.line)?;
    }
    if index + 1 == count {
        let b = row.bottom() - 0.5;
        p.draw_line(Point::new(row.x, b), Point::new(row.right(), b), 1.0, pal.line)?;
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
/// Posted by the recording hook: `wparam` = virtual key (0 = cancel), `lparam` = modifier bits.
const WM_SHORTCUT: u32 = WM_APP + 0x5E;
const TEST_HOTKEY_ID: i32 = 0x5E70;
const SETTINGS_HOTKEY_IDS: [i32; 2] = [0x5E71, 0x5E72];
const CITY_LIST_ID: u16 = 99;
const EN_CHANGE: u32 = 0x0300;
const ODT_LISTBOX: u32 = 2;
const LB_ADDSTRING: u32 = 0x0180;
const LB_RESETCONTENT: u32 = 0x0184;
const LB_SETCURSEL: u32 = 0x0186;
const LB_GETCURSEL: u32 = 0x0188;
const LB_SETITEMHEIGHT: u32 = 0x01A0;
const LB_ITEMFROMPOINT: u32 = 0x01A9;
const LBS_LIST: u32 = 0x0001 | 0x0010 | 0x0040 | 0x0100; // NOTIFY, OWNERDRAWFIXED, HASSTRINGS, NOINTEGRALHEIGHT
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

struct ControlMotion {
    ctl: Ctl,
    target: bool,
    from: f32,
    started: Option<Instant>,
}

impl ControlMotion {
    fn position(&self, now: Instant) -> f32 {
        let target = u8::from(self.target) as f32;
        self.started.map_or(target, |started| {
            let elapsed = now.saturating_duration_since(started).as_secs_f32();
            let fraction = (elapsed / CONTROL_MOTION_DURATION.as_secs_f32()).min(1.0);
            let eased = 1.0 - (1.0 - fraction).powi(3);
            self.from + (target - self.from) * eased
        })
    }
}


fn page_fade_alpha(started: Option<Instant>, now: Instant) -> f32 {
    started.map_or(0.0, |start| {
        let elapsed = now.saturating_duration_since(start).as_secs_f32();
        let remaining = (1.0 - elapsed / CONTROL_MOTION_DURATION.as_secs_f32()).max(0.0);
        remaining * remaining * 0.75
    })
}
enum WallpaperTarget {
    Single(String),
    All,
}

enum WallpaperExit {
    Display(WallpaperTarget),
    Close,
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
    /// The shortcut pill waiting for a key combination.
    recording: Option<Ctl>,
    /// Live drag value for `Ctl::GlassClarity` while the mouse button is held.
    clarity_drag: Option<u8>,
    /// Live drag value for `Ctl::WallpaperVolume` while the mouse button is held.
    volume_drag: Option<u8>,
    /// Last non-zero wallpaper volume remembered when toggling `Ctl::WallpaperAudio`.
    last_wallpaper_volume: u8,
    city_list: HWND,
    city_matches: Vec<&'static str>,
    wallpaper: WallpaperDraft,
    wallpaper_status: String,
    wallpaper_prompt_open: bool,
    wallpaper_exit: Option<WallpaperExit>,
    wallpaper_display: String,
    all_wallpaper_displays: Option<Vec<(String, WallpaperConfig)>>,
    scroll: f32,
    sections: u8,
    windows_motion: bool,
    control_motion: Vec<ControlMotion>,
    page_fade_started: Option<Instant>,
}

impl Win {
    fn control_state(&self, ctl: Ctl, editing: bool) -> CtlState {
        if let Ctl::Section(section) = ctl {
            return CtlState { enabled: true, on: section.is_open(self.sections) };
        }
        if ctl == Ctl::WallpaperAudio {
            let vol = self.volume_drag.unwrap_or(self.cfg.wallpaper.video_volume.min(100) as u8);
            return CtlState { enabled: true, on: vol > 0 };
        }
        self.wallpaper.state(ctl, &self.cfg, editing, self.layout.page)
    }
}

struct WallpaperDraft {
    base: WallpaperConfig,
    next: WallpaperConfig,
    generation: u64,
    checking: bool,
    saving: bool,
    loader_started: Option<Instant>,
    video: VideoStatus,
    video_file: Option<crate::wallpaper::VideoFileStamp>,
    image: Option<std::sync::Arc<ImageData>>,
    mixed: bool,
}

impl WallpaperDraft {
    fn new(applied: &WallpaperConfig) -> Self {
        Self { base: applied.clone(), next: applied.clone(), generation: 0, checking: false,
            saving: false, loader_started: None, video: VideoStatus::Unselected, video_file: None, image: None, mixed: false }
    }

    fn has_edits(&self) -> bool { self.base != self.next }

    fn dirty(&self) -> bool { self.mixed || self.has_edits() }

    fn can_apply(&self) -> bool {
        self.dirty() && !self.saving && (self.next.mode != WallpaperMode::Video
            || (!self.checking && self.video == VideoStatus::Ready))
    }

    fn state(&self, ctl: Ctl, cfg: &MarginConfig, editing: bool, page: Page) -> CtlState {
        let mut visible_cfg = cfg.clone();
        visible_cfg.wallpaper = self.next.clone();
        let mut st = page_control_state(ctl, &visible_cfg, editing, page);
        match ctl {
            Ctl::WallpaperApply => st.enabled = self.can_apply(),
            Ctl::WallpaperDiscard => st.enabled = self.dirty() && !self.saving,
            Ctl::WallpaperRefresh => st.enabled = online_wallpaper(&self.base) && !self.dirty() && !self.saving,
            Ctl::WallpaperDisplay => st.enabled = !self.saving,
            Ctl::WallpaperMode(_) | Ctl::WallpaperPreset(_) | Ctl::WallpaperSource(_)
            | Ctl::WallpaperSection(_) | Ctl::WallpaperDaily | Ctl::WallpaperVideo => {
                st.enabled &= !self.saving;
            }
            _ => {}
        }
        st
    }
}

thread_local! {
    static WIN: RefCell<Option<Win>> = const { RefCell::new(None) };
    /// The keyboard hook while a shortcut is recorded, and the window it reports to.
    static HOOK: Cell<Option<(HHOOK, HWND)>> = const { Cell::new(None) };
    /// Modifier bits whose key-down the hook swallowed (so it swallows their key-up too).
    static HELD: Cell<u32> = const { Cell::new(0) };
    static SETTINGS_SHORTCUT: Cell<Option<(i32, u32, u32)>> = const { Cell::new(None) };
    static RECORDING_SHORTCUT: Cell<bool> = const { Cell::new(false) };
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

pub(crate) fn request_about() {
    if let Some(app) = APP.get() {
        let _ = app.run_on_main_thread(|| {
            open();
            on_click(Ctl::Page(Page::About));
        });
    }
}

pub(crate) fn notification_access_changed() {
    if let Some(Some(hwnd)) = with_win(|win| (win.layout.page == Page::Widgets).then_some(win.hwnd)) {
        unsafe { let _ = InvalidateRect(hwnd, None, BOOL(0)); }
    }
}

pub(crate) fn configure_shortcut(cfg: &MarginConfig) {
    if RECORDING_SHORTCUT.get() { return; }
    let Ok((mods, key)) = parse_hotkey(&cfg.general.settings_hotkey) else { return; };
    let previous = SETTINGS_SHORTCUT.get();
    if previous.is_some_and(|(_, m, k)| (m, k) == (mods, key)) { return; }
    let [first, second] = SETTINGS_HOTKEY_IDS;
    let id = if previous.is_some_and(|(old, _, _)| old == first) { second } else { first };
    let hwnd = crate::app::dispatcher_window();
    if hwnd.is_invalid() { return; }
    match unsafe { RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, key) } {
        Ok(()) => {
            SETTINGS_SHORTCUT.set(Some((id, mods, key)));
            if let Some((old, _, _)) = previous { let _ = unsafe { UnregisterHotKey(hwnd, old) }; }
            logger::info(format!("settings: shortcut {} registered", cfg.general.settings_hotkey));
            crate::tray::sync_with_config(cfg);
        }
        Err(error) => logger::warn(format!("settings: shortcut unavailable: {error}")),
    }
}

pub(crate) fn on_hotkey(id: i32, data: isize) -> bool {
    if !SETTINGS_HOTKEY_IDS.contains(&id) { return false; }
    if SETTINGS_SHORTCUT.get() == Some((id, data as u32 & 0xf, data as u32 >> 16)) {
        request_open();
    }
    true
}

pub(crate) fn menu_label() -> String {
    SETTINGS_SHORTCUT.get().and_then(|(_, mods, key)| format_hotkey(mods, key))
        .map_or_else(|| "Settings…".into(), |shortcut| format!("Settings…\t{shortcut}"))
}

fn with_win<R>(f: impl FnOnce(&mut Win) -> R) -> Option<R> {
    WIN.with(|w| w.try_borrow_mut().ok()?.as_mut().map(f))
}

/// Escapes literal ampersands for Win32 BUTTON window text so UIA/Narrator does not strip them
/// as mnemonic prefixes (buttons are `BS_OWNERDRAW` and paint directly from `label()`).
fn escape_button_ampersands(name: &str) -> String {
    name.replace('&', "&&")
}

fn button_window_text(name: &str) -> HSTRING {
    HSTRING::from(escape_button_ampersands(name))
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
    let result = if let Some(hwnd) = with_win(|w| w.hwnd) {
        show_settings(hwnd)
    } else {
        create(true)
    };
    if let Err(e) = result {
        logger::error(format!("settings: window failed: {e}"));
    }
}

fn show_settings(hwnd: HWND) -> Result<()> {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        // SetWindowPos makes an explicit Settings request visible even when the launcher supplied
        // SW_HIDE for the process's first top-level ShowWindow call.
        SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

fn create(visible: bool) -> Result<()> {
    let cfg = config::current_payload().config;
    let monitors = crate::monitor::enumerate_monitors();
    let foreground = crate::monitor::monitor_for_window(unsafe { GetForegroundWindow() });
    let mon = foreground.as_ref().or_else(|| monitors.iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first()));
    let wallpaper_display = mon.map_or_else(|| "DISPLAY1".into(), |monitor| monitor.name.clone());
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
    let ex = WS_EX_CONTROLPARENT;
    let mut frame = RECT::default();
    unsafe { let _ = AdjustWindowRectExForDpi(&mut frame, STYLE, false, ex, dpi); }
    let height = DpiScale::from_dpi(dpi).px_to_dip(work.bottom - work.top - frame.bottom + frame.top - 16)
        .clamp(MIN_HEIGHT, HEIGHT);
    let layout = layout_settings(Page::Appearance, width, height);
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
                recording: None,
                clarity_drag: None,
                volume_drag: None,
                last_wallpaper_volume: (cfg.wallpaper.video_volume.min(100) as u8).max(50),
                city_list: HWND::default(),
                city_matches: Vec::new(),
                wallpaper: WallpaperDraft::new(cfg.wallpaper_for(&wallpaper_display)),
                wallpaper_status: String::new(),
                wallpaper_prompt_open: false,
                wallpaper_exit: None,
                wallpaper_display,
                all_wallpaper_displays: None,
                scroll: 0.0,
                sections: 0,
                windows_motion: crate::ui::system_animations_enabled(),
                control_motion: Vec::new(),
                page_fade_started: None,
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
                    WS_CHILD | WS_TABSTOP | WS_CLIPSIBLINGS | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    0, 0, 1, 1, hwnd, id, hinst, None,
                )
            } else {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("BUTTON"),
                    &button_window_text(label(*ctl)),
                    WS_CHILD | WS_TABSTOP | WS_CLIPSIBLINGS | WINDOW_STYLE(BS_OWNERDRAW as u32),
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
        // The city dropdown: hidden until the city field has focus; siblings clip around it.
        if let Ok(list) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("LISTBOX"),
            w!("Cities"),
            WS_CHILD | WS_CLIPSIBLINGS | WINDOW_STYLE(LBS_LIST),
            0, 0, 1, 1, hwnd, HMENU(CITY_LIST_ID as usize as *mut c_void), hinst, None,
        ) {
            let _ = SetWindowSubclass(list, Some(city_list_proc), SUBCLASS_ID, 0);
            with_win(|w| w.city_list = list);
        }
        // The real DPI may differ from the monitor's guess (per-monitor awareness).
        let real = GetDpiForWindow(hwnd);
        if real != 0 && real != dpi {
            with_win(|w| w.dpi = real);
        }
        apply_theme(&theme);
        relayout();
        refresh_controls(false);
        if visible {
            show_settings(hwnd)?;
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
        stop_recording();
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
        commit_text(ctl, hwnd, false);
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
        if let Some(r) = layout.rect_of(ctl).filter(|r| fixed(ctl) || layout.body_fits(*r)) {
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
        w.layout = layout_with_sections(
            w.layout.page,
            scale.px_to_dip(client.right),
            scale.px_to_dip(client.bottom),
            &w.wallpaper.next,
            w.scroll,
            w.sections,
            w.cfg.widgets.mode,
        );
        w.scroll = w.scroll.min(w.layout.scroll_max);
    });
    relayout();
    unsafe {
        let _ = InvalidateRect(hwnd, None, BOOL(0));
    }
}

/// Updates animation targets before the native controls receive their new state.
fn sync_control_motion() {
    let editing = crate::edit_mode::is_active();
    let now = Instant::now();
    let Some((hwnd, active)) = with_win(|w| {
        let animate = w.cfg.settings.animations && w.windows_motion;
        if !animate { w.page_fade_started = None; }
        w.control_motion.retain(|motion| w.layout.rect_of(motion.ctl).is_some_and(|r| w.layout.body_fits(r)));
        for &(ctl, rect) in &w.layout.controls {
            if !(matches!(ctl, Ctl::Section(_)) || kind(ctl) == Kind::Toggle) || !w.layout.body_fits(rect) {
                continue;
            }
            let state = w.control_state(ctl, editing);
            if let Some(motion) = w.control_motion.iter_mut().find(|motion| motion.ctl == ctl) {
                if animate && state.enabled && motion.target != state.on {
                    motion.from = motion.position(now);
                    motion.started = Some(now);
                } else if !animate || !state.enabled {
                    motion.started = None;
                }
                motion.target = state.on;
            } else {
                w.control_motion.push(ControlMotion {
                    ctl, target: state.on, from: u8::from(state.on) as f32, started: None,
                });
            }
        }
        (w.hwnd, w.page_fade_started.is_some() || w.control_motion.iter().any(|motion| motion.started.is_some()))
    }) else { return; };
    unsafe {
        if active {
            if SetTimer(hwnd, CONTROL_MOTION_TIMER, CONTROL_MOTION_FRAME_MS, None) == 0 {
                with_win(|w| {
                    w.page_fade_started = None;
                    w.control_motion.iter_mut().for_each(|motion| motion.started = None);
                });
            }
        } else {
            let _ = KillTimer(hwnd, CONTROL_MOTION_TIMER);
        }
    }
}

fn tick_control_motion(hwnd: HWND) {
    let now = Instant::now();
    let Some((dirty, content, active)) = with_win(|w| {
        let mut dirty = Vec::new();
        let content = w.page_fade_started.map(|start| {
            if page_fade_alpha(Some(start), now) == 0.0 { w.page_fade_started = None; }
            for &(ctl, child) in &w.children {
                if !matches!(ctl, Ctl::Page(_)) && kind(ctl) != Kind::Text
                    && w.layout.rect_of(ctl).is_some_and(|r| fixed(ctl) || w.layout.body_fits(r))
                {
                    dirty.push(child);
                }
            }
            px(w.dpi, Rect::new(SIDEBAR_W, 0.0, w.layout.size.width - SIDEBAR_W, w.layout.size.height))
        });
        for motion in &mut w.control_motion {
            let Some(started) = motion.started else { continue; };
            if let Some((_, child)) = w.children.iter().find(|(ctl, _)| *ctl == motion.ctl) {
                dirty.push(*child);
            }
            if now.saturating_duration_since(started) >= CONTROL_MOTION_DURATION {
                motion.started = None;
            }
        }
        (dirty, content, w.page_fade_started.is_some() || w.control_motion.iter().any(|motion| motion.started.is_some()))
    }) else { return; };
    unsafe {
        if !active { let _ = KillTimer(hwnd, CONTROL_MOTION_TIMER); }
        if let Some(content) = content { let _ = InvalidateRect(hwnd, Some(&content), BOOL(0)); }
        for child in dirty { let _ = InvalidateRect(child, None, BOOL(0)); }
    }
}

/// Re-reads state into every control: enabled, accessible name, field text, repaint.
fn refresh_controls(reload_fields: bool) {
    sync_control_motion();
    let editing = crate::edit_mode::is_active();
    let Some((hwnd, cfg, children, focused, recording, display, windows_motion)) = with_win(|w| {
        (
            w.hwnd,
            w.cfg.clone(),
            w.children.iter().map(|&(ctl, hwnd)| {
                (ctl, hwnd, w.control_state(ctl, editing))
            }).collect::<Vec<_>>(),
            w.focused_field,
            w.recording,
            if w.all_wallpaper_displays.is_some() { "All displays".into() } else { w.wallpaper_display.clone() },
            w.windows_motion,
        )
    }) else {
        return;
    };
    for (ctl, c, st) in children {
        unsafe {
            if kind(ctl) == Kind::Slider {
                let name = if ctl == Ctl::WallpaperVolume {
                    format!(
                        "Volume, {}. Use Left and Right arrows to adjust",
                        wallpaper_volume_label(cfg.wallpaper.video_volume.min(100) as u8)
                    )
                } else {
                    format!(
                        "Glass clarity, {}. Use Left and Right arrows to adjust",
                        clarity_label(cfg.appearance.glass_clarity)
                    )
                };
                let _ = SetWindowTextW(c, &button_window_text(&name));
                let _ = EnableWindow(c, st.enabled);
                let _ = InvalidateRect(c, None, BOOL(0));
            } else if kind(ctl) == Kind::Shortcut {
                let name = shortcut_name(ctl, &text_value(ctl, &cfg), recording == Some(ctl));
                let _ = SetWindowTextW(c, &button_window_text(&name));
                let _ = InvalidateRect(c, None, BOOL(0));
            } else if kind(ctl) == Kind::Text {
                if reload_fields && focused != Some(ctl) {
                    let _ = SetWindowTextW(c, &HSTRING::from(text_value(ctl, &cfg)));
                }
            } else {
                let name = if ctl == Ctl::WallpaperDisplay {
                    format!("Wallpaper display, {}", display_label(&display))
                } else if ctl == Ctl::DashboardDisplay {
                    format!("Dashboard display, {}", dashboard_display_label(&cfg))
                } else if ctl == Ctl::EditWidgets && cfg.widgets.mode != DesktopMode::Dashboard {
                    "Edit Dashboard is available in Dashboard mode".into()
                } else if ctl == Ctl::SettingsAnimations && !windows_motion {
                    format!("{}. {WINDOWS_MOTION_OFF}", accessible_name(ctl, st))
                } else { accessible_name(ctl, st) };
                let _ = SetWindowTextW(c, &button_window_text(&name));
                let _ = EnableWindow(c, st.enabled);
                let _ = InvalidateRect(c, None, BOOL(0));
            }
        }
    }
    sync_wallpaper_loader_timer(hwnd);
    unsafe {
        let _ = InvalidateRect(hwnd, None, BOOL(0));
    }
}

/// Runs the 30 fps loader timer only while Settings is on Wallpaper and checking/applying
/// with Windows animations enabled (zero idle cost).
fn sync_wallpaper_loader_timer(hwnd: HWND) {
    let action = with_win(|w| {
        let want = w.layout.page == Page::Wallpaper && (w.wallpaper.checking || w.wallpaper.saving)
            && w.cfg.settings.animations && w.windows_motion;
        match (want, w.wallpaper.loader_started.is_some()) {
            (true, false) => {
                w.wallpaper.loader_started = Some(Instant::now());
                Some(true)
            }
            (false, true) => {
                w.wallpaper.loader_started = None;
                Some(false)
            }
            _ => None,
        }
    }).flatten();
    unsafe {
        match action {
            Some(true) => { let _ = SetTimer(hwnd, WALLPAPER_LOADER_TIMER, WALLPAPER_LOADER_MS, None); }
            Some(false) => { let _ = KillTimer(hwnd, WALLPAPER_LOADER_TIMER); }
            None => {}
        }
    }
}

/// Hot-reloaded config: refresh the window when it is open (main thread).
pub fn apply_config(payload: &ConfigPayload) {
    configure_shortcut(&payload.config);
    let Some((hwnd, old_theme, refresh_preview, relayout_desktop)) = with_win(|w| {
        let t = settings_theme(&w.cfg);
        let applied = payload.config.wallpaper_for(&w.wallpaper_display);
        let changed = w.cfg.wallpaper_for(&w.wallpaper_display) != applied;
        let reset = changed && !w.wallpaper.dirty() && !w.wallpaper.saving;
        let mode_changed = w.layout.page == Page::Widgets && w.cfg.widgets.mode != payload.config.widgets.mode;
        if reset { w.wallpaper = WallpaperDraft::new(applied); }
        w.cfg = payload.config.clone();
        (w.hwnd, t, reset && w.layout.page == Page::Wallpaper, mode_changed)
    }) else {
        return;
    };
    let theme = settings_theme(&payload.config);
    if theme != old_theme {
        apply_theme(&theme);
    }
    if relayout_desktop {
        resize_layout(hwnd);
    }
    refresh_controls(true);
    if refresh_preview { update_wallpaper_page(); }
    weather_changed();
}

const FALLBACK_NOTE: &str = "Location unavailable:";

/// Weather changed (main thread): note on the status line when Auto fell back to the region's
/// main city.
pub fn weather_changed() {
    let Some((auto, status)) = with_win(|w| (w.cfg.weather.auto_location, w.status.clone())) else {
        return;
    };
    if !status.is_empty() && !status.starts_with(FALLBACK_NOTE) {
        return;
    }
    let note = crate::weather::fallback_city().filter(|_| auto).map(|city| {
        format!("{FALLBACK_NOTE} Weather uses {city}, the main city of your Windows region.")
    });
    let note = note.unwrap_or_default();
    if note != status {
        set_status(note);
    }
}

fn suspend_hotkeys(suspended: bool) {
    crate::edit_mode::suspend_hotkey(suspended);
    crate::launcher::suspend_hotkey(suspended);
    crate::overlay::suspend_hotkey(suspended);
    crate::island::suspend_number_hotkeys(suspended);
    crate::dock_actions::suspend_numbers(suspended);
    RECORDING_SHORTCUT.set(suspended);
    if suspended {
        if let Some((id, _, _)) = SETTINGS_SHORTCUT.take() {
            let _ = unsafe { UnregisterHotKey(crate::app::dispatcher_window(), id) };
        }
    } else {
        configure_shortcut(&config::current_payload().config);
    }
}

/// Starts recording a shortcut: the Settings hotkeys are released and a keyboard hook (only
/// while recording) reports the next key combination.
fn start_recording(ctl: Ctl) {
    stop_recording();
    let Some(hwnd) = with_win(|w| {
        w.recording = Some(ctl);
        w.hwnd
    }) else {
        return;
    };
    suspend_hotkeys(true);
    HELD.set(0);
    let hinst = unsafe { GetModuleHandleW(None) }.map(|h| HINSTANCE(h.0)).unwrap_or_default();
    match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(record_hook), hinst, 0) } {
        Ok(hook) => HOOK.set(Some((hook, hwnd))),
        Err(e) => {
            logger::warn(format!("settings: shortcut recording unavailable: {e}"));
            with_win(|w| w.recording = None);
            suspend_hotkeys(false);
            set_status("Could not record a shortcut.".to_string());
            return;
        }
    }
    set_status(STATUS_IDLE.to_string());
    refresh_controls(false);
}

/// Ends recording (every exit path) and takes the hotkeys back.
fn stop_recording() {
    if let Some((hook, _)) = HOOK.take() {
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
    }
    if with_win(|w| w.recording.take()).flatten().is_some() {
        suspend_hotkeys(false);
        refresh_controls(false);
    }
}

fn modifier_bit(vk: u32) -> u32 {
    match vk {
        0x12 | 0xA4 | 0xA5 => 0x1, // Alt
        0x11 | 0xA2 | 0xA3 => 0x2, // Ctrl
        0x10 | 0xA0 | 0xA1 => 0x4, // Shift
        0x5B | 0x5C => 0x8,        // Win
        _ => 0,
    }
}

/// Swallows every key while recording so the combination reaches no other app.
unsafe extern "system" fn record_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let (Some((_, hwnd)), Some(info), true) = (
        HOOK.get(),
        (lparam.0 as *const KBDLLHOOKSTRUCT).as_ref(),
        code >= 0,
    ) else {
        return CallNextHookEx(None, code, wparam, lparam);
    };
    if GetForegroundWindow() != hwnd {
        let _ = PostMessageW(hwnd, WM_SHORTCUT, WPARAM(0), LPARAM(0));
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
    let bit = modifier_bit(info.vkCode);
    let held = HELD.get();
    if bit != 0 {
        if down {
            HELD.set(held | bit);
        } else if held & bit != 0 {
            HELD.set(held & !bit);
        } else {
            return CallNextHookEx(None, code, wparam, lparam);
        }
    } else if down {
        let _ = PostMessageW(hwnd, WM_SHORTCUT, WPARAM(info.vkCode as usize), LPARAM(held as isize));
    }
    LRESULT(1)
}

/// A key combination arrived while recording.
fn on_shortcut_key(vk: u32, mods: u32) {
    let Some((ctl, cfg, hwnd)) = with_win(|w| Some((w.recording?, w.cfg.clone(), w.hwnd))).flatten()
    else {
        return;
    };
    if vk == 0 || (vk == VK_ESCAPE.0 as u32 && mods == 0) {
        stop_recording();
        return;
    }
    let Some(spec) = format_hotkey(mods, vk) else {
        set_status(SHORTCUT_HINT.to_string());
        return;
    };
    match shortcut_edit(ctl, mods, vk, &cfg) {
        Ok(None) => {
            stop_recording();
            set_status(STATUS_IDLE.to_string());
        }
        Ok(Some(edit)) => {
            // Margin's own hotkeys are released now, so a failure means another app owns it.
            let free = unsafe {
                RegisterHotKey(hwnd, TEST_HOTKEY_ID, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, vk)
            }
            .is_ok();
            if free {
                unsafe {
                    let _ = UnregisterHotKey(hwnd, TEST_HOTKEY_ID);
                }
            }
            stop_recording();
            if free {
                write(edit);
            } else {
                set_status(format!(
                    "{spec} is used by another app. Kept {}.",
                    text_value(ctl, &cfg)
                ));
            }
        }
        Err(msg) => {
            stop_recording();
            set_status(msg);
        }
    }
}

fn city_field() -> Option<(HWND, HWND, u32, Rect)> {
    with_win(|w| {
        let edit = w.children.iter().find(|(c, _)| *c == Ctl::City)?.1;
        Some((edit, w.city_list, w.dpi, w.layout.rect_of(Ctl::City)?))
    })
    .flatten()
}

/// Shows the dropdown with the cities matching `query` (hidden when none match).
fn show_city_list(query: &str) {
    let matches = city_matches(query);
    let Some((_, list, dpi, field)) = city_field() else {
        return;
    };
    if list.is_invalid() {
        return;
    }
    with_win(|w| w.city_matches = matches.clone());
    unsafe {
        SendMessageW(list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
        if matches.is_empty() {
            let _ = ShowWindow(list, SW_HIDE);
            return;
        }
        for city in &matches {
            let text = HSTRING::from(*city);
            SendMessageW(list, LB_ADDSTRING, WPARAM(0), LPARAM(text.as_ptr() as isize));
        }
        let row_px = (CITY_ROW_H * DpiScale::from_dpi(dpi).factor()).round() as isize;
        SendMessageW(list, LB_SETITEMHEIGHT, WPARAM(0), LPARAM(row_px));
        let rc = px(dpi, city_list_rect(field, matches.len()));
        let _ = SetWindowPos(
            list,
            HWND_TOP,
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

fn hide_city_list() {
    if let Some((_, list, _, _)) = city_field() {
        unsafe {
            let _ = ShowWindow(list, SW_HIDE);
        }
    }
}

fn city_list_open() -> bool {
    city_field().is_some_and(|(_, list, _, _)| unsafe { IsWindowVisible(list).as_bool() })
}

/// A city was chosen from the list: shown, saved at once, and Auto turned off.
fn pick_city(index: usize) {
    let Some(city) = with_win(|w| w.city_matches.get(index).copied()).flatten() else {
        return;
    };
    let Some((edit_hwnd, _, _, _)) = city_field() else {
        return;
    };
    unsafe {
        let _ = SetWindowTextW(edit_hwnd, &HSTRING::from(city));
        SendMessageW(edit_hwnd, EM_SETSEL, WPARAM(usize::MAX), LPARAM(-1));
    }
    hide_city_list();
    commit_text(Ctl::City, edit_hwnd, true);
}

/// Edit Widgets mode turned on or off: the button shows it.
pub fn edit_mode_changed() {
    refresh_controls(false);
}

fn set_status(text: String) {
    if let Some(hwnd) = with_win(|w| {
        if w.layout.page == Page::Wallpaper { w.wallpaper_status = text; } else { w.status = text; }
        w.hwnd
    }) {
        unsafe {
            let _ = InvalidateRect(hwnd, None, BOOL(0));
        }
    }
}

fn set_wallpaper_status(text: String) {
    if let Some(hwnd) = with_win(|w| { w.wallpaper_status = text; w.hwnd }) {
        unsafe { let _ = InvalidateRect(hwnd, None, BOOL(0)); }
    }
}

fn write(edit: ConfigEdit) -> bool {
    let value = toml_edit::Value::from(edit.value);
    match config::update_config_key(&edit.section, edit.key, value) {
        Ok(()) => {
            set_status(STATUS_IDLE.to_string());
            true
        }
        Err(e) => {
            // Never log or show the city itself: update errors carry key names only.
            logger::warn(format!("settings: could not save {}.{}: {e}", edit.section, edit.key));
            set_status("Not saved: config.toml has an error or could not be written.".to_string());
            false
        }
    }
}

fn on_click(ctl: Ctl) {
    if let Ctl::Section(section) = ctl {
        if let Some((hwnd, opened)) = with_win(|w| {
            w.sections ^= 1 << section as u8;
            (w.hwnd, section.is_open(w.sections))
        }) {
            sync_control_motion();
            resize_layout(hwnd);
            if opened {
                let extra = with_win(|w| w.layout.rect_of(ctl)
                    .map_or(0.0, |rect| (rect.bottom() + ROW_STEP - w.layout.body_bottom()).max(0.0)))
                    .unwrap_or_default();
                if extra > 0.0 { scroll_body(extra); }
            }
            refresh_controls(false);
        }
        return;
    }
    if let Ctl::Page(page) = ctl {
        if let Some((hwnd, button, needs_preview)) = with_win(|w| {
            if w.layout.page == page { return None; }
            w.scroll = 0.0;
            w.status.clear();
            w.layout.page = page;
            w.page_fade_started = (w.cfg.settings.animations && w.windows_motion).then(Instant::now);
            Some((
                w.hwnd,
                w.children.iter().find(|(c, _)| *c == ctl).map(|(_, h)| *h),
                page == Page::Wallpaper && w.wallpaper.generation == 0,
            ))
        }).flatten() {
            if let Some(button) = button.filter(|_| unsafe { IsWindowVisible(hwnd).as_bool() }) {
                unsafe {
                    let _ = SetFocus(button);
                }
            }
            resize_layout(hwnd);
            refresh_controls(false);
            if needs_preview { update_wallpaper_page(); }
            if page == Page::Shortcuts {
                let expected = with_win(|w| w.cfg.general.settings_hotkey.clone());
                let active = SETTINGS_SHORTCUT.get().map(|(_, mods, key)| (mods, key));
                if expected.as_deref().and_then(|key| parse_hotkey(key).ok()) != active {
                    set_status("The requested Open Settings shortcut is unavailable. Choose another combination.".into());
                }
            }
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
    match ctl {
        Ctl::OpenConfig => { crate::tray::open_with_shell(&config::config_dir()); return; }
        Ctl::OpenLogs => { crate::tray::open_with_shell(&logger::logs_dir()); return; }
        Ctl::OpenUserCss => {
            let path = config::config_dir().join("user.css");
            if !path.exists() && std::fs::OpenOptions::new().write(true).create_new(true).open(&path).is_err() && !path.exists() {
                set_status("Could not create user.css.".into());
            } else { crate::tray::open_with_shell(&path); }
            return;
        }
        Ctl::ReloadConfig => { config::reload_now(); set_status("Config reload requested.".into()); return; }
        Ctl::NotificationAccess => { crate::ui::panels::notifications::open_windows_settings(); return; }
        _ => {}
    }
    if ctl == Ctl::WallpaperVideo {
        pick_wallpaper_video();
        return;
    }
    if ctl == Ctl::WallpaperAudio {
        toggle_wallpaper_audio();
        return;
    }
    if ctl == Ctl::DashboardDisplay {
        choose_dashboard_display();
        return;
    }
    if ctl == Ctl::WallpaperDisplay {
        choose_wallpaper_display(ctl);
        return;
    }
    if ctl == Ctl::WallpaperWindowsSettings {
        if !crate::launcher::open_uri("ms-settings:personalization-background") {
            set_status("Could not open Windows Background settings.".into());
        }
        return;
    }
    if ctl == Ctl::DockImportPins {
        crate::dock::import_taskbar_pins();
        return;
    }
    if ctl == Ctl::WallpaperRefresh {
        set_status("Refreshing wallpaper…".into());
        if let Some(displays) = with_win(|w| w.all_wallpaper_displays.clone()
            .unwrap_or_else(|| vec![(w.wallpaper_display.clone(), w.wallpaper.base.clone())])) {
            for (display, config) in displays { crate::wallpaper::feeds::request(&display, &config, true); }
        }
        return;
    }
    if ctl == Ctl::WallpaperApply {
        apply_wallpaper(None);
        return;
    }
    if ctl == Ctl::WallpaperDiscard {
        if with_win(|w| w.wallpaper.saving) != Some(false) { return; }
        with_win(|w| {
            w.wallpaper = WallpaperDraft::new(w.cfg.wallpaper_for(&w.wallpaper_display));
            if let Some(displays) = &mut w.all_wallpaper_displays {
                for (display, wallpaper) in displays.iter_mut() {
                    wallpaper.clone_from(w.cfg.wallpaper_for(display));
                }
                w.wallpaper.mixed = displays.iter().any(|(_, wallpaper)| *wallpaper != w.wallpaper.base);
            }
        });
        set_status(String::new());
        update_wallpaper_page();
        return;
    }
    if with_win(|w| {
        if w.wallpaper.saving { return false; }
        let next = &mut w.wallpaper.next;
        match ctl {
            Ctl::WallpaperMode(mode) => { next.mode = mode; w.scroll = 0.0; }
            Ctl::WallpaperPreset(preset) => next.shader_preset = preset,
            Ctl::WallpaperSource(source) => next.source = source,
            Ctl::WallpaperSection(section) => next.section = section,
            Ctl::WallpaperDaily => next.daily = !next.daily,
            _ => return false,
        }
        true
    }).unwrap_or(false) {
        set_status(String::new());
        update_wallpaper_page();
        return;
    }
    if kind(ctl) == Kind::Shortcut {
        if with_win(|w| w.recording == Some(ctl)).unwrap_or(false) {
            stop_recording();
        } else {
            start_recording(ctl);
        }
        return;
    }
    let Some(cfg) = with_win(|w| w.cfg.clone()) else {
        return;
    };
    if let Some(edit) = click_edit(ctl, &cfg) {
        write(edit);
    }
}

fn dashboard_display_label(cfg: &MarginConfig) -> String {
    match &cfg.widgets.dashboard.placement {
        Some(p) if !p.position.monitor.is_empty() => display_label(&p.position.monitor),
        _ => "Primary display".to_owned(),
    }
}

/// Computes the saved Dashboard placement when switching displays in Settings → Desktop:
/// preserves the current DIP width/height (default 640×400) and clamps `(x, y)` inside the
/// target display's usable work area.
pub(crate) fn dashboard_placement_for_display(
    saved: Option<&DashboardPlacement>,
    target: &crate::monitor::MonitorInfo,
) -> DashboardPlacement {
    let area = crate::widgets::effective_work_area(target);
    let clear = crate::dock::clear_of_dock(area, &target.name);
    let dpi = DpiScale::from_dpi(target.dpi);
    let avail_w = dpi.px_to_dip((clear.right - clear.left).max(1));
    let avail_h = dpi.px_to_dip((clear.bottom - clear.top).max(1));
    let width = saved.map_or(crate::ui::dashboard::PREFERRED_SIZE.width as u32, |p| p.width);
    let height = saved.map_or(crate::ui::dashboard::PREFERRED_SIZE.height as u32, |p| p.height);
    let eff_w = (width as f32).min(avail_w.max(1.0));
    let eff_h = (height as f32).min(avail_h.max(1.0));
    let (raw_x, raw_y) = saved.map_or((16, 16), |p| (p.position.x, p.position.y));
    let left = (area.left + dpi.dip_to_px(raw_x as f32)).clamp(
        clear.left,
        (clear.right - dpi.dip_to_px(eff_w)).max(clear.left),
    );
    let top = (area.top + dpi.dip_to_px(raw_y as f32)).clamp(
        clear.top,
        (clear.bottom - dpi.dip_to_px(eff_h)).max(clear.top),
    );
    DashboardPlacement {
        position: WidgetPosition {
            monitor: target.name.clone(),
            x: dpi.px_to_dip(left - area.left).round() as i32,
            y: dpi.px_to_dip(top - area.top).round() as i32,
        },
        width,
        height,
    }
}

fn choose_dashboard_display() {
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetWindowRect, TrackPopupMenuEx, MF_CHECKED,
        MF_STRING, TPM_NONOTIFY, TPM_RETURNCMD,
    };
    let Some(Some((owner, button, saved))) = with_win(|w| {
        let button = w.children.iter().find(|(child, _)| *child == Ctl::DashboardDisplay)?.1;
        Some((w.hwnd, button, w.cfg.widgets.dashboard.placement.clone()))
    }) else {
        return;
    };
    let monitors = crate::monitor::enumerate_monitors();
    if monitors.is_empty() {
        return;
    }
    let current_mon = saved
        .as_ref()
        .map(|p| p.position.monitor.as_str())
        .or_else(|| monitors.iter().find(|m| m.is_primary).map(|m| m.name.as_str()))
        .unwrap_or("");
    let chosen = unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(button, &mut rect).is_err() {
            return;
        }
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        for (index, monitor) in monitors.iter().enumerate() {
            let primary = if monitor.is_primary { " · Primary" } else { "" };
            let label = HSTRING::from(format!(
                "{} · {}×{}{}",
                display_label(&monitor.name),
                monitor.bounds.right - monitor.bounds.left,
                monitor.bounds.bottom - monitor.bounds.top,
                primary
            ));
            let checked = if current_mon == monitor.name {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu, checked, index + 1, PCWSTR(label.as_ptr()));
        }
        let id = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_NONOTIFY).0,
            rect.left,
            rect.bottom,
            owner,
            None,
        )
        .0 as usize;
        let _ = DestroyMenu(menu);
        id
    };
    if let Some(target) = chosen.checked_sub(1).and_then(|i| monitors.get(i)) {
        let placement = dashboard_placement_for_display(saved.as_ref(), target);
        if let Err(err) = config::save_dashboard_placement(&placement) {
            set_status(format!("Could not save Dashboard display: {err}"));
        } else {
            set_status(String::new());
        }
    }
}

fn choose_wallpaper_display(ctl: Ctl) {
    use windows::Win32::UI::WindowsAndMessaging::{AppendMenuW, CreatePopupMenu, DestroyMenu, GetWindowRect,
        TrackPopupMenuEx, MF_CHECKED, MF_STRING, TPM_NONOTIFY, TPM_RETURNCMD};
    let Some(Some((owner, button, selected, all))) = with_win(|w| {
        let button = w.children.iter().find(|(child, _)| *child == ctl)?.1;
        Some((w.hwnd, button, w.wallpaper_display.clone(), w.all_wallpaper_displays.is_some()))
    }) else { return; };
    let monitors = crate::monitor::enumerate_monitors();
    if monitors.is_empty() { return; }
    let chosen = unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(button, &mut rect).is_err() { return; }
        let Ok(menu) = CreatePopupMenu() else { return; };
        for (index, monitor) in monitors.iter().enumerate() {
            let primary = if monitor.is_primary { " · Primary" } else { "" };
            let label = HSTRING::from(format!("{} · {}×{}{}", display_label(&monitor.name),
                monitor.bounds.right - monitor.bounds.left, monitor.bounds.bottom - monitor.bounds.top, primary));
            let checked = if !all && selected == monitor.name { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, checked, index + 1, PCWSTR(label.as_ptr()));
        }
        let all_flag = if all { MF_STRING | MF_CHECKED } else { MF_STRING };
        if monitors.len() > 1 {
            let _ = AppendMenuW(menu, all_flag, monitors.len() + 1, w!("All displays"));
        }
        let result = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_NONOTIFY).0, rect.left, rect.bottom, owner, None).0;
        let _ = DestroyMenu(menu);
        result as usize
    };
    if monitors.len() > 1 && chosen == monitors.len() + 1 {
        if !all { resolve_wallpaper_exit(WallpaperExit::Display(WallpaperTarget::All)); }
    } else if let Some(monitor) = chosen.checked_sub(1).and_then(|index| monitors.get(index)) {
        if all || monitor.name != selected {
            resolve_wallpaper_exit(WallpaperExit::Display(WallpaperTarget::Single(monitor.name.clone())));
        }
    }
}

/// One native prompt serves both actions that can abandon the draft.
fn resolve_wallpaper_exit(action: WallpaperExit) {
    let Some((owner, changed, busy)) = with_win(|w| {
        (w.hwnd, w.wallpaper.has_edits(), w.wallpaper.saving || w.wallpaper_prompt_open)
    }) else { return; };
    if busy { return; }
    if !changed {
        finish_wallpaper_exit(action);
        return;
    }

    use windows::Win32::UI::Controls::{
        TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDCBF_CANCEL_BUTTON,
        TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::IDCANCEL;
    const APPLY_DRAFT: i32 = 100;
    const DISCARD_DRAFT: i32 = 101;
    let buttons = [
        TASKDIALOG_BUTTON { nButtonID: APPLY_DRAFT, pszButtonText: w!("Apply") },
        TASKDIALOG_BUTTON { nButtonID: DISCARD_DRAFT, pszButtonText: w!("Discard") },
    ];
    let dialog = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: w!("Margin Settings"),
        pszMainInstruction: w!("Apply wallpaper changes?"),
        pszContent: w!("Apply the changes to the current display selection, or discard them to continue."),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: IDCANCEL.0,
        ..Default::default()
    };
    with_win(|w| w.wallpaper_prompt_open = true);
    let mut selected = IDCANCEL.0;
    let result = unsafe { TaskDialogIndirect(&dialog, Some(&mut selected), None, None) };
    if with_win(|w| { w.wallpaper_prompt_open = false; w.hwnd == owner }) != Some(true) {
        return;
    }
    match (result, selected) {
        (Ok(()), APPLY_DRAFT) => apply_wallpaper(Some(action)),
        (Ok(()), DISCARD_DRAFT) => finish_wallpaper_exit(action),
        (Err(error), _) => {
            logger::warn(format!("settings wallpaper confirmation: {error}"));
            on_click(Ctl::Page(Page::Wallpaper));
            set_wallpaper_status("Could not open confirmation. Apply or discard the wallpaper changes here.".into());
        }
        _ => {}
    }
}

fn finish_wallpaper_exit(action: WallpaperExit) {
    match action {
        WallpaperExit::Close => {
            commit_focused_field();
            if let Some(hwnd) = with_win(|w| w.hwnd) {
                unsafe { let _ = DestroyWindow(hwnd); }
            }
        }
        WallpaperExit::Display(target) => {
            let monitors = crate::monitor::enumerate_monitors();
            let Some(hwnd) = with_win(|w| {
                let all = matches!(target, WallpaperTarget::All);
                let display = match target {
                    WallpaperTarget::Single(ref name) => {
                        if !monitors.iter().any(|monitor| monitor.name == *name) { return None; }
                        name.clone()
                    }
                    WallpaperTarget::All => monitors.iter().find(|monitor| monitor.name == w.wallpaper_display)
                        .or_else(|| monitors.first())?.name.clone(),
                };
                w.wallpaper_display = display;
                w.wallpaper = WallpaperDraft::new(w.cfg.wallpaper_for(&w.wallpaper_display));
                w.all_wallpaper_displays = all.then(|| monitors.iter().map(|monitor| {
                    (monitor.name.clone(), w.cfg.wallpaper_for(&monitor.name).clone())
                }).collect());
                w.wallpaper.mixed = w.all_wallpaper_displays.as_ref().is_some_and(|displays| {
                    displays.iter().any(|(_, wallpaper)| *wallpaper != w.wallpaper.base)
                });
                w.wallpaper_status.clear();
                w.scroll = 0.0;
                Some(w.hwnd)
            }).flatten() else {
                set_wallpaper_status("That display is no longer connected.".into());
                return;
            };
            if with_win(|w| w.layout.page == Page::Wallpaper) == Some(true) {
                update_wallpaper_page();
            } else {
                resize_layout(hwnd);
            }
        }
    }
}

fn pick_wallpaper_video() {
    use windows::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, GetOpenFileNameW, OPENFILENAMEW, OFN_EXPLORER, OFN_FILEMUSTEXIST,
        OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
    };
    let Some((hwnd, saved)) = with_win(|w| {
        (!w.wallpaper.saving).then(|| (w.hwnd, w.wallpaper.next.video_path.clone()))
    }).flatten() else {
        return;
    };
    let mut file = vec![0u16; 32_768];
    for (slot, ch) in file.iter_mut().take(32_767).zip(saved.encode_utf16()) {
        *slot = ch;
    }
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: w!("Video files\0*.mp4;*.webm\0MP4\0*.mp4\0WebM\0*.webm\0"),
        lpstrFile: windows::core::PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrTitle: w!("Choose a wallpaper video"),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dialog).as_bool() } {
        if unsafe { CommDlgExtendedError().0 } != 0 {
            set_status("Could not open the video picker.".into());
        }
        return;
    }
    let len = file.iter().position(|&ch| ch == 0).unwrap_or(file.len());
    let Ok(path) = String::from_utf16(&file[..len]) else {
        set_status("The selected video path contains unsupported text.".into());
        return;
    };
    if !config::wallpaper_video_extension(std::path::Path::new(&path)) {
        set_status("Choose an MP4 or WebM file.".into());
        return;
    }
    with_win(|w| w.wallpaper.next.video_path = path);
    set_status(String::new());
    update_wallpaper_page();
}

fn next_wallpaper_request() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn update_wallpaper_page() {
    let Some((hwnd, token, next, display)) = with_win(|w| {
        w.wallpaper.generation = next_wallpaper_request();
        w.wallpaper.image = None;
        w.wallpaper.video = VideoStatus::Unselected;
        w.wallpaper.video_file = None;
        w.wallpaper.checking = true;
        (w.hwnd, w.wallpaper.generation, w.wallpaper.next.clone(), w.wallpaper_display.clone())
    }) else { return; };
    resize_layout(hwnd);
    refresh_controls(false);
    let result = std::thread::Builder::new().name("margin-wallpaper-preview".into()).spawn(move || {
        let before = crate::wallpaper::video_file_stamp(&next);
        let (mut status, mut image) = crate::wallpaper::settings_preview(&display, &next);
        let verified = if status == VideoStatus::Ready && before.is_some()
            && before == crate::wallpaper::video_file_stamp(&next) {
            before
        } else {
            if status == VideoStatus::Ready { status = VideoStatus::Missing; image = None; }
            None
        };
        let _ = AppHandle.run_on_main_thread(move || finish_wallpaper_preview(token, status, image, verified));
    });
    if result.is_err() { finish_wallpaper_preview(token, VideoStatus::Undecodable, None, None); }
}

fn finish_wallpaper_preview(token: u64, status: VideoStatus, image: Option<ImageData>, verified: Option<crate::wallpaper::VideoFileStamp>) {
    let active = with_win(|w| {
        if w.wallpaper.generation != token { return false; }
        w.wallpaper.checking = false;
        w.wallpaper.video = status;
        w.wallpaper.video_file = verified;
        w.wallpaper.image = image.map(std::sync::Arc::new);
        true
    });
    if active == Some(true) { refresh_controls(false); }
}

fn apply_wallpaper(after: Option<WallpaperExit>) {
    let navigate_to_wallpaper = after.is_some();
    let Some(Some((token, targets, next, verified))) = with_win(|w| {
        if !w.wallpaper.can_apply() { return None; }
        w.wallpaper_exit = after;
        w.wallpaper.saving = true;
        let targets = w.all_wallpaper_displays.clone()
            .unwrap_or_else(|| vec![(w.wallpaper_display.clone(), w.wallpaper.base.clone())]);
        Some((w.wallpaper.generation, targets, w.wallpaper.next.clone(), w.wallpaper.video_file))
    }) else {
        if navigate_to_wallpaper {
            set_wallpaper_status("Wallpaper is not ready to apply yet.".into());
            on_click(Ctl::Page(Page::Wallpaper));
        }
        return;
    };
    refresh_controls(false);
    let spawned = std::thread::Builder::new().name("margin-wallpaper-apply".into()).spawn(move || {
        let result = if next.mode == WallpaperMode::Video {
            match crate::wallpaper::video_file_stamp(&next) {
                Some(current) if Some(current) == verified => Ok(()),
                None => Err("Video file not found. Choose the file again.".into()),
                Some(_) => Err("The video changed after preview. Check the new preview and apply again.".into()),
            }
        } else {
            targets.iter().try_for_each(|(display, _)| crate::wallpaper::feeds::prepare(display, &next))
                .map_err(|_| "Could not download this wallpaper. The desktop wallpaper was kept.".to_owned())
        }.and_then(|()| config::save_wallpaper(&targets, &next));
        let _ = AppHandle.run_on_main_thread(move || wallpaper_applied(token, result.map(|()| (targets, next))));
    });
    if spawned.is_err() { wallpaper_applied(token, Err("Could not start wallpaper Apply.".into())); }
}

type AppliedWallpaper = (Vec<(String, WallpaperConfig)>, WallpaperConfig);

fn wallpaper_applied(token: u64, result: std::result::Result<AppliedWallpaper, String>) {
    let message = with_win(|w| {
        if w.wallpaper.generation != token || !w.wallpaper.saving { return None; }
        w.wallpaper.saving = false;
        let after = w.wallpaper_exit.take();
        Some(match result {
            Ok((targets, next)) => {
                let preview = online_wallpaper(&next);
                if let Some(displays) = &mut w.all_wallpaper_displays {
                    for (_, wallpaper) in displays { wallpaper.clone_from(&next); }
                }
                for (display, _) in targets { w.cfg.wallpaper_displays.insert(display, next.clone()); }
                w.wallpaper.base = next;
                w.wallpaper.mixed = false;
                ("Wallpaper saved".into(), preview, after, false)
            }
            Err(error) => (error, w.wallpaper.next.mode == WallpaperMode::Video, None, after.is_some()),
        })
    }).flatten();
    if let Some((message, preview, after, return_to_wallpaper)) = message {
        set_wallpaper_status(message);
        if let Some(action) = after {
            finish_wallpaper_exit(action);
            return;
        }
        if return_to_wallpaper { on_click(Ctl::Page(Page::Wallpaper)); }
        if preview { update_wallpaper_page(); } else { refresh_controls(false); }
    }
}

pub(crate) fn wallpaper_refreshed(display: &str, success: bool) {
    if with_win(|w| w.layout.page == Page::Wallpaper && w.wallpaper_display == display && !w.wallpaper.dirty()).unwrap_or(false) {
        set_status(if success { "Wallpaper refreshed" } else { "Could not refresh the wallpaper" }.into());
        if success { update_wallpaper_page(); }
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

/// Saves a text field. A changed city, or a city `picked` from the list, turns Auto off.
fn commit_text(ctl: Ctl, hwnd: HWND, picked: bool) {
    let Some(cfg) = with_win(|w| w.cfg.clone()) else {
        return;
    };
    match text_edit(ctl, &read_text(hwnd), &cfg) {
        Ok(edit) => {
            let changed = edit.is_some();
            if let Some(edit) = edit {
                write(edit);
            }
            if ctl == Ctl::City && cfg.weather.auto_location && (changed || picked) {
                write(ConfigEdit {
                    section: "weather".into(),
                    key: "auto_location",
                    value: EditValue::Bool(false),
                });
            }
        }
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
            .filter_map(|(ctl, rect)| w.children.iter().find(|(c, _)| *c == *ctl).map(|(_, h)| (*h, *ctl, *rect)))
            .collect::<Vec<_>>()
    }) else {
        return;
    };
    let order: Vec<_> = children
        .into_iter()
        .filter(|(hwnd, _, _)| unsafe { IsWindowEnabled(*hwnd).as_bool() })
        .collect();
    if order.is_empty() {
        return;
    }
    let n = order.len();
    let (next, ctl, rect) = match order.iter().position(|(hwnd, _, _)| *hwnd == from) {
        Some(i) if back => order[(i + n - 1) % n],
        Some(i) => order[(i + 1) % n],
        None => order[0],
    };
    if !fixed(ctl) {
        let bottom = with_win(|w| w.layout.body_bottom()).unwrap_or_default();
        if rect.y < 85.0 { scroll_body(rect.y - 85.0); }
        else if rect.bottom() > bottom { scroll_body(rect.bottom() - bottom); }
    }
    unsafe {
        let _ = SetFocus(next);
    }
}

fn scroll_body(delta: f32) {
    let hwnd = with_win(|w| {
        let next = (w.scroll + delta).clamp(0.0, w.layout.scroll_max);
        if (next - w.scroll).abs() < 0.01 { return None; }
        w.scroll = next;
        Some(w.hwnd)
    }).flatten();
    if let Some(hwnd) = hwnd { resize_layout(hwnd); }
}

fn paint_window(hwnd: HWND) {
    let Some((dpi, layout, cfg, status, focused, wallpaper, windows_motion, fade)) =
        with_win(|w| (w.dpi, w.layout.clone(), w.cfg.clone(),
            if w.layout.page == Page::Wallpaper { w.wallpaper_status.clone() } else { w.status.clone() },
            w.focused_field, WallpaperView::from(&w.wallpaper), w.windows_motion,
            page_fade_alpha(w.page_fade_started, Instant::now())))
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
                let ok = surf.render(theme.palette.solid, |p| {
                    paint_backdrop(p, &theme, &layout, &status, focused)?;
                    if !windows_motion {
                        if let Some(toggle) = layout.rect_of(Ctl::SettingsAnimations) {
                            let note = Rect::new(toggle.x, toggle.bottom() + 26.0, toggle.width, 18.0);
                            if layout.body_fits(note) {
                                p.draw_text(WINDOWS_MOTION_OFF, note, body(), theme.palette.muted,
                                    TextOptions::single_line())?;
                            }
                        }
                    }
                    paint_desktop_preview(p, &theme, &layout, &cfg)?;
                    paint_wallpaper(p, &theme, &layout, &wallpaper)?;
                    if fade > 0.0 {
                        let content = Rect::new(SIDEBAR_W, 0.0, layout.size.width - SIDEBAR_W, layout.size.height);
                        p.fill_rect(content, with_alpha(theme.palette.solid, fade))?;
                    }
                    Ok(())
                });
                if ok.is_ok() {
                    let _ = surf.blit_to(hdc, 0, 0);
                }
            }
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

fn draw_city_item(di: &DrawItem) {
    let Some((dpi, cfg, matches)) = with_win(|w| (w.dpi, w.cfg.clone(), w.city_matches.clone()))
    else {
        return;
    };
    let index = di.item_id as usize;
    let (Some(city), Some(gfx)) = (matches.get(index), shared_graphics()) else {
        return;
    };
    let theme = settings_theme(&cfg);
    let (w, h) = (di.rc_item.right - di.rc_item.left, di.rc_item.bottom - di.rc_item.top);
    let scale = DpiScale::from_dpi(dpi);
    let row = Rect::from_size(scale.px_to_dip(w), scale.px_to_dip(h));
    if let Ok(mut surf) = DibSurface::new_px(gfx, w.max(1), h.max(1), dpi) {
        let selected = di.item_state & ODS_SELECTED != 0;
        let ok = surf.render(theme.palette.solid_layer(), |p| {
            paint_city_row(p, &theme, row, city, selected, index, matches.len())
        });
        if ok.is_ok() {
            let _ = surf.blit_to(di.hdc, di.rc_item.left, di.rc_item.top);
        }
    }
}

fn draw_item(di: &DrawItem) {
    if di.ctl_type == ODT_LISTBOX {
        draw_city_item(di);
        return;
    }
    let Some(ctl) = ctl_from_id(di.ctl_id as u16) else {
        return;
    };
    let Some((dpi, cfg, hovered, recording, mut st, display, motion, fade)) =
        with_win(|w| (w.dpi, w.cfg.clone(), w.hovered, w.recording,
            w.control_state(ctl, crate::edit_mode::is_active()),
            if w.all_wallpaper_displays.is_some() { "All displays".into() } else { w.wallpaper_display.clone() },
            w.control_motion.iter().find(|motion| motion.ctl == ctl && motion.started.is_some())
                .map(|motion| motion.position(Instant::now())),
            page_fade_alpha(w.page_fade_started, Instant::now())))
    else {
        return;
    };
    let theme = settings_theme(&cfg);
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
            let dim = if matches!(ctl, Ctl::Page(_)) { 0.0 } else { fade };
            let paint = || {
            if ctl == Ctl::DashboardDisplay {
                return paint_picker_button(p, &theme, visual, &dashboard_display_label(&cfg), st, focused && dim == 0.0);
            }
            if ctl == Ctl::WallpaperDisplay {
                return paint_display_button(p, &theme, visual, &display, st, focused && dim == 0.0);
            }
            if kind(ctl) == Kind::Slider {
                if ctl == Ctl::WallpaperVolume {
                    let volume = with_win(|w| {
                        w.volume_drag.unwrap_or(w.cfg.wallpaper.video_volume.min(100) as u8)
                    })
                    .unwrap_or(cfg.wallpaper.video_volume.min(100) as u8);
                    return paint_slider(
                        p,
                        &theme,
                        visual,
                        volume,
                        &wallpaper_volume_label(volume),
                        &[],
                        st.enabled,
                        focused && dim == 0.0,
                        pressed || hovered == di.hwnd_item,
                    );
                }
                let clarity = with_win(|w| w.clarity_drag.unwrap_or(w.cfg.appearance.glass_clarity))
                    .unwrap_or(cfg.appearance.glass_clarity);
                return paint_clarity_slider(
                    p,
                    &theme,
                    visual,
                    clarity,
                    st.enabled,
                    focused && dim == 0.0,
                    pressed || hovered == di.hwnd_item,
                );
            }
            if kind(ctl) == Kind::Shortcut {
                return paint_shortcut_pill(
                    p,
                    &theme,
                    visual,
                    &text_value(ctl, &cfg),
                    recording == Some(ctl),
                    focused && dim == 0.0,
                    pressed || hovered == di.hwnd_item,
                );
            }
            paint_control_motion(p, &theme, ctl, visual, st,
                (focused && dim == 0.0, pressed || hovered == di.hwnd_item), motion)
            };
            paint()?;
            if dim > 0.0 {
                p.fill_rect(Rect::from_size(scale.px_to_dip(w), scale.px_to_dip(h)),
                    with_alpha(control_background(&theme, ctl), dim))?;
                if focused { p.draw_focus_ring(visual, 8.0, theme.palette.accent)?; }
            }
            Ok(())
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
        WM_SETTINGCHANGE => {
            with_win(|w| w.windows_motion = crate::ui::system_animations_enabled());
            refresh_controls(false);
        }
        WM_TIMER if wparam.0 == CONTROL_MOTION_TIMER => {
            tick_control_motion(hwnd);
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == WALLPAPER_LOADER_TIMER => {
            let tick = with_win(|w| (w.dpi, w.layout.preview, w.wallpaper.loader_started.is_some()));
            if let Some((dpi, Some(preview), true)) = tick {
                let rect = px(dpi, preview);
                let _ = InvalidateRect(hwnd, Some(&rect), BOOL(0));
            } else {
                let _ = KillTimer(hwnd, WALLPAPER_LOADER_TIMER);
            }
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
                        if ctl == Ctl::City {
                            show_city_list("");
                        }
                    }
                    EN_CHANGE if ctl == Ctl::City && GetFocus() == child => {
                        show_city_list(&read_text(child));
                    }
                    EN_KILLFOCUS => {
                        hide_city_list();
                        with_win(|w| w.focused_field = None);
                        commit_text(ctl, child, false);
                        let _ = InvalidateRect(hwnd, None, BOOL(0));
                    }
                    _ => {}
                }
            }
            return LRESULT(0);
        }
        WM_SHORTCUT => {
            on_shortcut_key(wparam.0 as u32, lparam.0 as u32);
            return LRESULT(0);
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                stop_recording();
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
                let mut min = px(dpi, Rect::from_size(MIN_WIDTH, MIN_HEIGHT));
                let _ = AdjustWindowRectExForDpi(&mut min, STYLE, false, WS_EX_CONTROLPARENT, dpi);
                info.ptMinTrackSize.x = min.right - min.left;
                info.ptMinTrackSize.y = min.bottom - min.top;
            }
            return LRESULT(0);
        }
        WM_SIZE if wparam.0 != 1 => {
            resize_layout(hwnd);
        }
        WM_MOUSEWHEEL => {
            let delta = (wparam.0 >> 16) as i16;
            scroll_body(-f32::from(delta) / 120.0 * ROW_STEP * 2.0);
            return LRESULT(0);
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
            resolve_wallpaper_exit(WallpaperExit::Close);
            return LRESULT(0);
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, WALLPAPER_LOADER_TIMER);
            let _ = KillTimer(hwnd, CONTROL_MOTION_TIMER);
            stop_recording();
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
        WM_LBUTTONDOWN if child_ctl(hwnd) == Some(Ctl::WallpaperVolume) => {
            if IsWindowEnabled(hwnd).as_bool() {
                let _ = SetFocus(hwnd);
                SetCapture(hwnd);
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let value = slider_value_from_client_x(hwnd, x);
                preview_wallpaper_volume(hwnd, value);
                return LRESULT(0);
            }
        }
        WM_MOUSEMOVE if child_ctl(hwnd) == Some(Ctl::WallpaperVolume) => {
            if with_win(|w| w.volume_drag.is_some()).unwrap_or(false) {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let value = slider_value_from_client_x(hwnd, x);
                preview_wallpaper_volume(hwnd, value);
                return LRESULT(0);
            }
        }
        WM_LBUTTONUP if child_ctl(hwnd) == Some(Ctl::WallpaperVolume) => {
            if let Some(value) = with_win(|w| w.volume_drag.take()).flatten() {
                let _ = ReleaseCapture();
                commit_wallpaper_volume(hwnd, value);
                return LRESULT(0);
            }
        }
        WM_CAPTURECHANGED if child_ctl(hwnd) == Some(Ctl::WallpaperVolume) => {
            if let Some(value) = with_win(|w| w.volume_drag.take()).flatten() {
                commit_wallpaper_volume(hwnd, value);
            }
        }
        WM_LBUTTONDOWN if child_ctl(hwnd) == Some(Ctl::GlassClarity) => {
            if IsWindowEnabled(hwnd).as_bool() {
                let _ = SetFocus(hwnd);
                SetCapture(hwnd);
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let value = slider_value_from_client_x(hwnd, x);
                preview_glass_clarity(hwnd, value);
                return LRESULT(0);
            }
        }
        WM_MOUSEMOVE if child_ctl(hwnd) == Some(Ctl::GlassClarity) => {
            if with_win(|w| w.clarity_drag.is_some()).unwrap_or(false) {
                let x = (lparam.0 & 0xFFFF) as i16 as f32;
                let value = slider_value_from_client_x(hwnd, x);
                preview_glass_clarity(hwnd, value);
                return LRESULT(0);
            }
        }
        WM_LBUTTONUP if child_ctl(hwnd) == Some(Ctl::GlassClarity) => {
            if let Some(value) = with_win(|w| w.clarity_drag.take()).flatten() {
                let _ = ReleaseCapture();
                commit_glass_clarity(hwnd, value);
                return LRESULT(0);
            }
        }
        WM_CAPTURECHANGED if child_ctl(hwnd) == Some(Ctl::GlassClarity) => {
            if let Some(value) = with_win(|w| w.clarity_drag.take()).flatten() {
                commit_glass_clarity(hwnd, value);
            }
        }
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
        WM_KILLFOCUS => {
            if child_ctl(hwnd).is_some_and(|c| with_win(|w| w.recording == Some(c)).unwrap_or(false)) {
                stop_recording();
            }
        }
        WM_KEYDOWN => {
            let ctl = child_ctl(hwnd);
            if ctl == Some(Ctl::WallpaperVolume) && IsWindowEnabled(hwnd).as_bool() {
                let cur = with_win(|w| {
                    w.volume_drag.unwrap_or(w.cfg.wallpaper.video_volume.min(100) as u8)
                })
                .unwrap_or(0);
                if let Some(next) = slider_key_step(cur, wparam.0 as u16) {
                    commit_wallpaper_volume(hwnd, next);
                    return LRESULT(0);
                }
            }
            if ctl == Some(Ctl::GlassClarity) && IsWindowEnabled(hwnd).as_bool() {
                let cur = with_win(|w| w.clarity_drag.unwrap_or(w.cfg.appearance.glass_clarity))
                    .unwrap_or(50);
                if let Some(next) = slider_key_step(cur, wparam.0 as u16) {
                    commit_glass_clarity(hwnd, next);
                    return LRESULT(0);
                }
            }
            let is_text = ctl.is_some_and(|c| kind(c) == Kind::Text);
            if ctl == Some(Ctl::City) {
                if let Some(handled) = city_key(hwnd, wparam.0 as u16) {
                    return handled;
                }
            }
            match wparam.0 as u16 {
                k if !is_text && (k == VK_PRIOR.0 || k == VK_NEXT.0) => {
                    let delta = if k == VK_PRIOR.0 { -200.0 } else { 200.0 };
                    scroll_body(delta);
                    return LRESULT(0);
                }
                k if k == VK_TAB.0 => {
                    move_focus(hwnd, GetKeyState(VK_SHIFT.0 as i32) < 0);
                    return LRESULT(0);
                }
                k if k == VK_RETURN.0 => {
                    if is_text {
                        if let Some(c) = ctl {
                            commit_text(c, hwnd, false);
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

/// Up, Down, Enter and Esc in the city field drive the dropdown; `None` lets the field have it.
unsafe fn city_key(edit: HWND, key: u16) -> Option<LRESULT> {
    let list = city_field()?.1;
    let open = city_list_open();
    let count = with_win(|w| w.city_matches.len()).unwrap_or(0) as isize;
    let current = SendMessageW(list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
    match key {
        k if k == VK_DOWN.0 || k == VK_UP.0 => {
            if !open {
                show_city_list(&read_text(edit));
            } else if count > 0 {
                let next = match (k == VK_DOWN.0, current) {
                    (true, c) if c < 0 => 0,
                    (true, c) => (c + 1).min(count - 1),
                    (false, c) => (c - 1).max(0),
                };
                SendMessageW(list, LB_SETCURSEL, WPARAM(next as usize), LPARAM(0));
            }
            Some(LRESULT(0))
        }
        k if k == VK_RETURN.0 && open && current >= 0 => {
            pick_city(current as usize);
            Some(LRESULT(0))
        }
        k if k == VK_RETURN.0 && open => {
            hide_city_list();
            None
        }
        k if k == VK_ESCAPE.0 && open => {
            hide_city_list();
            Some(LRESULT(0))
        }
        _ => None,
    }
}

/// The dropdown never takes focus: a click picks the row, hovering highlights it.
unsafe extern "system" fn city_list_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN | WM_MOUSEMOVE => {
            let hit = SendMessageW(hwnd, LB_ITEMFROMPOINT, WPARAM(0), lparam).0 as u32;
            let (index, outside) = (hit & 0xFFFF, hit >> 16 != 0);
            if !outside {
                if msg == WM_LBUTTONDOWN {
                    pick_city(index as usize);
                } else if SendMessageW(hwnd, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 != index as isize {
                    SendMessageW(hwnd, LB_SETCURSEL, WPARAM(index as usize), LPARAM(0));
                }
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(city_list_proc), id);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_settings_have_unique_ids_and_a_page() {
        let cases = [
            WallpaperConfig::default(),
            WallpaperConfig { source: WallpaperSource::Wallhaven, ..WallpaperConfig::default() },
            WallpaperConfig { mode: WallpaperMode::InkShader, ..WallpaperConfig::default() },
            WallpaperConfig { mode: WallpaperMode::Video, ..WallpaperConfig::default() },
        ];
        for (ctl, label) in controls() {
            assert!(!label.is_empty());
            assert_eq!(ctl_from_id(ctl_id(*ctl)), Some(*ctl));
            let visible_pages = Page::ALL
                .into_iter()
                .filter(|&page| cases.iter().any(|cfg| {
                    [DesktopMode::Dashboard, DesktopMode::ZenRail, DesktopMode::Off]
                        .into_iter()
                        .any(|dm| layout_with_sections(page, WIDTH, HEIGHT, cfg, 0.0, u8::MAX, dm).rect_of(*ctl).is_some())
                }))
                .count();
            assert_eq!(
                visible_pages,
                if matches!(ctl, Ctl::Page(_)) { Page::ALL.len() } else { 1 },
                "{ctl:?}"
            );
        }
        assert_eq!(ctl_from_id(99), None);
        assert_eq!(ctl_from_id(100 + controls().len() as u16), None);
    }

    #[test]
    fn wallpaper_apply_requires_a_changed_and_verified_draft() {
        let applied = WallpaperConfig::default();
        let mut draft = WallpaperDraft::new(&applied);
        assert!(!draft.can_apply());
        draft.next.mode = WallpaperMode::Video;
        for status in [VideoStatus::Unselected, VideoStatus::Missing, VideoStatus::Undecodable] {
            draft.video = status;
            assert!(!draft.can_apply());
        }
        draft.video = VideoStatus::Ready;
        draft.next.video_path = "loop.mp4".into();
        assert!(draft.can_apply());
        draft.checking = true;
        assert!(!draft.can_apply());
        draft.next.mode = WallpaperMode::InkShader;
        assert!(draft.can_apply());
        draft.saving = true;
        assert!(!draft.can_apply());
    }

    #[test]
    fn compact_wallpaper_pins_apply_and_scrolls_to_online_controls() {
        let cfg = WallpaperConfig { source: WallpaperSource::Wallhaven, ..WallpaperConfig::default() };
        let normal = layout_page(Page::Wallpaper, WIDTH, HEIGHT, &cfg, 0.0);
        let compact = layout_page(Page::Wallpaper, WIDTH, 440.0, &cfg, 0.0);
        assert!(compact.preview.unwrap().height < normal.preview.unwrap().height);
        assert!(compact.scroll_max > 0.0);
        let end = layout_page(Page::Wallpaper, WIDTH, 440.0, &cfg, compact.scroll_max);
        assert_eq!(compact.rect_of(Ctl::WallpaperApply), end.rect_of(Ctl::WallpaperApply));
        assert!(end.body_fits(end.rect_of(Ctl::WallpaperRefresh).unwrap()));
    }

    #[test]
    fn the_dock_keeps_its_advanced_rows_reachable_in_a_short_window() {
        let wallpaper = WallpaperConfig::default();
        let collapsed = layout_with_sections(Page::Dock, MIN_WIDTH, 500.0, &wallpaper, 0.0, 0, DesktopMode::Dashboard);
        assert!(collapsed.rect_of(Ctl::Section(Section::DockWindows)).is_some());
        assert!(collapsed.rect_of(Ctl::DockWheel).is_none());
        let expanded = layout_with_sections(Page::Dock, MIN_WIDTH, 500.0, &wallpaper, 0.0, u8::MAX, DesktopMode::Dashboard);
        assert!(expanded.scroll_max > 0.0);
        let end = layout_with_sections(Page::Dock, MIN_WIDTH, 500.0, &wallpaper, expanded.scroll_max, u8::MAX, DesktopMode::Dashboard);
        assert!(end.body_fits(end.rect_of(Ctl::DockImportPins).unwrap()));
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
    fn opening_hidden_settings_shows_existing_window() {
        create(false).unwrap();
        let hwnd = with_win(|window| window.hwnd).unwrap();
        assert!(!unsafe { IsWindowVisible(hwnd).as_bool() });
        open();
        let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
        let same_window = with_win(|window| window.hwnd) == Some(hwnd);
        close();
        assert!(visible && same_window);
    }

    #[test]
    fn wallpaper_draft_survives_page_changes_and_failed_apply_keeps_its_target() {
        create(false).unwrap();
        let token = next_wallpaper_request();
        with_win(|w| {
            w.wallpaper_display = "DISPLAY2".into();
            w.wallpaper.next.mode = WallpaperMode::Video;
            w.wallpaper.next.video_path = "draft.mp4".into();
            w.wallpaper.generation = token;
            w.wallpaper.video = VideoStatus::Ready;
            w.wallpaper.saving = true;
            w.wallpaper_exit = Some(WallpaperExit::Display(WallpaperTarget::All));
        });

        on_click(Ctl::Page(Page::Wallpaper));
        on_click(Ctl::Page(Page::Dock));
        with_win(|w| {
            assert_eq!(w.wallpaper.generation, token);
            assert_eq!(w.wallpaper.video, VideoStatus::Ready);
            assert!(w.wallpaper.saving);
        }).unwrap();

        // A late worker from another draft cannot consume the queued action.
        wallpaper_applied(token + 1, Err("stale".into()));
        assert!(with_win(|w| w.wallpaper_exit.is_some()).unwrap());
        wallpaper_applied(token, Err("Could not apply this wallpaper.".into()));
        with_win(|w| {
            assert_eq!(w.layout.page, Page::Wallpaper);
            assert_eq!(w.wallpaper_display, "DISPLAY2");
            assert_eq!(w.wallpaper.next.video_path, "draft.mp4");
            assert!(w.wallpaper.has_edits());
            assert!(!w.wallpaper.saving);
            assert!(w.wallpaper_exit.is_none());
            assert_eq!(w.wallpaper_status, "Could not apply this wallpaper.");
        }).unwrap();
        close();
    }

    #[test]
    fn selecting_all_with_mixed_wallpapers_does_not_by_itself_create_an_edit() {
        let mut draft = WallpaperDraft::new(&WallpaperConfig::default());
        draft.mixed = true;
        assert!(!draft.has_edits());
        assert!(draft.can_apply());
        draft.next.mode = WallpaperMode::InkShader;
        assert!(draft.has_edits());
    }

    #[test]
    fn page_fade_is_nonblocking_and_finishes_at_the_motion_deadline() {
        let now = Instant::now();
        assert_eq!(page_fade_alpha(None, now), 0.0);
        let start = page_fade_alpha(Some(now), now);
        let middle = page_fade_alpha(Some(now), now + CONTROL_MOTION_DURATION / 2);
        assert!(start > middle && middle > 0.0);
        assert_eq!(page_fade_alpha(Some(now), now + CONTROL_MOTION_DURATION), 0.0);
    }

    #[test]
    fn native_page_walk_hides_other_pages_controls_and_isolates_previews() {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::ScreenToClient;
        use windows::Win32::UI::WindowsAndMessaging::{
            ChildWindowFromPointEx, GetWindowLongW, GetWindowRect,
            CWP_SKIPINVISIBLE, GWL_STYLE, WS_VISIBLE,
        };
        use crate::ui::surface::{DibSurface, Graphics};

        create(false).unwrap();
        let hwnd = with_win(|w| w.hwnd).unwrap();
        // Put the wallpaper draft into Video mode (exact repro for the Settings > Desktop leak).
        with_win(|w| {
            w.wallpaper.next.mode = WallpaperMode::Video;
        });

        for page in Page::ALL {
            unsafe {
                let _ = SendMessageW(
                    hwnd,
                    WM_COMMAND,
                    WPARAM(ctl_id(Ctl::Page(page)) as usize),
                    LPARAM(0),
                );
            }
            let (layout, children) = with_win(|w| (w.layout.clone(), w.children.clone())).unwrap();
            assert_eq!(layout.page, page);

            for (ctl, child) in children {
                let expected_shown = layout
                    .rect_of(ctl)
                    .is_some_and(|r| fixed(ctl) || layout.body_fits(r));
                let shown = unsafe { GetWindowLongW(child, GWL_STYLE) & WS_VISIBLE.0 as i32 != 0 };
                assert_eq!(
                    shown, expected_shown,
                    "page {page:?}: control {ctl:?} visibility mismatch (expected {expected_shown}, got {shown})"
                );
                if !expected_shown {
                    let mut rc = RECT::default();
                    if unsafe { GetWindowRect(child, &mut rc) }.is_ok() {
                        let mut pt = POINT {
                            x: (rc.left + rc.right) / 2,
                            y: (rc.top + rc.bottom) / 2,
                        };
                        unsafe {
                            let _ = ScreenToClient(hwnd, &mut pt);
                            let hit = ChildWindowFromPointEx(hwnd, pt, CWP_SKIPINVISIBLE);
                            assert_ne!(
                                hit, child,
                                "page {page:?}: hidden control {ctl:?} must not be hit-testable"
                            );
                        }
                    }
                }
            }

            if page == Page::Widgets {
                let video_child = with_win(|w| {
                    w.children.iter().find(|(c, _)| *c == Ctl::WallpaperVideo).unwrap().1
                })
                .unwrap();
                let video_shown =
                    unsafe { GetWindowLongW(video_child, GWL_STYLE) & WS_VISIBLE.0 as i32 != 0 };
                assert!(!video_shown, "WallpaperVideo must be hidden on Settings > Desktop");
            }
        }
        close();

        // Offscreen proof: paint_wallpaper must draw zero pixels when layout.page == Page::Widgets
        // even though layout.preview is Some(..) and wallpaper mode is Video.
        let gfx = Graphics::new().expect("Graphics");
        let theme = Theme::new(ColorMode::Dark, Material::Solid, 38);
        let wp = WallpaperConfig { mode: WallpaperMode::Video, ..WallpaperConfig::default() };
        let desktop_layout = layout_with_sections(Page::Widgets, WIDTH, HEIGHT, &wp, 0.0, 0, DesktopMode::Dashboard);
        assert!(desktop_layout.preview.is_some(), "Desktop page has a preview rect");
        let draft = WallpaperDraft::new(&wp);
        let mut surf = DibSurface::new(gfx, WIDTH, HEIGHT, 96).expect("DibSurface");
        surf.render(crate::ui::tokens::TRANSPARENT, |p| {
            paint_wallpaper(p, &theme, &desktop_layout, &WallpaperView::from(&draft))
        })
        .expect("paint_wallpaper");
        assert!(
            surf.pixels_pbgra().iter().all(|&b| b == 0),
            "paint_wallpaper must not paint onto Settings > Desktop preview"
        );
    }

    #[test]
    fn control_state_follows_config_and_disables_what_cannot_apply() {
        let mut cfg = MarginConfig::default();
        let on = |c, cfg: &MarginConfig| ctl_state(c, cfg, false).on;
        assert!(on(Ctl::DesktopMode(DesktopMode::Dashboard), &cfg));
        assert!(!on(Ctl::DesktopMode(DesktopMode::ZenRail), &cfg));
        assert!(on(Ctl::Material(Material::Glass), &cfg));
        assert!(on(Ctl::Edge(BarEdge::Top), &cfg));
        assert!(ctl_state(Ctl::EditWidgets, &cfg, false).enabled);
        assert!(ctl_state(Ctl::EditWidgets, &cfg, true).on);

        cfg.widgets.mode = DesktopMode::ZenRail;
        assert!(!ctl_state(Ctl::EditWidgets, &cfg, false).enabled, "Edit Dashboard is Dashboard only");
        assert!(!ctl_state(Ctl::DashboardDisplay, &cfg, false).enabled);
        cfg.widgets.mode = DesktopMode::Off;
        cfg.widgets.enabled = false;
        assert!(!ctl_state(Ctl::AudioVisualizer, &cfg, false).enabled);
        assert!(ctl_state(Ctl::DesktopMode(DesktopMode::Off), &cfg, false).on);
        assert_eq!(
            accessible_name(
                Ctl::DesktopMode(DesktopMode::Off),
                ctl_state(Ctl::DesktopMode(DesktopMode::Off), &cfg, false)
            ),
            "Desktop mode: Off, selected"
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
                Ctl::DashboardSection("batteries"),
                CtlState {
                    on: true,
                    enabled: true
                }
            ),
            "Power section, on"
        );
    }

    #[test]
    fn dashboard_display_switch_preserves_size_and_clamps_to_target_work_area() {
        let target = crate::monitor::MonitorInfo {
            name: "DISPLAY2".into(),
            bounds: RECT { left: 1920, top: 0, right: 3200, bottom: 720 },
            work: RECT { left: 1920, top: 38, right: 3200, bottom: 720 },
            dpi: 120,
            is_primary: false,
        };
        let saved = DashboardPlacement {
            position: WidgetPosition { monitor: "DISPLAY1".into(), x: 900, y: 500 },
            width: 720,
            height: 420,
        };
        let next = dashboard_placement_for_display(Some(&saved), &target);
        assert_eq!(next.position.monitor, "DISPLAY2");
        assert_eq!((next.width, next.height), (720, 420));
        // Target work area at 125% DPI is 1024×545.6 DIP; x=900 must clamp to <= 304, y=500 <= 125.
        assert!(next.position.x <= 305 && next.position.x >= 0);
        assert!(next.position.y <= 126 && next.position.y >= 0);
    }

    #[test]
    fn settings_animation_switch_writes_only_its_setting() {
        let ctl = Ctl::SettingsAnimations;
        let mut cfg = MarginConfig::default();
        assert_eq!(click_edit(ctl, &cfg), edit("settings", "animations", EditValue::Bool(false)));
        cfg.settings.animations = false;
        assert_eq!(click_edit(ctl, &cfg), edit("settings", "animations", EditValue::Bool(true)));
        assert_eq!(accessible_name(ctl, ctl_state(ctl, &cfg, false)), "Settings animations, off");
    }

    #[test]
    fn control_motion_reaches_its_target_and_can_reverse_in_place() {
        let now = Instant::now();
        let half = now + CONTROL_MOTION_DURATION / 2;
        let mut motion = ControlMotion {
            ctl: Ctl::SettingsAnimations, target: true, from: 0.0, started: Some(now),
        };
        assert_eq!(motion.position(now), 0.0);
        assert_eq!(motion.position(now + CONTROL_MOTION_DURATION), 1.0);
        let middle = motion.position(half);
        assert!(middle > 0.0 && middle < 1.0);
        motion.from = middle;
        motion.target = false;
        motion.started = Some(half);
        assert_eq!(motion.position(half), middle);
        assert_eq!(motion.position(half + CONTROL_MOTION_DURATION), 0.0);
    }

    #[test]
    fn clicks_and_text_fields_map_to_exact_config_edits() {
        let mut cfg = MarginConfig::default();
        assert_eq!(click_edit(Ctl::DesktopMode(DesktopMode::Dashboard), &cfg), None, "already selected");
        assert_eq!(
            click_edit(Ctl::DesktopMode(DesktopMode::ZenRail), &cfg),
            edit("widgets", "mode", EditValue::Str("zen_rail".into()))
        );
        assert_eq!(click_edit(Ctl::Rail("weather"), &cfg), edit("widgets.rail", "weather", EditValue::Bool(false)));
        assert_eq!(click_edit(Ctl::DashboardSection("now_playing"), &cfg), edit("widgets.dashboard.sections", "now_playing", EditValue::Bool(false)));
        assert_eq!(click_edit(Ctl::Edge(BarEdge::Left), &cfg), edit("bar", "edge", EditValue::Str("left".into())));
        assert_eq!(click_edit(Ctl::Mode(ColorMode::Light), &cfg), edit("appearance", "mode", EditValue::Str("light".into())));
        assert_eq!(click_edit(Ctl::Autostart, &cfg), edit("general", "autostart", EditValue::Bool(true)));
        assert_eq!(click_edit(Ctl::DockVisibility(DockVisibility::SmartHide), &cfg), None, "default");
        assert_eq!(
            click_edit(Ctl::DockVisibility(DockVisibility::AlwaysShow), &cfg),
            edit("dock", "visibility", EditValue::Str("always_show".into()))
        );
        assert_eq!(
            click_edit(Ctl::DockMonitor(DockMonitor::BottomMost), &cfg),
            edit("dock", "monitor", EditValue::Str("bottom_most".into()))
        );
        assert_eq!(click_edit(Ctl::DockHeight(52), &cfg), None, "default height");
        assert_eq!(click_edit(Ctl::DockHeight(60), &cfg), edit("dock", "height", EditValue::Int(60)));
        assert_eq!(click_edit(Ctl::DockIcons(125), &cfg), edit("dock", "icons", EditValue::Int(125)));
        assert_eq!(click_edit(Ctl::DockGap(16), &cfg), edit("dock", "gap", EditValue::Int(16)));
        assert_eq!(click_edit(Ctl::DockWidth(DockWidth::Full), &cfg), edit("dock", "width", EditValue::Str("full".into())));
        let mut full = cfg.clone();
        full.dock.width = DockWidth::Full;
        assert_eq!(click_edit(Ctl::DockGap(16), &full), None, "edge gap disabled when width is full");
        let mut off = cfg.clone();
        off.dock.enabled = false;
        assert_eq!(click_edit(Ctl::DockMonitor(DockMonitor::BottomMost), &off), None, "dock off: greyed");
        assert_eq!(
            accessible_name(Ctl::DockVisibility(DockVisibility::SmartHide), ctl_state(Ctl::DockVisibility(DockVisibility::SmartHide), &cfg, false)),
            "Topbar, Dock & Island visibility: Smart hide, selected"
        );
        assert_eq!(
            escape_button_ampersands("Topbar, Dock & Island visibility: Smart hide, selected"),
            "Topbar, Dock && Island visibility: Smart hide, selected"
        );
        assert_eq!(
            escape_button_ampersands("Shortcuts & Location, current page"),
            "Shortcuts && Location, current page"
        );
        assert_eq!(
            escape_button_ampersands("Show Dock & Topbar shortcut, Alt+B. Press Space to change"),
            "Show Dock && Topbar shortcut, Alt+B. Press Space to change"
        );
        assert_eq!(click_edit(Ctl::EditWidgets, &cfg), None);
        cfg.widgets.mode = DesktopMode::Off;
        assert_eq!(click_edit(Ctl::DashboardSection("clock"), &cfg), None, "disabled toggles do nothing");

        // Every edit the model produces is accepted by the real config patcher.
        let mut raw = config::DEFAULT_CONFIG_TOML.to_string();
        let cfg = MarginConfig::default();
        for (ctl, _) in controls() {
            if let Some(e) = click_edit(*ctl, &cfg) {
                let v = toml_edit::Value::from(e.value);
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
            Ok(edit("overlay", "summon_hotkey", EditValue::Str("Alt+Grave".into()))));
        assert!(text_edit(Ctl::DockHotkey, "Grave", &cfg).is_err());
        assert!(text_edit(Ctl::EditHotkey, "E", &cfg).is_err());
        assert_eq!(
            text_edit(Ctl::City, "Hà Nội", &cfg),
            Ok(edit("widgets.weather", "city", EditValue::Str("Hà Nội".into())))
        );
        let long = "x".repeat(MAX_WEATHER_CITY_CHARS + 1);
        let err = text_edit(Ctl::City, &long, &cfg).unwrap_err();
        assert!(!err.contains("xxx"), "errors never echo the city");
        assert_eq!(
            click_edit(Ctl::AutoLocation, &cfg),
            edit("weather", "auto_location", EditValue::Bool(true))
        );
    }

    #[test]
    fn recorded_shortcuts_format_validate_and_refuse_margins_own_keys() {
        let cfg = MarginConfig::default();
        let (alt, ctrl) = (0x1, 0x2);
        assert_eq!(
            shortcut_edit(Ctl::EditHotkey, ctrl | alt, 0x57, &cfg),
            Ok(edit("widgets", "edit_hotkey", EditValue::Str("Ctrl+Alt+W".into())))
        );
        assert_eq!(shortcut_edit(Ctl::EditHotkey, alt, 0x45, &cfg), Ok(None), "Alt+E is current");
        assert_eq!(
            shortcut_edit(Ctl::EditHotkey, alt, 0x20, &cfg),
            Err("Alt+Space is already the Search shortcut.".into())
        );
        assert_eq!(shortcut_edit(Ctl::DockHotkey, 0, 0x57, &cfg), Err(SHORTCUT_HINT.into()));
        assert_eq!(shortcut_edit(Ctl::DockHotkey, alt, 0x09, &cfg), Err(SHORTCUT_HINT.into()));
        assert_eq!(kind(Ctl::DockHotkey), Kind::Shortcut);
        assert_eq!(
            shortcut_name(Ctl::EditHotkey, "Alt+E", false),
            "Edit widgets shortcut, Alt+E. Press Space to change"
        );
        assert!(shortcut_name(Ctl::EditHotkey, "Alt+E", true).contains("recording"));
    }

    #[test]
    fn city_dropdown_filters_ignoring_accents_and_shares_the_row_with_auto() {
        assert_eq!(city_matches("").len(), CITY_ROWS);
        assert_eq!(city_matches("sao paulo"), vec!["São Paulo"]);
        assert_eq!(city_matches("ho chi")[0], "Ho Chi Minh City");
        assert_eq!(city_matches("lon")[0], "London", "starts-with first");
        assert!(city_matches("zzzz").is_empty());
        let layout = layout_settings(Page::Shortcuts, WIDTH, HEIGHT);
        let (city, auto) = (layout.rect_of(Ctl::City).unwrap(), layout.rect_of(Ctl::AutoLocation).unwrap());
        assert_eq!(city.y, auto.y);
        assert!(city.right() < auto.x);
        assert!(city_list_rect(city, CITY_ROWS).y > city.bottom());
    }

    #[test]
    fn online_wallpaper_controls_follow_mode_and_source() {
        let mut cfg = MarginConfig::default();
        fn off(ctl: Ctl, cfg: &MarginConfig) -> bool {
            !ctl_state(ctl, cfg, false).enabled
        }
        assert!(off(Ctl::WallpaperDaily, &cfg) && off(Ctl::WallpaperRefresh, &cfg), "Windows source: nothing to refresh");
        assert!(off(Ctl::WallpaperSection(WallpaperSection::Calm), &cfg), "sections are Wallhaven only");
        assert_eq!(click_edit(Ctl::WallpaperSource(WallpaperSource::BingDaily), &cfg), None);
        cfg.wallpaper.source = WallpaperSource::Wallhaven;
        assert!(!off(Ctl::WallpaperSection(WallpaperSection::Space), &cfg));
        assert_eq!(click_edit(Ctl::WallpaperSection(WallpaperSection::Space), &cfg), None);
        assert_eq!(click_edit(Ctl::WallpaperDaily, &cfg), None);
        cfg.wallpaper.source = WallpaperSource::Picsum;
        assert!(off(Ctl::WallpaperSection(WallpaperSection::Calm), &cfg), "Picsum has no sections");
        cfg.wallpaper.mode = WallpaperMode::InkShader;
        assert!(off(Ctl::WallpaperSource(WallpaperSource::Picsum), &cfg) && off(Ctl::WallpaperDaily, &cfg), "shader and video modes ignore feeds");
    }

    #[test]
    fn wallpaper_loader_bar_and_skeleton_respect_bounds_and_reduced_motion() {
        let preview = Rect::new(20.0, 90.0, 400.0, 160.0);
        let still = loader_bar_rect(preview, 0.4, false);
        assert_eq!(still.height, 2.0);
        assert_eq!(still.bottom(), preview.bottom());
        assert!((still.x + still.width * 0.5 - (preview.x + preview.width * 0.5)).abs() < 0.01, "centered when reduced motion");
        for step in 0..=20 {
            let elapsed = step as f32 * 0.1;
            let bar = loader_bar_rect(preview, elapsed, true);
            assert!(bar.x >= preview.x - 0.01 && bar.right() <= preview.right() + 0.01, "clipped to preview at {elapsed}");
            assert_eq!(bar.bottom(), preview.bottom());
            let alpha = skeleton_alpha(elapsed, true);
            assert!((0.35..=0.75).contains(&alpha), "alpha {alpha} out of range");
        }
        assert_eq!(skeleton_alpha(0.7, false), 0.50);
    }

    #[test]
    fn clarity_slider_maps_pointer_and_keys_and_disables_in_solid() {
        let mut cfg = MarginConfig::default();
        assert!(ctl_state(Ctl::GlassClarity, &cfg, false).enabled);
        cfg.appearance.material = Material::Solid;
        assert!(!ctl_state(Ctl::GlassClarity, &cfg, false).enabled);

        let visual = Rect::new(0.0, 0.0, 320.0, 34.0);
        let (left, right) = slider_track_bounds(visual);
        assert_eq!(slider_value_from_x(visual, left), 0);
        assert_eq!(slider_value_from_x(visual, (left + right) * 0.5), 50);
        assert_eq!(slider_value_from_x(visual, right), 100);
        assert_eq!(slider_key_step(50, VK_LEFT.0), Some(45));
        assert_eq!(slider_key_step(50, VK_RIGHT.0), Some(55));
        assert_eq!(slider_key_step(50, VK_HOME.0), Some(0));
        assert_eq!(slider_key_step(50, VK_END.0), Some(100));
        assert_eq!(clarity_label(50), "50% · Balanced");
        assert_eq!(clarity_label(85), "85% · Clear");
    }
}
