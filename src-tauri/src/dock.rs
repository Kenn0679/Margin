//! Floating App Dock (N10, DESIGN_FROZEN "Dock").
//!
//! A 52px pill centred at the bottom of one monitor's work area, 8px above it (so above the
//! Windows taskbar or a bottom bar): pinned apps, a 1px divider, then running apps; 32px icons,
//! 6px apart; 4px dots 4px under running apps (muted; accent plus an icon-tinted glow for the
//! active app; one per window up to three). Hover raises the icon 2px and shows its
//! name in the bar's tooltip. Click follows the Windows taskbar ([`click_action`]); right-click
//! opens an owner-drawn Ink menu (window list, New window, Pin/Unpin, Close).
//!
//! - **Pinned apps:** `[dock] pinned` accepts Launcher names, executables and app IDs. Without the key the dock pins
//!   the most launched apps from the launcher history, topped up with common apps (File
//!   Explorer, the default browser, a terminal, an editor) while fewer than four. Pin/Unpin in
//!   the menu writes the list.
//! - **Windows taskbar:** with `[dock] hide_windows_taskbar` (default) every taskbar is hidden
//!   while the dock runs and re-hidden when Explorer shows or re-creates one; margin-guard's state
//!   file records it first, and quit, session end, the panic hook, Ctrl+C and margin-guard show it
//!   again ([`restore_windows_taskbar`]). With the option off, an auto-hide taskbar that pops up
//!   on the dock's monitor raises the dock 8px above it. Both use WinEvent hooks (show,
//!   location change) on Explorer's process, filtered to the taskbar windows.
//! - **Launcher button** (`[dock] show_launcher_button`): a leading search button, then a divider.
//!   Middle click on an app opens a new window (as the menu's New window).
//! - **Running apps:** taskbar-style top-level windows, one icon per app (same identity as the
//!   active-app pill and the taskbar: window AUMID, package AUMID or exe path). Kept current by the shell hook
//!   (`RegisterShellHookWindow`: window created, destroyed, replaced); no polling.
//! - **Visibility** (`[dock] visibility`): `always_show` or `smart_hide` (hidden while the active
//!   window overlaps it). Every mode hides while a fullscreen app is on the dock's
//!   monitor. Foreground, move and resize events come from the AppBar hooks
//!   ([`on_windows_changed`]). The only timer is a 100ms cursor check (50ms during a dwell) that
//!   runs while the dock is hidden waiting for the bottom-edge push, or shown only because the
//!   pointer is on it.
//! - **Stacked monitors:** when a monitor below shares the dock monitor's bottom edge, the
//!   trigger strip is taller and needs [`DWELL`] of rest, so passing between the monitors does
//!   not flash the dock.
//!
//! The pure parts (placement, monitor choice, visibility and dwell, layout, merging, pin edits)
//! are unit tested. Window code is main thread only; a worker thread (COM STA) resolves apps and
//! icons. The model lives in an `Rc<RefCell>` that is never borrowed across a window call.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, ScreenToClient, MONITOR_DEFAULTTONULL};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, DeregisterShellHookWindow,
    DestroyWindow, EnumWindows, FindWindowExW, FindWindowW, GetAncestor, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetPropW, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, KillTimer, PostMessageW, RegisterClassExW,
    RegisterShellHookWindow, RegisterWindowMessageW, SetForegroundWindow, SetTimer, ShowWindow,
    ShowWindowAsync, SwitchToThisWindow, CHILDID_SELF, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW, GA_ROOTOWNER,
    GWL_EXSTYLE, GW_OWNER, OBJID_WINDOW, SW_HIDE,
    SW_MINIMIZE, SW_RESTORE, SW_SHOW,
    WINEVENT_OUTOFCONTEXT, WM_CLOSE,
    WM_TIMER, WNDCLASSEXW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::config::DockHover;
use crate::app::AppHandle;
use crate::config::{self, BarEdge, ConfigPayload, DockConfig, DockMonitor, DockVisibility, DockWidth, MAX_DOCK_PINNED};
use crate::dock_drop;
use crate::dock_menu::{self, FlyoutItem, FlyoutRow, MenuAnchor, PickOutcome};
use crate::dock_preview;
use crate::launcher::{self, Entry, History, Target};
use crate::logger;
use crate::monitor;
use crate::ui::draw::Painter;
use crate::ui::surface::{shared_graphics, ImageData};
use crate::ui::tokens::{spacing, Theme};
use crate::ui::window::{CursorKind, HitMap, PointerEvent, SurfaceWindow, WindowConfig, WindowCtx, WindowHandler, WindowMode};
use crate::ui::{DpiScale, Point, Rect, Size};

// ---------------------------------------------------------------------------
// Metrics (logical DIPs)
// ---------------------------------------------------------------------------

pub const DOCK_H: f32 = 52.0;
pub const DOCK_RADIUS: f32 = 14.0;
/// Gap between the pill and the edge of the work area.
pub const EDGE_GAP: f32 = 8.0;
pub const ICON: f32 = 32.0;
pub const ICON_GAP: f32 = 6.0;
#[cfg(test)]
pub const PAD_X: f32 = (DOCK_H - ICON) / 2.0;
const DIVIDER_W: f32 = 1.0;
const DOT: f32 = 4.0;
/// Gap between the icon and its indicator dots, and between dots.
const DOT_TOP_GAP: f32 = 4.0;
const DOT_GAP: f32 = 2.0;
const MAX_DOTS: usize = 3;
const RISE: f32 = 2.0;
pub const DWELL: Duration = Duration::from_millis(150);
/// Trigger strip height without a monitor below (the pointer stops at the edge).
pub(crate) const STRIP_EDGE_DIP: f32 = 2.0;
/// Trigger strip height above a shared edge (the pointer has to rest there for [`DWELL`]).
pub(crate) const STRIP_SHARED_DIP: f32 = 8.0;
pub(crate) const HOT_MARGIN_DIP: f32 = 4.0;
/// Minimum width of the reveal strip (and hot area), centred on the dock.
const REVEAL_MIN_DIP: f32 = 480.0;
/// A taskbar showing at most this much at the monitor bottom is hidden (auto-hide).
const TASKBAR_SLIVER_DIP: f32 = 4.0;
const SIDE_MARGIN_DIP: f32 = 16.0;
pub const POLL_MS: u32 = 100;
pub const POLL_DWELL_MS: u32 = 50;
const MAX_ITEMS: usize = 32;
pub const FALLBACK_PINS: usize = 6;

const HIT_PILL: u32 = 1;
const HIT_LAUNCHER: u32 = 2;
const HIT_POWER: u32 = 3;
const HIT_MORE: u32 = 4;
const HIT_ITEM_BASE: u32 = 100;
/// A press must travel this far before releasing on another icon reorders.
const DRAG_MIN_DIP: f32 = 10.0;
const SLIDE_ANIM: u32 = 1;
const HOVER_ANIM: u32 = 2;
const HOVER_TIME: Duration = Duration::from_millis(120);
/// Largest icon scale of `[dock] hover_effect = "magnify"`.
const MAGNIFY: f32 = 1.35;

/// The Dock's edge and size (DIPs). The layout is worked out along the edge ("x") and across it
/// ("y"); on a side edge it is transposed when painted and hit-tested.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub edge: BarEdge,
    /// Pill thickness: its height, or its width on a side edge.
    pub thick: f32,
    pub icon: f32,
    /// Between the pill and the edge of the work area.
    pub gap: f32,
    /// Spans the whole edge, flat on it with square corners.
    pub full: bool,
}

impl Default for Metrics {
    fn default() -> Self {
        Self { edge: BarEdge::Bottom, thick: DOCK_H, icon: ICON, gap: EDGE_GAP, full: false }
    }
}

impl Metrics {
    // Adapted from PixelPerch (MIT, (c) Rover1218)
    pub fn from_config(cfg: &DockConfig) -> Self {
        let thick = cfg.height.clamp(32, 72) as f32;
        let scale = cfg.icons.clamp(100, 150) as f32 / 100.0;
        let icon = (ICON * scale * (thick / DOCK_H)).min(thick - 16.0).round();
        let full = cfg.width == DockWidth::Full;
        let gap = if full { 0.0 } else { cfg.gap.clamp(0, 24) as f32 };
        Self { edge: cfg.edge, thick, icon, gap, full }
    }

    pub fn vertical(&self) -> bool {
        matches!(self.edge, BarEdge::Left | BarEdge::Right)
    }

    /// The screen edge is on the "+y" side of the layout frame (bottom, or right once transposed):
    /// indicator dots go toward it and a hovered icon rises away from it.
    fn edge_far(&self) -> bool {
        matches!(self.edge, BarEdge::Bottom | BarEdge::Right)
    }

    fn radius(&self) -> f32 {
        if self.full { 0.0 } else { DOCK_RADIUS }
    }

    /// Where the pill starts in the dock window (the gap is on the screen-edge side).
    fn pill_origin(&self) -> Point {
        match self.edge {
            BarEdge::Top => Point::new(0.0, self.gap),
            BarEdge::Left => Point::new(self.gap, 0.0),
            _ => Point::new(0.0, 0.0),
        }
    }

    /// Layout frame to pill frame.
    fn tr(&self, r: Rect) -> Rect {
        if self.vertical() { Rect::new(r.y, r.x, r.height, r.width) } else { r }
    }

    fn tr_pt(&self, p: Point) -> Point {
        if self.vertical() { Point::new(p.y, p.x) } else { p }
    }

    /// A point in the dock window (DIPs) in the layout frame.
    fn in_layout(&self, p: Point) -> Point {
        let o = self.pill_origin();
        self.tr_pt(Point::new(p.x - o.x, p.y - o.y))
    }

    /// The dock window's size for a layout `len` long: the pill plus the gap.
    fn window_size(&self, len: f32) -> Size {
        let across = self.thick + self.gap;
        if self.vertical() { Size::new(across, len) } else { Size::new(len, across) }
    }

    /// The pill's displacement at slide `offset` (0 = in place, 1 = hidden past the edge).
    fn slide(&self, offset: f32) -> Point {
        let d = offset * (self.thick + self.gap);
        match self.edge {
            BarEdge::Bottom => Point::new(0.0, d),
            BarEdge::Top => Point::new(0.0, -d),
            BarEdge::Left => Point::new(-d, 0.0),
            BarEdge::Right => Point::new(d, 0.0),
        }
    }
}

// ---------------------------------------------------------------------------
// Pure geometry: monitor choice and placement
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorSlot {
    pub name: String,
    pub bounds: RECT,
    pub work: RECT,
    pub dpi: u32,
    pub primary: bool,
}

impl From<&monitor::MonitorInfo> for MonitorSlot {
    fn from(m: &monitor::MonitorInfo) -> Self {
        Self {
            name: m.name.clone(),
            bounds: m.bounds,
            work: crate::widgets::effective_work_area(m),
            dpi: m.dpi,
            primary: m.is_primary,
        }
    }
}

/// The dock's monitor: the primary one, or the one reaching lowest on the desktop (ties: the
/// primary, then the leftmost). `All` places one dock per monitor; this is its first one.
pub fn select_monitor(mons: &[MonitorSlot], which: DockMonitor) -> Option<usize> {
    match which {
        DockMonitor::Primary | DockMonitor::Active | DockMonitor::All => {
            mons.iter().position(|m| m.primary).or(if mons.is_empty() { None } else { Some(0) })
        }
        DockMonitor::Secondary => mons.iter().position(|monitor| !monitor.primary).or_else(|| select_monitor(mons, DockMonitor::Primary)),
        DockMonitor::BottomMost => (0..mons.len()).max_by(|&a, &b| {
            let (ma, mb) = (&mons[a], &mons[b]);
            ma.bounds
                .bottom
                .cmp(&mb.bounds.bottom)
                .then(ma.primary.cmp(&mb.primary))
                .then(mb.bounds.left.cmp(&ma.bounds.left))
        }),
    }
}

/// `r` in a frame where `edge` is the bottom: the placement maths is written for the bottom edge
/// and every other edge is mapped onto it and back ([`from_bottom`]).
pub fn to_bottom(edge: BarEdge, r: RECT) -> RECT {
    match edge {
        BarEdge::Bottom => r,
        BarEdge::Top => RECT { left: r.left, top: -r.bottom, right: r.right, bottom: -r.top },
        BarEdge::Left => RECT { left: r.top, top: -r.right, right: r.bottom, bottom: -r.left },
        BarEdge::Right => RECT { left: r.top, top: r.left, right: r.bottom, bottom: r.right },
    }
}

/// Inverse of [`to_bottom`].
pub fn from_bottom(edge: BarEdge, r: RECT) -> RECT {
    match edge {
        BarEdge::Bottom => r,
        BarEdge::Top => RECT { left: r.left, top: -r.bottom, right: r.right, bottom: -r.top },
        BarEdge::Left => RECT { left: -r.bottom, top: r.left, right: -r.top, bottom: r.right },
        BarEdge::Right => RECT { left: r.top, top: r.left, right: r.bottom, bottom: r.right },
    }
}

/// The pointer is within `px` of `edge` of `bounds`.
pub fn near_edge(edge: BarEdge, bounds: RECT, p: POINT, px: i32) -> bool {
    match edge {
        BarEdge::Bottom => p.y >= bounds.bottom - px,
        BarEdge::Top => p.y < bounds.top + px,
        BarEdge::Left => p.x < bounds.left + px,
        BarEdge::Right => p.x >= bounds.right - px,
    }
}

/// True when another monitor starts exactly at `mons[idx]`'s bottom edge and overlaps the
/// horizontal span `left..right` (the pointer can pass through the trigger strip).
pub fn has_monitor_below(mons: &[MonitorSlot], idx: usize, left: i32, right: i32) -> bool {
    let bottom = mons[idx].bounds.bottom;
    mons.iter()
        .enumerate()
        .any(|(i, m)| i != idx && m.bounds.top == bottom && m.bounds.left < right && m.bounds.right > left)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub monitor: usize,
    pub monitor_name: String,
    pub dpi: u32,
    pub edge: BarEdge,
    /// The monitor's work area the dock sits in.
    pub work: RECT,
    /// The dock window: the pill plus the gap toward the edge, ending at the work-area edge, so
    /// a slide-out is clipped there and never shows on a neighbouring monitor.
    pub window: RECT,
    pub pill: RECT,
    /// Edge strip that reveals a hidden dock.
    pub strip: RECT,
    /// Area that keeps a revealed dock open (pill to the screen edge).
    pub hot: RECT,
    pub needs_dwell: bool,
}

/// How far an auto-hide taskbar on `m` that has popped up reaches above the work-area bottom
/// (px; 0 while it is hidden). A normal taskbar is already outside the work area, so it gives 0.
pub fn taskbar_lift(m: &MonitorSlot, taskbars: &[RECT]) -> i32 {
    // A hidden auto-hide taskbar keeps a 2px sliver on screen.
    let hidden_from = m.bounds.bottom - DpiScale::from_dpi(m.dpi).dip_to_px(TASKBAR_SLIVER_DIP);
    let mid = (m.bounds.top + m.bounds.bottom) / 2;
    taskbars
        .iter()
        .filter(|t| t.left < m.bounds.right && t.right > m.bounds.left && t.top >= mid && t.top < hidden_from)
        .map(|t| m.work.bottom - t.top)
        .max()
        .unwrap_or(0)
        .max(0)
}

/// `taskbars`: screen rects of the visible taskbars (an auto-hide one that pops up raises the dock).
#[cfg(test)]
pub fn place(mons: &[MonitorSlot], which: DockMonitor, width_dip: f32, taskbars: &[RECT]) -> Option<Placement> {
    let idx = select_monitor(mons, which)?;
    Some(place_on(mons, idx, width_dip, &Metrics::default(), taskbars))
}

/// The dock on `mons[idx]` at `m.edge`, `len_dip` long. Only a bottom dock follows an auto-hide
/// taskbar (`taskbars`).
fn place_on(mons: &[MonitorSlot], idx: usize, len_dip: f32, m: &Metrics, taskbars: &[RECT]) -> Placement {
    let e = m.edge;
    let canon: Vec<MonitorSlot> = mons
        .iter()
        .map(|x| MonitorSlot { bounds: to_bottom(e, x.bounds), work: to_bottom(e, x.work), ..x.clone() })
        .collect();
    let taskbars = if e == BarEdge::Bottom { taskbars } else { &[] };
    let c = place_bottom(&canon, idx, len_dip, m, taskbars);
    let back = |r| from_bottom(e, r);
    Placement {
        work: mons[idx].work,
        window: back(c.window),
        pill: back(c.pill),
        strip: back(c.strip),
        hot: back(c.hot),
        edge: e,
        ..c
    }
}

fn place_bottom(mons: &[MonitorSlot], idx: usize, len_dip: f32, metrics: &Metrics, taskbars: &[RECT]) -> Placement {
    let m = &mons[idx];
    let s = DpiScale::from_dpi(m.dpi);
    let work_w = m.work.right - m.work.left;
    let w = if metrics.full { work_w } else { s.dip_to_px(len_dip).min(work_w) };
    let h = s.dip_to_px(metrics.thick + metrics.gap);
    let bottom = m.work.bottom - taskbar_lift(m, taskbars).min((m.work.bottom - m.work.top - h).max(0));
    let left = m.work.left + (work_w - w) / 2;
    let window = RECT { left, top: bottom - h, right: left + w, bottom };
    let pill = RECT { bottom: window.top + s.dip_to_px(metrics.thick), ..window };
    let reveal_w = s.dip_to_px(REVEAL_MIN_DIP).max(w);
    let strip_left = ((pill.left + pill.right) / 2 - reveal_w / 2).max(m.bounds.left);
    let strip_right = (strip_left + reveal_w).min(m.bounds.right);
    let needs_dwell = has_monitor_below(mons, idx, strip_left, strip_right);
    let strip_h = s.dip_to_px(if needs_dwell { STRIP_SHARED_DIP } else { STRIP_EDGE_DIP });
    let strip = RECT { left: strip_left, top: m.bounds.bottom - strip_h, right: strip_right, bottom: m.bounds.bottom };
    let margin = s.dip_to_px(HOT_MARGIN_DIP);
    let hot = RECT {
        left: (pill.left - margin).min(strip.left),
        top: pill.top - margin,
        right: (pill.right + margin).max(strip.right),
        bottom: m.bounds.bottom,
    };
    Placement {
        monitor: idx,
        monitor_name: m.name.clone(),
        dpi: m.dpi,
        edge: BarEdge::Bottom,
        work: m.work,
        window,
        pill,
        strip,
        hot,
        needs_dwell,
    }
}

pub fn contains(r: RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

pub fn rects_overlap(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// `win` covers more than a sliver of `pill`. A borderless game on the monitor above reaches a
/// pixel past its own edge, which must not hide the bar of the monitor below.
pub fn overlaps_visibly(win: RECT, pill: RECT) -> bool {
    const BLEED: i32 = 2;
    let inner = RECT { left: pill.left + BLEED, top: pill.top + BLEED, right: pill.right - BLEED, bottom: pill.bottom - BLEED };
    rects_overlap(win, inner)
}

/// Smart hide: a window (visible frame `win`) hides the dock when it is maximised or snapped
/// under it, i.e. it overlaps the pill and is maximised or reaches the work-area edge the dock
/// sits on. A floating window that merely overlaps does not, unless it is the active one.
pub fn covers_dock(win: RECT, zoomed: bool, work: RECT, pill: RECT, edge: BarEdge) -> bool {
    const SLACK: i32 = 2;
    let (w, k) = (to_bottom(edge, win), to_bottom(edge, work));
    overlaps_visibly(win, pill) && (zoomed || w.bottom >= k.bottom - SLACK)
}

// ---------------------------------------------------------------------------
// Pure visibility: smart-hide, auto-hide and the edge dwell guard
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub mode: DockVisibility,
    /// A fullscreen app is on the dock's monitor.
    pub fullscreen: bool,
    /// The active window overlaps the dock's pill.
    pub overlapped: bool,
    pub cursor: Option<POINT>,
    pub strip: RECT,
    pub hot: RECT,
    pub needs_dwell: bool,
    /// The dock is on screen now (the pointer on a visible dock keeps it).
    pub was_shown: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub shown: bool,
    /// Cursor check interval while one is needed; `None` = no timer.
    pub poll_ms: Option<u32>,
}

#[derive(Debug, Default, Clone)]
pub struct AutoHide {
    in_strip_since: Option<Instant>,
    revealed: bool,
}

impl AutoHide {
    pub fn update(&mut self, s: &Sample, now: Instant) -> Decision {
        if s.fullscreen || s.mode == DockVisibility::AlwaysShow {
            *self = Self::default();
            return Decision {
                shown: !s.fullscreen,
                poll_ms: None,
            };
        }
        let in_strip = s.cursor.is_some_and(|p| contains(s.strip, p));
        let in_hot = s
            .cursor
            .is_some_and(|p| contains(s.hot, p) || contains(s.strip, p));
        if self.revealed && !in_hot {
            self.revealed = false;
        }
        if !self.revealed && s.was_shown && in_hot {
            // The pointer is on the visible dock (e.g. a click just opened a covering window).
            self.revealed = true;
        }
        if self.revealed {
            self.in_strip_since = None;
        } else if in_strip {
            let since = *self.in_strip_since.get_or_insert(now);
            if !s.needs_dwell || now.saturating_duration_since(since) >= DWELL {
                self.revealed = true;
                self.in_strip_since = None;
            }
        } else {
            self.in_strip_since = None;
        }
        let covered = s.overlapped;
        let poll_ms = match (covered, self.in_strip_since.is_some()) {
            (false, _) => None,
            (true, true) => Some(POLL_DWELL_MS),
            (true, false) => Some(POLL_MS),
        };
        Decision {
            shown: !covered || self.revealed,
            poll_ms,
        }
    }
}

// ---------------------------------------------------------------------------
// Pure layout and painting
// ---------------------------------------------------------------------------

/// Laid out along the dock ("x") and across it ("y", 0..`thick`), whatever its edge.
#[derive(Debug, Clone, PartialEq)]
pub struct DockLayout {
    pub width: f32,
    gap: f32,
    /// Pill thickness, and the padding before the first and after the last slot.
    thick: f32,
    pad: f32,
    /// The leading App Launcher button, when shown.
    pub launcher: Option<Rect>,
    /// Item slots (pinned, then running).
    pub slots: Vec<Rect>,
    /// 1px dividers: after the launcher button, and between pinned and running apps.
    pub dividers: Vec<f32>,
    /// The trailing Power button (`[dock] show_power_button`), after its own divider.
    pub power: Option<Rect>,
    /// The "more" button for running apps that did not fit, before the Power button.
    pub more: Option<Rect>,
}

/// An optional launcher button, then icon slots for `pinned` + `running` items; each divider
/// only when there is something on both sides of it.
#[cfg(test)]
pub fn layout_dock(launcher: bool, pinned: usize, running: usize) -> DockLayout {
    layout_slots(launcher, pinned, running, ICON, ICON_GAP, DOCK_H, PAD_X)
}

fn layout_slots(launcher: bool, pinned: usize, running: usize, icon: f32, gap: f32, thick: f32, pad: f32) -> DockLayout {
    let mut slots = Vec::with_capacity(pinned + running);
    let mut x = pad;
    let top = (thick - icon) / 2.0;
    let mut dividers = Vec::new();
    let mut launcher_slot = None;
    if launcher {
        launcher_slot = Some(Rect::new(x, top, icon, icon));
        x += icon + gap;
    }
    for i in 0..pinned + running {
        if (launcher && i == 0) || (i == pinned && pinned > 0) {
            dividers.push(x);
            x += DIVIDER_W + gap;
        }
        slots.push(Rect::new(x, top, icon, icon));
        x += icon + gap;
    }
    let width = if slots.is_empty() && !launcher { 0.0 } else { x - gap + pad };
    DockLayout { width, gap, thick, pad, launcher: launcher_slot, slots, dividers, power: None, more: None }
}

/// Width the Power button adds: its divider, a gap and one icon slot, plus the gap before it.
fn power_extra(icon: f32, gap: f32) -> f32 {
    gap + DIVIDER_W + gap + icon
}

/// Appends the "more" and Power buttons, each after its own divider, to a laid-out dock that
/// has something on it.
pub fn add_trailing(mut layout: DockLayout, more: bool, power: bool) -> DockLayout {
    let Some(icon) = layout.slots.first().or(layout.launcher.as_ref()).map(|r| r.width) else {
        return layout;
    };
    let top = (layout.thick - icon) / 2.0;
    for (wanted, is_more) in [(more, true), (power, false)] {
        if !wanted {
            continue;
        }
        let x = layout.width - layout.pad + layout.gap;
        layout.dividers.push(x);
        let slot = Rect::new(x + DIVIDER_W + layout.gap, top, icon, icon);
        layout.width = slot.right() + layout.pad;
        if is_more {
            layout.more = Some(slot);
        } else {
            layout.power = Some(slot);
        }
    }
    layout
}

/// [`fit_layout`] with the trailing buttons counted in the width budget: the Power button, and
/// a "more" button when running apps do not fit.
fn fit_layout_with_power(width: f32, launcher: bool, pinned: usize, running: usize, power: bool, m: &Metrics) -> DockLayout {
    let extra = power_extra(m.icon, ICON_GAP);
    let budget = |buttons: f32| width - extra * buttons;
    let first = fit_layout(budget(f32::from(u8::from(power))), launcher, pinned, running, m);
    if first.slots.len() >= pinned + running {
        return add_trailing(first, false, power);
    }
    let fitted = fit_layout(budget(f32::from(u8::from(power)) + 1.0), launcher, pinned, running, m);
    add_trailing(fitted, true, power)
}

// Adapted from PixelPerch (MIT, (c) Rover1218)
/// Stretches a fitted layout to `span` (DIPs) for `width = "full"`, centring all elements
/// along the dock. Leaves an empty layout or one already at least `span` wide untouched.
fn stretch_layout(mut layout: DockLayout, span: f32) -> DockLayout {
    if layout.width <= 0.0 || span <= layout.width {
        return layout;
    }
    let dx = (span - layout.width) / 2.0;
    let shift = |r: &mut Rect| r.x += dx;
    if let Some(r) = &mut layout.launcher {
        shift(r);
    }
    for r in &mut layout.slots {
        shift(r);
    }
    for x in &mut layout.dividers {
        *x += dx;
    }
    if let Some(r) = &mut layout.more {
        shift(r);
    }
    if let Some(r) = &mut layout.power {
        shift(r);
    }
    layout.width = span;
    layout
}

fn fit_layout(width: f32, launcher: bool, pinned: usize, running: usize, m: &Metrics) -> DockLayout {
    let budget = (width - 2.0 * SIDE_MARGIN_DIP).max(0.0);
    let cap = MAX_ITEMS.saturating_sub(usize::from(launcher)).max(pinned);
    let count = (pinned + running).min(cap);
    let pad = (m.thick - m.icon) / 2.0;
    // The last step shrinks icons by an eighth (32px -> 28px at the default size).
    let small = (m.icon * 0.875).round();
    let layouts = [(m.icon, ICON_GAP), (m.icon, 4.0), (m.icon, 2.0), (small, 2.0)];
    let layout_for = |count: usize, icon, gap| {
        layout_slots(launcher, pinned.min(count), count.saturating_sub(pinned), icon, gap, m.thick, pad)
    };
    for (icon, gap) in layouts {
        let layout = layout_for(count, icon, gap);
        if layout.width <= budget {
            return layout;
        }
    }
    (0..count)
        .rev()
        .map(|count| layout_for(count, small, 2.0))
        .find(|layout| layout.width <= budget)
        .unwrap_or_else(|| layout_slots(false, 0, 0, m.icon, ICON_GAP, m.thick, pad))
}

pub struct ItemView<'a> {
    pub icon: Option<&'a ImageData>,
    /// Open windows (0 = not running).
    pub windows: usize,
    pub active: bool,
    /// Icon-tinted glow colour behind the active icon (the bar pill's glow).
    pub glow: Option<D2D1_COLOR_F>,
    /// The app asked for attention (a flashing taskbar button): larger accent dots.
    pub flash: bool,
}

/// Indicator dot centres beside `slot` on the screen-edge side (`far`: below it in the layout
/// frame): none when not running, one per window up to three.
pub fn indicator_dots(slot: Rect, windows: usize, far: bool) -> Vec<Point> {
    let n = windows.min(MAX_DOTS);
    let span = n as f32 * DOT + n.saturating_sub(1) as f32 * DOT_GAP;
    let cy = if far { slot.bottom() + DOT_TOP_GAP + DOT / 2.0 } else { slot.y - DOT_TOP_GAP - DOT / 2.0 };
    let x0 = slot.x + (slot.width - span) / 2.0 + DOT / 2.0;
    (0..n).map(|k| Point::new(x0 + k as f32 * (DOT + DOT_GAP), cy)).collect()
}

/// The icon slot under a point (DIPs, layout frame): the slot plus half the gap on each side,
/// the full pill thickness (the same area as its hit region).
pub fn slot_at(layout: &DockLayout, pt: Point) -> Option<usize> {
    layout.slots.iter().position(|s| in_slot(layout, *s, pt))
}

/// The point is on the launcher button (same hit area as an icon slot).
pub fn launcher_at(layout: &DockLayout, pt: Point) -> bool {
    layout.launcher.is_some_and(|s| in_slot(layout, s, pt))
}

/// The point is on the "more" button.
pub fn more_at(layout: &DockLayout, pt: Point) -> bool {
    layout.more.is_some_and(|s| in_slot(layout, s, pt))
}

/// The point is on the Power button.
pub fn power_at(layout: &DockLayout, pt: Point) -> bool {
    layout.power.is_some_and(|s| in_slot(layout, s, pt))
}

fn in_slot(layout: &DockLayout, slot: Rect, pt: Point) -> bool {
    let r = slot_hit_rect(layout, slot);
    pt.x >= r.x && pt.x < r.right() && pt.y >= r.y && pt.y < r.bottom()
}

fn slot_hit_rect(layout: &DockLayout, slot: Rect) -> Rect {
    slot.inset(-layout.gap / 2.0, -(layout.thick - slot.height) / 2.0)
}

/// Scale of the icon centred at `centre` while the pointer is at `pointer` (both along the Dock):
/// largest under the pointer, back to 1 two slots away. Capped so it stays inside the pill.
fn magnify_scale(m: &Metrics, centre: f32, pointer: f32, pitch: f32, amount: f32) -> f32 {
    let max = MAGNIFY.min(1.0 + (m.thick - m.icon - 2.0).max(0.0) / 2.0 / m.icon);
    let d = ((pointer - centre).abs() / (2.0 * pitch)).min(1.0);
    let fall = (d * std::f32::consts::FRAC_PI_2).cos().powi(2);
    1.0 + (max - 1.0) * fall * amount
}

/// Paints the pill at the origin (live window and gallery). `hover` raises that icon by 2px
/// when `rise` (Windows animations on). `launcher` adds the leading search button (the bar's
/// 16px search icon in ink).
#[cfg(test)]
pub fn paint_dock(
    p: &Painter<'_>,
    theme: &Theme,
    launcher: bool,
    items: &[ItemView<'_>],
    pinned: usize,
    hover: Option<usize>,
    rise: bool,
) -> Result<()> {
    // The sample sheets show the Dock as shipped: with its Power button.
    let layout = add_trailing(layout_dock(launcher, pinned.min(items.len()), items.len().saturating_sub(pinned)), false, true);
    paint_layout(p, theme, &Metrics::default(), &layout, items, hover, rise, None)
}

/// Paints the pill at the origin in the pill frame (`m` transposes a side-edge dock).
#[allow(clippy::too_many_arguments)]
fn paint_layout(
    p: &Painter<'_>,
    theme: &Theme,
    m: &Metrics,
    layout: &DockLayout,
    items: &[ItemView<'_>],
    hover: Option<usize>,
    rise: bool,
    magnify: Option<(f32, f32)>,
) -> Result<()> {
    let pal = &theme.palette;
    let radius = m.radius();
    let pill = m.tr(Rect::new(0.0, 0.0, layout.width, layout.thick));
    p.fill_rounded_rect(pill, radius, pal.surface())?;
    for x in &layout.dividers {
        let (a, b) = (Point::new(x + 0.5, 12.0), Point::new(x + 0.5, layout.thick - 12.0));
        p.draw_line(m.tr_pt(a), m.tr_pt(b), DIVIDER_W, pal.line)?;
    }
    let glyph_rect = |slot: Rect| {
        let s = 16.0;
        m.tr(Rect::new(slot.x + (slot.width - s) / 2.0, slot.y + (slot.height - s) / 2.0, s, s))
    };
    if let Some(slot) = layout.launcher {
        p.draw_icon(crate::ui::draw::Icon::Search, glyph_rect(slot), pal.ink)?;
    }
    if let Some(slot) = layout.more {
        p.draw_icon(crate::ui::draw::Icon::More, glyph_rect(slot), pal.ink)?;
    }
    if let Some(slot) = layout.power {
        p.draw_icon(crate::ui::draw::Icon::Power, glyph_rect(slot), pal.ink)?;
    }
    let lift = if m.edge_far() { -RISE } else { RISE };
    for (i, (item, slot)) in items.iter().zip(&layout.slots).enumerate() {
        let dy = if rise && hover == Some(i) { lift } else { 0.0 };
        let s = magnify.map_or(1.0, |(pointer, amount)| {
            magnify_scale(m, slot.x + slot.width / 2.0, pointer, slot.width + layout.gap, amount)
        });
        // Grown from the screen-edge side, so the indicator dots stay clear.
        let (w, h) = (slot.width * s, slot.height * s);
        let y = if m.edge_far() { slot.bottom() - h } else { slot.y };
        let r = m.tr(Rect::new(slot.x + (slot.width - w) / 2.0, y + dy, w, h));
        if item.active {
            let glow = item.glow.unwrap_or(crate::active_window::FALLBACK_GLOW_COLOR);
            let centre = Point::new(r.x + r.width / 2.0, r.y + r.height / 2.0);
            p.draw_radial_glow(pill, radius, centre, r.width * 1.1, glow, crate::bar::app_glow_peak(pal))?;
        }
        match item.icon {
            Some(img) => p.draw_image(img, r, 0.0)?,
            None => p.fill_rounded_rect(r.inset(3.0, 3.0), 7.0, pal.line)?,
        }
        let dot = if item.active || item.flash { pal.accent } else { pal.muted };
        let dot_r = if item.flash { DOT * 0.75 } else { DOT / 2.0 };
        for c in indicator_dots(*slot, item.windows.max(usize::from(item.flash)), m.edge_far()) {
            p.fill_circle(m.tr_pt(c), dot_r, dot)?;
        }
    }
    p.stroke_rounded_rect(pill, radius, spacing::BORDER_WIDTH, pal.line)
}

// ---------------------------------------------------------------------------
// Pure items: pinned resolution, merging, pin edits
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DockItem {
    /// Stable identity (app key for running groups or launcher entry id for pins). Menus and clicks
    /// address the app by this, not by its slot, so a refresh in between cannot retarget them.
    pub key: String,
    pub name: String,
    pub icon: Option<Arc<ImageData>>,
    /// The launcher entry (pinned items; running items that the index knows).
    pub entry: Option<Arc<Entry>>,
    pin_specs: Vec<String>,
    /// Open windows in first-seen order.
    pub windows: Vec<isize>,
    pub glow: Option<D2D1_COLOR_F>,
}

#[derive(Debug, Clone)]
pub struct Running {
    pub key: String,
    candidates: IdentityKeys,
    pub name: String,
    pub icon: Option<Arc<ImageData>>,
    pub windows: Vec<isize>,
}

#[derive(Debug, Default, Clone)]
struct IdentityKeys(Vec<String>);

impl IdentityKeys {
    fn new(aumid: Option<&str>, executable: Option<&str>) -> Self {
        let aumid = aumid
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_lowercase);
        let mut keys = Vec::new();
        if let Some(id) = &aumid {
            keys.push(format!("aumid:{id}"));
        }
        // Chromium web apps share a browser executable but have independent window identities.
        if aumid.as_deref().is_some_and(|id| id.contains("._crx_")) {
            return Self(keys);
        }
        let Some(path) = executable.and_then(normalize_executable) else {
            return Self(keys);
        };
        let name = path.rsplit('\\').next().unwrap_or(&path);
        let generic = is_generic_host(name);
        if !generic {
            keys.push(format!("exe_name:{name}"));
        }
        if !generic || aumid.is_none() {
            keys.push(format!("exe_path:{path}"));
        }
        if let Some(root) = squirrel_root(&path) {
            keys.push(format!("squirrel:{root}"));
        }
        Self(keys)
    }

    fn extend(&mut self, other: Self) {
        for key in other.0 {
            if !self.0.contains(&key) {
                self.0.push(key);
            }
        }
    }

    fn match_strength(&self, other: &Self) -> Option<MatchStrength> {
        self.0
            .iter()
            .filter(|key| other.0.contains(key))
            .map(|key| match_strength(key))
            .max()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MatchStrength {
    ExeName,
    ExePath,
    Aumid,
}

fn is_generic_host(name: &str) -> bool {
    matches!(
        name,
        "applicationframehost.exe"
            | "wwahost.exe"
            | "cmd.exe"
            | "conhost.exe"
            | "rundll32.exe"
            | "dllhost.exe"
            | "wscript.exe"
            | "cscript.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "svchost.exe"
            | "mshta.exe"
            | "java.exe"
            | "javaw.exe"
            | "chrome_proxy.exe"
            | "msedge_proxy.exe"
            | "update.exe"
    )
}

// Adapted from PixelPerch (MIT, (c) Rover1218)
/// Install root of a Squirrel-style self-updating app (Discord, Slack, ...): matches both
/// `<root>\update.exe` and `<root>\app-<ver>\<name>.exe` (excluding generic host names).
fn squirrel_root(normalized_path: &str) -> Option<&str> {
    let (parent, name) = normalized_path.rsplit_once('\\')?;
    if name == "update.exe" && !parent.is_empty() {
        return Some(parent);
    }
    if is_generic_host(name) {
        return None;
    }
    let (root, dir) = parent.rsplit_once('\\')?;
    let ver = dir.strip_prefix("app-")?;
    (ver.starts_with(|c: char| c.is_ascii_digit()) && !root.is_empty()).then_some(root)
}

fn match_strength(key: &str) -> MatchStrength {
    if key.starts_with("aumid:") {
        MatchStrength::Aumid
    } else if key.starts_with("exe_path:") || key.starts_with("squirrel:") {
        MatchStrength::ExePath
    } else {
        MatchStrength::ExeName
    }
}

fn normalize_executable(raw: &str) -> Option<String> {
    let text = raw.trim().replace('/', "\\");
    let path = Path::new(&text);
    if !path.is_absolute() || !path.extension()?.eq_ignore_ascii_case("exe") {
        return None;
    }
    // Resolve installed local executables (including short names and symlinks). Avoid
    // opening UNC targets during indexing and fall back to lexical normalization for stale links.
    let unc = text.starts_with(r"\\") && !text.starts_with(r"\\?\")
        || text.to_ascii_lowercase().starts_with(r"\\?\unc\");
    let path = (!unc)
        .then(|| std::fs::canonicalize(path).ok())
        .flatten()
        .or_else(|| std::path::absolute(path).ok())?;
    let lower = path.to_string_lossy().to_lowercase();
    if let Some(path) = lower.strip_prefix(r"\\?\unc\") {
        return Some(format!(r"\\{path}"));
    }
    Some(lower.strip_prefix(r"\\?\").unwrap_or(&lower).to_owned())
}

fn same_name(a: &str, b: &str) -> bool {
    launcher::fold_query(a) == launcher::fold_query(b)
}

/// Starter pins by category (index names on Windows 11; File Explorer is a Start Menu
/// shortcut, Terminal and Notepad are Store apps). First installed name per category wins.
const STARTER_PINS: [&[&str]; 4] = [
    &["File Explorer"],
    &["Google Chrome", "Microsoft Edge", "Brave", "Firefox", "Mozilla Firefox", "Opera", "Opera GX", "Vivaldi"],
    &["Terminal", "Windows Terminal", "Windows PowerShell", "Command Prompt"],
    &["Visual Studio Code", "Cursor", "Notepad++", "Notepad"],
];
const STARTER_BELOW: usize = 4;

/// Without an explicit list, keep the history and starter-category defaults.
fn default_pins(index: &[Arc<Entry>], history: &History, browser: Option<&str>) -> Vec<Arc<Entry>> {
    let mut out: Vec<Arc<Entry>> = launcher::rank(index, "", history)
        .into_iter()
        .map(|i| index[i].clone())
        .filter(|e| history.get(&e.id).is_some_and(|r| r.count > 0))
        .take(FALLBACK_PINS)
        .collect();
    if out.len() < STARTER_BELOW {
        for names in STARTER_PINS {
            let preferred = browser.filter(|b| names.iter().any(|n| same_name(n, b)));
            let taken = out.iter().any(|e| names.iter().any(|n| same_name(n, &e.name)));
            let pick = preferred.into_iter().chain(names.iter().copied()).find_map(|n| index.iter().find(|e| same_name(&e.name, n)));
            if let Some(e) = pick.filter(|e| !taken && !out.iter().any(|o| o.id == e.id)) {
                out.push(e.clone());
            }
        }
        out.truncate(FALLBACK_PINS);
    }
    out
}

fn indexed_pin<'a>(spec: &str, index: &'a [Arc<Entry>], keys: &HashMap<String, IdentityKeys>) -> Option<&'a Arc<Entry>> {
    if let Some(entry) = index.iter().find(|entry| same_name(&entry.name, spec)) {
        return Some(entry);
    }
    let path = Path::new(spec);
    let key = if path.is_absolute() {
        format!("exe_path:{}", normalize_executable(spec)?)
    } else if is_executable_filename(path) {
        format!("exe_name:{}", spec.to_lowercase())
    } else {
        format!("aumid:{}", spec.to_lowercase())
    };
    index.iter().find(|entry| keys.get(&entry.id).is_some_and(|keys| {
        keys.0.contains(&key) || key.strip_prefix("exe_name:").is_some_and(|name| {
            keys.0.iter().any(|item| item.strip_prefix("exe_path:")
                .is_some_and(|path| path.rsplit('\\').next() == Some(name)))
        })
    }))
}

fn is_executable_filename(path: &Path) -> bool {
    path.file_name() == Some(path.as_os_str())
        && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

fn local_executable(path: &Path) -> bool {
    launcher::is_local_absolute(path)
        && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        && path.is_file()
}

fn registered_executable(name: &str) -> Option<PathBuf> {
    use windows::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    };
    let key: Vec<u16> = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{name}")
        .encode_utf16().chain([0]).collect();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let mut value = vec![0u16; 32768];
        let mut len = std::mem::size_of_val(value.as_slice()) as u32;
        let status = unsafe {
            RegGetValueW(root, PCWSTR(key.as_ptr()), PCWSTR::null(), RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                None, Some(value.as_mut_ptr().cast()), Some(&mut len))
        };
        if status.is_ok() {
            let path = String::from_utf16_lossy(&value[..(len as usize / 2).saturating_sub(1)]);
            let path = PathBuf::from(path.trim().trim_matches('"'));
            if local_executable(&path) {
                return Some(path);
            }
        }
    }
    None
}

fn executable_pin(path: PathBuf) -> Option<Entry> {
    if !local_executable(&path) {
        return None;
    }
    // Keep the original Windows path for ShellExecute and shell icon extraction.
    let name = crate::active_window::query_file_description(&path.to_string_lossy())
        .or_else(|| path.file_stem().map(|name| name.to_string_lossy().into_owned()))?;
    Some(Entry::new(&name, Target::Executable(path)))
}

fn resolve_unindexed_pin(spec: &str) -> Option<Entry> {
    let path = Path::new(spec);
    if path.is_absolute() {
        return executable_pin(path.to_owned());
    }
    if is_executable_filename(path) {
        let from_path = || std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths).map(|dir| dir.join(path)).find(|file| local_executable(file))
        });
        let from_windows = || std::env::var_os("SystemRoot").and_then(|root| {
            let root = PathBuf::from(root);
            [root.join("System32"), root]
                .into_iter()
                .map(|dir| dir.join(path))
                .find(|file| local_executable(file))
        });
        return registered_executable(spec)
            .or_else(from_windows)
            .or_else(from_path)
            .and_then(executable_pin);
    }
    launcher::resolve_app_id(spec)
}

/// Launcher name of the default web browser (from its `https` ProgId), if it is a known one.
fn default_browser() -> Option<&'static str> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let mut buf = [0u16; 128];
    let mut len = std::mem::size_of_val(&buf) as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice"),
            w!("ProgId"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if err.is_err() {
        return None;
    }
    let prog = String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]);
    const KNOWN: [(&str, &str); 6] = [
        ("ChromeHTML", "Google Chrome"),
        ("MSEdgeHTM", "Microsoft Edge"),
        ("BraveHTML", "Brave"),
        ("FirefoxURL", "Firefox"),
        ("Opera", "Opera"),
        ("VivaldiHTM", "Vivaldi"),
    ];
    KNOWN.iter().find(|(p, _)| prog.starts_with(p)).map(|(_, n)| *n)
}

type PinnedItem = (Arc<Entry>, IdentityKeys, Option<Arc<ImageData>>);

/// Collect each running group into its strongest pin match before appending unpinned groups.
fn merge_items(
    pinned: Vec<PinnedItem>,
    running: Vec<Running>,
    index_by_key: &HashMap<String, Arc<Entry>>,
    max: usize,
) -> (Vec<DockItem>, usize) {
    let (mut items, pin_keys): (Vec<_>, Vec<_>) = pinned
        .into_iter()
        .take(max)
        .map(|(entry, keys, icon)| {
            (
                DockItem {
                    key: format!("pin:{}", entry.id),
                    name: entry.name.clone(),
                    icon,
                    entry: Some(entry),
                    pin_specs: Vec::new(),
                    windows: Vec::new(),
                    glow: None,
                },
                keys,
            )
        })
        .unzip();
    let pinned_count = items.len();
    for group in running {
        // Iterating backwards lets the earlier pin win a tie without sacrificing match precision.
        let best_pin = pin_keys
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(i, keys)| {
                keys.match_strength(&group.candidates)
                    .map(|strength| (i, strength))
            })
            .max_by_key(|&(_, strength)| strength);
        if let Some((i, _)) = best_pin {
            let item = &mut items[i];
            item.windows.extend(group.windows);
            if item.icon.is_none() {
                item.icon = group.icon;
            }
        } else if items.len() < max {
            let entry = group
                .candidates
                .0
                .iter()
                .filter_map(|key| {
                    index_by_key
                        .get(key)
                        .map(|entry| (match_strength(key), entry))
                })
                .max_by_key(|&(strength, _)| strength)
                .map(|(_, entry)| entry.clone());
            items.push(DockItem {
                entry,
                pin_specs: Vec::new(),
                key: group.key,
                name: group.name,
                icon: group.icon,
                windows: group.windows,
                glow: None,
            });
        }
    }
    (items, pinned_count)
}

/// "Apps on this screen only": keeps each window `keep` accepts. A pinned app stays (with no
/// windows it is just a launcher); a running-only app with no window left goes.
pub fn filter_items(raw: &[DockItem], pinned: usize, keep: impl Fn(isize) -> bool) -> (Vec<DockItem>, usize) {
    let mut out = Vec::new();
    let mut kept_pinned = 0;
    for (i, item) in raw.iter().enumerate() {
        let mut item = item.clone();
        item.windows.retain(|&h| keep(h));
        if i < pinned {
            kept_pinned += 1;
        } else if item.windows.is_empty() {
            continue;
        }
        out.push(item);
    }
    (out, kept_pinned)
}

/// Pin specs found in the taskbar that the Dock does not pin yet, appended in order and capped.
pub fn merge_pin_specs(current: &[String], found: &[String], max: usize) -> Vec<String> {
    let mut out = current.to_vec();
    for spec in found {
        let dup = out.iter().any(|c| c.eq_ignore_ascii_case(spec) || same_name(c, spec));
        if !dup && out.len() < max {
            out.push(spec.clone());
        }
    }
    out
}

/// Executables pinned to the Windows taskbar, from its shortcut folder (the folder keeps no
/// order, so they come sorted by shortcut name). Explorer and store-app shortcuts are skipped:
/// the Dock pins by executable.
fn taskbar_pin_specs(launcher_names: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for link in taskbar_pin_links() {
        if let Some(Some(spec)) = link_spec(&link, launcher_names) {
            if !out.contains(&spec) {
                out.push(spec);
            }
        }
    }
    out
}

fn taskbar_pin_dir() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(Path::new(&appdata).join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"))
}

/// The taskbar's pinned shortcuts, sorted by name.
fn taskbar_pin_links() -> Vec<PathBuf> {
    let Some(read) = taskbar_pin_dir().and_then(|d| std::fs::read_dir(d).ok()) else {
        return Vec::new();
    };
    let mut links: Vec<PathBuf> = read
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .collect();
    links.sort();
    links
}

/// What one taskbar shortcut pins ([`classify_pin`]); `None` while it cannot be read yet.
fn link_spec(link: &Path, launcher_names: &[String]) -> Option<Option<String>> {
    let stem = link.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let id = launcher::shortcut_identity(link)?;
    let exe = id.executable.filter(|e| local_executable(Path::new(e)));
    Some(classify_pin(&stem, exe.as_deref(), launcher_names))
}

// Adapted from PixelPerch (MIT, (c) Rover1218)
/// Taskbar shortcuts seen this session. It only grows, so a pin the user removed from the Dock
/// comes back only if it is pinned to the Windows taskbar anew in a later session.
/// shortcut: kept in memory, so pins made while Margin is not running are not picked up; a saved
/// list would need a new config key or data file.
static SEEN_PINS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// The shortcut names in `now` that `seen` has not had, in order.
pub fn unseen_pins(seen: &HashSet<String>, now: &[String]) -> Vec<String> {
    now.iter().filter(|n| !seen.contains(&n.to_lowercase())).cloned().collect()
}

fn link_name(link: &Path) -> String {
    link.file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Takes the session's first look at the taskbar pins and starts watching the folder (once per
/// process; a change notification, no polling).
fn watch_taskbar_pins() {
    {
        let mut seen = SEEN_PINS.lock().unwrap_or_else(|p| p.into_inner());
        if seen.is_some() {
            return;
        }
        *seen = Some(taskbar_pin_links().iter().map(|l| link_name(l)).collect());
    }
    let Some(dir) = taskbar_pin_dir() else { return };
    let spawned = std::thread::Builder::new().name("dock-pins".into()).spawn(move || {
        use windows::Win32::Storage::FileSystem::{
            FindFirstChangeNotificationW, FindNextChangeNotification, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
        };
        use windows::Win32::System::Threading::{WaitForSingleObject, INFINITE};
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let Ok(h) = (unsafe { FindFirstChangeNotificationW(PCWSTR(wide.as_ptr()), false, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE) }) else {
            logger::info("dock: the taskbar pin folder cannot be watched; new taskbar pins are not added");
            return;
        };
        loop {
            if unsafe { WaitForSingleObject(h, INFINITE) }.0 != 0 {
                return;
            }
            post(sync_taskbar_pins);
            if unsafe { FindNextChangeNotification(h) }.is_err() {
                return;
            }
        }
    });
    if let Err(e) = spawned {
        logger::warn(format!("dock: pin watcher failed: {e}"));
    }
}

/// The taskbar pin folder changed: pins that are new this session join the Dock's pins.
fn sync_taskbar_pins() {
    if !running() {
        return;
    }
    let names = launcher_app_names().unwrap_or_default();
    let links = taskbar_pin_links();
    let found: Vec<String> = {
        let mut guard = SEEN_PINS.lock().unwrap_or_else(|p| p.into_inner());
        let Some(seen) = guard.as_mut() else { return };
        let now: Vec<String> = links.iter().map(|l| link_name(l)).collect();
        let fresh = unseen_pins(seen, &now);
        let mut found = Vec::new();
        for link in links.iter().filter(|l| fresh.contains(&link_name(l))) {
            // A shortcut still being written is left unseen for the next notification.
            if let Some(spec) = link_spec(link, &names) {
                seen.insert(link_name(link));
                found.extend(spec);
            }
        }
        found
    };
    // Without a `[dock] pinned` key the first-run import takes every taskbar pin anyway.
    let Some(current) = config::current_payload().config.dock.pinned else { return };
    let merged = merge_pin_specs(&current, &found, MAX_DOCK_PINNED);
    if merged.len() > current.len() {
        let array: toml_edit::Array = merged.iter().map(String::as_str).collect();
        match config::update_config_key("dock", "pinned", array) {
            Ok(_) => logger::info(format!("dock: added {} new taskbar pin(s)", merged.len() - current.len())),
            Err(e) => logger::warn(format!("dock: could not save new taskbar pins: {e}")),
        }
    }
}

/// What to pin for one taskbar shortcut. A Chromium web app (Brave, Chrome, Edge) points at the
/// shared `chrome_proxy.exe` launcher, so it is pinned by the shortcut's own name, and only when
/// the App Launcher knows an app of that name; a bare proxy never becomes a pin. Explorer is
/// skipped. Anything else is pinned by its executable.
pub fn classify_pin(link_name: &str, exe: Option<&str>, launcher_names: &[String]) -> Option<String> {
    let exe = exe?;
    let file = Path::new(exe).file_name()?.to_string_lossy().to_ascii_lowercase();
    match file.as_str() {
        "explorer.exe" => None,
        "chrome_proxy.exe" | "msedge_proxy.exe" | "brave_proxy.exe" => launcher_names
            .iter()
            .find(|n| same_name(n, link_name.trim()))
            .filter(|_| !link_name.trim().is_empty())
            .cloned(),
        _ => Some(exe.to_owned()),
    }
}

fn launcher_app_names() -> Option<Vec<String>> {
    launcher::snapshot().map(|index| index.iter().map(|e| e.name.clone()).collect())
}

/// Settings action: adds the taskbar's pinned apps to the Dock.
pub fn import_taskbar_pins() {
    let found = taskbar_pin_specs(&launcher_app_names().unwrap_or_default());
    if found.is_empty() {
        logger::info("dock: no Windows taskbar pins to import");
        return;
    }
    let current: Vec<String> = lead_id()
        .and_then(|id| dock_ref(id, |d| Some(current_pins(d))))
        .or_else(|| config::current_payload().config.dock.pinned)
        .unwrap_or_default();
    let merged = merge_pin_specs(&current, &found, MAX_DOCK_PINNED);
    let array: toml_edit::Array = merged.iter().map(String::as_str).collect();
    match config::update_config_key("dock", "pinned", array) {
        Ok(_) => logger::info(format!("dock: imported {} taskbar pin(s)", merged.len().saturating_sub(current.len()))),
        Err(e) => logger::warn(format!("dock: could not save imported pins: {e}")),
    }
}

/// First run with no `[dock] pinned` key: take the Windows taskbar's pins once. Writing the key
/// is what makes it one-time; a user with no taskbar pins keeps the starter set.
fn auto_import_pins(cfg: &DockConfig) {
    if cfg.pinned.is_none() {
        post(|| {
            // Web apps are matched by name against the App Launcher, so wait for its index
            // (`index_updated` calls this again).
            let Some(names) = launcher_app_names() else { return };
            if config::current_payload().config.dock.pinned.is_none() {
                let found = taskbar_pin_specs(&names);
                if !found.is_empty() {
                    let list = merge_pin_specs(&[], &found, MAX_DOCK_PINNED);
                    let array: toml_edit::Array = list.iter().map(String::as_str).collect();
                    let _ = config::update_config_key("dock", "pinned", array);
                    logger::info("dock: imported the Windows taskbar pins once");
                }
            }
        });
    }
}

/// The AppBar reservation is opt-in and only meaningful while the Dock stays put.
pub fn reserve_wanted(cfg: &DockConfig) -> bool {
    cfg.enabled && cfg.reserve_space && cfg.visibility == DockVisibility::AlwaysShow
}

/// The strip along `edge` of `bounds` that the Dock reserves, `thickness` px deep.
pub fn reserve_rect(bounds: RECT, thickness: i32, edge: BarEdge) -> RECT {
    let b = to_bottom(edge, bounds);
    from_bottom(edge, RECT { top: b.bottom - thickness.max(0), ..b })
}

/// `work` with the Dock's own `reserved` px on `edge` given back (never past the monitor).
pub fn unreserved_work(work: RECT, bounds: RECT, reserved: i32, edge: BarEdge) -> RECT {
    let (w, b) = (to_bottom(edge, work), to_bottom(edge, bounds));
    from_bottom(edge, RECT { bottom: (w.bottom + reserved).min(b.bottom), ..w })
}

const APPBAR_CALLBACK: u32 = 0x8007;

/// Registers, moves or removes the Dock's AppBar (its host window) so windows keep clear of it.
/// The host window is recorded in margin-guard's file BEFORE `ABM_NEW`, so a crash still releases the
/// space; with one dock per monitor each AppBar is recorded.
fn sync_reservation(dock: &mut Dock, placement: Option<&Placement>, bounds: Option<RECT>) {
    use windows::Win32::UI::Shell::{SHAppBarMessage, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_SETPOS, APPBARDATA};
    let want = reserve_wanted(&dock.cfg).then_some(()).and(placement).zip(bounds);
    let hwnd = dock.host;
    let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() };
    match want {
        Some((p, bounds)) if !hwnd.0.is_null() => {
            let thickness = to_bottom(p.edge, p.window);
            let thickness = thickness.bottom - thickness.top;
            let mut rc = reserve_rect(bounds, thickness, p.edge);
            if dock.reserved.as_ref().is_some_and(|(n, e, r)| *n == p.monitor_name && *e == p.edge && *r == rc) {
                return;
            }
            unsafe {
                if dock.reserved.is_none() {
                    // Unrecorded reservations would outlive a crash: retry on the next pass.
                    if !crate::guard::set_dock_appbar(hwnd.0 as isize, true) {
                        return;
                    }
                    abd.uCallbackMessage = APPBAR_CALLBACK;
                    SHAppBarMessage(ABM_NEW, &mut abd);
                }
                abd.uEdge = match p.edge {
                    BarEdge::Bottom => ABE_BOTTOM,
                    BarEdge::Top => ABE_TOP,
                    BarEdge::Left => ABE_LEFT,
                    BarEdge::Right => ABE_RIGHT,
                };
                abd.rc = rc;
                SHAppBarMessage(ABM_QUERYPOS, &mut abd);
                // The query may move the strip inward (another reservation on that edge, such as
                // the Topbar); the thickness stays.
                let mut c = to_bottom(p.edge, abd.rc);
                c.top = c.bottom - thickness;
                abd.rc = from_bottom(p.edge, c);
                SHAppBarMessage(ABM_SETPOS, &mut abd);
                rc = abd.rc;
            }
            logger::info("dock: reserving screen space");
            dock.reserved = Some((p.monitor_name.clone(), p.edge, rc));
        }
        _ => release_reservation(dock),
    }
}

fn release_reservation(dock: &mut Dock) {
    use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_REMOVE, APPBARDATA};
    if dock.reserved.take().is_some() {
        let hwnd = dock.host;
        let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() };
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
        crate::guard::set_dock_appbar(hwnd.0 as isize, false);
        logger::info("dock: screen space released");
    }
}

/// Moves the element at `from` to `to` (the drop slot), shifting the ones between.
pub fn move_to<T>(list: &mut Vec<T>, from: usize, to: usize) {
    if from < list.len() && to < list.len() && from != to {
        let item = list.remove(from);
        list.insert(to, item);
    }
}

/// What a drag that ended at `pos` (window DIPs) does.
#[derive(Debug, PartialEq)]
enum DropPlan {
    /// Pinned icon `from` takes pinned slot `to` (saved).
    Pins(usize, usize),
    /// Running app `from` takes running slot `to` (kept while the app runs).
    Running(usize, usize),
}

/// The drop slot comes from the pointer's position, not from the pressed icon: the pointer
/// event's id is always the icon the press began on. Pins and running apps never cross.
fn drop_plan(layout: &DockLayout, metrics: &Metrics, pinned: usize, from: usize, start: Point, pos: Point) -> Option<DropPlan> {
    let to = slot_at(layout, metrics.in_layout(pos))?;
    let moved = (pos.x - start.x).hypot(pos.y - start.y) > DRAG_MIN_DIP;
    if !moved || from == to {
        None
    } else if from < pinned && to < pinned {
        Some(DropPlan::Pins(from, to))
    } else if from >= pinned && to >= pinned {
        Some(DropPlan::Running(from, to))
    } else {
        None
    }
}

/// Running apps dragged onto another running app: (dragged key, drop key), applied by the
/// worker to its running order, which then holds until the app closes.
static PENDING_MOVES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Moves the running app `from` into the slot of `to` (by key; unknown keys do nothing).
pub fn move_running(list: &mut Vec<Running>, from: &str, to: &str) {
    let at = |k: &str| list.iter().position(|r| r.key == k);
    if let (Some(f), Some(t)) = (at(from), at(to)) {
        move_to(list, f, t);
    }
}

fn reorder_running(from: String, to: String) {
    PENDING_MOVES.lock().unwrap_or_else(|p| p.into_inner()).push((from, to));
    request_refresh();
}

/// Drag and drop on the Dock: pinned icon `from` dropped on pinned icon `to` takes its place.
fn reorder_pins(id: u32, from: usize, to: usize) {
    let groups: Option<Vec<Vec<String>>> = dock_ref(id, |d| {
        let m = d.model.borrow();
        Some(
            m.items[..m.pinned.min(m.items.len())]
                .iter()
                .map(|it| if it.pin_specs.is_empty() { vec![it.name.clone()] } else { it.pin_specs.clone() })
                .collect(),
        )
    });
    let Some(mut groups) = groups else { return };
    move_to(&mut groups, from, to);
    let list: Vec<String> = groups.into_iter().flatten().collect();
    let array: toml_edit::Array = list.iter().map(String::as_str).collect();
    if let Err(e) = config::update_config_key("dock", "pinned", array) {
        logger::warn(format!("dock: could not save the new pin order: {e}"));
    }
}

/// Keeps the running apps of `prev` in their slots (dropping closed ones), appends newly seen
/// apps on the right, and orders each app's windows first-seen. `fresh` comes in Z-order, which
/// changes on every focus change, so without this the dock would shuffle.
#[cfg(test)]
pub fn stable_running(prev: &[Running], mut fresh: Vec<Running>) -> Vec<Running> {
    let mut out = Vec::with_capacity(fresh.len());
    for old in prev {
        if let Some(pos) = fresh.iter().position(|r| r.key == old.key) {
            let mut r = fresh.remove(pos);
            let mut windows: Vec<isize> = old.windows.iter().copied().filter(|h| r.windows.contains(h)).collect();
            windows.extend(r.windows.iter().copied().filter(|h| !old.windows.contains(h)));
            r.windows = windows;
            out.push(r);
        }
    }
    out.extend(fresh);
    out
}

// Adapted from PixelPerch (MIT, (c) Rover1218)
/// How long an unpinned app keeps its slot after its last window closes, so a recreated window
/// does not jump to the end.
pub const KEEP_PLACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
struct HeldSlot {
    key: String,
    windows: Vec<isize>,
    /// `None` while at least one remembered window still exists and is cloaked (e.g. on another
    /// virtual desktop); `Some(at)` once none does, starting the [`KEEP_PLACE`] countdown.
    gone_at: Option<Instant>,
}

/// Slot order for running apps, holding a disappeared app's place for [`KEEP_PLACE`] (or without
/// a time limit while any of its remembered windows is still cloaked on another virtual desktop).
#[derive(Debug, Default)]
struct RunningSlots {
    order: Vec<String>,
    held: Vec<HeldSlot>,
}

impl RunningSlots {
    fn reconcile(
        &mut self,
        prev: &[Running],
        mut fresh: Vec<Running>,
        now: Instant,
        is_cloaked: impl Fn(isize) -> bool,
    ) -> Vec<Running> {
        let mut expired = Vec::new();
        self.held.retain_mut(|h| {
            if fresh.iter().any(|r| r.key == h.key) {
                return false;
            }
            if h.windows.iter().any(|&w| is_cloaked(w)) {
                h.gone_at = None;
                return true;
            }
            let at = *h.gone_at.get_or_insert(now);
            if now.saturating_duration_since(at) >= KEEP_PLACE {
                expired.push(h.key.clone());
                false
            } else {
                true
            }
        });
        if !expired.is_empty() {
            self.order.retain(|k| !expired.contains(k));
        }

        let mut out = Vec::with_capacity(fresh.len());
        let mut newly_held = Vec::new();
        for key in &self.order {
            if let Some(pos) = fresh.iter().position(|r| &r.key == key) {
                let mut r = fresh.remove(pos);
                if let Some(old) = prev.iter().find(|o| &o.key == key) {
                    let mut windows: Vec<isize> = old.windows.iter().copied().filter(|h| r.windows.contains(h)).collect();
                    windows.extend(r.windows.iter().copied().filter(|h| !old.windows.contains(h)));
                    r.windows = windows;
                }
                out.push(r);
            } else if !self.held.iter().any(|h| &h.key == key) {
                let windows = prev.iter().find(|o| &o.key == key).map(|o| o.windows.clone()).unwrap_or_default();
                let cloaked = windows.iter().any(|&w| is_cloaked(w));
                newly_held.push(HeldSlot {
                    key: key.clone(),
                    windows,
                    gone_at: if cloaked { None } else { Some(now) },
                });
            }
        }
        self.held.extend(newly_held);

        for r in fresh {
            self.order.push(r.key.clone());
            out.push(r);
        }
        out
    }

    fn forget_gone(&mut self, now: Instant, is_cloaked: impl Fn(isize) -> bool) {
        let mut expired = Vec::new();
        self.held.retain_mut(|h| {
            let Some(at) = h.gone_at else {
                return true;
            };
            if now.saturating_duration_since(at) < KEEP_PLACE {
                return true;
            }
            if h.windows.iter().any(|&w| is_cloaked(w)) {
                h.gone_at = None;
                return true;
            }
            expired.push(h.key.clone());
            false
        });
        if !expired.is_empty() {
            self.order.retain(|k| !expired.contains(k));
        }
    }

    /// Time until the next timed held slot expires; `None` when nothing timed is held (untimed
    /// cloaked slots are ignored so the worker never wakes while idle).
    fn next_expiry(&self, now: Instant) -> Option<Duration> {
        self.held
            .iter()
            .filter_map(|h| h.gone_at.map(|at| KEEP_PLACE.saturating_sub(now.saturating_duration_since(at))))
            .min()
    }

    fn move_key(&mut self, from: &str, to: &str) {
        if let (Some(a), Some(b)) = (
            self.order.iter().position(|k| k == from),
            self.order.iter().position(|k| k == to),
        ) {
            let item = self.order.remove(a);
            self.order.insert(b, item);
        }
    }
}

fn is_window_still_cloaked(h: isize) -> bool {
    let hwnd = HWND(h as *mut c_void);
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return false;
        }
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4).is_ok()
            && cloaked != 0
    }
}

/// The pinned list after pinning or unpinning `name`.
pub fn edit_pins(mut base: Vec<String>, name: &str, pin: bool) -> Vec<String> {
    base.retain(|n| !same_name(n, name));
    if pin {
        base.push(name.to_string());
        base.truncate(MAX_DOCK_PINNED);
    }
    base
}

// Adapted from PixelPerch (MIT, (c) Rover1218)
/// Taskbar rule: visible, not cloaked, not marked `ITaskList_Deleted`, titled, and either
/// `WS_EX_APPWINDOW` or an unowned, activatable non-tool window.
pub fn is_taskbar_window(visible: bool, cloaked: bool, deleted: bool, owned: bool, ex_style: u32, has_title: bool) -> bool {
    if !visible || cloaked || deleted || !has_title {
        return false;
    }
    if ex_style & WS_EX_APPWINDOW.0 != 0 {
        return true;
    }
    !owned && ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0
}

unsafe fn is_tasklist_deleted(hwnd: HWND) -> bool {
    !GetPropW(hwnd, w!("ITaskList_Deleted")).is_invalid()
}

/// Index of the item owning `fg` (or its root owner).
pub fn active_index(items: &[DockItem], fg: isize, root: isize) -> Option<usize> {
    if fg == 0 {
        return None;
    }
    items.iter().position(|it| it.windows.iter().any(|&h| h == fg || h == root))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickAction {
    Launch,
    /// Restore if minimised, then bring to the front.
    Focus(isize),
    Minimize(isize),
    /// Several windows: let the person pick one (the window picker).
    Choose,
    Nothing,
}

/// Windows taskbar left click. `windows` in dock order; `fg` / `fg_root` the foreground window
/// and its root owner (pass 0 when there is none or it is minimised); `recent` the app's window
/// highest in Z-order. Not running: launch (pinned). In the background or minimised: focus its
/// most recent window. In front with one window: minimise. With several windows, `cycle` selects
/// the next window in turn. Ctrl+Click requests the picker instead.
pub fn click_action(
    windows: &[isize],
    fg: isize,
    fg_root: isize,
    recent: Option<isize>,
    launchable: bool,
    cycle: bool,
) -> ClickAction {
    let front = if fg == 0 { None } else { windows.iter().position(|&h| h == fg || h == fg_root) };
    if windows.len() > 1 && !cycle {
        return ClickAction::Choose;
    }
    match front {
        Some(i) if windows.len() == 1 => ClickAction::Minimize(windows[i]),
        Some(i) => ClickAction::Focus(windows[(i + 1) % windows.len()]),
        None => match recent.filter(|h| windows.contains(h)).or(windows.first().copied()) {
            Some(h) => ClickAction::Focus(h),
            None if launchable => ClickAction::Launch,
            None => ClickAction::Nothing,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuCmd {
    Focus(isize),
    NewWindow,
    Pin,
    Unpin,
    Close(isize),
    CloseAll,
    /// End the app's processes after a confirmation.
    EndTask,
    Power(crate::dock_actions::PowerAction),
    /// The Nth item of the Dock (the "more" menu).
    Open(usize),
    Settings,
    EditWidgets,
    ToggleVisibility,
    ToggleTaskbar,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuRow {
    Item(String, MenuCmd),
    Separator,
}

/// Right-click menu rows: open window titles, New window (Open when not running), Pin/Unpin,
/// Close window (`target`: the app's active window, else its most recent) and Close all windows.
pub fn menu_rows(windows: &[(isize, String)], target: Option<isize>, pinned: bool, launchable: bool, can_end: bool) -> Vec<MenuRow> {
    let mut rows: Vec<MenuRow> = windows.iter().map(|(h, t)| MenuRow::Item(t.clone(), MenuCmd::Focus(*h))).collect();
    let mut middle = Vec::new();
    if launchable {
        let label = if windows.is_empty() { "Open" } else { "New window" };
        middle.push(MenuRow::Item(label.into(), MenuCmd::NewWindow));
    }
    if pinned {
        middle.push(MenuRow::Item("Unpin from Dock".into(), MenuCmd::Unpin));
    } else if launchable {
        middle.push(MenuRow::Item("Pin to Dock".into(), MenuCmd::Pin));
    }
    if !rows.is_empty() && !middle.is_empty() {
        rows.push(MenuRow::Separator);
    }
    rows.extend(middle);
    if let Some(first) = windows.first() {
        rows.push(MenuRow::Separator);
        let h = target.filter(|t| windows.iter().any(|(w, _)| w == t)).unwrap_or(first.0);
        rows.push(MenuRow::Item("Close window".into(), MenuCmd::Close(h)));
        if windows.len() > 1 {
            rows.push(MenuRow::Item("Close all windows".into(), MenuCmd::CloseAll));
        }
        if can_end {
            rows.push(MenuRow::Item("End task".into(), MenuCmd::EndTask));
        }
    }
    rows
}

/// The window picker: one row per open window (a click on an app with several windows).
pub fn picker_rows(windows: &[(isize, String)]) -> Vec<MenuRow> {
    windows.iter().map(|(h, t)| MenuRow::Item(t.clone(), MenuCmd::Focus(*h))).collect()
}

/// The Dock menu on the App Launcher button.
pub fn dock_menu_rows(cfg: &DockConfig, cards: bool) -> Vec<MenuRow> {
    let item = |l: &str, c| MenuRow::Item(l.to_owned(), c);
    let settings = crate::settings::menu_label().replace('\t', " · ");
    let mut rows = vec![item(&settings, MenuCmd::Settings)];
    if cards {
        rows.push(item("Edit widgets", MenuCmd::EditWidgets));
    }
    rows.push(MenuRow::Separator);
    rows.push(item(
        if cfg.visibility == DockVisibility::AlwaysShow { "Hide Dock when not needed" } else { "Always show Dock" },
        MenuCmd::ToggleVisibility,
    ));
    rows.push(item(
        if cfg.hide_windows_taskbar { "Show Windows taskbar" } else { "Hide Windows taskbar" },
        MenuCmd::ToggleTaskbar,
    ));
    rows.push(MenuRow::Separator);
    rows.push(item("Quit Margin", MenuCmd::Quit));
    rows
}

/// The "more" menu: the apps that did not fit on the Dock.
pub fn overflow_rows(names: &[String], first: usize) -> Vec<MenuRow> {
    names.iter().enumerate().map(|(i, n)| MenuRow::Item(n.clone(), MenuCmd::Open(first + i))).collect()
}

/// The Power button's menu; a Restart or Shut down that was already picked asks for a second pick.
pub fn power_rows(armed: Option<crate::dock_actions::PowerAction>) -> Vec<MenuRow> {
    use crate::dock_actions::{power_label, PowerAction};
    let row = |a: PowerAction| MenuRow::Item(power_label(a, armed), MenuCmd::Power(a));
    vec![row(PowerAction::Lock), row(PowerAction::Sleep), MenuRow::Separator, row(PowerAction::Restart), row(PowerAction::Shutdown)]
}

// ---------------------------------------------------------------------------
// Worker: windows, apps and icons (COM STA)
// ---------------------------------------------------------------------------

static WORKER_TX: OnceLock<Mutex<Sender<()>>> = OnceLock::new();
static ICON_PX: AtomicU32 = AtomicU32::new(32);
const REFRESH_DEBOUNCE: Duration = Duration::from_millis(200);

fn request_refresh() {
    if let Some(tx) = WORKER_TX.get() {
        let _ = tx.lock().unwrap_or_else(|p| p.into_inner()).send(());
    }
}

fn start_worker() {
    if WORKER_TX.get().is_some() {
        return;
    }
    let (tx, rx) = mpsc::channel();
    let _ = WORKER_TX.set(Mutex::new(tx));
    if std::thread::Builder::new().name("margin-dock".into()).spawn(move || worker_main(rx)).is_err() {
        logger::error("dock: could not start the worker thread");
    }
}

struct WorkerState {
    resolver: crate::active_window::AppResolver,
    /// Rebuilt when the launcher publishes a new index, including retargeted shortcuts.
    index: Option<launcher::Index>,
    keys: HashMap<String, IdentityKeys>,
    direct_pins: HashMap<String, Option<Arc<Entry>>>,
    unresolved_pins: HashSet<String>,
    /// (entry id, px) -> icon at the dock's size.
    icons: HashMap<(String, u32), Option<Arc<ImageData>>>,
    /// Last running list, in dock order ([`RunningSlots`]).
    running: Vec<Running>,
    slots: RunningSlots,
}

fn worker_main(rx: Receiver<()>) {
    let _com = ComGuard::init();
    let mut st = WorkerState {
        resolver: crate::active_window::AppResolver::new(),
        index: None,
        keys: HashMap::new(),
        direct_pins: HashMap::new(),
        unresolved_pins: HashSet::new(),
        icons: HashMap::new(),
        running: Vec::new(),
        slots: RunningSlots::default(),
    };
    loop {
        let got = match st.slots.next_expiry(Instant::now()) {
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(()) => true,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    st.slots.forget_gone(Instant::now(), is_window_still_cloaked);
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => false,
            },
            None => rx.recv().is_ok(),
        };
        if !got {
            break;
        }
        while rx.recv_timeout(REFRESH_DEBOUNCE).is_ok() {}
        let (items, pinned) = build_items(&mut st);
        let _ = AppHandle.run_on_main_thread(move || set_items(items, pinned));
    }
}

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

fn build_items(st: &mut WorkerState) -> (Vec<DockItem>, usize) {
    let px = ICON_PX.load(Ordering::Relaxed);
    let index = launcher::snapshot();
    let entries: &[Arc<Entry>] = index.as_deref().map_or(&[], |v| v.as_slice());
    let pinned_cfg = config::current_payload().config.dock.pinned;

    let same_index = match (&st.index, &index) {
        (Some(old), Some(new)) => Arc::ptr_eq(old, new),
        (None, None) => true,
        _ => false,
    };
    if !same_index {
        st.keys = entries.iter().map(|e| (e.id.clone(), entry_keys(&e.target))).collect();
        st.index = index.clone();
        st.direct_pins.clear();
        st.icons.clear();
    }
    let mut pin_specs: HashMap<String, Vec<String>> = HashMap::new();
    let configured = pinned_cfg.as_deref().unwrap_or_default();
    st.direct_pins.retain(|spec, _| configured.contains(spec));
    st.unresolved_pins.retain(|spec| configured.contains(spec));
    let pinned = if pinned_cfg.is_some() {
        let mut pinned = Vec::new();
        for spec in configured {
            let entry = indexed_pin(spec.trim(), entries, &st.keys).cloned().or_else(|| {
                st.direct_pins.entry(spec.clone())
                    .or_insert_with(|| resolve_unindexed_pin(spec.trim()).map(Arc::new)).clone()
            });
            if let Some(entry) = entry {
                st.unresolved_pins.remove(spec);
                let specs = pin_specs.entry(entry.id.clone()).or_default();
                if specs.is_empty() {
                    pinned.push(entry);
                }
                specs.push(spec.clone());
            } else if index.is_some() && st.unresolved_pins.insert(spec.clone()) {
                logger::warn(format!("dock: unresolved pinned entry {spec:?}"));
            }
        }
        pinned
    } else {
        let browser = default_browser();
        launcher::with_history(|h| default_pins(entries, h, browser))
    };
    let mut index_by_key = HashMap::new();
    for e in entries {
        if let Some(keys) = st.keys.get(&e.id) {
            for key in &keys.0 {
                index_by_key.entry(key.clone()).or_insert_with(|| e.clone());
            }
        }
    }

    let fresh = enumerate_running(&mut st.resolver, px);
    st.running = st.slots.reconcile(&st.running, fresh, Instant::now(), is_window_still_cloaked);
    for (from, to) in std::mem::take(&mut *PENDING_MOVES.lock().unwrap_or_else(|p| p.into_inner())) {
        move_running(&mut st.running, &from, &to);
        st.slots.move_key(&from, &to);
    }
    let running = st.running.clone();
    let wic = st.resolver.wic().cloned();
    let pinned: Vec<PinnedItem> = pinned
        .into_iter()
        .map(|e| {
            let key = st.keys.get(&e.id).cloned().unwrap_or_else(|| entry_keys(&e.target));
            let icon = st
                .icons
                .entry((e.id.clone(), px))
                .or_insert_with(|| {
                    wic.as_ref()
                        .and_then(|w| e.target.extract_icon(px, w))
                        .map(Arc::new)
                        .or_else(|| e.icon.clone())
                })
                .clone();
            (e, key, icon)
        })
        .collect();
    st.icons.retain(|(id, size), _| *size == px && pinned.iter().any(|(e, ..)| &e.id == id));
    let (mut items, pinned) = merge_items(pinned, running, &index_by_key, MAX_ITEMS);
    for it in &mut items {
        if let Some(entry) = &it.entry {
            if let Some(specs) = pin_specs.remove(&entry.id) {
                it.pin_specs = specs;
            }
        }
        it.glow = it.icon.as_deref().map(crate::active_window::extract_dominant_color);
    }
    (items, pinned)
}

fn entry_keys(target: &Target) -> IdentityKeys {
    match target {
        Target::Executable(path) => IdentityKeys::new(None, path.to_str()),
        Target::Store(aumid) => IdentityKeys::new(Some(aumid), None),
        Target::FolderApp(id) => {
            let target = Path::new(id).is_absolute().then(|| id.clone());
            let identity = launcher::ShortcutIdentity::from_target(target, Some(id.clone()));
            IdentityKeys::new(identity.aumid.as_deref(), identity.executable.as_deref())
        }
        Target::Protocol { .. } | Target::DesktopFolder(_) => IdentityKeys::default(),
        Target::Shortcut(path) => {
            let identity = launcher::shortcut_identity(path).unwrap_or_default();
            IdentityKeys::new(identity.aumid.as_deref(), identity.executable.as_deref())
        }
    }
}

/// Windows of the running apps that `keys` identifies, by the same rules that fold running
/// groups into Dock pins.
fn matching_windows(keys: &IdentityKeys, running: &[Running]) -> Vec<isize> {
    running
        .iter()
        .filter(|r| keys.match_strength(&r.candidates).is_some())
        .flat_map(|r| r.windows.iter().copied())
        .collect()
}

/// The most recently used taskbar window of `entry`'s app, if it is running. Works whether or not
/// the Dock is enabled. Worker thread with COM initialised: enumeration resolves every window.
pub(crate) fn running_window_for(entry: &Entry) -> Option<isize> {
    let keys = entry_keys(&entry.target);
    if keys.0.is_empty() {
        return None;
    }
    let mut resolver = crate::active_window::AppResolver::new();
    let running = enumerate_running(&mut resolver, 16);
    most_recent(&matching_windows(&keys, &running))
}

fn enumerate_running(resolver: &mut crate::active_window::AppResolver, px: u32) -> Vec<Running> {
    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        (*(lparam.0 as *mut Vec<HWND>)).push(hwnd);
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut Vec<HWND> as isize));
    }
    let own_pid = unsafe { GetCurrentProcessId() };
    let mut out: Vec<Running> = Vec::new();
    for hwnd in all {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == own_pid {
            continue;
        }
        let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
        if !visible {
            continue;
        }
        let mut cloaked = 0u32;
        let is_cloaked = unsafe {
            DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4).is_ok() && cloaked != 0
        };
        let deleted = unsafe { is_tasklist_deleted(hwnd) };
        let owned = unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|o| !o.0.is_null());
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        // GetWindowTextW reads another process's caption without sending it a message.
        let mut title = [0u16; 2];
        let has_title = unsafe { GetWindowTextW(hwnd, &mut title) } > 0;
        if !is_taskbar_window(visible, is_cloaked, deleted, owned, ex, has_title) {
            continue;
        }
        let Some(app) = resolver.resolve(hwnd, px) else {
            continue;
        };
        let raw = hwnd.0 as isize;
        let candidates = IdentityKeys::new(app.app_key.strip_prefix("aumid:"), Some(&app.exe_path));
        match out.iter_mut().find(|r| r.key == app.app_key) {
            Some(r) => {
                r.windows.push(raw);
                r.candidates.extend(candidates);
            }
            None => out.push(Running { key: app.app_key, candidates, name: app.app_name, icon: app.icon, windows: vec![raw] }),
        }
        if out.len() >= MAX_ITEMS * 2 {
            break;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Window model and handler (main thread)
// ---------------------------------------------------------------------------

struct Model {
    theme: Theme,
    items: Vec<DockItem>,
    pinned: usize,
    /// Every item before the "this screen only" filter, as the worker built them.
    raw: Vec<DockItem>,
    raw_pinned: usize,
    layout: DockLayout,
    metrics: Metrics,
    active: Option<usize>,
    hover: Option<usize>,
    /// A drag in progress past the threshold: (dragged slot, slot under the pointer).
    drag: Option<(usize, Option<usize>)>,
    /// The leading App Launcher button (`[dock] show_launcher_button`).
    launcher: bool,
    /// The trailing Power button (`[dock] show_power_button`).
    power: bool,
    /// The wheel steps the volume (`[dock] wheel_volume`).
    wheel: bool,
    /// `[dock] hover_effect = "magnify"`.
    magnify: bool,
    /// Pointer position along the Dock (layout frame), kept while the effect fades out.
    pointer: f32,
    /// The pointer is over the Dock, and the effect's strength when the running fade began.
    pointed: bool,
    point_from: f32,
    /// Slide target: on screen.
    shown: bool,
    /// Slide offset at the start of the running transition (0 = in place, 1 = hidden).
    from: f32,
    border_cursor: Option<Point>,
}

impl Model {
    fn layout(&self) -> &DockLayout {
        &self.layout
    }

    fn magnify_amount(&self, progress: f32) -> f32 {
        let to = if self.pointed { 1.0 } else { 0.0 };
        self.point_from + (to - self.point_from) * progress
    }

    fn size(&self) -> Size {
        self.metrics.window_size(self.layout().width.max(1.0))
    }

    /// The pill in window DIPs.
    fn pill(&self) -> Rect {
        let o = self.metrics.pill_origin();
        let r = self.metrics.tr(Rect::new(0.0, 0.0, self.layout.width, self.layout.thick));
        Rect::new(o.x + r.x, o.y + r.y, r.width, r.height)
    }

    /// A slot's hit area in window DIPs.
    fn hit_rect(&self, slot: Rect) -> Rect {
        let o = self.metrics.pill_origin();
        let r = self.metrics.tr(slot_hit_rect(&self.layout, slot));
        Rect::new(o.x + r.x, o.y + r.y, r.width, r.height)
    }
}

fn slide_offset(from: f32, shown: bool, progress: f32) -> f32 {
    let to = if shown { 0.0 } else { 1.0 };
    from + (to - from) * progress
}

struct DockHandler {
    /// The [`Dock`] this window belongs to.
    id: u32,
    model: Rc<RefCell<Model>>,
    /// An icon held down: its slot index and where it was pressed.
    drag: Option<(usize, Point)>,
}

impl WindowHandler for DockHandler {
    fn supports_liquid_glass(&self) -> bool { true }

    fn on_wheel(&mut self, delta: i32, _hit: u32, _: &mut WindowCtx<'_>) {
        // The Topbar's volume step; the Island OSD follows from the Core Audio callback.
        if self.model.borrow().wheel {
            crate::audio_devices::step(delta);
        }
    }

    fn paint(&mut self, p: &mut Painter<'_>, hits: &mut HitMap, ctx: &mut WindowCtx<'_>) -> Result<()> {
        let m = self.model.borrow();
        let progress = ctx.animations.eased_progress(SLIDE_ANIM, Instant::now());
        let offset = slide_offset(m.from, m.shown, progress);
        if !m.shown && progress >= 1.0 {
            let id = self.id;
            post(move || hide_window_if_hidden(id));
            return Ok(());
        }
        let views: Vec<ItemView<'_>> = m
            .items
            .iter()
            .take(m.layout.slots.len())
            .enumerate()
            .map(|(i, it)| ItemView {
                icon: it.icon.as_deref(),
                windows: it.windows.len(),
                active: m.active == Some(i),
                glow: it.glow,
                flash: flashing(&it.windows),
            })
            .collect();
        // With Windows animations off, Magnify behaves as Default (which then does not rise either).
        let animated = ctx.animations.animations_enabled();
        let magnify = (m.magnify && animated)
            .then(|| (m.pointer, m.magnify_amount(ctx.animations.eased_progress(HOVER_ANIM, Instant::now()))));
        let rise = animated && !m.magnify;
        let origin = m.metrics.pill_origin();
        let slide = m.metrics.slide(offset);
        let pill = m.pill();
        p.with_offset_scale(Point::new(origin.x + slide.x, origin.y + slide.y), 1.0, |p| {
            paint_layout(p, &m.theme, &m.metrics, m.layout(), &views, m.hover, rise, magnify)?;
            if let Some(cursor) = m.border_cursor {
                p.stroke_proximity_border(
                    Rect::new(0.0, 0.0, pill.width, pill.height),
                    m.metrics.radius(),
                    Point::new(cursor.x - origin.x, cursor.y - origin.y),
                    m.theme.palette.ink,
                )?;
            }
            Ok(())
        })?;
        if let Some((from, over)) = m.drag {
            let pal = m.theme.palette;
            if let Some(slot) = m.layout.slots.get(from) {
                p.fill_rounded_rect(m.hit_rect(*slot), 10.0, windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F { a: 0.55, ..pal.solid })?;
            }
            if let Some(slot) = over.filter(|o| *o != from).and_then(|o| m.layout.slots.get(o)) {
                p.stroke_rounded_rect(m.hit_rect(*slot), 10.0, 1.5, pal.accent)?;
            }
        }
        if ctx.has_composition_backdrop() {
            let slid_pill = Rect::new(
                origin.x + slide.x,
                origin.y + slide.y,
                pill.width,
                pill.height,
            );
            if m.theme.palette.material == crate::config::Material::Glass {
                ctx.set_backdrop_shape(slid_pill, m.metrics.radius());
            }
            ctx.set_region_spec(pill, m.metrics.radius(), None);
        }
        if m.shown && progress >= 1.0 {
            let layout = m.layout();
            hits.push_rounded(HIT_PILL, pill, m.metrics.radius(), CursorKind::Arrow);
            if let Some(slot) = layout.launcher {
                hits.push_rect(HIT_LAUNCHER, m.hit_rect(slot), CursorKind::Hand);
            }
            if let Some(slot) = layout.more {
                hits.push_rect(HIT_MORE, m.hit_rect(slot), CursorKind::Hand);
            }
            if let Some(slot) = layout.power {
                hits.push_rect(HIT_POWER, m.hit_rect(slot), CursorKind::Hand);
            }
            for (i, slot) in layout.slots.iter().enumerate() {
                hits.push_rect(HIT_ITEM_BASE + i as u32, m.hit_rect(*slot), CursorKind::Hand);
            }
        }
        Ok(())
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        let item = |id: u32| id.checked_sub(HIT_ITEM_BASE).map(|i| i as usize);
        let id = self.id;
        match event {
            PointerEvent::HoverEnter { pos, .. } | PointerEvent::HoverMove { pos, .. } => {
                let mut model = self.model.borrow_mut();
                let pill = model.pill();
                let distance = (pos.x - pill.x).min(pos.y - pill.y).min(pill.right() - pos.x).min(pill.bottom() - pos.y);
                let cursor = (distance < 42.0).then_some(pos);
                if model.border_cursor != cursor {
                    model.border_cursor = cursor;
                    ctx.request_redraw();
                }
                if model.magnify {
                    let at = model.metrics.in_layout(pos).x;
                    if !model.pointed {
                        let now = Instant::now();
                        model.point_from = model.magnify_amount(ctx.animations.eased_progress(HOVER_ANIM, now));
                        model.pointed = true;
                        ctx.animations.start_transition(HOVER_ANIM, HOVER_TIME, now);
                    }
                    if model.pointer != at {
                        model.pointer = at;
                        ctx.request_redraw();
                    }
                }
            }
            PointerEvent::HoverLeave { .. } => {
                let mut model = self.model.borrow_mut();
                model.border_cursor = None;
                if model.magnify && model.pointed {
                    let now = Instant::now();
                    model.point_from = model.magnify_amount(ctx.animations.eased_progress(HOVER_ANIM, now));
                    model.pointed = false;
                    ctx.animations.start_transition(HOVER_ANIM, HOVER_TIME, now);
                }
                ctx.request_redraw();
            }
            _ => {}
        }
        match event {
            PointerEvent::HoverEnter { id: hit, .. } | PointerEvent::HoverMove { id: hit, .. } => {
                let idx = item(hit);
                let changed = {
                    let mut m = self.model.borrow_mut();
                    let changed = m.hover != idx;
                    m.hover = idx;
                    changed
                };
                if let (Some((from, start)), PointerEvent::HoverMove { pos, .. } | PointerEvent::HoverEnter { pos, .. }) = (self.drag, event) {
                    if (pos.x - start.x).hypot(pos.y - start.y) > DRAG_MIN_DIP {
                        let mut m = self.model.borrow_mut();
                        let next = Some((from, idx));
                        if m.drag != next {
                            m.drag = next;
                            ctx.request_redraw();
                        }
                    }
                }
                if changed {
                    ctx.request_redraw();
                    post(move || {
                        show_tooltip(id, idx);
                        preview_hover(id, idx);
                    });
                }
            }
            // Also fires on every icon-to-icon crossing, so it keeps the press; a lost capture
            // is what cancels a drag.
            PointerEvent::HoverLeave { .. } => {
                let mut model = self.model.borrow_mut();
                model.hover = None;
                model.drag = model.drag.map(|(from, _)| (from, None));
                drop(model);
                ctx.request_redraw();
                post(move || show_tooltip(id, None));
            }
            PointerEvent::MouseDown { id: hit, pos } => {
                self.drag = item(hit).map(|i| (i, pos));
            }
            PointerEvent::MouseUp { pos, .. } => {
                // The event's id is the pressed icon; the drop slot comes from the pointer.
                let down = self.drag.take();
                self.model.borrow_mut().drag = None;
                ctx.request_redraw();
                let plan = down.and_then(|(from, start)| {
                    let m = self.model.borrow();
                    drop_plan(m.layout(), &m.metrics, m.pinned, from, start, pos)
                });
                match plan {
                    Some(DropPlan::Pins(from, to)) => post(move || reorder_pins(id, from, to)),
                    Some(DropPlan::Running(from, to)) => {
                        let keys = {
                            let m = self.model.borrow();
                            m.items.get(from).zip(m.items.get(to)).map(|(a, b)| (a.key.clone(), b.key.clone()))
                        };
                        if let Some((a, b)) = keys {
                            reorder_running(a, b);
                        }
                    }
                    None => {}
                }
            }
            PointerEvent::Click { id: HIT_LAUNCHER, .. } => launcher::request_open(),
            PointerEvent::Click { id: HIT_POWER, .. } => post(move || show_power_menu(id)),
            PointerEvent::Click { id: HIT_MORE, .. } => post(move || show_overflow_menu(id)),
            PointerEvent::Click { id: hit, .. } => {
                if let Some(key) = item(hit).and_then(|i| self.model.borrow().items.get(i).map(|it| it.key.clone())) {
                    post(move || activate(id, &key));
                }
            }
        }
    }

    fn on_capture_changed(&mut self, ctx: &mut WindowCtx<'_>) {
        self.drag = None;
        if self.model.borrow_mut().drag.take().is_some() {
            ctx.request_redraw();
        }
    }

    // Resolved from the click point, not `hover`: a worker refresh (`set_items`) clears hover,
    // and a right-click without a mouse move after it used to do nothing.
    fn on_context_menu(&mut self, screen_pt: POINT, ctx: &mut WindowCtx<'_>) {
        let mut pt = screen_pt;
        if !unsafe { ScreenToClient(ctx.hwnd, &mut pt) }.as_bool() {
            return;
        }
        let id = self.id;
        let m = self.model.borrow();
        let dip = m.metrics.in_layout(Point::new(ctx.dpi.px_to_dip(pt.x), ctx.dpi.px_to_dip(pt.y)));
        let layout = m.layout();
        if power_at(layout, dip) {
            post(move || show_power_menu(id));
            return;
        }
        if more_at(layout, dip) {
            post(move || show_overflow_menu(id));
            return;
        }
        if launcher_at(layout, dip) {
            // The launcher button gets the bar's menu (Edit widgets, Settings, Quit Margin).
            post(move || show_dock_menu(id));
            return;
        }
        if let Some(key) = slot_at(layout, dip).and_then(|i| m.items.get(i)).map(|it| it.key.clone()) {
            post(move || show_menu(id, key, screen_pt));
        }
    }

    fn on_middle_click(&mut self, hit: u32, _ctx: &mut WindowCtx<'_>) {
        let key = hit
            .checked_sub(HIT_ITEM_BASE)
            .and_then(|i| self.model.borrow().items.get(i as usize).map(|it| it.key.clone()));
        let id = self.id;
        if let Some(key) = key {
            post(move || new_window(id, &key));
        }
    }

    fn on_animations_changed(&mut self, _enabled: bool, ctx: &mut WindowCtx<'_>) {
        ctx.request_redraw();
    }
}

fn post(f: impl FnOnce() + Send + 'static) {
    let _ = AppHandle.run_on_main_thread(f);
}

// ---------------------------------------------------------------------------
// Controller (main thread)
// ---------------------------------------------------------------------------

/// One dock window. With `[dock] monitor = "all"` there is one per monitor; the first ("lead")
/// also owns the shell hook, the taskbar hooks and the cursor check timer.
struct Dock {
    id: u32,
    window: SurfaceWindow,
    model: Rc<RefCell<Model>>,
    /// Hidden tool window: menu owner, preview timer and AppBar (and, on the lead, the shell
    /// hook and the cursor check timer).
    host: HWND,
    cfg: DockConfig,
    /// `monitor = "all"`: the monitor this dock belongs to.
    monitor: Option<String>,
    placement: Option<Placement>,
    active_display: Option<String>,
    edge_candidate: Option<(String, Instant)>,
    autohide: AutoHide,
    visible: bool,
    poll_ms: Option<u32>,
    /// Location-change and show hooks on the taskbar's process (Explorer) and that process id.
    taskbar_hooks: Vec<HWINEVENTHOOK>,
    taskbar_pid: u32,
    /// The AppBar reservation in force: monitor name, edge and the rectangle reserved (px).
    reserved: Option<(String, BarEdge, RECT)>,
}

impl Drop for Dock {
    fn drop(&mut self) {
        release_reservation(self);
        dock_drop::revoke(self.window.hwnd());
        crate::bar::hide_tooltip_for_bar(self.window.hwnd().0 as isize);
        unsafe {
            for h in self.taskbar_hooks.drain(..) {
                let _ = UnhookWinEvent(h);
            }
            if IsWindow(self.host).as_bool() {
                let _ = DeregisterShellHookWindow(self.host);
                let _ = DestroyWindow(self.host);
            }
        }
    }
}

thread_local! {
    /// The docks; empty while the Dock is off. The first is the lead.
    static DOCKS: RefCell<Vec<Dock>> = const { RefCell::new(Vec::new()) };
    /// The dock a file drag is over (set by [`drop_probe`]).
    static DROP_DOCK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// The dock whose app preview is open (or was last).
    static PREVIEW_DOCK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// The dock window raised by the last summon, for putting it back afterwards.
    static SUMMONED: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    /// Visible frames of app windows and whether each is maximised, for smart hide; refreshed
    /// on the next window event ([`on_windows_changed`]), never by the cursor check.
    static COVERS: RefCell<Option<Vec<(RECT, bool)>>> = const { RefCell::new(None) };
}

static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static ENABLED: AtomicBool = AtomicBool::new(false);
static EVAL_PENDING: AtomicBool = AtomicBool::new(false);
static PLACE_PENDING: AtomicBool = AtomicBool::new(false);
static SHELLHOOK_MSG: AtomicU32 = AtomicU32::new(0);
/// Where docks sit without an AppBar reservation (widgets keep their margin from them while
/// editing): monitor name, edge and depth in px.
static RESERVED: Mutex<Vec<(String, BarEdge, i32)>> = Mutex::new(Vec::new());
const HOST_CLASS: PCWSTR = w!("MarginDockHost");
const POLL_TIMER: usize = 1;
const PREVIEW_TIMER: usize = 2;
/// How long the pointer rests on an app before its preview opens.
const PREVIEW_REST_MS: u32 = 300;
static REGISTER_HOST: Once = Once::new();

/// `f` on dock `id`, borrowed shared; `None` when it is gone.
fn dock_ref<R>(id: u32, f: impl FnOnce(&Dock) -> Option<R>) -> Option<R> {
    DOCKS.with(|d| d.borrow().iter().find(|x| x.id == id).and_then(f))
}

/// `f` on dock `id`, borrowed mutably; `None` when it is gone.
fn dock_mut<R>(id: u32, f: impl FnOnce(&mut Dock) -> Option<R>) -> Option<R> {
    DOCKS.with(|d| d.borrow_mut().iter_mut().find(|x| x.id == id).and_then(f))
}

fn dock_ids() -> Vec<u32> {
    DOCKS.with(|d| d.borrow().iter().map(|x| x.id).collect())
}

fn lead_id() -> Option<u32> {
    DOCKS.with(|d| d.borrow().first().map(|x| x.id))
}

fn running() -> bool {
    DOCKS.with(|d| !d.borrow().is_empty())
}

/// The floor the visualizer may drop to and whether the dock is hidden now.
pub type StripDrop = Option<(i32, bool)>;

/// Where the audio visualizer sits: over a bottom dock, else at the bottom of the dock's work
/// area (its strip is horizontal and never goes over a side or top dock).
/// The last value: over a bottom dock, the work-area bottom the strip drops to and whether the
/// dock is hidden now.
pub fn visualizer_anchor() -> Option<(RECT, u32, StripDrop)> {
    DOCKS.with(|d| {
        let docks = d.borrow();
        let dock = docks.first()?;
        let placement = dock.placement.as_ref()?;
        if crate::appbar::is_monitor_fullscreen(&placement.monitor_name) {
            return None;
        }
        if placement.edge == BarEdge::Bottom {
            let drop = (placement.work.bottom, !dock.model.borrow().shown);
            return Some((placement.pill, placement.dpi, Some(drop)));
        }
        let work = placement.work;
        let top = work.bottom - DpiScale::from_dpi(placement.dpi).dip_to_px(60.0);
        Some((RECT { top, ..work }, placement.dpi, None))
    })
}

/// `area` (px) on `monitor_name` without the strip a dock there keeps (widgets keep clear of it).
pub fn clear_of_dock(area: RECT, monitor_name: &str) -> RECT {
    let guard = RESERVED.lock().unwrap_or_else(|p| p.into_inner());
    guard
        .iter()
        .filter(|(name, ..)| name == monitor_name)
        .fold(area, |a, &(_, edge, depth)| {
            let c = to_bottom(edge, a);
            from_bottom(edge, RECT { bottom: (c.bottom - depth).max(c.top), ..c })
        })
}

/// Main thread, once at startup.
pub fn init(cfg: &DockConfig) {
    crate::dock_actions::configure_numbers(cfg.enabled && cfg.number_hotkeys);
    if cfg.enabled {
        enable(cfg.clone());
    }
}

/// A new dock window and host. `lead`: the host also gets the shell hook.
fn new_dock(cfg: &DockConfig, lead: bool) -> Option<Dock> {
    let gfx = shared_graphics()?;
    let theme = Theme::from_config(&config::current_payload().config);
    let metrics = Metrics::from_config(cfg);
    let model = Rc::new(RefCell::new(Model {
        theme,
        items: Vec::new(),
        pinned: 0,
        raw: Vec::new(),
        raw_pinned: 0,
        layout: fit_layout(f32::INFINITY, cfg.show_launcher_button, 0, 0, &metrics),
        metrics,
        active: None,
        hover: None,
        launcher: cfg.show_launcher_button,
        power: cfg.show_power_button,
        wheel: cfg.wheel_volume,
        magnify: cfg.hover_effect == DockHover::Magnify,
        pointer: 0.0,
        pointed: false,
        point_from: 0.0,
        shown: false,
        from: 1.0,
        border_cursor: None,
        drag: None,
    }));
    let wcfg = WindowConfig {
        title: "Margin Dock".to_string(),
        mode: WindowMode::Topmost,
        position_px: POINT::default(),
        logical_size: model.borrow().size(),
        dpi: 96,
        visible: false,
    };
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let material = model.borrow().theme.palette.material;
    let window = match SurfaceWindow::create_for_material(material, gfx, wcfg, || DockHandler {
        id,
        model: model.clone(),
        drag: None,
    }) {
        Ok(w) => w,
        Err(e) => {
            logger::error(format!("dock: window failed: {e}"));
            return None;
        }
    };
    if !dock_drop::register(window.hwnd(), drop_probe, drop_over, drop_files) {
        logger::warn("dock: file drop unavailable (OLE could not start on this thread)");
    }
    let host = create_host(lead).unwrap_or_default();
    Some(Dock {
        id,
        window,
        model,
        host,
        cfg: cfg.clone(),
        monitor: None,
        placement: None,
        active_display: None,
        edge_candidate: None,
        autohide: AutoHide::default(),
        visible: false,
        poll_ms: None,
        taskbar_hooks: Vec::new(),
        taskbar_pid: 0,
        reserved: None,
    })
}

fn enable(cfg: DockConfig) {
    if running() {
        return;
    }
    let Some(dock) = new_dock(&cfg, true) else {
        return;
    };
    let hide_taskbar = hides_taskbar(&cfg);
    DOCKS.with(|d| d.borrow_mut().push(dock));
    ENABLED.store(true, Ordering::SeqCst);
    start_worker();
    request_refresh();
    auto_import_pins(&config::current_payload().config.dock);
    watch_taskbar_pins();
    set_taskbar_suppressed(hide_taskbar);
    replace();
    logger::info("dock: enabled");
}

fn disable() {
    dock_menu::dismiss();
    dock_preview::dismiss();
    // Before the hooks go away with the dock.
    set_taskbar_suppressed(false);
    ENABLED.store(false, Ordering::SeqCst);
    RESERVED.lock().unwrap_or_else(|p| p.into_inner()).clear();
    let docks: Vec<Dock> = DOCKS.with(|d| d.borrow_mut().drain(..).collect());
    if !docks.is_empty() {
        logger::info("dock: disabled");
    }
    drop(docks);
}

/// Exit cleanup.
pub fn destroy() {
    crate::dock_actions::configure_numbers(false);
    disable();
}

/// `Alt+<digit>` (`Shift`: new window): the Nth app on the Dock, pinned apps first.
pub fn open_number(digit: u8, in_new_window: bool) {
    let Some(id) = lead_id() else { return };
    let key = dock_ref(id, |d| {
        let m = d.model.borrow();
        let slot = crate::dock_actions::number_slot(digit, m.items.len())?;
        m.items.get(slot).map(|it| it.key.clone())
    });
    if let Some(key) = key {
        if in_new_window { new_window(id, &key) } else { activate_with(id, &key, true) }
    }
}

/// Hot-reloaded config (main thread).
pub fn apply_config(payload: &ConfigPayload) {
    crate::dock_actions::configure_numbers(payload.config.dock.enabled && payload.config.dock.number_hotkeys);
    let cfg = payload.config.dock.clone();
    match (running(), cfg.enabled) {
        (false, true) => return enable(cfg),
        (true, false) => return disable(),
        (false, false) => return,
        (true, true) => {}
    }
    let theme = Theme::from_config(&payload.config);
    let metrics = Metrics::from_config(&cfg);
    let (moved, pins_changed) = DOCKS.with(|d| {
        let mut docks = d.borrow_mut();
        let Some(old) = docks.first().map(|x| x.cfg.clone()) else {
            return (false, false);
        };
        let moved = old.monitor != cfg.monitor
            || Metrics::from_config(&old) != metrics
            || old.visibility != cfg.visibility
            || old.hide_windows_taskbar != cfg.hide_windows_taskbar
            || old.show_launcher_button != cfg.show_launcher_button
            || old.show_power_button != cfg.show_power_button
            || old.reserve_space != cfg.reserve_space
            || old.current_monitor_only != cfg.current_monitor_only;
        let pins_changed = old.pinned != cfg.pinned;
        for dock in docks.iter_mut() {
            {
                let mut m = dock.model.borrow_mut();
                m.theme = theme;
                m.launcher = cfg.show_launcher_button;
                m.power = cfg.show_power_button;
                m.wheel = cfg.wheel_volume;
                m.magnify = cfg.hover_effect == DockHover::Magnify;
                m.pointed = false;
                m.point_from = 0.0;
                m.metrics = metrics;
            }
            if old.monitor != cfg.monitor || old.visibility != cfg.visibility || old.edge != cfg.edge {
                dock.autohide = AutoHide::default();
                dock.active_display = None;
                dock.edge_candidate = None;
            }
            dock.cfg = cfg.clone();
            dock.window.request_redraw();
        }
        (moved, pins_changed)
    });
    if pins_changed {
        request_refresh();
    }
    set_taskbar_suppressed(payload.config.dock.hide_windows_taskbar);
    if moved {
        replace();
    }
}

/// Foreground, move/resize or window lifecycle events (from the AppBar hooks).
pub fn on_windows_changed() {
    if ENABLED.load(Ordering::Relaxed) && !EVAL_PENDING.swap(true, Ordering::SeqCst) {
        post(|| {
            EVAL_PENDING.store(false, Ordering::SeqCst);
            COVERS.with(|c| *c.borrow_mut() = None);
            evaluate();
        });
    }
}

/// Top-level window cloaked or uncloaked (virtual desktop switches, suspended Store apps):
/// refreshes the Dock's running list (debounced on the worker thread).
pub fn on_cloak_changed() {
    if ENABLED.load(Ordering::Relaxed) {
        request_refresh();
    }
}

/// Monitors, DPI or work areas changed.
pub fn on_display_changed() {
    if ENABLED.load(Ordering::Relaxed) && !PLACE_PENDING.swap(true, Ordering::SeqCst) {
        post(|| {
            PLACE_PENDING.store(false, Ordering::SeqCst);
            COVERS.with(|c| *c.borrow_mut() = None);
            replace();
        });
    }
}

/// A new launcher index was published (names and icons of pinned apps).
pub fn index_updated() {
    if let Some(cfg) = DOCKS.with(|d| d.borrow().first().map(|d| d.cfg.clone())) {
        auto_import_pins(&cfg);
    }
    if ENABLED.load(Ordering::Relaxed) {
        request_refresh();
    }
}

fn set_items(items: Vec<DockItem>, pinned: usize) {
    let changed = DOCKS.with(|d| {
        let docks = d.borrow();
        for dock in docks.iter() {
            let mut m = dock.model.borrow_mut();
            m.raw = items.clone();
            m.raw_pinned = pinned;
            m.items = items.clone();
            m.pinned = pinned;
            m.hover = None;
        }
        !docks.is_empty()
    });
    if changed {
        replace();
    }
}

/// Recomputes the monitor and size, moves the window, then re-evaluates visibility.
fn replace() {
    replace_geometry();
    evaluate();
}

/// Which monitor each of `count` docks takes for `monitor = "all"`: a dock keeps its monitor
/// while it is still there, the others take the rest in order.
pub fn assign_monitors(current: &[Option<String>], names: &[String]) -> Vec<Option<String>> {
    let mut free: Vec<&String> = names.iter().filter(|n| !current.contains(&Some((*n).clone()))).collect();
    free.reverse();
    (0..names.len())
        .map(|i| match current.get(i).cloned().flatten() {
            Some(n) if names.contains(&n) => Some(n),
            _ => free.pop().cloned(),
        })
        .collect()
}

/// `monitor = "all"`: one dock per monitor (the lead is kept); otherwise the lead alone.
fn sync_dock_count(monitors: &[MonitorSlot]) {
    let Some((all, cfg, have)) = DOCKS.with(|d| {
        let docks = d.borrow();
        let lead = docks.first()?;
        Some((lead.cfg.monitor == DockMonitor::All, lead.cfg.clone(), docks.len()))
    }) else {
        return;
    };
    let want = if all { monitors.len().max(1) } else { 1 };
    let fresh: Vec<Dock> = (have..want).filter_map(|_| new_dock(&cfg, false)).collect();
    let dropped: Vec<Dock> = DOCKS.with(|d| {
        let mut docks = d.borrow_mut();
        let (raw, raw_pinned, theme) = {
            let m = docks[0].model.borrow();
            (m.raw.clone(), m.raw_pinned, m.theme)
        };
        for dock in fresh {
            {
                let mut m = dock.model.borrow_mut();
                m.raw = raw.clone();
                m.items = raw.clone();
                m.raw_pinned = raw_pinned;
                m.pinned = raw_pinned;
                m.theme = theme;
            }
            docks.push(dock);
        }
        let dropped = if docks.len() > want { docks.drain(want..).collect() } else { Vec::new() };
        let names: Vec<String> = monitors.iter().map(|m| m.name.clone()).collect();
        let current: Vec<Option<String>> = docks.iter().map(|x| x.monitor.clone()).collect();
        let assigned = if all { assign_monitors(&current, &names) } else { vec![None] };
        for (dock, name) in docks.iter_mut().zip(assigned) {
            dock.monitor = name;
        }
        dropped
    });
    if !dropped.is_empty() {
        logger::info(format!("dock: {} dock(s) removed with their monitors", dropped.len()));
    }
    drop(dropped);
}

fn replace_geometry() {
    let monitors: Vec<MonitorSlot> = monitor::enumerate_monitors().iter().map(MonitorSlot::from).collect();
    let suppressed = TASKBAR_SUPPRESSED.load(Ordering::SeqCst);
    if suppressed {
        // Catches a taskbar Explorer re-created or showed while the show hook was not there yet.
        hide_taskbars();
    }
    let (taskbars, tray_pid) = taskbar_rects();
    // A hidden taskbar never pops up: the dock keeps its normal 8px above the bottom.
    let taskbars = if suppressed { Vec::new() } else { taskbars };
    sync_dock_count(&monitors);
    if let Some(lead) = lead_id() {
        dock_mut(lead, |dock| {
            follow_taskbar(dock, tray_pid);
            Some(())
        });
    }
    let mut reserved = Vec::new();
    for id in dock_ids() {
        dock_mut(id, |dock| {
            place_dock(dock, &monitors, &taskbars);
            let p = dock.placement.as_ref()?;
            // A real reservation already shrinks the work area for everyone else.
            if dock.reserved.is_none() {
                let w = to_bottom(p.edge, p.window);
                reserved.push((p.monitor_name.clone(), p.edge, w.bottom - w.top));
            }
            Some(())
        });
    }
    *RESERVED.lock().unwrap_or_else(|p| p.into_inner()) = reserved;
    let dpi = DOCKS.with(|d| d.borrow().iter().filter_map(|x| x.placement.as_ref().map(|p| p.dpi)).max());
    if let Some(dpi) = dpi {
        let icon = DOCKS.with(|d| d.borrow().first().map_or(ICON, |x| x.model.borrow().metrics.icon));
        let px = (icon * dpi.max(96) as f32 / 96.0).round() as u32;
        if ICON_PX.swap(px, Ordering::Relaxed) != px {
            request_refresh();
        }
    }
}

/// First run or Explorer restarted: follow the taskbar's moves (auto-hide pop-up) and its show
/// events (re-hide while suppressed). The lead dock holds the hooks.
fn follow_taskbar(dock: &mut Dock, tray_pid: u32) {
    if tray_pid == dock.taskbar_pid {
        return;
    }
    unsafe {
        for h in dock.taskbar_hooks.drain(..) {
            let _ = UnhookWinEvent(h);
        }
        if tray_pid != 0 {
            for ev in [EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW] {
                let h = SetWinEventHook(ev, ev, None, Some(taskbar_event_proc), tray_pid, 0, WINEVENT_OUTOFCONTEXT);
                if h.is_invalid() {
                    logger::warn(format!("dock: taskbar hook {ev:#x} unavailable"));
                } else {
                    dock.taskbar_hooks.push(h);
                }
            }
        }
    }
    dock.taskbar_pid = tray_pid;
}

fn place_dock(dock: &mut Dock, monitors: &[MonitorSlot], taskbars: &[RECT]) {
    let mut monitors = monitors.to_vec();
    if let Some((name, edge, rect)) = &dock.reserved {
        // Our own reservation is not space the Dock can be placed outside of.
        if let Some(m) = monitors.iter_mut().find(|m| &m.name == name) {
            let r = to_bottom(*edge, *rect);
            m.work = unreserved_work(m.work, m.bounds, r.bottom - r.top, *edge);
        }
    }
    let which = dock.cfg.monitor;
    let index = match &dock.monitor {
        Some(name) => monitors.iter().position(|m| &m.name == name),
        None => {
            let summoned = crate::overlay::target();
            summoned
                .as_deref()
                .or_else(|| dock.active_display.as_deref().filter(|_| which == DockMonitor::Active))
                .and_then(|name| monitors.iter().position(|m| m.name == name))
                .or_else(|| select_monitor(&monitors, which))
        }
    };
    let (size, metrics) = {
        let mut m = dock.model.borrow_mut();
        let metrics = m.metrics;
        let only = dock.cfg.current_monitor_only;
        let name = index.map(|i| monitors[i].name.clone());
        let (items, pinned) = match name.filter(|_| only) {
            Some(name) => filter_items(&m.raw, m.raw_pinned, |h| {
                monitor::monitor_for_window(HWND(h as *mut c_void)).is_none_or(|w| w.name == name)
            }),
            None => (m.raw.clone(), m.raw_pinned),
        };
        m.items = items;
        m.pinned = pinned;
        let len = index.map(|i| {
            let w = to_bottom(metrics.edge, monitors[i].work);
            DpiScale::from_dpi(monitors[i].dpi).px_to_dip(w.right - w.left)
        });
        let running = m.items.len() - m.pinned;
        let mut layout = fit_layout_with_power(len.unwrap_or(f32::INFINITY), m.launcher, m.pinned, running, m.power, &metrics);
        if metrics.full {
            if let Some(span) = len {
                layout = stretch_layout(layout, span);
            }
        }
        m.layout = layout;
        (m.size(), metrics)
    };
    let placement = index.map(|i| place_on(&monitors, i, if metrics.vertical() { size.height } else { size.width }, &metrics, taskbars));
    sync_reservation(dock, placement.as_ref(), index.map(|i| monitors[i].bounds));
    if let Some(p) = &placement {
        dock.window.sync_bounds_dip(POINT { x: p.window.left, y: p.window.top }, size, p.dpi, true);
    }
    dock.placement = placement;
}

pub(crate) fn summon_changed() {
    DOCKS.with(|d| {
        for dock in d.borrow_mut().iter_mut() {
            dock.autohide = AutoHide::default();
        }
    });
    replace();
    if crate::overlay::target().is_some() {
        let hwnd = summon_hwnd();
        SUMMONED.with(|s| s.set(hwnd));
        crate::overlay::refresh_z_order(crate::overlay::window(hwnd));
    }
}

/// The dock window on the summoned monitor (the lead when there is one dock), or the one the
/// last summon raised once the hold has ended.
pub(crate) fn summon_hwnd() -> isize {
    let target = crate::overlay::target();
    let found = DOCKS.with(|d| {
        let docks = d.borrow();
        let on_target = target.as_deref().and_then(|name| {
            docks.iter().find(|x| x.placement.as_ref().is_some_and(|p| p.monitor_name == name))
        });
        on_target.or(docks.first().filter(|_| target.is_some())).map(|x| x.window.hwnd().0 as isize)
    });
    found.unwrap_or_else(|| {
        let last = SUMMONED.with(|s| s.get());
        let alive = DOCKS.with(|d| d.borrow().iter().any(|x| x.window.hwnd().0 as isize == last));
        if alive { last } else { DOCKS.with(|d| d.borrow().first().map_or(0, |x| x.window.hwnd().0 as isize)) }
    })
}

pub(crate) fn menu_open() -> bool {
    dock_menu::is_open()
}

pub(crate) fn cursor_position() -> Option<POINT> {
    let mut position = POINT::default();
    unsafe { GetCursorPos(&mut position) }.ok().map(|_| position)
}

fn cursor_monitor(point: POINT) -> Option<monitor::MonitorInfo> {
    monitor::info_for(unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONULL) })
}

fn foreground_display(hwnd: HWND, app: bool) -> Option<String> {
    let mut name = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut name) };
    let class = String::from_utf16_lossy(&name[..len.max(0) as usize]);
    if foreground_sets_display(&class, app) {
        monitor::monitor_for_window(hwnd).map(|m| m.name)
    } else {
        None
    }
}

fn foreground_sets_display(class: &str, real_app: bool) -> bool {
    real_app && !class.is_empty() && !crate::active_window::is_desktop_or_shell_surface(class)
}

fn move_active_display(id: u32, name: String, edge_start: Option<Instant>) -> bool {
    let changed = dock_mut(id, |dock| {
        if dock.placement.as_ref().is_some_and(|p| p.monitor_name == name) {
            dock.active_display = Some(name);
            return Some(false);
        }
        dock.active_display = Some(name);
        dock.edge_candidate = None;
        dock.autohide = AutoHide { in_strip_since: edge_start, ..AutoHide::default() };
        dock.model.borrow_mut().hover = None;
        Some(true)
    })
    .unwrap_or(false);
    if changed {
        show_tooltip(id, None);
        replace_geometry();
        request_refresh();
    }
    changed
}

/// `monitor = "active"` (one dock): follows the foreground app, or the pointer pushed against
/// the dock's edge of another monitor.
fn update_active_display(id: u32, fg: HWND, overlap: bool, cursor: Option<POINT>) {
    let target = dock_mut(id, |dock| {
        let placement = dock.placement.as_ref()?;
        if dock.cfg.monitor != DockMonitor::Active || dock_menu::is_open() {
            return None;
        }
        if crate::overlay::target().is_some() {
            return None;
        }
        if dock.cfg.visibility == DockVisibility::AlwaysShow {
            return foreground_display(fg, overlap).map(|name| (name, None));
        }
        if let Some(point) = cursor {
            if (dock.visible || dock.autohide.revealed) && contains(placement.hot, point)
                && cursor_monitor(point).is_some_and(|m| m.name == placement.monitor_name)
            {
                dock.edge_candidate = None;
                return None;
            }
            if let Some(mon) = cursor_monitor(point) {
                let max_strip = DpiScale::from_dpi(mon.dpi).dip_to_px(STRIP_SHARED_DIP);
                let metrics = dock.model.borrow().metrics;
                if mon.name != placement.monitor_name && near_edge(metrics.edge, mon.bounds, point, max_strip)
                    && !crate::appbar::is_monitor_fullscreen(&mon.name)
                {
                    let monitors: Vec<_> = monitor::enumerate_monitors().iter().map(MonitorSlot::from).collect();
                    if let Some(index) = monitors.iter().position(|m| m.name == mon.name) {
                        let size = dock.model.borrow().size();
                        let len = if metrics.vertical() { size.height } else { size.width };
                        let candidate = place_on(&monitors, index, len, &metrics, &[]);
                        if contains(candidate.strip, point) {
                            let now = Instant::now();
                            let pending = dock.edge_candidate.get_or_insert_with(|| (mon.name.clone(), now));
                            if pending.0 != mon.name {
                                *pending = (mon.name.clone(), now);
                            }
                            return (!candidate.needs_dwell || now.duration_since(pending.1) >= DWELL)
                                .then_some((mon.name, Some(pending.1)));
                        }
                    }
                }
            }
        }
        dock.edge_candidate = None;
        foreground_display(fg, overlap).map(|name| (name, None))
    });
    if let Some((name, start)) = target {
        move_active_display(id, name, start);
    }
}

fn dock_visibility(
    auto_hide: &mut AutoHide,
    sample: &Sample,
    now: Instant,
    summoned: bool,
    empty: bool,
) -> Decision {
    if empty {
        Decision { shown: false, poll_ms: None }
    } else if summoned {
        Decision { shown: true, poll_ms: None }
    } else {
        auto_hide.update(sample, now)
    }
}

/// Visible app windows (not Margin's, not minimised or cloaked) and whether each is maximised.
fn app_window_frames() -> Vec<(RECT, bool)> {
    use windows::Win32::Graphics::Dwm::DWMWA_EXTENDED_FRAME_BOUNDS;
    use windows::Win32::UI::WindowsAndMessaging::IsZoomed;
    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        (*(lparam.0 as *mut Vec<HWND>)).push(hwnd);
        BOOL(1)
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut Vec<HWND> as isize));
    }
    let own_pid = unsafe { GetCurrentProcessId() };
    let mut out = Vec::new();
    for hwnd in all {
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == own_pid || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                continue;
            }
            let mut cloaked = 0u32;
            let is_cloaked = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4).is_ok() && cloaked != 0;
            let deleted = is_tasklist_deleted(hwnd);
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.0.is_null());
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let mut title = [0u16; 2];
            let has_title = GetWindowTextW(hwnd, &mut title) > 0;
            if !is_taskbar_window(true, is_cloaked, deleted, owned, ex, has_title) {
                continue;
            }
            let mut frame = RECT::default();
            let ok = DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut frame as *mut RECT as *mut c_void, std::mem::size_of::<RECT>() as u32).is_ok();
            if !ok && GetWindowRect(hwnd, &mut frame).is_err() {
                continue;
            }
            out.push((frame, IsZoomed(hwnd).as_bool()));
        }
    }
    out
}

pub(crate) fn invalidate_covers_cache() {
    COVERS.with(|c| *c.borrow_mut() = None);
}

/// Some window maximised or snapped under `target` on `edge` (reuses the Dock's coverage rule).
pub(crate) fn any_window_covers_edge(work: RECT, target: RECT, edge: BarEdge) -> bool {
    COVERS.with(|c| {
        let mut c = c.borrow_mut();
        c.get_or_insert_with(app_window_frames)
            .iter()
            .any(|&(r, zoomed)| covers_dock(r, zoomed, work, target, edge))
    })
}

/// Some window maximised or snapped under the pill (cached until the next window event).
fn covered_by_any(p: &Placement) -> bool {
    any_window_covers_edge(p.work, p.pill, p.edge)
}

/// Active-monitor docks that hide must watch the pointer for another monitor's edge.
fn follows_pointer(cfg: &DockConfig, many_monitors: bool) -> bool {
    many_monitors && cfg.monitor == DockMonitor::Active && cfg.visibility != DockVisibility::AlwaysShow
}

fn evaluate() {
    let fg = unsafe { GetForegroundWindow() };
    let root = unsafe { GetAncestor(fg, GA_ROOTOWNER) };
    let cursor = cursor_position();
    let overlap_rect = crate::appbar::foreground_app_rect();
    let menu_open = dock_menu::is_open();
    let summoned = crate::overlay::target();
    let ids = dock_ids();
    let many_monitors = unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CMONITORS)
    } > 1;
    if let Some(&lead) = ids.first() {
        update_active_display(lead, fg, overlap_rect.is_some(), cursor);
    }
    let mut poll: Option<u32> = None;
    for &id in &ids {
        let action = dock_mut(id, |dock| {
            let p = dock.placement.clone()?;
            let empty = {
                let mut m = dock.model.borrow_mut();
                let active = active_index(&m.items[..m.layout.slots.len()], fg.0 as isize, root.0 as isize);
                // While the menu is open its owner (the host) is in front; keep the app's dot.
                if !menu_open && m.active != active {
                    m.active = active;
                    dock.window.request_redraw();
                }
                m.layout.slots.is_empty() && m.layout.launcher.is_none()
            };
            let smart = dock.cfg.visibility == DockVisibility::SmartHide;
            let sample = Sample {
                mode: dock.cfg.visibility,
                fullscreen: crate::appbar::is_monitor_fullscreen(&p.monitor_name),
                overlapped: overlap_rect.is_some_and(|r| overlaps_visibly(r, p.pill)) || (smart && covered_by_any(&p)),
                cursor: if menu_open { None } else { cursor },
                strip: p.strip,
                hot: p.hot,
                needs_dwell: p.needs_dwell,
                was_shown: dock.visible,
            };
            let near_reveal = smart && !empty && !sample.fullscreen && !sample.was_shown
                && sample.cursor.is_some_and(|pt| contains(sample.strip, pt));
            crate::ui::comp_window::prepare_liquid_at_edge(
                dock.window.hwnd(), near_reveal.then_some(p.pill),
            );
            let override_visibility = summoned.as_deref() == Some(p.monitor_name.as_str());
            let mut decision = dock_visibility(&mut dock.autohide, &sample, Instant::now(), override_visibility, empty);
            if !empty && menu_open && !sample.fullscreen {
                decision.shown = true;
            }
            if !override_visibility && !empty && follows_pointer(&dock.cfg, many_monitors) {
                decision.poll_ms = Some(if dock.edge_candidate.is_some() { POLL_DWELL_MS } else { decision.poll_ms.unwrap_or(POLL_MS) });
            }
            Some(decision)
        });
        if let Some(decision) = action {
            poll = match (poll, decision.poll_ms) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            set_shown(id, decision.shown);
        }
    }
    // One cursor check for every dock, on the lead's host.
    if let Some(&lead) = ids.first() {
        dock_mut(lead, |dock| {
            if poll != dock.poll_ms {
                unsafe {
                    match poll {
                        Some(ms) => {
                            SetTimer(dock.host, POLL_TIMER, ms, None);
                        }
                        None => {
                            let _ = KillTimer(dock.host, POLL_TIMER);
                        }
                    }
                }
                dock.poll_ms = poll;
            }
            Some(())
        });
    }
    crate::ui::visualizer::refresh();
}

/// Starts the 160ms slide towards `shown` (instant with Windows animations off).
fn set_shown(id: u32, shown: bool) {
    if !shown && PREVIEW_DOCK.with(|p| p.get()) == id {
        dock_preview::dismiss();
    }
    let hide_tip = dock_mut(id, |dock| {
        let current = {
            let m = dock.model.borrow();
            if m.shown == shown {
                return None;
            }
            let progress = dock.window.eased_progress(SLIDE_ANIM, Instant::now());
            slide_offset(m.from, m.shown, progress)
        };
        {
            let mut m = dock.model.borrow_mut();
            m.from = current;
            m.shown = shown;
            if !shown {
                m.hover = None;
                m.border_cursor = None;
                m.pointed = false;
                m.point_from = 0.0;
            }
        }
        crate::ui::comp_window::trace_glass_reveal(dock.window.hwnd(), "Dock", shown);
        if shown && !dock.visible {
            dock.visible = true;
            dock.window.set_visible(true);
        }
        dock.window.cancel_hover();
        dock.window.start_transition(SLIDE_ANIM, Duration::from_millis(dock.cfg.speed.slide_ms()), Instant::now());
        dock.window.request_redraw();
        Some(!shown)
    });
    if hide_tip == Some(true) {
        show_tooltip(id, None);
    }
}

/// The slide-out finished: hide the window so it has no hit area at all.
fn hide_window_if_hidden(id: u32) {
    dock_mut(id, |dock| {
        let hidden = !dock.model.borrow().shown;
        if hidden && dock.visible && dock.window.eased_progress(SLIDE_ANIM, Instant::now()) >= 1.0 {
            dock.visible = false;
            dock.window.set_visible(false);
        }
        Some(())
    });
}

/// A slot of dock `d` in screen px (`lift`: raised as a hovered icon is).
fn slot_screen_rect(d: &Dock, slot: Rect, lift: bool) -> Option<RECT> {
    let p = d.placement.as_ref()?;
    let m = d.model.borrow();
    let dy = match (lift, m.metrics.edge_far()) {
        (false, _) => 0.0,
        (true, true) => -RISE,
        (true, false) => RISE,
    };
    let o = m.metrics.pill_origin();
    let r = m.metrics.tr(Rect::new(slot.x, slot.y + dy, slot.width, slot.height));
    let s = DpiScale::from_dpi(p.dpi);
    let to_px = |v: f32| (v * s.factor()).round() as i32;
    Some(RECT {
        left: p.window.left + to_px(o.x + r.x),
        top: p.window.top + to_px(o.y + r.y),
        right: p.window.left + to_px(o.x + r.right()),
        bottom: p.window.top + to_px(o.y + r.bottom()),
    })
}

fn show_tooltip(id: u32, idx: Option<usize>) {
    let target = dock_ref(id, |dock| {
        let p = dock.placement.as_ref()?;
        let (name, slot, theme) = {
            let m = dock.model.borrow();
            let i = idx.filter(|_| m.shown)?;
            (m.items.get(i)?.name.clone(), *m.layout().slots.get(i)?, m.theme)
        };
        let rect = slot_screen_rect(dock, slot, true)?;
        let bounds = monitor::enumerate_monitors().into_iter().find(|m| m.name == p.monitor_name)?.bounds;
        Some((rect, p.edge, bounds, DpiScale::from_dpi(p.dpi), theme, name))
    });
    let owner = dock_ref(id, |d| Some(d.window.hwnd().0 as isize)).unwrap_or(0);
    match target {
        Some((rect, edge, bounds, s, theme, name)) => {
            crate::bar::show_tooltip_on_main_thread(owner, rect, edge, bounds, s, theme, &name)
        }
        None if owner != 0 => crate::bar::hide_tooltip_for_bar(owner),
        None => {}
    }
}

fn item_by_key(id: u32, key: &str) -> Option<(DockItem, bool)> {
    dock_ref(id, |d| {
        let m = d.model.borrow();
        let i = m.items.iter().position(|it| it.key == key)?;
        Some((m.items[i].clone(), i < m.pinned))
    })
}

/// The foreground window and its root owner, or zeros when there is none or it is minimised
/// (a minimised window can stay foreground; clicking its app must restore it).
fn foreground_pair() -> (isize, isize) {
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() || unsafe { IsIconic(fg) }.as_bool() {
        return (0, 0);
    }
    (fg.0 as isize, unsafe { GetAncestor(fg, GA_ROOTOWNER) }.0 as isize)
}

/// The window of `windows` highest in Z-order (the app's most recently used one).
fn most_recent(windows: &[isize]) -> Option<isize> {
    unsafe extern "system" fn find(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let (set, found) = &mut *(lparam.0 as *mut (&[isize], Option<isize>));
        if set.contains(&(hwnd.0 as isize)) {
            *found = Some(hwnd.0 as isize);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut state: (&[isize], Option<isize>) = (windows, None);
    unsafe {
        let _ = EnumWindows(Some(find), LPARAM(&mut state as *mut _ as isize));
    }
    state.1
}

/// True when `fg` is `target` or a window owned by `target` (`GA_ROOTOWNER`).
fn is_foreground_target(target: isize, fg: isize, fg_root_owner: isize) -> bool {
    target != 0 && (fg == target || fg_root_owner == target)
}

unsafe fn foreground_is(target: HWND) -> bool {
    let fg = GetForegroundWindow();
    if fg.0.is_null() {
        return false;
    }
    let owner = GetAncestor(fg, GA_ROOTOWNER);
    is_foreground_target(target.0 as isize, fg.0 as isize, owner.0 as isize)
}

unsafe fn window_class_name(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return "<none>".to_string();
    }
    let mut buf = [0u16; 128];
    let len = GetClassNameW(hwnd, &mut buf).max(0) as usize;
    if len == 0 { "<unknown>".to_string() } else { String::from_utf16_lossy(&buf[..len]) }
}

/// Brings `h` to the front from the never-activating dock: restore if minimised, then attach
/// to the foreground thread's input for the call so the foreground lock lets it through.
/// If Windows still keeps another window in front, falls back to `SwitchToThisWindow`.
pub(crate) fn focus_window(h: isize) -> bool {
    let hwnd = HWND(h as *mut c_void);
    unsafe {
        if !IsWindow(hwnd).as_bool() || IsHungAppWindow(hwnd).as_bool() {
            return false;
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        let me = GetCurrentThreadId();
        let fg_thread = if fg.0.is_null() || IsHungAppWindow(fg).as_bool() { 0 } else { GetWindowThreadProcessId(fg, None) };
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let set_ok = SetForegroundWindow(hwnd).as_bool();
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        if foreground_is(hwnd) {
            return true;
        }
        let target_class = window_class_name(hwnd);
        let fg_class = window_class_name(GetForegroundWindow());
        // Adapted from PixelPerch (MIT, (c) Rover1218)
        SwitchToThisWindow(hwnd, true);
        let switched = foreground_is(hwnd);
        logger::info(format!(
            "dock: focus fallback target={target_class} fg={fg_class} set_fg={set_ok} switched={switched}"
        ));
        switched
    }
}

fn launch_entry(entry: Arc<Entry>) {
    launcher::launch(entry, |ok| {
        if !ok {
            logger::warn("dock: launch failed");
        }
    });
}

/// Left click ([`click_action`]).
fn activate(id: u32, key: &str) {
    activate_with(id, key, unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } >= 0);
}

/// `cycle`: an app with several windows goes to its next window instead of opening the picker.
fn activate_with(id: u32, key: &str, cycle: bool) {
    dock_preview::dismiss();
    let Some((item, _)) = item_by_key(id, key) else {
        return;
    };
    crate::overlay::dismiss();
    let (fg, root) = foreground_pair();
    match click_action(&item.windows, fg, root, most_recent(&item.windows), item.entry.is_some(), cycle) {
        ClickAction::Choose => show_picker(id, key),
        ClickAction::Focus(h) => {
            if !focus_window(h) {
                request_refresh();
            }
        }
        ClickAction::Minimize(h) => unsafe {
            let hwnd = HWND(h as *mut c_void);
            if IsWindow(hwnd).as_bool() && !IsHungAppWindow(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
        },
        ClickAction::Launch => {
            if let Some(entry) = item.entry {
                launch_entry(entry);
            }
        }
        ClickAction::Nothing => request_refresh(),
    }
}

/// Middle click: a new instance or window, like the menu's New window.
fn new_window(id: u32, key: &str) {
    crate::overlay::dismiss();
    if let Some(entry) = item_by_key(id, key).and_then(|(item, _)| item.entry) {
        launch_entry(entry);
    }
}

/// The pinned list as it stands: `[dock] pinned`, or the pins shown when the key is unset.
fn current_pins(dock: &Dock) -> Vec<String> {
    match &dock.cfg.pinned {
        Some(list) => list.clone(),
        None => {
            let m = dock.model.borrow();
            m.items[..m.pinned.min(m.items.len())].iter().map(|it| it.name.clone()).collect()
        }
    }
}

/// Pins or unpins the app `key` (writes `[dock] pinned`).
fn set_pin(id: u32, key: &str, pin: bool) {
    let info = dock_ref(id, |dock| {
        let item = dock.model.borrow().items.iter().find(|it| it.key == key)?.clone();
        Some((item.entry, current_pins(dock), item.pin_specs))
    });
    let Some((entry, mut current, specs)) = info else {
        return;
    };
    let Some(entry) = entry else {
        logger::info("dock: this app is not in the App Launcher index, so it cannot be pinned");
        return;
    };
    let list = if !pin && !specs.is_empty() {
        current.retain(|value| !specs.contains(value));
        current
    } else {
        edit_pins(current, &entry.name, pin)
    };
    let array: toml_edit::Array = list.iter().map(String::as_str).collect();
    if let Err(e) = config::update_config_key("dock", "pinned", array) {
        logger::warn(format!("dock: could not save pinned apps: {e}"));
    }
}

fn window_title(h: isize) -> String {
    let mut buf = [0u16; 256];
    // GetWindowTextW reads another process's caption without sending it a message.
    let n = unsafe { GetWindowTextW(HWND(h as *mut c_void), &mut buf) }.max(0) as usize;
    let t = crate::active_window::sanitize_untrusted_text(&String::from_utf16_lossy(&buf[..n]), 80);
    if t.is_empty() {
        "Window".to_string()
    } else {
        t
    }
}

// Adapted from PixelPerch (MIT, (c) Rover1218)
/// The Segoe Fluent Icons (MDL2 fallback) glyph leading a dock menu row.
fn menu_glyph(cmd: &MenuCmd) -> char {
    use crate::dock_actions::PowerAction;
    match cmd {
        MenuCmd::Focus(_) | MenuCmd::Open(_) => '\u{ECAA}',
        MenuCmd::NewWindow => '\u{E8A7}',
        MenuCmd::Pin => '\u{E718}',
        MenuCmd::Unpin => '\u{E77A}',
        MenuCmd::Close(_) | MenuCmd::CloseAll | MenuCmd::Quit => '\u{E8BB}',
        MenuCmd::EndTask => '\u{E71A}',
        MenuCmd::Power(PowerAction::Lock) => '\u{E72E}',
        MenuCmd::Power(PowerAction::Sleep) => '\u{E708}',
        MenuCmd::Power(PowerAction::Restart) => '\u{E777}',
        MenuCmd::Power(PowerAction::Shutdown) => '\u{E7E8}',
        MenuCmd::Settings => '\u{E713}',
        MenuCmd::EditWidgets => '\u{E70F}',
        MenuCmd::ToggleVisibility => '\u{E7B3}',
        MenuCmd::ToggleTaskbar => '\u{E75B}',
    }
}

fn to_flyout_rows(rows: &[MenuRow], armed: Option<crate::dock_actions::PowerAction>) -> Vec<FlyoutRow> {
    rows.iter()
        .map(|row| match row {
            MenuRow::Separator => FlyoutRow::Separator,
            MenuRow::Item(label, cmd) => {
                let danger = matches!(cmd, MenuCmd::EndTask | MenuCmd::Quit)
                    || matches!(cmd, MenuCmd::Power(a) if armed == Some(*a));
                FlyoutRow::Item(FlyoutItem {
                    label: label.clone(),
                    glyph: menu_glyph(cmd),
                    danger,
                })
            }
        })
        .collect()
}

/// Builds a [`MenuAnchor`] aligned to `slot` (or `fallback_pt`) and flush with the Dock pill's edge.
fn menu_anchor(id: u32, slot: Option<Rect>, fallback_pt: POINT) -> Option<MenuAnchor> {
    dock_ref(id, |d| {
        let place = d.placement.as_ref()?;
        let theme = d.model.borrow().theme;
        let info = monitor::resolve_monitor_by_name(&place.monitor_name, d.host)?;
        let slot_px = slot
            .and_then(|s| slot_screen_rect(d, s, false))
            .unwrap_or(RECT {
                left: fallback_pt.x,
                top: fallback_pt.y,
                right: fallback_pt.x + 1,
                bottom: fallback_pt.y + 1,
            });
        // Span across the pill's thickness so the flyout's 8 DIP gap is from the pill's outer edge.
        let anchor_px = match place.edge {
            BarEdge::Top | BarEdge::Bottom => RECT { top: place.pill.top, bottom: place.pill.bottom, ..slot_px },
            BarEdge::Left | BarEdge::Right => RECT { left: place.pill.left, right: place.pill.right, ..slot_px },
        };
        Some(MenuAnchor {
            anchor_px,
            monitor_px: info.bounds,
            edge: place.edge,
            dpi: place.dpi,
            theme,
        })
    })
}

fn on_menu_closed() {
    evaluate();
}

/// Opens a rounded Ink flyout menu anchored to `slot` on dock `id`.
fn open_flyout(
    id: u32,
    tag: String,
    slot: Option<Rect>,
    fallback_pt: POINT,
    rows: Vec<MenuRow>,
    armed: Option<crate::dock_actions::PowerAction>,
    mut on_cmd: impl FnMut(MenuCmd) -> Option<Vec<FlyoutRow>> + 'static,
) {
    dock_preview::dismiss();
    let Some(anchor) = menu_anchor(id, slot, fallback_pt) else {
        return;
    };
    show_tooltip(id, None);
    let flyout_rows = to_flyout_rows(&rows, armed);
    dock_menu::open(
        tag,
        anchor,
        flyout_rows,
        Box::new(move |idx| match rows.get(idx) {
            Some(MenuRow::Item(_, cmd)) => match on_cmd(cmd.clone()) {
                Some(next_rows) => PickOutcome::KeepOpen(next_rows),
                None => PickOutcome::Close,
            },
            _ => PickOutcome::Close,
        }),
        on_menu_closed,
    );
}

/// Right-click: opens the app's rounded Ink flyout menu; the pick is applied by key so item
/// refreshes while it is open are harmless.
fn show_menu(id: u32, key: String, pt: POINT) {
    let Some((item, pinned)) = item_by_key(id, &key) else {
        return;
    };
    let slot = dock_ref(id, |d| {
        let m = d.model.borrow();
        let idx = m.items.iter().position(|it| it.key == key)?;
        m.layout.slots.get(idx).copied()
    });
    let (fg, root) = foreground_pair();
    let front = item.windows.iter().copied().find(|&h| fg != 0 && (h == fg || h == root));
    let target = front.or_else(|| most_recent(&item.windows));
    let titles: Vec<(isize, String)> = item.windows.iter().map(|&h| (h, window_title(h))).collect();
    let ends = end_candidates(&item.windows);
    let rows = menu_rows(&titles, target, pinned, item.entry.is_some(), !ends.is_empty());
    if rows.is_empty() {
        return;
    }
    let windows = item.windows.clone();
    let name = item.name.clone();
    let tag = format!("app:{id}:{key}");
    open_flyout(id, tag, slot, pt, rows, None, move |cmd| {
        match cmd {
            MenuCmd::Focus(h) => {
                crate::overlay::dismiss();
                if !focus_window(h) {
                    request_refresh();
                }
            }
            // Single-instance apps (most Store apps, Spotify, Teams...) only bring their window up.
            MenuCmd::NewWindow => new_window(id, &key),
            MenuCmd::Pin => set_pin(id, &key, true),
            MenuCmd::Unpin => set_pin(id, &key, false),
            MenuCmd::Close(h) => close_window(h),
            MenuCmd::CloseAll => windows.iter().for_each(|&h| close_window(h)),
            MenuCmd::EndTask => end_task(&name, &ends),
            _ => {}
        }
        None
    });
}

fn close_window(h: isize) {
    let hwnd = HWND(h as *mut c_void);
    unsafe {
        if IsWindow(hwnd).as_bool() {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

fn cursor_point() -> POINT {
    let mut pt = POINT::default();
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) };
    pt
}

/// Ctrl+Click on an app with several windows: pick one.
fn show_picker(id: u32, key: &str) {
    let Some((item, _)) = item_by_key(id, key) else { return };
    let slot = dock_ref(id, |d| {
        let m = d.model.borrow();
        let idx = m.items.iter().position(|it| it.key == key)?;
        m.layout.slots.get(idx).copied()
    });
    let titles: Vec<(isize, String)> = item.windows.iter().map(|&h| (h, window_title(h))).collect();
    let rows = picker_rows(&titles);
    if rows.is_empty() {
        return;
    }
    open_flyout(id, format!("picker:{id}:{key}"), slot, cursor_point(), rows, None, move |cmd| {
        if let MenuCmd::Focus(h) = cmd {
            crate::overlay::dismiss();
            if !focus_window(h) {
                request_refresh();
            }
        }
        None
    });
}

thread_local! {
    static POWER_GATE: RefCell<crate::dock_actions::PowerGate> = RefCell::new(crate::dock_actions::PowerGate::default());
}

/// The pointer is on item `idx` of dock `id` (or off the items): (re)starts the 300 ms rest
/// timer, or drops a preview for an app that is not running.
fn preview_hover(id: u32, idx: Option<usize>) {
    let Some(host) = dock_ref(id, |d| Some(d.host)).filter(|h| !h.0.is_null()) else { return };
    unsafe {
        let _ = KillTimer(host, PREVIEW_TIMER);
    }
    let Some(i) = idx else { return };
    let windows = dock_ref(id, |d| d.model.borrow().items.get(i).map(|it| it.windows.clone()));
    match windows {
        Some(w) if !w.is_empty() && !dock_menu::is_open() => {
            if dock_preview::showing().as_deref() != Some(&w[..w.len().min(dock_preview::MAX_WINDOWS)]) {
                unsafe {
                    SetTimer(host, PREVIEW_TIMER, PREVIEW_REST_MS, None);
                }
            }
        }
        _ => dock_preview::dismiss(),
    }
}

fn pick_preview_window(h: isize) {
    crate::overlay::dismiss();
    if !focus_window(h) {
        request_refresh();
    }
}

fn open_hover_preview(id: u32) {
    if dock_menu::is_open() || launcher::game_running() {
        return;
    }
    let args = dock_ref(id, |dock| {
        let place = dock.placement.as_ref()?;
        let (windows, slot, theme) = {
            let m = dock.model.borrow();
            let i = m.hover?;
            let item = m.items.get(i)?;
            if item.windows.is_empty() || !m.shown {
                return None;
            }
            (item.windows.clone(), *m.layout.slots.get(i)?, m.theme)
        };
        let anchor = slot_screen_rect(dock, slot, false)?;
        // Across the whole pill, as the preview's leave check expects.
        let anchor = match place.edge {
            BarEdge::Top | BarEdge::Bottom => RECT { top: place.pill.top, bottom: place.pill.bottom, ..anchor },
            BarEdge::Left | BarEdge::Right => RECT { left: place.pill.left, right: place.pill.right, ..anchor },
        };
        let info = monitor::resolve_monitor_by_name(&place.monitor_name, dock.host)?;
        Some((windows, anchor, place.pill, info.bounds, place.dpi, theme, place.edge))
    });
    if let Some((windows, anchor, pill, work, dpi, theme, edge)) = args {
        let titles = windows.iter().map(|&h| window_title(h)).collect();
        show_tooltip(id, None);
        PREVIEW_DOCK.with(|p| p.set(id));
        dock_preview::show(windows, titles, anchor, pill, work, dpi, theme, edge, pick_preview_window, close_window);
    }
}

thread_local! {
    /// The app a drag has rested on: slot, since when, and whether it was raised already.
    static DROP_REST: RefCell<Option<(usize, Instant, bool)>> = const { RefCell::new(None) };
}

/// Where a dragged file is: the app slot under it and whether it is over a Dock pill (the dock
/// is remembered for [`drop_over`] and [`drop_files`]).
fn drop_probe(screen: POINT) -> (Option<usize>, bool) {
    DOCKS.with(|d| {
        let Ok(docks) = d.try_borrow() else { return (None, false) };
        for dock in docks.iter() {
            let Some(p) = dock.placement.as_ref().filter(|p| contains(p.window, screen)) else { continue };
            let Ok(m) = dock.model.try_borrow() else { return (None, false) };
            let mut pt = screen;
            if !unsafe { ScreenToClient(dock.window.hwnd(), &mut pt) }.as_bool() {
                return (None, false);
            }
            DROP_DOCK.with(|c| c.set(dock.id));
            let s = DpiScale::from_dpi(p.dpi);
            let dip = m.metrics.in_layout(Point::new(s.px_to_dip(pt.x), s.px_to_dip(pt.y)));
            let on_pill = dip.x >= 0.0 && dip.x < m.layout.width && dip.y >= 0.0 && dip.y < m.layout.thick;
            return (slot_at(&m.layout, dip).filter(|&i| i < m.items.len()), on_pill);
        }
        (None, false)
    })
}

/// A drag moved over `idx` (an app slot) or left: lifts the icon, and raises a running app the
/// drag has rested on.
fn drop_over(idx: Option<usize>) {
    let id = DROP_DOCK.with(|c| c.get());
    let raise = DROP_REST.with(|r| {
        let mut rest = r.borrow_mut();
        let Some(i) = idx else {
            *rest = None;
            return None;
        };
        let now = Instant::now();
        match rest.as_mut() {
            Some((cur, since, raised)) if *cur == i => {
                if dock_drop::should_raise(*since, now, *raised) {
                    *raised = true;
                    return Some(i);
                }
            }
            _ => *rest = Some((i, now, false)),
        }
        None
    });
    DOCKS.with(|d| {
        if let Ok(docks) = d.try_borrow() {
            for dock in docks.iter() {
                if let Ok(mut m) = dock.model.try_borrow_mut() {
                    let hover = if dock.id == id { idx } else { None };
                    if m.hover != hover && (dock.id == id || m.hover.is_some()) {
                        m.hover = hover;
                        dock.window.request_redraw();
                    }
                }
            }
        }
    });
    if let Some(i) = raise {
        post(move || {
            let windows = dock_ref(id, |d| d.model.borrow().items.get(i).map(|it| it.windows.clone()));
            if let Some(h) = windows.as_deref().and_then(most_recent) {
                focus_window(h);
            }
        });
    }
}

/// Resolves a dropped program or shortcut to the executable the Dock pins.
fn pin_target(path: &Path) -> Option<String> {
    let exe = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
        PathBuf::from(launcher::shortcut_identity(path)?.executable?)
    } else {
        path.to_path_buf()
    };
    local_executable(&exe).then(|| exe.to_string_lossy().into_owned())
}

fn drop_files(idx: Option<usize>, on_dock: bool, files: Vec<PathBuf>) {
    let id = DROP_DOCK.with(|c| c.get());
    post(move || {
        let target = idx.and_then(|i| dock_ref(id, |d| d.model.borrow().items.get(i).map(|it| PathBuf::from(&it.key))));
        let target = target.filter(|p| local_executable(p));
        match dock_drop::plan(target.as_deref(), on_dock, &files) {
            dock_drop::Plan::OpenWith { exe, files } => {
                let exe: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
                let args: Vec<u16> = dock_drop::parameters(&files).encode_utf16().chain([0]).collect();
                unsafe {
                    windows::Win32::UI::Shell::ShellExecuteW(
                        None,
                        w!("open"),
                        PCWSTR(exe.as_ptr()),
                        PCWSTR(args.as_ptr()),
                        PCWSTR::null(),
                        windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                    );
                }
            }
            dock_drop::Plan::Pin(paths) => {
                let found: Vec<String> = paths.iter().filter_map(|p| pin_target(p)).collect();
                if found.is_empty() {
                    return;
                }
                let current = dock_ref(id, |d| Some(current_pins(d)))
                    .or_else(|| config::current_payload().config.dock.pinned)
                    .unwrap_or_default();
                let merged = merge_pin_specs(&current, &found, MAX_DOCK_PINNED);
                let array: toml_edit::Array = merged.iter().map(String::as_str).collect();
                let _ = config::update_config_key("dock", "pinned", array);
            }
            dock_drop::Plan::Nothing => {}
        }
    });
}

fn show_overflow_menu(id: u32) {
    let (rows, slot) = match dock_ref(id, |d| {
        let m = d.model.borrow();
        let shown = m.layout.slots.len();
        let names: Vec<String> = m.items.iter().skip(shown).map(|i| i.name.clone()).collect();
        Some((overflow_rows(&names, shown), m.layout.more))
    }) {
        Some((r, s)) if !r.is_empty() => (r, s),
        _ => return,
    };
    open_flyout(id, format!("overflow:{id}"), slot, cursor_point(), rows, None, move |cmd| {
        if let MenuCmd::Open(i) = cmd {
            let key = dock_ref(id, |d| d.model.borrow().items.get(i).map(|it| it.key.clone()));
            if let Some(key) = key {
                activate(id, &key);
            }
        }
        None
    });
}

fn show_dock_menu(id: u32) {
    let cfg = config::current_payload().config;
    let cards = cfg.widgets.cards_shown();
    let slot = dock_ref(id, |d| d.model.borrow().layout.launcher);
    let rows = dock_menu_rows(&cfg.dock, cards);
    open_flyout(id, format!("dock:{id}"), slot, cursor_point(), rows, None, move |cmd| {
        match cmd {
            MenuCmd::Settings => crate::settings::request_open(),
            MenuCmd::EditWidgets => crate::edit_mode::request_set(!crate::edit_mode::is_active()),
            MenuCmd::ToggleVisibility => {
                let next = if cfg.dock.visibility == DockVisibility::AlwaysShow { "smart_hide" } else { "always_show" };
                let _ = config::update_config_key("dock", "visibility", next);
            }
            MenuCmd::ToggleTaskbar => {
                let _ = config::update_config_key("dock", "hide_windows_taskbar", !cfg.dock.hide_windows_taskbar);
            }
            MenuCmd::Quit => crate::tray::quit("dock menu"),
            _ => {}
        }
        None
    });
}

fn show_power_menu(id: u32) {
    let slot = dock_ref(id, |d| d.model.borrow().layout.power);
    let armed = POWER_GATE.with(|g| g.borrow().armed(Instant::now()));
    let rows = power_rows(armed);
    open_flyout(id, format!("power:{id}"), slot, cursor_point(), rows, armed, move |cmd| {
        if let MenuCmd::Power(action) = cmd {
            let now = Instant::now();
            if POWER_GATE.with(|g| g.borrow_mut().press(action, now)) {
                crate::dock_actions::run_power(action);
                return None;
            }
            // Armed on 1st click: update the label and Ink Red highlight in place without closing.
            let next_armed = POWER_GATE.with(|g| g.borrow().armed(now));
            return Some(to_flyout_rows(&power_rows(next_armed), next_armed));
        }
        None
    });
}

/// The distinct processes behind `windows` that Margin may end (never itself or Explorer).
fn end_candidates(windows: &[isize]) -> Vec<crate::process_end::ProcessIdentity> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for &h in windows {
        let mut pid = 0u32;
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(HWND(h as *mut c_void), Some(&mut pid)) };
        if pid != 0 && seen.insert(pid) {
            if let Some(row) = crate::process_end::identify(pid).filter(crate::process_end::endable) {
                out.push(row);
            }
        }
    }
    out
}

/// End task: confirmed first; each process is re-checked by id and creation time when it is ended.
fn end_task(name: &str, rows: &[crate::process_end::ProcessIdentity]) {
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_TOPMOST, MB_YESNO};
    if rows.is_empty() {
        return;
    }
    let text: Vec<u16> = format!("End {name}? Unsaved work in it will be lost.\0").encode_utf16().collect();
    let answer = unsafe {
        MessageBoxW(HWND::default(), PCWSTR(text.as_ptr()), w!("End task"), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST)
    };
    if answer == IDYES {
        rows.iter().for_each(|row| {
            crate::process_end::end(row);
        });
        request_refresh();
    }
}

/// `shell`: the lead dock's host also takes the shell hook (one per process is enough).
fn create_host(shell: bool) -> Option<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        REGISTER_HOST.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(host_proc),
                hInstance: hinst.into(),
                lpszClassName: HOST_CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        // A hidden top-level tool window: shell hook messages, menus and timers.
        let host = CreateWindowExW(WS_EX_TOOLWINDOW, HOST_CLASS, w!("Margin Dock host"), WS_POPUP, 0, 0, 0, 0, None, None, hinst, None)
            .map_err(|e| logger::warn(format!("dock: host window failed: {e}")))
            .ok()?;
        if !shell {
            return Some(host);
        }
        SHELLHOOK_MSG.store(RegisterWindowMessageW(w!("SHELLHOOK")), Ordering::SeqCst);
        if !RegisterShellHookWindow(host).as_bool() {
            logger::warn("dock: shell hook unavailable; running apps refresh on focus changes only");
        }
        Some(host)
    }
}

// ---------------------------------------------------------------------------
// Windows taskbar: avoidance and suppression (`[dock] hide_windows_taskbar`)
// ---------------------------------------------------------------------------

/// Margin has hidden the taskbar. The show hook re-hides only while this is set, and every
/// restore path clears it first, so the hook never fights a restore.
static TASKBAR_SUPPRESSED: AtomicBool = AtomicBool::new(false);

/// Whether the taskbar is hidden for this config: only while the dock itself is on.
pub fn hides_taskbar(cfg: &DockConfig) -> bool {
    cfg.enabled && cfg.hide_windows_taskbar
}

/// The primary taskbar, then every secondary one. Any thread; sends no messages.
fn for_each_taskbar(mut f: impl FnMut(HWND)) {
    unsafe {
        if let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            f(tray);
        }
        let mut prev = HWND::default();
        while let Ok(h) = FindWindowExW(HWND::default(), prev, w!("Shell_SecondaryTrayWnd"), PCWSTR::null()) {
            if h.0.is_null() {
                break;
            }
            f(h);
            prev = h;
        }
    }
}

/// Screen rects of the visible taskbars (primary and secondary) and the taskbar's process id.
fn taskbar_rects() -> (Vec<RECT>, u32) {
    let mut rects = Vec::new();
    let mut pid = 0;
    for_each_taskbar(|h| unsafe {
        if pid == 0 {
            GetWindowThreadProcessId(h, Some(&mut pid));
        }
        let mut r = RECT::default();
        if IsWindowVisible(h).as_bool() && GetWindowRect(h, &mut r).is_ok() {
            rects.push(r);
        }
    });
    (rects, pid)
}

/// Async so a hung Explorer can never block Margin's main thread.
fn hide_taskbars() {
    for_each_taskbar(|h| unsafe {
        if IsWindowVisible(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_HIDE);
        }
    });
}

/// Main thread. Records the state in margin-guard's file BEFORE hiding, so a crash at any
/// point after still gets the taskbar back.
fn set_taskbar_suppressed(on: bool) {
    if on {
        if !crate::guard::is_active() {
            // A guard that died after the taskbar was hidden can no longer restore it.
            restore_windows_taskbar();
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                logger::warn("dock: refusing to hide Windows taskbar because margin-guard.exe is not running");
            }
            return;
        }
        if !TASKBAR_SUPPRESSED.load(Ordering::SeqCst) {
            if !crate::guard::set_taskbar_hidden(true) {
                return;
            }
            TASKBAR_SUPPRESSED.store(true, Ordering::SeqCst);
            logger::info("dock: hiding the Windows taskbar");
        }
        hide_taskbars();
    } else if restore_windows_taskbar() {
        crate::guard::set_taskbar_hidden(false);
    }
}

/// Shows every taskbar again if Margin hid it; true when it did. Safe on any thread and in the
/// panic hook, Ctrl+C handler and session end: atomics, `FindWindow` and `ShowWindowAsync` only,
/// no locks and no main thread.
pub fn restore_windows_taskbar() -> bool {
    if !TASKBAR_SUPPRESSED.swap(false, Ordering::SeqCst) {
        return false;
    }
    for_each_taskbar(|h| unsafe {
        let _ = ShowWindowAsync(h, SW_SHOW);
    });
    logger::info("dock: Windows taskbar shown again");
    true
}

/// Explorer moved or showed one of its windows. A taskbar shown while suppressed is hidden
/// again at once; a taskbar move (auto-hide pop-up or slide-away) re-places the dock
/// (coalesced like a display change).
unsafe extern "system" fn taskbar_event_proc(_hook: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, id_child: i32, _thread: u32, _time: u32) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd.0.is_null() {
        return;
    }
    let mut buf = [0u16; 32];
    let n = GetClassNameW(hwnd, &mut buf).max(0) as usize;
    if !matches!(String::from_utf16_lossy(&buf[..n]).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
        return;
    }
    let suppressed = TASKBAR_SUPPRESSED.load(Ordering::SeqCst);
    if suppressed && event == EVENT_OBJECT_SHOW {
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
    } else if !suppressed && event == EVENT_OBJECT_LOCATIONCHANGE {
        on_display_changed();
    }
}

const HSHELL_WINDOWCREATED: usize = 1;
const HSHELL_WINDOWDESTROYED: usize = 2;
const HSHELL_WINDOWREPLACED: usize = 13;
const HSHELL_WINDOWACTIVATED: usize = 4;
/// `HSHELL_FLASH` is `HSHELL_REDRAW | HSHELL_HIGHBIT`: the window's taskbar button flashes.
const HSHELL_FLASH: usize = 0x8006;
const HSHELL_RUDEAPPACTIVATED: usize = 0x8004;

/// Windows whose taskbar button is flashing (a window asking for attention), by handle.
static FLASHING: Mutex<Vec<isize>> = Mutex::new(Vec::new());

fn flashing(windows: &[isize]) -> bool {
    let set = FLASHING.lock().unwrap_or_else(|p| p.into_inner());
    windows.iter().any(|w| set.contains(w))
}

/// Tracks a shell-hook flash event. True when the flashing set changed.
fn track_flash(code: usize, hwnd: isize) -> bool {
    let mut set = FLASHING.lock().unwrap_or_else(|p| p.into_inner());
    match code {
        HSHELL_FLASH if !set.contains(&hwnd) => {
            set.push(hwnd);
            true
        }
        HSHELL_WINDOWACTIVATED | HSHELL_RUDEAPPACTIVATED | HSHELL_WINDOWDESTROYED => {
            let before = set.len();
            set.retain(|w| *w != hwnd);
            set.len() != before
        }
        _ => false,
    }
}

/// Requests a coalesced repaint for every visible Glass Dock (main thread).
pub(crate) fn redraw_glass() -> usize {
    let mut count = 0;
    DOCKS.with(|docks| {
        let Ok(docks) = docks.try_borrow() else {
            return;
        };
        for dock in docks.iter() {
            if dock.visible
                && dock
                    .model
                    .try_borrow()
                    .is_ok_and(|m| m.theme.palette.material == crate::config::Material::Glass)
            {
                dock.window.request_redraw();
                count += 1;
            }
        }
    });
    count
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let shell = SHELLHOOK_MSG.load(Ordering::Relaxed);
    if shell != 0 && msg == shell {
        if matches!(wparam.0, HSHELL_FLASH | HSHELL_WINDOWACTIVATED | HSHELL_RUDEAPPACTIVATED) && track_flash(wparam.0, lparam.0) {
            post(|| DOCKS.with(|d| d.borrow().iter().for_each(|d| d.window.request_redraw())));
        }
        match wparam.0 & 0x7FFF {
            HSHELL_WINDOWCREATED | HSHELL_WINDOWDESTROYED | HSHELL_WINDOWREPLACED => request_refresh(),
            _ => {}
        }
        return LRESULT(0);
    }
    if msg == WM_TIMER && wparam.0 == PREVIEW_TIMER {
        let _ = KillTimer(hwnd, PREVIEW_TIMER);
        let id = DOCKS.with(|d| d.borrow().iter().find(|x| x.host == hwnd).map(|x| x.id));
        if let Some(id) = id {
            post(move || open_hover_preview(id));
        }
        return LRESULT(0);
    }
    if msg == WM_TIMER && wparam.0 == POLL_TIMER {
        post(evaluate);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    fn mon(name: &str, bounds: RECT, taskbar: i32, dpi: u32, primary: bool) -> MonitorSlot {
        MonitorSlot { name: name.into(), bounds, work: RECT { bottom: bounds.bottom - taskbar, ..bounds }, dpi, primary }
    }

    /// Primary 1920x1080 at 100% with a 48px taskbar; secondary 2560x1440 at 125% directly below.
    fn stacked() -> Vec<MonitorSlot> {
        vec![
            mon("DISPLAY1", r(0, 0, 1920, 1080), 48, 96, true),
            mon("DISPLAY2", r(-320, 1080, 2240, 2520), 0, 120, false),
        ]
    }

    #[test]
    fn magnify_peaks_under_the_pointer_fades_two_slots_out_and_stays_in_the_pill() {
        let m = Metrics::default();
        let at = |d: f32, amount| magnify_scale(&m, 100.0, 100.0 + d, 40.0, amount);
        assert!(at(0.0, 1.0) > at(40.0, 1.0) && at(40.0, 1.0) > 1.0);
        assert!((at(80.0, 1.0) - 1.0).abs() < 1e-4);
        assert_eq!(at(0.0, 0.0), 1.0);
        for thick in [32.0, 52.0, 72.0] {
            for icon in [16.0, 32.0, thick - 16.0] {
                let m = Metrics { thick, icon, ..Metrics::default() };
                assert!(icon * magnify_scale(&m, 0.0, 0.0, 40.0, 1.0) <= thick);
            }
        }
    }

    #[test]
    fn active_display_ignores_desktop_and_other_non_application_windows() {
        assert!(foreground_sets_display("Notepad", true));
        assert!(!foreground_sets_display("Progman", true));
        assert!(!foreground_sets_display("WorkerW", true));
        assert!(!foreground_sets_display("Margin", false));
        let cfg: crate::config::MarginConfig = toml::from_str("[dock]\nmonitor = \"active\"").unwrap();
        assert_eq!(cfg.dock.monitor, DockMonitor::Active);
        assert_eq!(cfg.dock.monitor.as_str(), "active");
    }

    #[test]
    fn monitor_selection_primary_and_bottom_most() {
        let m = stacked();
        assert_eq!(select_monitor(&m, DockMonitor::Primary), Some(0));
        assert_eq!(select_monitor(&m, DockMonitor::Secondary), Some(1));
        assert_eq!(select_monitor(&m[..1], DockMonitor::Secondary), Some(0));
        assert_eq!(select_monitor(&m, DockMonitor::BottomMost), Some(1));
        // Side by side with equal bottoms: the primary wins the tie, then the leftmost.
        let side = vec![mon("A", r(1920, 0, 3840, 1080), 0, 96, false), mon("B", r(0, 0, 1920, 1080), 0, 96, true)];
        assert_eq!(select_monitor(&side, DockMonitor::BottomMost), Some(1));
        let side2 = vec![mon("A", r(1920, 0, 3840, 1080), 0, 96, false), mon("B", r(-1920, 0, 0, 1080), 0, 96, false)];
        assert_eq!(select_monitor(&side2, DockMonitor::BottomMost), Some(1));
        // No primary flag (odd driver state): the first monitor.
        assert_eq!(select_monitor(&side2, DockMonitor::Primary), Some(0));
        assert_eq!(select_monitor(&[], DockMonitor::Primary), None);
        assert_eq!(select_monitor(&[], DockMonitor::BottomMost), None);
    }

    #[test]
    fn placement_sits_8px_above_the_work_area_and_detects_the_shared_edge() {
        let m = stacked();
        let p = place(&m, DockMonitor::Primary, 300.0, &[]).unwrap();
        assert_eq!(p.monitor_name, "DISPLAY1");
        assert_eq!(p.window, r(810, 1032 - 60, 1110, 1032));
        assert_eq!(p.pill, r(810, 972, 1110, 1024));
        assert_eq!(p.window.bottom - p.pill.bottom, 8);
        assert!(p.needs_dwell, "DISPLAY2 starts at the primary's bottom edge");
        assert_eq!(p.strip, r(720, 1072, 1200, 1080), "480px wide, centred on the dock");
        assert!(contains(p.hot, POINT { x: 720, y: 1079 }) && contains(p.hot, POINT { x: 1199, y: 1079 }));
        assert!(contains(p.hot, POINT { x: 900, y: 1079 }) && contains(p.hot, POINT { x: 900, y: 970 }));

        // The bottom monitor at 125%: 52px -> 65px, no monitor below, a 2px (3px) edge strip.
        let b = place(&m, DockMonitor::BottomMost, 300.0, &[]).unwrap();
        assert_eq!(b.dpi, 120);
        assert_eq!(b.window.bottom, 2520);
        assert_eq!(b.pill.bottom - b.pill.top, 65);
        assert_eq!(b.window.right - b.window.left, 375);
        assert_eq!(b.window.left, -320 + (2560 - 375) / 2);
        assert!(!b.needs_dwell);
        assert_eq!(b.strip.bottom - b.strip.top, 3);
        assert_eq!(b.strip.right - b.strip.left, 600, "480 DIP at 125%");
        // A dock wider than 480 DIP: the strip spans the dock.
        let wide = place(&m, DockMonitor::Primary, 700.0, &[]).unwrap();
        assert_eq!((wide.strip.left, wide.strip.right), (wide.pill.left, wide.pill.right));
        // Clamped to a narrow monitor.
        let narrow = vec![mon("N", r(0, 0, 400, 800), 0, 96, true)];
        let n = place(&narrow, DockMonitor::Primary, 100.0, &[]).unwrap();
        assert_eq!((n.strip.left, n.strip.right), (0, 400));

        // A monitor below that does not reach under the dock's span needs no dwell.
        let offset = vec![m[0].clone(), mon("DISPLAY2", r(1500, 1080, 3420, 2160), 0, 96, false)];
        assert!(!place(&offset, DockMonitor::Primary, 300.0, &[]).unwrap().needs_dwell);
        // A monitor to the right sharing no bottom edge.
        let side = vec![m[0].clone(), mon("R", r(1920, 0, 3840, 1080), 0, 96, false)];
        assert!(!place(&side, DockMonitor::Primary, 300.0, &[]).unwrap().needs_dwell);
        assert!(rects_overlap(r(0, 0, 10, 10), r(9, 9, 20, 20)) && !rects_overlap(r(0, 0, 10, 10), r(10, 0, 20, 10)));
    }

    #[test]
    fn an_auto_hide_taskbar_raises_the_dock_only_while_it_is_up() {
        // Auto-hide: the work area reaches the bottom; a monitor below shares the edge.
        let m = vec![mon("DISPLAY1", r(0, 0, 1920, 1080), 0, 96, true), mon("DISPLAY2", r(0, 1080, 1536, 1944), 0, 96, false)];
        let base = place(&m, DockMonitor::Primary, 300.0, &[]).unwrap();
        assert_eq!(base.pill.bottom, 1072);
        // Hidden: a 2px sliver (reaching into the monitor below), and the secondary one hidden too.
        let hidden = [r(0, 1078, 1920, 1126), r(0, 1942, 1536, 1990)];
        assert_eq!(place(&m, DockMonitor::Primary, 300.0, &hidden).unwrap(), base);
        // Popped up: the pill sits 8px above the taskbar's top; strip and hot area stay at the edge.
        let up = place(&m, DockMonitor::Primary, 300.0, &[r(0, 1032, 1920, 1080)]).unwrap();
        assert_eq!(up.pill.bottom, 1032 - 8);
        assert_eq!(up.window.bottom, 1032, "the slide-out is clipped at the taskbar, never below");
        assert_eq!(up.strip, base.strip);
        assert!(contains(up.hot, POINT { x: 960, y: 1079 }) && contains(up.hot, POINT { x: 960, y: 1050 }) && contains(up.hot, POINT { x: 960, y: up.pill.top }));
        // Half way through its slide.
        assert_eq!(place(&m, DockMonitor::Primary, 300.0, &[r(0, 1060, 1920, 1108)]).unwrap().pill.bottom, 1052);
        // The secondary taskbar popping up only moves a dock on that monitor.
        let tb2 = [r(0, 1896, 1536, 1944)];
        assert_eq!(place(&m, DockMonitor::Primary, 300.0, &tb2).unwrap(), base);
        assert_eq!(place(&m, DockMonitor::BottomMost, 300.0, &tb2).unwrap().pill.bottom, 1896 - 8);
        // A normal taskbar is already outside the work area: nothing changes.
        let normal = stacked();
        let p = place(&normal, DockMonitor::Primary, 300.0, &[r(0, 1032, 1920, 1080)]).unwrap();
        assert_eq!(p, place(&normal, DockMonitor::Primary, 300.0, &[]).unwrap());
        // Taskbars at the top or the side are ignored.
        assert_eq!(place(&m, DockMonitor::Primary, 300.0, &[r(0, 0, 1920, 48), r(0, 0, 48, 1080)]).unwrap(), base);
    }

    #[test]
    fn the_taskbar_is_hidden_only_while_the_dock_runs_with_the_option_on() {
        let mut c = DockConfig::default();
        assert!(hides_taskbar(&c), "on by default");
        c.hide_windows_taskbar = false;
        assert!(!hides_taskbar(&c));
        c.hide_windows_taskbar = true;
        c.enabled = false;
        assert!(!hides_taskbar(&c), "dock off: taskbar shown");
        // Nothing was hidden: restoring is a no-op (and touches no window).
        assert!(!restore_windows_taskbar());
    }

    fn sample(mode: DockVisibility, p: &Placement) -> Sample {
        Sample { mode, fullscreen: false, overlapped: false, cursor: None, strip: p.strip, hot: p.hot, needs_dwell: p.needs_dwell, was_shown: false }
    }

    #[test]
    fn summon_takes_priority_in_each_mode_then_restores_fullscreen_hiding() {
        let monitors = [MonitorSlot {
            name: "TEST".into(),
            bounds: RECT { left: 0, top: 0, right: 1920, bottom: 1080 },
            work: RECT { left: 0, top: 38, right: 1920, bottom: 1040 },
            dpi: 120,
            primary: true,
        }];
        let placement = place_on(&monitors, 0, 200.0, &Metrics::default(), &[]);
        for mode in [DockVisibility::AlwaysShow, DockVisibility::SmartHide] {
            let mut state = AutoHide::default();
            let mut sample = sample(mode, &placement);
            sample.fullscreen = true;
            sample.overlapped = true;
            assert!(dock_visibility(&mut state, &sample, Instant::now(), true, false).shown);
            assert!(!dock_visibility(&mut state, &sample, Instant::now(), false, false).shown);
        }
    }

    #[test]
    fn modes_follow_overlap_and_fullscreen_per_monitor() {
        let p = place(&stacked(), DockMonitor::Primary, 300.0, &[]).unwrap();
        let t = Instant::now();
        let mut a = AutoHide::default();
        let mut s = sample(DockVisibility::AlwaysShow, &p);
        s.overlapped = true;
        assert_eq!(a.update(&s, t), Decision { shown: true, poll_ms: None }, "always_show ignores overlap");
        s.fullscreen = true;
        assert_eq!(a.update(&s, t), Decision { shown: false, poll_ms: None }, "but not fullscreen");

        let mut s = sample(DockVisibility::SmartHide, &p);
        assert_eq!(a.update(&s, t), Decision { shown: true, poll_ms: None }, "uncovered: shown, no timer");
        s.overlapped = true;
        assert_eq!(a.update(&s, t), Decision { shown: false, poll_ms: Some(POLL_MS) });
        s.fullscreen = true;
        s.cursor = Some(POINT { x: 900, y: 1079 });
        assert_eq!(a.update(&s, t), Decision { shown: false, poll_ms: None }, "fullscreen: no cursor timer, edge does nothing");

        // Fullscreen is per monitor: the caller passes the dock monitor's state only, so a
        // fullscreen video on the other monitor leaves the dock alone.
        let fs_by_monitor = [("DISPLAY1", false), ("DISPLAY2", true)];
        let dock_fs = fs_by_monitor.iter().find(|(n, _)| *n == p.monitor_name).unwrap().1;
        let mut s = sample(DockVisibility::AlwaysShow, &p);
        s.fullscreen = dock_fs;
        assert!(a.update(&s, t).shown);
    }

    #[test]
    fn edge_reveal_is_instant_on_a_free_edge_and_holds_while_the_pointer_is_on_the_dock() {
        let m = vec![mon("DISPLAY1", r(0, 0, 1920, 1080), 48, 96, true)];
        let p = place(&m, DockMonitor::Primary, 300.0, &[]).unwrap();
        assert!(!p.needs_dwell);
        let t = Instant::now();
        let mut a = AutoHide::default();
        let mut s = sample(DockVisibility::SmartHide, &p);
        s.overlapped = true;
        s.cursor = Some(POINT { x: 900, y: 1079 });
        assert_eq!(a.update(&s, t), Decision { shown: true, poll_ms: Some(POLL_MS) }, "pushed to the edge");
        s.was_shown = true;
        s.cursor = Some(POINT { x: 900, y: 990 }); // moved up onto the pill
        assert!(a.update(&s, t).shown);
        s.cursor = Some(POINT { x: 900, y: 500 }); // left the dock
        assert_eq!(a.update(&s, t), Decision { shown: false, poll_ms: Some(POLL_MS) });
        // Outside the dock's span the edge does nothing.
        s.was_shown = false;
        s.cursor = Some(POINT { x: 100, y: 1079 });
        assert!(!a.update(&s, t).shown);

        // A window that opens under the pointer on a visible dock does not pull it away.
        let mut a = AutoHide::default();
        let mut s = sample(DockVisibility::SmartHide, &p);
        s.was_shown = true;
        s.overlapped = true;
        s.cursor = Some(POINT { x: 900, y: 1000 });
        assert!(a.update(&s, t).shown);
        // But the same spot on a hidden dock does not reveal it (only the edge does).
        let mut a = AutoHide::default();
        s.was_shown = false;
        assert!(!a.update(&s, t).shown);
    }

    #[test]
    fn stacked_shared_edge_needs_a_150ms_dwell() {
        let p = place(&stacked(), DockMonitor::Primary, 300.0, &[]).unwrap();
        assert!(p.needs_dwell);
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut a = AutoHide::default();
        let mut s = sample(DockVisibility::SmartHide, &p);
        s.overlapped = true;
        let edge = POINT { x: 900, y: 1076 };

        // Passing through to the lower monitor: seen once in the strip, then gone.
        s.cursor = Some(edge);
        assert_eq!(a.update(&s, ms(0)), Decision { shown: false, poll_ms: Some(POLL_DWELL_MS) }, "fast checks while dwelling");
        s.cursor = Some(POINT { x: 900, y: 1300 });
        assert_eq!(a.update(&s, ms(50)), Decision { shown: false, poll_ms: Some(POLL_MS) });
        s.cursor = Some(edge);
        assert!(!a.update(&s, ms(100)).shown, "the dwell restarts");
        assert!(!a.update(&s, ms(200)).shown, "100ms is not enough");
        assert!(a.update(&s, ms(250)).shown, "150ms of rest reveals");

        // Same edge without a monitor below: no dwell.
        let mut a = AutoHide::default();
        s.needs_dwell = false;
        assert!(a.update(&s, ms(0)).shown);
        // always_show never waits or polls.
        let mut a = AutoHide::default();
        s.mode = DockVisibility::AlwaysShow;
        s.needs_dwell = true;
        assert_eq!(a.update(&s, ms(0)), Decision { shown: true, poll_ms: None });
    }

    #[test]
    fn layout_matches_the_design_metrics() {
        assert_eq!(layout_dock(false, 0, 0).width, 0.0);
        let one = layout_dock(false, 1, 0);
        assert_eq!(one.width, 52.0, "a single icon makes a 52x52 pill");
        assert_eq!(one.slots[0], Rect::new(10.0, 10.0, 32.0, 32.0));
        let l = layout_dock(false, 2, 3);
        assert_eq!(l.slots.len(), 5);
        assert_eq!(l.slots[1].x - l.slots[0].right(), 6.0, "6px apart");
        assert_eq!(l.dividers.len(), 1);
        let d = l.dividers[0];
        assert_eq!(d, l.slots[1].right() + 6.0);
        assert_eq!(l.slots[2].x, d + 1.0 + 6.0);
        assert_eq!(l.width, l.slots[4].right() + 10.0);
        assert!(layout_dock(false, 0, 3).dividers.is_empty() && layout_dock(false, 3, 0).dividers.is_empty());

        // The launcher button leads, then the same 1px divider before the apps.
        let only = layout_dock(true, 0, 0);
        assert_eq!((only.width, only.launcher), (52.0, Some(Rect::new(10.0, 10.0, 32.0, 32.0))), "alone, no divider");
        assert!(only.dividers.is_empty());
        let lb = layout_dock(true, 2, 3);
        assert_eq!(lb.dividers, vec![10.0 + 32.0 + 6.0, lb.slots[1].right() + 6.0]);
        assert_eq!(lb.slots[0].x, lb.dividers[0] + 1.0 + 6.0);
        assert_eq!(lb.width, l.width + 32.0 + 6.0 + 1.0 + 6.0, "one icon and one divider wider");
        assert!(launcher_at(&lb, Point::new(20.0, 20.0)) && slot_at(&lb, Point::new(20.0, 20.0)).is_none());
        assert_eq!(slot_at(&lb, Point::new(lb.slots[0].x + 1.0, 20.0)), Some(0), "items keep their indices");
        assert!(!launcher_at(&l, Point::new(20.0, 20.0)));
        assert_eq!(slide_offset(1.0, true, 0.0), 1.0);
        assert_eq!(slide_offset(1.0, true, 1.0), 0.0);
        assert!((slide_offset(0.4, false, 0.5) - 0.7).abs() < 1e-6);
    }

    fn entry(name: &str) -> Arc<Entry> {
        Arc::new(Entry::new(name, Target::Store(format!("Pub.{}_x!App", name.replace(' ', "")))))
    }

    #[test]
    fn large_pin_lists_compact_before_truncation_and_restore_slots_on_wider_displays() {
        let pinned = 22;
        let running = 8;
        for (width, icon, gap) in [(1280.0, 32.0, 6.0), (1180.0, 32.0, 4.0),
            (1115.0, 32.0, 2.0), (1020.0, 28.0, 2.0)] {
            let layout = fit_layout(width, true, pinned, running, &Metrics::default());
            assert_eq!(layout.slots.len(), pinned + running);
            assert_eq!(layout.gap, gap);
            assert_eq!(layout.slots[0].width, icon);
            assert_eq!(layout.launcher.unwrap().width, icon);
            assert_eq!(layout.dividers.len(), 2);
            assert!(layout.width + 2.0 * SIDE_MARGIN_DIP <= width);
            let slot = layout.slots[1];
            assert_eq!(slot_at(&layout, Point::new(slot.x - gap / 2.0, 2.0)), Some(1));
        }
        let smaller = fit_layout(760.0, true, pinned, running, &Metrics::default());
        assert!(smaller.slots.len() >= pinned && smaller.slots.len() < pinned + running);
        assert_eq!(fit_layout(1920.0, true, pinned, 32, &Metrics::default()).slots.len(), 31);
        assert_eq!(fit_layout(1920.0, true, 32, 5, &Metrics::default()).slots.len(), 32);
    }

    #[test]
    fn pins_match_indexed_executable_paths_filenames_and_app_ids() {
        let code = entry("Visual Studio Code");
        let store = entry("Calculator");
        let index = [code.clone(), store.clone()];
        let path = r"C:\Users\Me\Apps\Code.exe";
        let keys = HashMap::from([
            (code.id.clone(), IdentityKeys::new(Some("Microsoft.VisualStudioCode"), Some(path))),
            (store.id.clone(), key(&store)),
        ]);
        for spec in [path, "Code.EXE", "microsoft.visualstudiocode"] {
            assert!(Arc::ptr_eq(indexed_pin(spec, &index, &keys).unwrap(), &code));
        }
        let Target::Store(id) = &store.target else { unreachable!() };
        assert!(Arc::ptr_eq(indexed_pin(&id.to_uppercase(), &index, &keys).unwrap(), &store));
        assert!(indexed_pin(r"C:\Other\Code.exe", &index, &keys).is_none());
    }

    #[test]
    fn absolute_executable_pin_resolves_outside_the_index() {
        let path = std::env::current_exe().unwrap();
        let spec = path.to_str().unwrap();
        let entry = resolve_unindexed_pin(spec).expect("resolve the local test executable");
        assert_eq!(entry.target, Target::Executable(path.clone()));
        assert!(key(&entry).0.contains(&format!("exe_path:{}", normalize_executable(spec).unwrap())));
        assert!(resolve_unindexed_pin(&path.with_extension("missing.exe").to_string_lossy()).is_none());
    }

    #[test]
    #[ignore = "requires an interactive Windows shell with Calculator installed"]
    fn live_pins_load_executable_and_app_id_icons_without_the_launcher_index() {
        let _com = ComGuard::init();
        let resolver = crate::active_window::AppResolver::new();
        let wic = resolver.wic().expect("Windows Imaging Component");
        for spec in ["explorer.exe", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"] {
            let pin = resolve_unindexed_pin(spec).unwrap_or_else(|| panic!("resolve {spec}"));
            assert!(pin.target.extract_icon(32, wic).is_some(), "load icon for {spec}");
        }
        let explorer = resolve_unindexed_pin("Microsoft.Windows.Explorer").expect("Explorer AppUserModelID");
        assert!(key(&explorer).0.contains(&"exe_name:explorer.exe".to_string()));
    }

    fn key(e: &Entry) -> IdentityKeys {
        entry_keys(&e.target)
    }

    fn running(key: &str, executable: Option<&str>, windows: &[isize]) -> Running {
        Running {
            key: key.into(), name: key.into(), icon: None, windows: windows.to_vec(),
            candidates: IdentityKeys::new(key.strip_prefix("aumid:"), executable),
        }
    }

    #[test]
    fn pinned_apps_come_from_config_or_the_most_launched() {
        let index: Vec<Arc<Entry>> = ["Alpha", "Beta", "Gamma", "Tiếng Việt"].iter().map(|n| entry(n)).collect();
        let mut h = History::empty();
        let names = |v: Vec<Arc<Entry>>| v.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert!(default_pins(&index, &h, None).is_empty(), "no history: nothing pinned");
        for _ in 0..3 {
            h.record(&index[2].id, 10).unwrap();
        }
        h.record(&index[0].id, 20).unwrap();
        assert_eq!(names(default_pins(&index, &h, None)), ["Gamma", "Alpha"]);
        let cfg = ["tieng viet", "BETA", "Missing", "beta"];
        let matches = cfg.iter().filter_map(|n| indexed_pin(n, &index, &HashMap::new()).cloned()).collect();
        assert_eq!(names(matches), ["Tiếng Việt", "Beta", "Beta"]);
    }

    #[test]
    fn few_launches_are_topped_up_with_one_common_app_per_category() {
        let shortcut = |n: &str| Arc::new(Entry::new(n, Target::Shortcut(format!(r"C:\sm\{n}.lnk").into())));
        let index: Vec<Arc<Entry>> = vec![
            shortcut("Brave"),
            shortcut("Discord"),
            shortcut("File Explorer"),
            shortcut("Google Chrome"),
            shortcut("Microsoft Edge"),
            entry("Notepad"),
            entry("Terminal"),
            shortcut("Visual Studio Code"),
            shortcut("Windows PowerShell"),
        ];
        let names = |v: Vec<Arc<Entry>>| v.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        let mut h = History::empty();
        assert_eq!(
            names(default_pins(&index, &h, None)),
            ["File Explorer", "Google Chrome", "Terminal", "Visual Studio Code"],
            "no history: one per category"
        );
        assert_eq!(names(default_pins(&index, &h, Some("Brave")))[1], "Brave", "the default browser first");
        // History first; a launched browser fills the browser category; no duplicates.
        h.record(&index[1].id, 10).unwrap();
        h.record(&index[4].id, 20).unwrap();
        h.record(&index[2].id, 30).unwrap();
        assert_eq!(
            names(default_pins(&index, &h, Some("Brave"))),
            ["File Explorer", "Microsoft Edge", "Discord", "Terminal", "Visual Studio Code"]
        );
        // Four or more launched apps: history only.
        h.record(&index[5].id, 40).unwrap();
        assert_eq!(default_pins(&index, &h, None).len(), 4);
        // An explicit list is used as is.
    }

    #[test]
    fn merge_puts_pinned_first_and_folds_their_running_windows_in() {
        let (a, b) = (entry("Alpha"), entry("Beta"));
        let run = |path: &str, name: &str, windows: &[isize]| {
            let mut group = running(path, Some(path), windows);
            group.name = name.into();
            group
        };
        let mut beta = running(&key(&b).0[0], None, &[3, 4]);
        beta.name = "Beta".into();
        let running = vec![run(r"C:\x.exe", "X", &[7]), beta, run(r"C:\y.exe", "Y", &[9])];
        let mut by_key = HashMap::new();
        by_key.insert(r"exe_path:c:\y.exe".to_string(), entry("Why"));
        let (items, pinned) = merge_items(vec![(a.clone(), key(&a), None), (b.clone(), key(&b), None)], running.clone(), &by_key, 24);
        assert_eq!(pinned, 2);
        let n: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(n, ["Alpha", "Beta", "X", "Y"]);
        assert_eq!(items[1].windows, [3, 4]);
        assert!(items[0].windows.is_empty());
        assert!(items[2].entry.is_none() && items[3].entry.as_ref().unwrap().name == "Why");
        // The cap keeps pinned apps first.
        let (items, pinned) = merge_items(vec![(a.clone(), key(&a), None)], running, &by_key, 2);
        assert_eq!((items.len(), pinned), (2, 1));
        assert_eq!(items[1].name, "X");

        assert_eq!(active_index(&items, 7, 7), Some(1));
        assert_eq!(active_index(&items, 55, 7), Some(1), "an owned popup counts for its owner");
        assert_eq!(active_index(&items, 0, 0), None);
        assert_eq!(items[0].key, format!("pin:{}", a.id));
        assert_eq!(items[1].key, r"C:\x.exe");
    }

    #[test]
    fn left_click_follows_the_taskbar() {
        use ClickAction::*;
        assert_eq!(click_action(&[], 0, 0, None, true, false), Launch, "pinned, not running");
        assert_eq!(click_action(&[], 0, 0, None, false, false), Nothing);
        assert_eq!(click_action(&[3], 9, 9, Some(3), true, false), Focus(3), "background, one window");
        assert_eq!(click_action(&[3], 0, 0, None, true, false), Focus(3), "minimised (fg passed as 0)");
        assert_eq!(click_action(&[3], 3, 3, Some(3), true, false), Minimize(3), "in front with one window");
        assert_eq!(click_action(&[3], 55, 3, Some(3), true, false), Minimize(3), "its dialog in front counts");
        // Ctrl+Click opens the picker, whatever is in front.
        assert_eq!(click_action(&[3, 4], 9, 9, Some(4), true, false), Choose);
        assert_eq!(click_action(&[3, 4, 5], 4, 4, Some(4), true, false), Choose);
        // A plain click activates the group and cycles its windows.
        assert_eq!(click_action(&[3, 4], 9, 9, Some(4), true, true), Focus(4), "background: its most recent window");
        assert_eq!(click_action(&[3, 4], 0, 0, None, true, true), Focus(3), "minimised (fg passed as 0)");
        assert_eq!(click_action(&[3, 4], 9, 9, Some(77), true, true), Focus(3), "a stale recent window is ignored");
        assert_eq!(click_action(&[3, 4, 5], 4, 4, Some(4), true, true), Focus(5), "in front with more: the next");
        assert_eq!(click_action(&[3, 4, 5], 5, 5, Some(5), true, true), Focus(3), "and around");
    }

    #[test]
    fn a_full_dock_gets_a_more_button_and_still_fits() {
        let roomy = fit_layout_with_power(1920.0, true, 3, 5, true, &Metrics::default());
        assert!(roomy.more.is_none() && roomy.power.is_some(), "everything fits: no more button");
        let tight = fit_layout_with_power(520.0, true, 3, 20, true, &Metrics::default());
        let (more, power) = (tight.more.expect("more"), tight.power.expect("power"));
        assert!(tight.slots.len() < 23 && more.x < power.x, "more sits before power");
        assert!(tight.width <= 520.0 - 2.0 * SIDE_MARGIN_DIP + 0.01, "{}", tight.width);
        assert!(more_at(&tight, Point::new(more.x + 4.0, DOCK_H / 2.0)));
        let names: Vec<String> = vec!["Zed".into(), "Vim".into()];
        assert_eq!(overflow_rows(&names, 7)[1], MenuRow::Item("Vim".into(), MenuCmd::Open(8)));
    }

    #[test]
    fn flashing_windows_are_tracked_until_activated_or_closed() {
        assert!(track_flash(HSHELL_FLASH, 4242));
        assert!(!track_flash(HSHELL_FLASH, 4242), "already flashing");
        assert!(flashing(&[1, 4242]));
        assert!(track_flash(HSHELL_WINDOWACTIVATED, 4242));
        assert!(!flashing(&[4242]));
        assert!(track_flash(HSHELL_FLASH, 4243) && track_flash(HSHELL_WINDOWDESTROYED, 4243));
        assert!(!track_flash(HSHELL_WINDOWACTIVATED, 99), "nothing to clear");
    }

    #[test]
    fn dock_menu_follows_the_visibility_and_taskbar_settings() {
        let label = |r: &MenuRow| match r { MenuRow::Item(l, _) => l.clone(), MenuRow::Separator => "-".into() };
        let mut cfg = DockConfig::default();
        let rows: Vec<_> = dock_menu_rows(&cfg, true).iter().map(label).collect();
        assert_eq!(rows, ["Settings…", "Edit widgets", "-", "Always show Dock", "Show Windows taskbar", "-", "Quit Margin"]);
        cfg.visibility = DockVisibility::AlwaysShow;
        cfg.hide_windows_taskbar = false;
        let rows: Vec<_> = dock_menu_rows(&cfg, false).iter().map(label).collect();
        assert_eq!(rows, ["Settings…", "-", "Hide Dock when not needed", "Hide Windows taskbar", "-", "Quit Margin"]);
    }

    #[test]
    fn reservation_is_opt_in_and_only_for_always_show() {
        let mut cfg = DockConfig::default();
        assert!(!reserve_wanted(&cfg), "off by default");
        cfg.reserve_space = true;
        assert!(!reserve_wanted(&cfg), "smart_hide never reserves");
        cfg.visibility = DockVisibility::AlwaysShow;
        assert!(reserve_wanted(&cfg));
        cfg.enabled = false;
        assert!(!reserve_wanted(&cfg));
    }

    #[test]
    fn the_reserved_strip_is_given_back_when_placing_the_dock() {
        let bounds = r(0, 0, 1920, 1080);
        let strip = reserve_rect(bounds, 60, BarEdge::Bottom);
        assert_eq!((strip.top, strip.bottom, strip.left, strip.right), (1020, 1080, 0, 1920));
        let shrunk = r(0, 0, 1920, 1020);
        assert_eq!(unreserved_work(shrunk, bounds, 60, BarEdge::Bottom).bottom, 1080, "placement sees the space again");
        assert_eq!(unreserved_work(r(0, 0, 1920, 1060), bounds, 60, BarEdge::Bottom).bottom, 1080, "never past the monitor");
    }

    #[test]
    fn a_dragged_pin_takes_the_drop_slot() {
        let mut v = vec!["a", "b", "c", "d"];
        move_to(&mut v, 0, 2);
        assert_eq!(v, ["b", "c", "a", "d"]);
        move_to(&mut v, 3, 0);
        assert_eq!(v, ["d", "b", "c", "a"]);
        move_to(&mut v, 1, 1);
        move_to(&mut v, 9, 0);
        assert_eq!(v, ["d", "b", "c", "a"], "same or out-of-range slot: unchanged");
    }

    #[test]
    fn this_screen_filter_keeps_pins_and_drops_running_apps_elsewhere() {
        let item = |k: &str, w: &[isize]| DockItem {
            key: k.into(), name: k.into(), icon: None, entry: None, pin_specs: Vec::new(), windows: w.to_vec(), glow: None,
        };
        let raw = vec![item("pin_here", &[1, 9]), item("pin_away", &[8]), item("run_here", &[2]), item("run_away", &[7])];
        let (out, pinned) = filter_items(&raw, 2, |h| h < 5);
        let keys: Vec<_> = out.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, ["pin_here", "pin_away", "run_here"]);
        assert_eq!(pinned, 2);
        assert_eq!(out[0].windows, [1], "only this screen's windows");
        assert!(out[1].windows.is_empty(), "pinned stays as a launcher");
    }

    #[test]
    fn web_app_shortcuts_keep_their_name_and_a_bare_proxy_never_leaks() {
        let names = vec!["YouTube".to_string(), "Brave".to_string()];
        let proxy = r"C:\Program Files\BraveSoftware\Brave-Browser\Application\chrome_proxy.exe";
        assert_eq!(classify_pin("YouTube", Some(proxy), &names), Some("YouTube".to_string()), "PWA: the clean name");
        assert_eq!(classify_pin("youtube ", Some(proxy), &names), Some("YouTube".to_string()), "matched like the Launcher");
        assert_eq!(classify_pin("Unknown App", Some(proxy), &names), None, "no Launcher identity: skipped");
        assert_eq!(classify_pin("", Some(proxy), &names), None);
        assert_eq!(classify_pin("Brave", Some(r"C:\Brave\brave.exe"), &names), Some(r"C:\Brave\brave.exe".to_string()));
        assert_eq!(classify_pin("Files", Some(r"C:\Windows\explorer.exe"), &names), None);
        assert_eq!(classify_pin("Gone", None, &names), None);
    }

    #[test]
    fn imported_pins_are_appended_once_without_duplicates_and_capped() {
        let cur = vec!["Firefox".to_string(), r"C:\Apps\Code.exe".to_string()];
        let found = vec![r"c:\apps\code.exe".to_string(), r"C:\Apps\Notes.exe".to_string(), r"C:\Apps\Zed.exe".to_string()];
        assert_eq!(merge_pin_specs(&cur, &found, 32), [r"Firefox", r"C:\Apps\Code.exe", r"C:\Apps\Notes.exe", r"C:\Apps\Zed.exe"]);
        assert_eq!(merge_pin_specs(&cur, &found, 3).len(), 3, "capped");
        assert_eq!(merge_pin_specs(&[], &[], 32), Vec::<String>::new());
    }

    #[test]
    fn picker_end_task_and_power_rows() {
        let two = vec![(3, "Doc A".to_string()), (4, "Doc B".to_string())];
        assert_eq!(
            picker_rows(&two),
            [MenuRow::Item("Doc A".into(), MenuCmd::Focus(3)), MenuRow::Item("Doc B".into(), MenuCmd::Focus(4))]
        );
        let ends = |rows: Vec<MenuRow>| rows.iter().any(|r| matches!(r, MenuRow::Item(_, MenuCmd::EndTask)));
        assert!(ends(menu_rows(&two, None, false, true, true)), "offered when a process may be ended");
        assert!(!ends(menu_rows(&two, None, false, true, false)), "never for Explorer or Margin");
        assert!(!ends(menu_rows(&[], None, true, true, true)), "not running: nothing to end");
        use crate::dock_actions::PowerAction::*;
        let labels = |armed| power_rows(armed).iter().map(|r| match r {
            MenuRow::Item(l, _) => l.clone(),
            MenuRow::Separator => "-".into(),
        }).collect::<Vec<_>>();
        assert_eq!(labels(None), ["Lock", "Sleep", "-", "Restart", "Shut down"]);
        assert_eq!(labels(Some(Shutdown)), ["Lock", "Sleep", "-", "Restart", "Click again to shut down"]);
    }

    #[test]
    fn power_button_is_appended_after_its_own_divider_and_counted_in_the_fit() {
        let base = layout_dock(true, 2, 3);
        let with = add_trailing(base.clone(), false, true);
        let slot = with.power.expect("power slot");
        assert_eq!(with.dividers.len(), base.dividers.len() + 1);
        assert!(slot.x > base.slots.last().unwrap().right(), "after the last app");
        assert_eq!(with.width, slot.right() + PAD_X);
        assert_eq!(add_trailing(layout_dock(false, 0, 0), false, true).power, None, "an empty dock stays empty");
        assert!(power_at(&with, Point::new(slot.x + 4.0, DOCK_H / 2.0)));
        assert!(!power_at(&base, Point::new(slot.x + 4.0, DOCK_H / 2.0)));
        for width in [400.0, 760.0, 1200.0, 1920.0] {
            let fitted = fit_layout_with_power(width, true, 6, 12, true, &Metrics::default());
            assert!(fitted.width <= width - 2.0 * SIDE_MARGIN_DIP + 0.01, "{width}: {}", fitted.width);
            assert!(fitted.power.is_some());
        }
        assert!(fit_layout_with_power(1920.0, true, 6, 12, false, &Metrics::default()).power.is_none());
    }

    #[test]
    fn menu_rows_list_windows_then_actions() {
        let item = |r: &MenuRow| match r {
            MenuRow::Item(l, c) => (l.clone(), Some(c.clone())),
            MenuRow::Separator => ("-".to_string(), None),
        };
        let labels = |rows: Vec<MenuRow>| rows.iter().map(|r| item(r).0).collect::<Vec<_>>();
        let two = vec![(3, "Doc A".to_string()), (4, "Doc B".to_string())];
        let rows = menu_rows(&two, Some(4), true, true, false);
        assert_eq!(labels(rows.clone()), ["Doc A", "Doc B", "-", "New window", "Unpin from Dock", "-", "Close window", "Close all windows"]);
        assert_eq!(item(&rows[0]).1, Some(MenuCmd::Focus(3)));
        assert_eq!(item(&rows[6]).1, Some(MenuCmd::Close(4)), "closes the active window");
        let one = vec![(7, "Only".to_string())];
        let rows = menu_rows(&one, None, false, true, false);
        assert_eq!(labels(rows.clone()), ["Only", "-", "New window", "Pin to Dock", "-", "Close window"]);
        assert_eq!(item(&rows[5]).1, Some(MenuCmd::Close(7)));
        assert_eq!(labels(menu_rows(&[], None, true, true, false)), ["Open", "Unpin from Dock"], "pinned, not running");
        assert_eq!(labels(menu_rows(&one, None, false, false, false)), ["Only", "-", "Close window"], "unknown to the launcher: no pin");
    }

    #[test]
    fn indicators_and_slot_lookup() {
        let l = layout_dock(false, 1, 1);
        let s = l.slots[0];
        assert!(indicator_dots(s, 0, true).is_empty(), "not running: no dot");
        let one = indicator_dots(s, 1, true);
        assert_eq!(one, [Point::new(s.x + 16.0, s.bottom() + 4.0 + 2.0)], "4px dot 4px below the icon, centred");
        let three = indicator_dots(s, 7, true);
        assert_eq!(three.len(), 3, "at most three");
        assert_eq!(three[1].x, s.x + 16.0);
        assert_eq!(three[2].x - three[1].x, 6.0, "4px dots 2px apart");
        assert!(three[2].y + 2.0 <= DOCK_H, "inside the pill");
        assert_eq!(slot_at(&l, Point::new(s.x + 1.0, 1.0)), Some(0));
        assert_eq!(slot_at(&l, Point::new(l.slots[1].x + 16.0, 50.0)), Some(1));
        assert_eq!(slot_at(&l, Point::new(2.0, 26.0)), None, "the pill's side padding is no app");
        assert_eq!(slot_at(&l, Point::new(s.x, DOCK_H + 2.0)), None, "the gap under the pill");
    }

    #[test]
    fn running_apps_keep_their_slots_and_window_order_across_focus_changes() {
        let run = |k: &str, w: &[isize]| running(k, None, w);
        let keys = |v: &[Running]| v.iter().map(|r| r.key.clone()).collect::<Vec<_>>();
        let first = stable_running(&[], vec![run("a", &[1, 2]), run("b", &[3])]);
        assert_eq!(keys(&first), ["a", "b"]);
        // Focus moved to b's window and a's second window: Z-order flips, the dock does not.
        let second = stable_running(&first, vec![run("b", &[3]), run("a", &[2, 1])]);
        assert_eq!(keys(&second), ["a", "b"]);
        assert_eq!(second[0].windows, [1, 2], "windows stay first-seen");
        // A new app and a new window append on the right.
        let third = stable_running(&second, vec![run("c", &[9]), run("b", &[4, 3]), run("a", &[2, 1])]);
        assert_eq!(keys(&third), ["a", "b", "c"]);
        assert_eq!(third[1].windows, [3, 4]);
        // Closing compacts: a goes, b and c slide left; a closed window leaves the list.
        let fourth = stable_running(&third, vec![run("c", &[9]), run("b", &[4])]);
        assert_eq!(keys(&fourth), ["b", "c"]);
        assert_eq!(fourth[0].windows, [4]);
    }

    #[test]
    fn pin_edits_and_taskbar_window_rule() {
        let base = vec!["Alpha".to_string(), "Beta".to_string()];
        assert_eq!(edit_pins(base.clone(), "beta", false), ["Alpha"]);
        assert_eq!(edit_pins(base.clone(), "Gamma", true), ["Alpha", "Beta", "Gamma"]);
        assert_eq!(edit_pins(base, "ALPHA", true), ["Beta", "ALPHA"], "pinning again moves it last, once");
        let full: Vec<String> = (0..MAX_DOCK_PINNED).map(|i| format!("App {i}")).collect();
        assert_eq!(edit_pins(full, "New", true).len(), MAX_DOCK_PINNED);

        let app = WS_EX_APPWINDOW.0;
        let tool = WS_EX_TOOLWINDOW.0;
        assert!(is_taskbar_window(true, false, false, false, 0, true));
        assert!(!is_taskbar_window(false, false, false, false, 0, true), "hidden");
        assert!(!is_taskbar_window(true, true, false, false, 0, true), "cloaked (suspended Store app, other desktop)");
        assert!(!is_taskbar_window(true, false, true, false, 0, true), "ITaskList_Deleted");
        assert!(!is_taskbar_window(true, false, true, false, app, true), "ITaskList_Deleted overrides WS_EX_APPWINDOW");
        assert!(!is_taskbar_window(true, false, false, false, 0, false), "untitled");
        assert!(!is_taskbar_window(true, false, false, true, 0, true), "owned dialog");
        assert!(is_taskbar_window(true, false, false, true, app, true), "owned but WS_EX_APPWINDOW");
        assert!(!is_taskbar_window(true, false, false, false, tool, true), "tool window");
        assert!(!is_taskbar_window(true, false, false, false, WS_EX_NOACTIVATE.0, true));
        assert_eq!(entry_keys(&Target::Store("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into())).0,
            ["aumid:microsoft.windowscalculator_8wekyb3d8bbwe!app"]);
        assert!(entry_keys(&Target::Shortcut(r"C:\nope\missing.lnk".into())).0.is_empty());
    }

    #[test]
    fn web_apps_and_store_apps_group_with_their_pin() {
        let proxy = r"C:\Program Files\Google\Chrome\Application\chrome_proxy.exe";
        let chrome = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let pwa = IdentityKeys::new(Some("Chrome._crx_abcdef"), Some(proxy));
        let plain = IdentityKeys::new(None, Some(chrome));
        let (p_entry, b_entry, s_entry) = (entry("Web App"), entry("Chrome"), entry("Calculator"));
        let store = key(&s_entry);
        let groups = vec![
            running("chrome", Some(chrome), &[1]),
            running("aumid:chrome._crx_abcdef", Some(chrome), &[2]),
            running(
                &store.0[0],
                Some(r"C:\Windows\System32\ApplicationFrameHost.exe"),
                &[3],
            ),
        ];
        let (items, pinned) = merge_items(
            vec![
                (b_entry.clone(), plain.clone(), None),
                (p_entry, pwa, None),
                (s_entry, store, None),
            ],
            groups.clone(),
            &HashMap::new(),
            24,
        );
        assert_eq!((items.len(), pinned), (3, 3));
        assert_eq!(
            (
                items[0].windows.as_slice(),
                items[1].windows.as_slice(),
                items[2].windows.as_slice()
            ),
            (&[1][..], &[2][..], &[3][..])
        );
        let (items, pinned) =
            merge_items(vec![(b_entry, plain, None)], groups, &HashMap::new(), 24);
        assert_eq!((items.len(), pinned), (3, 1));
        assert_eq!(
            items[0].windows,
            [1],
            "the browser pin does not swallow the web app"
        );
    }

    #[test]
    fn launcher_matching_finds_running_windows_but_not_web_apps_or_generic_hosts() {
        let code = IdentityKeys::new(None, Some(r"C:\Users\Me\Apps\Code.EXE"));
        let chrome = IdentityKeys::new(Some("Chrome"), Some(r"C:\Apps\chrome.exe"));
        let running = [
            running("aumid:microsoft.visualstudiocode", Some(r"C:\Program Files\Microsoft VS Code\Code.exe"), &[11, 12]),
            // A Chrome web app keeps its own identity.
            running("aumid:chrome._crx_abc", Some(r"C:\Apps\chrome.exe"), &[21]),
            running("exe:powershell", Some(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"), &[31]),
        ];
        // VS Code is running: its windows are raised instead of launching another instance.
        assert_eq!(matching_windows(&code, &running), [11, 12]);
        // Chrome itself is not running: only its web app is, so the launcher launches Chrome.
        assert!(matching_windows(&chrome, &running).is_empty());
        // A Store app with no running window launches.
        assert!(matching_windows(&key(&entry("Calculator")), &running).is_empty());
    }

    #[test]
    fn vscode_merges_executable_only_pin_with_running_aumid() {
        let pinned = IdentityKeys::new(None, Some(r"C:\Users\Me\Apps\Code.EXE"));
        let running = running(
            "aumid:microsoft.visualstudiocode",
            Some(r"C:\Program Files\Microsoft VS Code\Code.exe"),
            &[11, 12],
        );
        assert!(pinned.0.contains(&"exe_name:code.exe".into()));
        let (items, count) = merge_items(
            vec![(entry("Visual Studio Code"), pinned, None)],
            vec![running],
            &HashMap::new(),
            24,
        );
        assert_eq!((items.len(), count), (1, 1));
        assert_eq!(items[0].windows, [11, 12]);
    }

    #[test]
    fn explorer_shell_clsid_and_aumid_pins_merge_with_explorer_windows() {
        for shortcut in [
            launcher::ShortcutIdentity::from_target(
                Some("::{52205fd8-5dfb-447d-801a-d0b52f2a83e7}".into()),
                None,
            ),
            launcher::ShortcutIdentity::from_target(
                None,
                Some("Microsoft.Windows.Explorer".into()),
            ),
        ] {
            let exe = shortcut
                .executable
                .as_deref()
                .expect("Explorer link maps to Windows Explorer");
            let pinned = IdentityKeys::new(shortcut.aumid.as_deref(), Some(exe));
            assert!(pinned.0.contains(&"exe_name:explorer.exe".into()));
            let running = running("explorer", Some(exe), &[14, 15]);
            let (items, count) = merge_items(
                vec![(entry("File Explorer"), pinned, None)],
                vec![running],
                &HashMap::new(),
                24,
            );
            assert_eq!((items.len(), count), (1, 1));
            assert_eq!(items[0].windows, [14, 15]);
        }
    }

    #[test]
    fn exact_pins_beat_earlier_basename_matches_and_generic_hosts_stay_separate() {
        let pinned = vec![
            (
                entry("Different install"),
                IdentityKeys::new(None, Some(r"C:\Other\Code.exe")),
                None,
            ),
            (
                entry("Exact path"),
                IdentityKeys::new(None, Some(r"C:\Apps\Code.exe")),
                None,
            ),
            (
                entry("Exact ID"),
                IdentityKeys::new(Some("VSCode.Custom"), None),
                None,
            ),
            (
                entry("Command Prompt"),
                IdentityKeys::new(None, Some(r"C:\Windows\System32\cmd.exe")),
                None,
            ),
        ];
        let groups = vec![
            running("aumid:vscode.custom", Some(r"C:\Apps\Code.exe"), &[1]),
            running("code", Some(r"C:\Apps\Code.exe"), &[2]),
            running("cmd", Some(r"C:\Other\cmd.exe"), &[3]),
        ];
        let (items, _) = merge_items(pinned, groups, &HashMap::new(), 24);
        assert_eq!(items[2].windows, [1]);
        assert_eq!(items[1].windows, [2]);
        assert!(items[0].windows.is_empty() && items[3].windows.is_empty());
        assert_eq!(items[4].windows, [3]);
    }

    fn edge(e: BarEdge) -> Metrics {
        Metrics { edge: e, ..Metrics::default() }
    }

    #[test]
    fn every_edge_maps_onto_the_bottom_and_back() {
        let a = r(10, 20, 300, 400);
        for e in [BarEdge::Bottom, BarEdge::Top, BarEdge::Left, BarEdge::Right] {
            assert_eq!(from_bottom(e, to_bottom(e, a)), a, "{e:?}");
            let c = to_bottom(e, a);
            assert!(c.left < c.right && c.top < c.bottom, "{e:?} stays a proper rect");
        }
    }

    #[test]
    fn each_edge_places_the_dock_against_that_edge_of_the_work_area() {
        // A 1920x1080 monitor with a 38px Topbar reservation at the top.
        let m = vec![MonitorSlot { name: "D1".into(), bounds: r(0, 0, 1920, 1080), work: r(0, 38, 1920, 1080), dpi: 96, primary: true }];
        let bottom = place_on(&m, 0, 300.0, &edge(BarEdge::Bottom), &[]);
        assert_eq!((bottom.pill, bottom.window.bottom), (r(810, 1020, 1110, 1072), 1080));
        let top = place_on(&m, 0, 300.0, &edge(BarEdge::Top), &[]);
        assert_eq!(top.window, r(810, 38, 1110, 98), "below the Topbar, never over it");
        assert_eq!(top.pill, r(810, 46, 1110, 98), "8px gap on the edge side");
        assert_eq!((top.strip.top, top.strip.bottom), (0, 2), "the reveal strip is the monitor's top edge");
        assert_eq!((top.hot.top, top.hot.bottom), (0, 102));
        let left = place_on(&m, 0, 300.0, &edge(BarEdge::Left), &[]);
        assert_eq!(left.window, r(0, 409, 60, 709), "centred on the work area's height");
        assert_eq!(left.pill, r(8, 409, 60, 709));
        assert_eq!((left.strip.left, left.strip.right), (0, 2));
        let right = place_on(&m, 0, 300.0, &edge(BarEdge::Right), &[]);
        assert_eq!(right.window, r(1860, 409, 1920, 709));
        assert_eq!(right.pill, r(1860, 409, 1912, 709));
        assert_eq!((right.strip.left, right.strip.right), (1918, 1920));
        // A side dock is clamped to the work area's height.
        assert_eq!(place_on(&m, 0, 5000.0, &edge(BarEdge::Left), &[]).window, r(0, 38, 60, 1080));
        // Only a bottom dock follows an auto-hide taskbar.
        let tb = [r(0, 1032, 1920, 1080)];
        assert_eq!(place_on(&m, 0, 300.0, &edge(BarEdge::Top), &tb), top);
    }

    #[test]
    fn a_shared_side_edge_needs_the_dwell_and_the_pointer_must_reach_the_edge() {
        let m = vec![
            mon("L", r(0, 0, 1920, 1080), 0, 96, true),
            mon("R", r(1920, 0, 3840, 1080), 0, 96, false),
        ];
        let right = place_on(&m, 0, 300.0, &edge(BarEdge::Right), &[]);
        assert!(right.needs_dwell, "a monitor continues past the right edge");
        assert_eq!((right.strip.left, right.strip.right), (1912, 1920), "8px strip on a shared edge");
        assert!(!place_on(&m, 0, 300.0, &edge(BarEdge::Left), &[]).needs_dwell);
        assert!(!place_on(&m, 1, 300.0, &edge(BarEdge::Right), &[]).needs_dwell);
        assert!(place_on(&m, 1, 300.0, &edge(BarEdge::Left), &[]).needs_dwell);
        let b = r(0, 0, 1920, 1080);
        assert!(near_edge(BarEdge::Right, b, POINT { x: 1915, y: 5 }, 8));
        assert!(!near_edge(BarEdge::Right, b, POINT { x: 1900, y: 5 }, 8));
        assert!(near_edge(BarEdge::Top, b, POINT { x: 5, y: 0 }, 2) && !near_edge(BarEdge::Top, b, POINT { x: 5, y: 2 }, 2));
        assert!(near_edge(BarEdge::Left, b, POINT { x: 1, y: 500 }, 2));
        assert!(near_edge(BarEdge::Bottom, b, POINT { x: 1, y: 1079 }, 2));
    }

    #[test]
    fn a_drag_drops_where_the_pointer_is_not_where_it_began() {
        for edge_side in [BarEdge::Bottom, BarEdge::Left] {
            let m = edge(edge_side);
            let l = add_trailing(layout_dock(true, 4, 0), false, true);
            let o = m.pill_origin();
            // The window point for the centre of slot `i`.
            let at = |i: usize| {
                let c = Point::new(l.slots[i].x + l.slots[i].width / 2.0, DOCK_H / 2.0);
                let w = m.tr_pt(c);
                Point::new(w.x + o.x, w.y + o.y)
            };
            // Two pins then two running apps (pinned = 2).
            assert_eq!(drop_plan(&l, &m, 2, 0, at(0), at(1)), Some(DropPlan::Pins(0, 1)), "{edge_side:?}");
            assert_eq!(drop_plan(&l, &m, 2, 3, at(3), at(2)), Some(DropPlan::Running(3, 2)), "{edge_side:?}");
            // A pin never lands among running apps, nor the reverse.
            assert_eq!(drop_plan(&l, &m, 2, 0, at(0), at(3)), None);
            assert_eq!(drop_plan(&l, &m, 2, 2, at(2), at(1)), None);
            // A click (no travel) or a drop on its own slot does nothing.
            assert_eq!(drop_plan(&l, &m, 2, 0, at(0), at(0)), None);
            assert_eq!(drop_plan(&l, &m, 2, 0, at(1), at(1)), None);
            // Released off every icon: nothing moves.
            assert_eq!(drop_plan(&l, &m, 2, 0, at(0), Point::new(-50.0, -50.0)), None);
        }
    }

    #[test]
    fn a_press_dragged_across_icons_stays_a_drag_through_the_window_procedure() {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE};

        let metrics = Metrics::default();
        let layout = layout_dock(false, 4, 0);
        let origin = metrics.pill_origin();
        let at = |i: usize| {
            let c = metrics.tr_pt(Point::new(layout.slots[i].x + layout.slots[i].width / 2.0, DOCK_H / 2.0));
            LPARAM((((c.y + origin.y) as i32 as isize) << 16) | (c.x + origin.x) as i32 as isize)
        };
        let model = Rc::new(RefCell::new(Model {
            theme: Theme::from_config(&crate::config::current_payload().config),
            items: Vec::new(), pinned: 4, raw: Vec::new(), raw_pinned: 0,
            layout: layout.clone(), metrics, active: None, hover: None, launcher: false,
            power: false, wheel: false, magnify: false, pointer: 0.0, pointed: false, point_from: 0.0, shown: true, from: 1.0, border_cursor: None, drag: None,
        }));
        let wcfg = WindowConfig {
            title: "dock drag probe".into(), mode: WindowMode::Topmost, position_px: POINT::default(),
            logical_size: model.borrow().size(), dpi: 96, visible: false,
        };
        let gfx = crate::ui::surface::Graphics::new().expect("graphics");
        let win = crate::ui::window::LayeredWindow::create(gfx, wcfg, DockHandler { id: 0, model: model.clone(), drag: None }).expect("window");
        unsafe {
            SendMessageW(win.hwnd(), WM_LBUTTONDOWN, WPARAM(1), at(0));
            SendMessageW(win.hwnd(), WM_MOUSEMOVE, WPARAM(1), at(1));
            assert_eq!(model.borrow().drag, Some((0, Some(1))), "crossing onto the next icon");
            SendMessageW(win.hwnd(), WM_MOUSEMOVE, WPARAM(1), at(2));
            assert_eq!(model.borrow().drag, Some((0, Some(2))));
            SendMessageW(win.hwnd(), WM_MOUSEMOVE, WPARAM(1), LPARAM(0));
            assert_eq!(model.borrow().drag, Some((0, None)), "off the icons: nothing to drop on");
            SendMessageW(win.hwnd(), WM_LBUTTONUP, WPARAM(0), LPARAM(0));
            assert_eq!(model.borrow().drag, None);
        }
    }

    #[test]
    fn a_side_dock_is_laid_out_along_its_edge_and_transposed() {
        let m = edge(BarEdge::Left);
        assert!(m.vertical() && !m.edge_far());
        assert_eq!(m.window_size(200.0), Size::new(60.0, 200.0));
        assert_eq!(m.pill_origin(), Point::new(8.0, 0.0));
        assert_eq!(m.tr(Rect::new(10.0, 2.0, 32.0, 30.0)), Rect::new(2.0, 10.0, 30.0, 32.0));
        // A window point on the pill maps back to the layout frame.
        assert_eq!(m.in_layout(Point::new(30.0, 100.0)), Point::new(100.0, 22.0));
        assert_eq!(m.slide(1.0), Point::new(-60.0, 0.0), "slides toward the left edge");
        assert_eq!(edge(BarEdge::Right).slide(0.5), Point::new(30.0, 0.0));
        assert_eq!(edge(BarEdge::Top).slide(1.0), Point::new(0.0, -60.0));
        assert_eq!(edge(BarEdge::Top).pill_origin(), Point::new(0.0, 8.0));
        assert_eq!(Metrics::default().window_size(200.0), Size::new(200.0, 60.0), "bottom: as before");
        // Dots sit toward the screen edge: under the icon at the bottom, over it at the top.
        let s = Rect::new(10.0, 10.0, 32.0, 32.0);
        assert!(indicator_dots(s, 1, true)[0].y > s.bottom());
        assert!(indicator_dots(s, 1, false)[0].y < s.y);
        let l = add_trailing(layout_dock(true, 2, 1), false, true);
        let probe = Point::new(l.slots[1].x + 4.0, DOCK_H / 2.0);
        let (w, o) = (m.tr_pt(probe), m.pill_origin());
        assert_eq!(slot_at(&l, m.in_layout(Point::new(w.x + o.x, w.y + o.y))), Some(1));
    }

    #[test]
    fn smart_hide_counts_maximised_and_snapped_windows_under_the_dock() {
        let work = r(0, 0, 1920, 1080);
        let pill = r(810, 1020, 1110, 1072);
        let e = BarEdge::Bottom;
        assert!(covers_dock(work, true, work, pill, e), "maximised");
        assert!(covers_dock(r(0, 0, 960, 1080), false, work, pill, e), "snapped left half reaching the bottom");
        assert!(covers_dock(r(960, 540, 1920, 1080), false, work, pill, e), "snapped quarter under the dock");
        assert!(!covers_dock(r(0, 0, 960, 540), false, work, pill, e), "top quarter: clear of the dock");
        assert!(!covers_dock(r(700, 600, 1200, 1050), false, work, pill, e), "a floating window that only overlaps");
        assert!(!covers_dock(r(1920, 0, 3840, 1080), true, work, pill, e), "maximised on another monitor");
        // Stacked monitors: a game on the upper one, [-1,-31,1921,1081], bleeds 1px into the lower.
        let (lower, bar) = (r(0, 1080, 1920, 2160), r(0, 1080, 1920, 1108));
        let game = r(-1, -31, 1921, 1081);
        assert!(!covers_dock(game, false, lower, bar, BarEdge::Top), "bleed from the monitor above");
        assert!(!overlaps_visibly(game, bar), "nor as the active window");
        assert!(covers_dock(lower, true, lower, bar, BarEdge::Top), "maximised on the lower monitor");
        let side = r(8, 390, 60, 690);
        assert!(covers_dock(r(0, 0, 960, 1080), false, work, side, BarEdge::Left), "snapped to the left under a left dock");
        assert!(!covers_dock(r(200, 0, 960, 1080), false, work, side, BarEdge::Left));
    }

    #[test]
    fn reservation_follows_the_edge() {
        let bounds = r(0, 0, 1920, 1080);
        assert_eq!(reserve_rect(bounds, 60, BarEdge::Top), r(0, 0, 1920, 60));
        assert_eq!(reserve_rect(bounds, 60, BarEdge::Left), r(0, 0, 60, 1080));
        assert_eq!(reserve_rect(bounds, 60, BarEdge::Right), r(1860, 0, 1920, 1080));
        assert_eq!(unreserved_work(r(60, 0, 1920, 1080), bounds, 60, BarEdge::Left), bounds);
        assert_eq!(unreserved_work(r(0, 98, 1920, 1080), bounds, 60, BarEdge::Top), r(0, 38, 1920, 1080), "the Topbar's part stays");
        assert_eq!(unreserved_work(r(0, 0, 1900, 1080), bounds, 60, BarEdge::Right).right, 1920, "never past the monitor");
    }

    #[test]
    fn all_monitors_keep_their_dock_and_new_monitors_take_the_free_ones() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let o = |v: &[Option<&str>]| v.iter().map(|x| x.map(String::from)).collect::<Vec<_>>();
        assert_eq!(assign_monitors(&o(&[None]), &s(&["A", "B"])), o(&[Some("A"), Some("B")]));
        assert_eq!(assign_monitors(&o(&[Some("B"), Some("A")]), &s(&["A", "B", "C"])), o(&[Some("B"), Some("A"), Some("C")]));
        assert_eq!(assign_monitors(&o(&[Some("B"), Some("C")]), &s(&["A", "C"])), o(&[Some("A"), Some("C")]), "B unplugged: its dock takes A");
        assert_eq!(assign_monitors(&o(&[Some("A"), Some("B")]), &s(&["A"])), o(&[Some("A")]));
        assert_eq!(select_monitor(&stacked(), DockMonitor::All), Some(0));
    }

    #[test]
    fn a_dragged_running_app_takes_the_drop_slot_and_keeps_it() {
        let run = |k: &str| Running { key: k.into(), candidates: IdentityKeys::default(), name: k.into(), icon: None, windows: vec![1] };
        let keys = |l: &[Running]| l.iter().map(|r| r.key.clone()).collect::<Vec<_>>();
        let mut list = vec![run("a"), run("b"), run("c")];
        move_running(&mut list, "c", "a");
        assert_eq!(keys(&list), ["c", "a", "b"]);
        move_running(&mut list, "c", "gone");
        assert_eq!(keys(&list), ["c", "a", "b"], "a closed app: nothing moves");
        // The next refresh keeps the dragged order; a closed app drops out, a new one appends.
        let fresh = vec![run("b"), run("d"), run("c")];
        assert_eq!(keys(&stable_running(&list, fresh)), ["c", "b", "d"]);
    }

    #[test]
    fn only_taskbar_pins_new_this_session_are_added() {
        let seen: HashSet<String> = ["firefox.lnk", "code.lnk"].iter().map(|s| s.to_string()).collect();
        let now = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(unseen_pins(&seen, &now(&["code.lnk", "firefox.lnk"])).is_empty(), "nothing new");
        assert_eq!(unseen_pins(&seen, &now(&["code.lnk", "spotify.lnk"])), ["spotify.lnk"], "a removed pin is not news");
        // A pin the user took off the Dock is still in `seen`, so it is never added again;
        // a new one is merged once, after the existing pins.
        let current = vec!["C:\\Apps\\code.exe".to_string()];
        let merged = merge_pin_specs(&current, &["C:\\Apps\\spotify.exe".to_string()], MAX_DOCK_PINNED);
        assert_eq!(merged.len(), 2);
        assert_eq!(merge_pin_specs(&merged, &["c:\\apps\\SPOTIFY.exe".to_string()], MAX_DOCK_PINNED), merged);
    }

    #[test]
    fn dock_sizing_metrics_and_full_width_stretch() {
        assert_eq!(Metrics::from_config(&DockConfig::default()), Metrics::default());
        let tall = Metrics::from_config(&DockConfig { height: 72, icons: 150, gap: 16, width: DockWidth::Fit, ..DockConfig::default() });
        assert_eq!((tall.thick, tall.icon, tall.gap, tall.full, tall.radius()), (72.0, 56.0, 16.0, false, DOCK_RADIUS));
        let compact = Metrics::from_config(&DockConfig { height: 32, icons: 100, gap: 12, width: DockWidth::Full, ..DockConfig::default() });
        assert_eq!((compact.thick, compact.icon, compact.gap, compact.full, compact.radius()), (32.0, 16.0, 0.0, true, 0.0));
        // Stretching centres launcher, slots, dividers, more and power across the span.
        let fitted = fit_layout_with_power(420.0, true, 2, 12, true, &tall);
        assert!(fitted.launcher.is_some() && fitted.more.is_some() && fitted.power.is_some());
        let span = 1920.0;
        let dx = (span - fitted.width) / 2.0;
        let stretched = stretch_layout(fitted.clone(), span);
        assert_eq!(stretched.width, span);
        assert!((stretched.launcher.unwrap().x - (fitted.launcher.unwrap().x + dx)).abs() < 0.01);
        assert!((stretched.slots[0].x - (fitted.slots[0].x + dx)).abs() < 0.01);
        assert!((stretched.dividers[0] - (fitted.dividers[0] + dx)).abs() < 0.01);
        assert!((stretched.more.unwrap().x - (fitted.more.unwrap().x + dx)).abs() < 0.01);
        assert!((stretched.power.unwrap().x - (fitted.power.unwrap().x + dx)).abs() < 0.01);
        // Empty or already-full layouts stay untouched.
        assert_eq!(stretch_layout(fitted.clone(), fitted.width), fitted);
        let empty = layout_dock(false, 0, 0);
        assert_eq!(stretch_layout(empty.clone(), span), empty);
        // Full width spans the work area with zero gap on every screen edge.
        let mons = [MonitorSlot {
            name: "DISPLAY1".into(),
            bounds: r(0, 0, 1920, 1080),
            work: r(0, 38, 1920, 1080),
            dpi: 96,
            primary: true,
        }];
        for (edge, expected_pill) in [
            (BarEdge::Bottom, r(0, 1048, 1920, 1080)),
            (BarEdge::Top, r(0, 38, 1920, 70)),
            (BarEdge::Left, r(0, 38, 32, 1080)),
            (BarEdge::Right, r(1888, 38, 1920, 1080)),
        ] {
            let m = Metrics { edge, ..compact };
            let p = place_on(&mons, 0, 200.0, &m, &[]);
            assert_eq!(p.pill, expected_pill, "{edge:?}");
            assert_eq!(p.window, expected_pill, "gap is 0 when full on {edge:?}");
        }
    }

    #[test]
    fn foreground_target_matches_self_or_root_owner_only() {
        assert!(is_foreground_target(42, 42, 42), "target itself");
        assert!(is_foreground_target(42, 99, 42), "owned dialog/popup whose GA_ROOTOWNER is target");
        assert!(!is_foreground_target(42, 99, 99), "different foreground window");
        assert!(!is_foreground_target(42, 0, 0), "no foreground window");
        assert!(!is_foreground_target(0, 0, 0), "null target never matches");
    }

    #[test]
    fn running_slots_hold_closed_apps_briefly_and_cloaked_apps_indefinitely() {
        let run = |k: &str, w: &[isize]| Running {
            key: k.into(),
            candidates: IdentityKeys::default(),
            name: k.into(),
            icon: None,
            windows: w.to_vec(),
        };
        let keys = |l: &[Running]| l.iter().map(|r| r.key.clone()).collect::<Vec<_>>();
        let t0 = Instant::now();
        let mut slots = RunningSlots::default();
        let cur = slots.reconcile(&[], vec![run("a", &[1]), run("b", &[2]), run("c", &[3])], t0, |_| false);
        assert_eq!(keys(&cur), ["a", "b", "c"]);
        assert_eq!(slots.next_expiry(t0), None);

        // "b" closes (not cloaked): hidden immediately, slot held for KEEP_PLACE, next_expiry is Some.
        let t1 = t0 + Duration::from_secs(1);
        let cur = slots.reconcile(&cur, vec![run("a", &[1]), run("c", &[3])], t1, |_| false);
        assert_eq!(keys(&cur), ["a", "c"]);
        assert_eq!(slots.next_expiry(t1), Some(KEEP_PLACE));

        // "b" returns within 5 s: reclaims its original middle slot.
        let t2 = t1 + Duration::from_secs(3);
        let cur = slots.reconcile(&cur, vec![run("c", &[3]), run("b", &[22]), run("a", &[1])], t2, |_| false);
        assert_eq!(keys(&cur), ["a", "b", "c"]);
        assert_eq!(slots.next_expiry(t2), None);

        // "b" closes again and stays gone past 5 s: expires and appends at the end if reopened later.
        let cur = slots.reconcile(&cur, vec![run("a", &[1]), run("c", &[3])], t2, |_| false);
        let t3 = t2 + KEEP_PLACE + Duration::from_millis(1);
        slots.forget_gone(t3, |_| false);
        assert_eq!(slots.next_expiry(t3), None);
        let cur = slots.reconcile(&cur, vec![run("a", &[1]), run("c", &[3]), run("b", &[23])], t3, |_| false);
        assert_eq!(keys(&cur), ["a", "c", "b"]);

        // "c" moves to another virtual desktop (window 3 is cloaked): untimed hold, next_expiry is None.
        let t4 = t3 + Duration::from_secs(1);
        let cur = slots.reconcile(&cur, vec![run("a", &[1]), run("b", &[23])], t4, |h| h == 3);
        assert_eq!(keys(&cur), ["a", "b"]);
        assert_eq!(slots.next_expiry(t4), None, "untimed cloaked slots never wake the worker");

        // Still cloaked well past 5 s: stays held and returns to its middle slot when uncloaked.
        let t5 = t4 + Duration::from_secs(60);
        slots.forget_gone(t5, |h| h == 3);
        let cur = slots.reconcile(&cur, vec![run("a", &[1]), run("b", &[23]), run("c", &[3])], t5, |h| h == 3);
        assert_eq!(keys(&cur), ["a", "c", "b"]);

        // Now "c" is cloaked again, then its window is destroyed: countdown starts on next refresh and expires after 5 s.
        let cur = slots.reconcile(&cur, vec![run("a", &[1]), run("b", &[23])], t5, |h| h == 3);
        assert_eq!(slots.next_expiry(t5), None);
        let t6 = t5 + Duration::from_secs(30);
        let cur = slots.reconcile(&cur, vec![run("a", &[1]), run("b", &[23])], t6, |_| false);
        assert_eq!(slots.next_expiry(t6), Some(KEEP_PLACE), "destroyed cloaked window starts the 5 s timer");
        let t7 = t6 + KEEP_PLACE + Duration::from_millis(1);
        slots.forget_gone(t7, |_| false);
        assert_eq!(slots.next_expiry(t7), None);
        let cur = slots.reconcile(&cur, vec![run("a", &[1]), run("b", &[23]), run("c", &[30])], t7, |_| false);
        assert_eq!(keys(&cur), ["a", "b", "c"], "expired after destruction");
    }

    #[test]
    fn squirrel_pins_match_versioned_app_folders_without_matching_generic_hosts() {
        let discord_update = IdentityKeys::new(None, Some(r"C:\Users\me\AppData\Local\Discord\Update.exe"));
        let discord_v1 = IdentityKeys::new(None, Some(r"C:\Users\me\AppData\Local\Discord\app-1.0.9164\Discord.exe"));
        let discord_v2 = IdentityKeys::new(None, Some(r"C:\Users\me\AppData\Local\Discord\app-1.0.9165\Discord.exe"));
        let slack_update = IdentityKeys::new(None, Some(r"C:\Users\me\AppData\Local\slack\Update.exe"));
        let slack_v1 = IdentityKeys::new(None, Some(r"C:\Users\me\AppData\Local\slack\app-4.38.0\slack.exe"));
        assert_eq!(discord_update.match_strength(&discord_v2), Some(MatchStrength::ExePath));
        assert_eq!(discord_v1.match_strength(&discord_v2), Some(MatchStrength::ExePath));
        assert_eq!(discord_update.match_strength(&slack_v1), None, "different Squirrel root");
        assert_eq!(discord_update.match_strength(&slack_update), None, "Update.exe is generic and never matches by filename");
        // Generic hosts inside a versioned folder or elsewhere never match on their own.
        let versioned_cmd = IdentityKeys::new(None, Some(r"C:\Users\me\AppData\Local\Discord\app-1.0.9165\cmd.exe"));
        assert_eq!(discord_update.match_strength(&versioned_cmd), None);
        let other_cmd = IdentityKeys::new(None, Some(r"C:\Windows\System32\cmd.exe"));
        assert_eq!(versioned_cmd.match_strength(&other_cmd), None);
    }
}

#[cfg(test)]
mod follow_pointer_tests {
    use super::*;

    #[test]
    fn one_monitor_never_forces_the_pointer_poll() {
        let cfg = DockConfig { monitor: DockMonitor::Active, visibility: DockVisibility::SmartHide, ..DockConfig::default() };
        assert!(follows_pointer(&cfg, true));
        assert!(!follows_pointer(&cfg, false));
        assert!(!follows_pointer(&DockConfig { visibility: DockVisibility::AlwaysShow, ..cfg }, true));
    }

    #[test]
    fn native_fixture_secondary_dock_at_125_dpi_paints_and_shows_under_always_show() {
        use windows::Win32::Graphics::Gdi::{GetWindowRgnBox, NULLREGION, RGN_ERROR};
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetWindowLongPtrW, GetWindowRect, IsWindowVisible, PeekMessageW,
            TranslateMessage, GWL_EXSTYLE, MSG, PM_REMOVE, WS_EX_NOACTIVATE, WS_EX_TOPMOST,
        };

        // Two stacked monitors matching the live bug report (placed off-screen to avoid visual flicker):
        // DISPLAY1: 1920x1080 @ 96 DPI (primary), DISPLAY2: 1920x1080 @ 120 DPI (125%, secondary).
        let monitors = vec![
            MonitorSlot {
                name: "DISPLAY1".into(),
                bounds: RECT { left: -32000, top: -32000, right: -30080, bottom: -30920 },
                work: RECT { left: -32000, top: -31962, right: -30080, bottom: -30920 },
                dpi: 96,
                primary: true,
            },
            MonitorSlot {
                name: "DISPLAY2".into(),
                bounds: RECT { left: -32000, top: -30920, right: -30080, bottom: -29840 },
                work: RECT { left: -32000, top: -30872, right: -30080, bottom: -29840 },
                dpi: 120,
                primary: false,
            },
        ];

        let cfg = DockConfig {
            enabled: true,
            monitor: DockMonitor::All,
            visibility: DockVisibility::AlwaysShow,
            height: 40,
            gap: 8,
            ..DockConfig::default()
        };

        let mut d1 = new_dock(&cfg, true).expect("create DISPLAY1 dock");
        let mut d2 = new_dock(&cfg, false).expect("create DISPLAY2 dock");
        d1.monitor = Some("DISPLAY1".into());
        d2.monitor = Some("DISPLAY2".into());

        place_dock(&mut d1, &monitors, &[]);
        place_dock(&mut d2, &monitors, &[]);
        let p1 = d1.placement.clone().expect("DISPLAY1 placement");
        let p2 = d2.placement.clone().expect("DISPLAY2 placement");
        assert_eq!(p1.dpi, 96);
        assert_eq!(p2.dpi, 120);
        // 48 DIP (40 height + 8 gap) = 48px @ 96 DPI, 60px @ 120 DPI.
        assert_eq!(p1.window.bottom - p1.window.top, 48);
        assert_eq!(p2.window.bottom - p2.window.top, 60);

        // Under always_show with a maximized window on DISPLAY2 (fullscreen = false), both docks show.
        let now = Instant::now();
        let s2 = Sample {
            mode: DockVisibility::AlwaysShow,
            fullscreen: false,
            overlapped: true,
            cursor: None,
            strip: p2.strip,
            hot: p2.hot,
            needs_dwell: p2.needs_dwell,
            was_shown: false,
        };
        assert!(dock_visibility(&mut d2.autohide, &s2, now, false, false).shown);

        // Show both docks immediately (0ms slide) and pump WM_APP_REDRAW so the surface paints.
        for dock in [&mut d1, &mut d2] {
            {
                let mut m = dock.model.borrow_mut();
                m.from = 0.0;
                m.shown = true;
            }
            dock.visible = true;
            dock.window.set_visible(true);
            dock.window.start_transition(SLIDE_ANIM, Duration::from_millis(0), now);
            dock.window.request_redraw();
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        for (label, dock, expected_p) in [("DISPLAY1", &d1, &p1), ("DISPLAY2", &d2, &p2)] {
            let hwnd = dock.window.hwnd();
            assert!(unsafe { IsWindowVisible(hwnd).as_bool() }, "{label} dock must be visible");
            let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
            assert_ne!(ex & WS_EX_TOPMOST.0, 0, "{label} dock must be WS_EX_TOPMOST");
            assert_ne!(ex & WS_EX_NOACTIVATE.0, 0, "{label} dock must be WS_EX_NOACTIVATE");
            let mut rc = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut rc) }.expect("GetWindowRect");
            assert_eq!(
                (rc.right - rc.left, rc.bottom - rc.top),
                (expected_p.window.right - expected_p.window.left, expected_p.window.bottom - expected_p.window.top),
                "{label} dock physical window size must match its DPI"
            );
            let mut rgn_rc = RECT::default();
            let rgn_kind = unsafe { GetWindowRgnBox(hwnd, &mut rgn_rc) };
            assert!(
                rgn_kind != NULLREGION && rgn_kind != RGN_ERROR,
                "{label} dock window region must be valid after paint (got kind={rgn_kind:?}, box={rgn_rc:?})"
            );
            assert!(
                rgn_rc.right > rgn_rc.left && rgn_rc.bottom > rgn_rc.top,
                "{label} dock window region must have non-zero area: {rgn_rc:?}"
            );
        }

        // Under smart_hide with a maximized window on DISPLAY2 (overlapped=true, fullscreen=false):
        // DISPLAY2 hides, and Alt+B summon on DISPLAY2 overrides and shows it.
        let mut s2_smart = s2;
        s2_smart.mode = DockVisibility::SmartHide;
        assert!(!dock_visibility(&mut d2.autohide, &s2_smart, now, false, false).shown);
        assert!(dock_visibility(&mut d2.autohide, &s2_smart, now, true, false).shown);
    }
}
