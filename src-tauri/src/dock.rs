//! Floating App Dock (N10, DESIGN_FROZEN "Dock").
//!
//! A 52px pill centred at the bottom of one monitor's work area, 8px above it (so above the
//! Windows taskbar or a bottom bar): pinned apps, a 1px divider, then running apps; 32px icons,
//! 6px apart; 4px dots 4px under running apps (muted; accent plus an icon-tinted glow for the
//! active app; one per window up to three). Hover raises the icon 2px and shows its
//! name in the bar's tooltip. Click follows the Windows taskbar ([`click_action`]); right-click
//! opens an owner-drawn Ink menu (window list, New window, Pin/Unpin, Close).
//!
//! - **Pinned apps:** `[dock] pinned` names App Launcher entries. Without the key the dock pins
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
//! - **Visibility** (`[dock] visibility`): `always_show`, `smart_hide` (hidden while the active
//!   window overlaps it) or `auto_hide`. Every mode hides while a fullscreen app is on the dock's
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
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT, VK_ESCAPE,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, BringWindowToTop, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DeregisterShellHookWindow,
    DestroyMenu, DestroyWindow, EnumWindows, FindWindowExW, FindWindowW, GetAncestor, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, KillTimer, PostMessageW, RegisterClassExW,
    RegisterShellHookWindow, RegisterWindowMessageW, SetForegroundWindow, SetMenuInfo, SetTimer, ShowWindow,
    ShowWindowAsync, TrackPopupMenuEx, CHILDID_SELF, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW, GA_ROOTOWNER,
    GWL_EXSTYLE, GW_OWNER, MENUINFO, MF_OWNERDRAW, MF_SEPARATOR, MIM_BACKGROUND, OBJID_WINDOW, SW_HIDE,
    SW_MINIMIZE, SW_RESTORE, SW_SHOW, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINEVENT_OUTOFCONTEXT, WM_CLOSE, WM_DRAWITEM, WM_MEASUREITEM,
    WM_NULL, WM_TIMER, WNDCLASSEXW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::app::AppHandle;
use crate::config::{self, BarEdge, ConfigPayload, DockConfig, DockMonitor, DockVisibility, MAX_DOCK_PINNED};
use crate::launcher::{self, Entry, History, Target};
use crate::logger;
use crate::monitor;
use crate::ui::draw::Painter;
use crate::ui::fonts::{TextOptions, VertAlign};
use crate::ui::notes_card::colorref;
use crate::ui::surface::{shared_graphics, DibSurface, ImageData};
use crate::ui::tokens::{spacing, Theme};
use crate::ui::window::{CursorKind, HitMap, LayeredWindow, PointerEvent, WindowConfig, WindowCtx, WindowHandler, WindowMode};
use crate::ui::{DpiScale, Point, Rect, Size};

// ---------------------------------------------------------------------------
// Metrics (logical DIPs)
// ---------------------------------------------------------------------------

pub const DOCK_H: f32 = 52.0;
pub const DOCK_RADIUS: f32 = 14.0;
/// Gap between the pill and the bottom of the work area.
pub const EDGE_GAP: f32 = 8.0;
pub const ICON: f32 = 32.0;
pub const ICON_GAP: f32 = 6.0;
pub const PAD_X: f32 = (DOCK_H - ICON) / 2.0;
const DIVIDER_W: f32 = 1.0;
const DOT: f32 = 4.0;
/// Gap between the icon and its indicator dots, and between dots.
const DOT_TOP_GAP: f32 = 4.0;
const DOT_GAP: f32 = 2.0;
const MAX_DOTS: usize = 3;
const RISE: f32 = 2.0;
pub const SLIDE: Duration = Duration::from_millis(160);
pub const DWELL: Duration = Duration::from_millis(150);
/// Trigger strip height without a monitor below (the pointer stops at the edge).
const STRIP_EDGE_DIP: f32 = 2.0;
/// Trigger strip height above a shared edge (the pointer has to rest there for [`DWELL`]).
const STRIP_SHARED_DIP: f32 = 8.0;
const HOT_MARGIN_DIP: f32 = 4.0;
/// Minimum width of the reveal strip (and hot area), centred on the dock.
const REVEAL_MIN_DIP: f32 = 480.0;
/// A taskbar showing at most this much at the monitor bottom is hidden (auto-hide).
const TASKBAR_SLIVER_DIP: f32 = 4.0;
const SIDE_MARGIN_DIP: f32 = 16.0;
pub const POLL_MS: u32 = 100;
pub const POLL_DWELL_MS: u32 = 50;
pub const MAX_ITEMS: usize = 24;
pub const FALLBACK_PINS: usize = 6;

const HIT_PILL: u32 = 1;
const HIT_LAUNCHER: u32 = 2;
const HIT_ITEM_BASE: u32 = 100;
const SLIDE_ANIM: u32 = 1;
const PULSE_ANIM: u32 = 2;
const PULSE: Duration = Duration::from_millis(120);
const DOCK_KEY_IDS: [i32; 2] = [0x44, 0x45];
const DOCK_ESCAPE: i32 = 0x46;
const PULSE_TIMER: usize = 2;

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
/// primary, then the leftmost).
pub fn select_monitor(mons: &[MonitorSlot], which: DockMonitor) -> Option<usize> {
    match which {
        DockMonitor::Primary => mons.iter().position(|m| m.primary).or(if mons.is_empty() { None } else { Some(0) }),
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
    /// The dock window: the pill plus the gap below it, ending at the work-area bottom, so a
    /// slide-out is clipped there and never shows on a monitor below.
    pub window: RECT,
    pub pill: RECT,
    /// Bottom-edge strip that reveals a hidden dock.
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
pub fn place(mons: &[MonitorSlot], which: DockMonitor, width_dip: f32, taskbars: &[RECT]) -> Option<Placement> {
    let idx = select_monitor(mons, which)?;
    let m = &mons[idx];
    let s = DpiScale::from_dpi(m.dpi);
    let w = s.dip_to_px(width_dip).min(m.work.right - m.work.left);
    let h = s.dip_to_px(DOCK_H + EDGE_GAP);
    let bottom = m.work.bottom - taskbar_lift(m, taskbars).min((m.work.bottom - m.work.top - h).max(0));
    let left = m.work.left + (m.work.right - m.work.left - w) / 2;
    let window = RECT { left, top: bottom - h, right: left + w, bottom };
    let pill = RECT { bottom: window.top + s.dip_to_px(DOCK_H), ..window };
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
    Some(Placement { monitor: idx, monitor_name: m.name.clone(), dpi: m.dpi, window, pill, strip, hot, needs_dwell })
}

pub fn contains(r: RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

pub fn rects_overlap(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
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
    pub pill: RECT,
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

#[derive(Debug, Default, PartialEq, Eq)]
enum ManualVisibility {
    #[default]
    Automatic,
    Revealed {
        entered: bool,
    },
    Hidden {
        edge_armed: bool,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum HotkeyAction {
    Ignore,
    Reevaluate,
    Pulse,
}

#[derive(Debug, Default)]
pub struct AutoHide {
    in_strip_since: Option<Instant>,
    revealed: bool,
    manual: ManualVisibility,
}

impl AutoHide {
    fn toggle(
        &mut self,
        mode: DockVisibility,
        shown: bool,
        exclusive: bool,
        fullscreen: bool,
    ) -> HotkeyAction {
        if exclusive || fullscreen {
            return HotkeyAction::Ignore;
        }
        if mode == DockVisibility::AlwaysShow {
            return HotkeyAction::Pulse;
        }
        if shown {
            self.hide_manually();
        } else {
            *self = Self {
                manual: ManualVisibility::Revealed { entered: false },
                ..Self::default()
            };
        }
        HotkeyAction::Reevaluate
    }

    fn hide_manually(&mut self) {
        *self = Self {
            manual: ManualVisibility::Hidden { edge_armed: false },
            ..Self::default()
        };
    }

    fn dismiss_reveal(&mut self) -> bool {
        if matches!(self.manual, ManualVisibility::Revealed { .. }) {
            self.hide_manually();
            true
        } else {
            false
        }
    }

    pub fn update(&mut self, s: &Sample, now: Instant) -> Decision {
        if s.fullscreen || s.mode == DockVisibility::AlwaysShow {
            *self = Self::default();
            return Decision {
                shown: !s.fullscreen,
                poll_ms: None,
            };
        }
        let in_strip = s.cursor.is_some_and(|p| contains(s.strip, p));
        match &mut self.manual {
            ManualVisibility::Revealed { entered } => {
                if let Some(cursor) = s.cursor {
                    if contains(s.pill, cursor) {
                        *entered = true;
                    } else if *entered {
                        self.hide_manually();
                        return Decision {
                            shown: false,
                            poll_ms: Some(POLL_MS),
                        };
                    }
                }
                return Decision {
                    shown: true,
                    poll_ms: Some(POLL_MS),
                };
            }
            ManualVisibility::Hidden { edge_armed } => {
                if *edge_armed && in_strip {
                    self.manual = ManualVisibility::Automatic;
                } else {
                    *edge_armed |= s.cursor.is_some() && !in_strip;
                    return Decision {
                        shown: false,
                        poll_ms: Some(POLL_MS),
                    };
                }
            }
            ManualVisibility::Automatic => {}
        }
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
        let covered = match s.mode {
            DockVisibility::SmartHide => s.overlapped,
            _ => true,
        };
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

#[derive(Debug, Clone, PartialEq)]
pub struct DockLayout {
    pub width: f32,
    /// The leading App Launcher button, when shown.
    pub launcher: Option<Rect>,
    /// Item slots (pinned, then running).
    pub slots: Vec<Rect>,
    /// 1px dividers: after the launcher button, and between pinned and running apps.
    pub dividers: Vec<f32>,
}

/// An optional launcher button, then icon slots for `pinned` + `running` items; each divider
/// only when there is something on both sides of it.
pub fn layout_dock(launcher: bool, pinned: usize, running: usize) -> DockLayout {
    let mut slots = Vec::with_capacity(pinned + running);
    let mut x = PAD_X;
    let top = (DOCK_H - ICON) / 2.0;
    let mut dividers = Vec::new();
    let mut launcher_slot = None;
    if launcher {
        launcher_slot = Some(Rect::new(x, top, ICON, ICON));
        x += ICON + ICON_GAP;
    }
    for i in 0..pinned + running {
        if (launcher && i == 0) || (i == pinned && pinned > 0) {
            dividers.push(x);
            x += DIVIDER_W + ICON_GAP;
        }
        slots.push(Rect::new(x, top, ICON, ICON));
        x += ICON + ICON_GAP;
    }
    let width = if slots.is_empty() && !launcher { 0.0 } else { x - ICON_GAP + PAD_X };
    DockLayout { width, launcher: launcher_slot, slots, dividers }
}

/// How many icons fit across a monitor `width_dip` wide (with side margins and a divider).
pub fn fit_count(width_dip: f32) -> usize {
    let avail = width_dip - SIDE_MARGIN_DIP * 2.0 - PAD_X * 2.0 - DIVIDER_W - ICON_GAP + ICON_GAP;
    ((avail / (ICON + ICON_GAP)).floor().max(0.0) as usize).min(MAX_ITEMS)
}

pub struct ItemView<'a> {
    pub icon: Option<&'a ImageData>,
    /// Open windows (0 = not running).
    pub windows: usize,
    pub active: bool,
    /// Icon-tinted glow colour behind the active icon (the bar pill's glow).
    pub glow: Option<D2D1_COLOR_F>,
}

/// Indicator dot centres under `slot`: none when not running, one per window up to three.
pub fn indicator_dots(slot: Rect, windows: usize) -> Vec<Point> {
    let n = windows.min(MAX_DOTS);
    let span = n as f32 * DOT + n.saturating_sub(1) as f32 * DOT_GAP;
    let cy = slot.bottom() + DOT_TOP_GAP + DOT / 2.0;
    let x0 = slot.x + (ICON - span) / 2.0 + DOT / 2.0;
    (0..n).map(|k| Point::new(x0 + k as f32 * (DOT + DOT_GAP), cy)).collect()
}

/// The icon slot under a point (DIPs, pill origin): the slot plus half the gap on each side,
/// the full pill height (the same area as its hit region).
pub fn slot_at(layout: &DockLayout, pt: Point) -> Option<usize> {
    layout.slots.iter().position(|s| in_slot(*s, pt))
}

/// The point is on the launcher button (same hit area as an icon slot).
pub fn launcher_at(layout: &DockLayout, pt: Point) -> bool {
    layout.launcher.is_some_and(|s| in_slot(s, pt))
}

fn in_slot(slot: Rect, pt: Point) -> bool {
    let r = slot_hit_rect(slot);
    pt.x >= r.x && pt.x < r.right() && pt.y >= r.y && pt.y < r.bottom()
}

fn slot_hit_rect(slot: Rect) -> Rect {
    slot.inset(-ICON_GAP / 2.0, -(DOCK_H - ICON) / 2.0)
}

/// Paints the pill at the origin (live window and gallery). `hover` raises that icon by 2px
/// when `rise` (Windows animations on). `launcher` adds the leading search button (the bar's
/// 16px search icon in ink).
pub fn paint_dock(
    p: &Painter<'_>,
    theme: &Theme,
    launcher: bool,
    items: &[ItemView<'_>],
    pinned: usize,
    hover: Option<usize>,
    rise: bool,
) -> Result<()> {
    let pal = &theme.palette;
    let layout = layout_dock(launcher, pinned.min(items.len()), items.len().saturating_sub(pinned));
    let pill = Rect::new(0.0, 0.0, layout.width, DOCK_H);
    p.fill_rounded_rect(pill, DOCK_RADIUS, pal.surface)?;
    for x in &layout.dividers {
        p.draw_line(Point::new(x + 0.5, 12.0), Point::new(x + 0.5, DOCK_H - 12.0), DIVIDER_W, pal.line)?;
    }
    if let Some(slot) = layout.launcher {
        let s = 16.0;
        let icon = Rect::new(slot.x + (ICON - s) / 2.0, slot.y + (ICON - s) / 2.0, s, s);
        p.draw_icon(crate::ui::draw::Icon::Search, icon, pal.ink)?;
    }
    for (i, (item, slot)) in items.iter().zip(&layout.slots).enumerate() {
        let lift = if rise && hover == Some(i) { RISE } else { 0.0 };
        let r = Rect::new(slot.x, slot.y - lift, slot.width, slot.height);
        if item.active {
            let glow = item.glow.unwrap_or(crate::active_window::FALLBACK_GLOW_COLOR);
            let centre = Point::new(r.x + ICON / 2.0, r.y + ICON / 2.0);
            p.draw_radial_glow(pill, DOCK_RADIUS, centre, ICON * 1.1, glow, crate::bar::app_glow_peak(pal))?;
        }
        match item.icon {
            Some(img) => p.draw_image(img, r, 0.0)?,
            None => p.fill_rounded_rect(r.inset(3.0, 3.0), 7.0, pal.line)?,
        }
        let dot = if item.active { pal.accent } else { pal.muted };
        for c in indicator_dots(*slot, item.windows) {
            p.fill_circle(c, DOT / 2.0, dot)?;
        }
    }
    p.stroke_rounded_rect(pill, DOCK_RADIUS, spacing::BORDER_WIDTH, pal.line)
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
        let generic = matches!(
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
        );
        if !generic {
            keys.push(format!("exe_name:{name}"));
        }
        if !generic || aumid.is_none() {
            keys.push(format!("exe_path:{path}"));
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

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MatchStrength {
    ExeName,
    ExePath,
    Aumid,
}

fn match_strength(key: &str) -> MatchStrength {
    if key.starts_with("aumid:") {
        MatchStrength::Aumid
    } else if key.starts_with("exe_path:") {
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

/// Launcher entries to pin: the configured names in order (unknown names skipped, duplicates
/// once), or without a list the most launched apps, topped up with [`STARTER_PINS`] (one per
/// category, `browser` first among browsers) while fewer than four.
pub fn pinned_entries(index: &[Arc<Entry>], pinned: Option<&[String]>, history: &History, browser: Option<&str>) -> Vec<Arc<Entry>> {
    match pinned {
        Some(names) => {
            let mut seen = HashSet::new();
            names
                .iter()
                .filter_map(|n| index.iter().find(|e| same_name(&e.name, n)))
                .filter(|e| seen.insert(e.id.clone()))
                .take(MAX_DOCK_PINNED)
                .cloned()
                .collect()
        }
        None => {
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
    }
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

/// Keeps the running apps of `prev` in their slots (dropping closed ones), appends newly seen
/// apps on the right, and orders each app's windows first-seen. `fresh` comes in Z-order, which
/// changes on every focus change, so without this the dock would shuffle.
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

/// The pinned list after pinning or unpinning `name`.
pub fn edit_pins(mut base: Vec<String>, name: &str, pin: bool) -> Vec<String> {
    base.retain(|n| !same_name(n, name));
    if pin {
        base.push(name.to_string());
        base.truncate(MAX_DOCK_PINNED);
    }
    base
}

/// Taskbar rule: visible, not cloaked, titled, and either `WS_EX_APPWINDOW` or an unowned,
/// activatable non-tool window.
pub fn is_taskbar_window(visible: bool, cloaked: bool, owned: bool, ex_style: u32, has_title: bool) -> bool {
    if !visible || cloaked || !has_title {
        return false;
    }
    if ex_style & WS_EX_APPWINDOW.0 != 0 {
        return true;
    }
    !owned && ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0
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
    Nothing,
}

/// Windows taskbar left click. `windows` in dock order; `fg` / `fg_root` the foreground window
/// and its root owner (pass 0 when there is none or it is minimised); `recent` the app's window
/// highest in Z-order. Not running: launch (pinned). In the background or minimised: focus its
/// most recent window. In front with one window: minimise. In front with more: the next one.
pub fn click_action(windows: &[isize], fg: isize, fg_root: isize, recent: Option<isize>, launchable: bool) -> ClickAction {
    let front = if fg == 0 { None } else { windows.iter().position(|&h| h == fg || h == fg_root) };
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuRow {
    Item(String, MenuCmd),
    Separator,
}

/// Right-click menu rows: open window titles, New window (Open when not running), Pin/Unpin,
/// Close window (`target`: the app's active window, else its most recent) and Close all windows.
pub fn menu_rows(windows: &[(isize, String)], target: Option<isize>, pinned: bool, launchable: bool) -> Vec<MenuRow> {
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
    }
    rows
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
    /// (entry id, px) -> icon at the dock's size.
    icons: HashMap<(String, u32), Option<Arc<ImageData>>>,
    /// Last running list, in dock order ([`stable_running`]).
    running: Vec<Running>,
}

fn worker_main(rx: Receiver<()>) {
    let _com = ComGuard::init();
    let mut st = WorkerState {
        resolver: crate::active_window::AppResolver::new(),
        index: None,
        keys: HashMap::new(),
        icons: HashMap::new(),
        running: Vec::new(),
    };
    while rx.recv().is_ok() {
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
    let browser = if pinned_cfg.is_none() { default_browser() } else { None };
    let pinned = launcher::with_history(|h| pinned_entries(entries, pinned_cfg.as_deref(), h, browser));

    let same_index = match (&st.index, &index) {
        (Some(old), Some(new)) => Arc::ptr_eq(old, new),
        (None, None) => true,
        _ => false,
    };
    if !same_index {
        st.keys = entries.iter().map(|e| (e.id.clone(), entry_keys(&e.target))).collect();
        st.index = index.clone();
    }
    let mut index_by_key = HashMap::new();
    for e in entries {
        if let Some(keys) = st.keys.get(&e.id) {
            for key in &keys.0 {
                index_by_key.entry(key.clone()).or_insert_with(|| e.clone());
            }
        }
    }

    let fresh = enumerate_running(&mut st.resolver, px);
    st.running = stable_running(&st.running, fresh);
    let running = st.running.clone();
    let wic = st.resolver.wic().cloned();
    let pinned: Vec<PinnedItem> = pinned
        .into_iter()
        .map(|e| {
            let key = st.keys.get(&e.id).cloned().unwrap_or_default();
            let icon = st
                .icons
                .entry((e.id.clone(), px))
                .or_insert_with(|| {
                    wic.as_ref()
                        .and_then(|w| crate::active_window::extract_shell_item_icon(&e.target.parsing_name(), px, w))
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
        it.glow = it.icon.as_deref().map(crate::active_window::extract_dominant_color);
    }
    (items, pinned)
}

fn entry_keys(target: &Target) -> IdentityKeys {
    match target {
        Target::Store(aumid) => IdentityKeys::new(Some(aumid), None),
        Target::Shortcut(path) => {
            let identity = launcher::shortcut_identity(path).unwrap_or_default();
            IdentityKeys::new(identity.aumid.as_deref(), identity.executable.as_deref())
        }
    }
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
        let owned = unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|o| !o.0.is_null());
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        // GetWindowTextW reads another process's caption without sending it a message.
        let mut title = [0u16; 2];
        let has_title = unsafe { GetWindowTextW(hwnd, &mut title) } > 0;
        if !is_taskbar_window(visible, is_cloaked, owned, ex, has_title) {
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
    active: Option<usize>,
    hover: Option<usize>,
    /// The leading App Launcher button (`[dock] show_launcher_button`).
    launcher: bool,
    /// Slide target: on screen.
    shown: bool,
    /// Slide offset at the start of the running transition (0 = in place, 1 = hidden).
    from: f32,
    static_pulse: bool,
}

impl Model {
    fn layout(&self) -> DockLayout {
        layout_dock(self.launcher, self.pinned, self.items.len() - self.pinned)
    }

    fn size(&self) -> Size {
        Size::new(self.layout().width.max(1.0), DOCK_H + EDGE_GAP)
    }
}

fn slide_offset(from: f32, shown: bool, progress: f32) -> f32 {
    let to = if shown { 0.0 } else { 1.0 };
    from + (to - from) * progress
}

struct DockHandler {
    model: Rc<RefCell<Model>>,
}

impl WindowHandler for DockHandler {
    fn paint(&mut self, p: &mut Painter<'_>, hits: &mut HitMap, ctx: &mut WindowCtx<'_>) -> Result<()> {
        let m = self.model.borrow();
        let progress = ctx.animations.eased_progress(SLIDE_ANIM, Instant::now());
        let offset = slide_offset(m.from, m.shown, progress);
        if !m.shown && progress >= 1.0 {
            post(hide_window_if_hidden);
            return Ok(());
        }
        let dy = offset * (DOCK_H + EDGE_GAP);
        let views: Vec<ItemView<'_>> = m
            .items
            .iter()
            .enumerate()
            .map(|(i, it)| ItemView {
                icon: it.icon.as_deref(),
                windows: it.windows.len(),
                active: m.active == Some(i),
                glow: it.glow,
            })
            .collect();
        let rise = ctx.animations.animations_enabled();
        let pulse = ctx.animations.eased_progress(PULSE_ANIM, Instant::now());
        p.with_offset_scale(Point::new(0.0, dy), 1.0, |p| {
            paint_dock(p, &m.theme, m.launcher, &views, m.pinned, m.hover, rise)?;
            if m.static_pulse || pulse < 1.0 {
                let layout = m.layout();
                let progress = if m.static_pulse { 0.4 } else { pulse };
                let color = crate::ui::tokens::with_alpha(m.theme.palette.accent, (1.0 - progress) * 0.75);
                if let Some(index) = m.active {
                    for center in indicator_dots(layout.slots[index], m.items[index].windows.len()) {
                        p.stroke_circle(center, DOT / 2.0 + 0.5 + progress, 1.0, color)?;
                    }
                } else {
                    let pill = Rect::new(0.0, 0.0, layout.width, DOCK_H).inset(0.5, 0.5);
                    p.stroke_rounded_rect(pill, DOCK_RADIUS, 1.0, color)?;
                }
            }
            Ok(())
        })?;
        if m.shown && progress >= 1.0 {
            let layout = m.layout();
            hits.push_rounded(HIT_PILL, Rect::new(0.0, 0.0, layout.width, DOCK_H), DOCK_RADIUS, CursorKind::Arrow);
            if let Some(slot) = layout.launcher {
                hits.push_rect(HIT_LAUNCHER, slot_hit_rect(slot), CursorKind::Hand);
            }
            for (i, slot) in layout.slots.iter().enumerate() {
                hits.push_rect(HIT_ITEM_BASE + i as u32, slot_hit_rect(*slot), CursorKind::Hand);
            }
        }
        Ok(())
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        let item = |id: u32| id.checked_sub(HIT_ITEM_BASE).map(|i| i as usize);
        match event {
            PointerEvent::HoverEnter { id, .. } | PointerEvent::HoverMove { id, .. } => {
                if matches!(event, PointerEvent::HoverEnter { .. }) {
                    post(note_pointer_entered);
                }
                let idx = item(id);
                let changed = {
                    let mut m = self.model.borrow_mut();
                    let changed = m.hover != idx;
                    m.hover = idx;
                    changed
                };
                if changed {
                    ctx.request_redraw();
                    post(move || show_tooltip(idx));
                }
            }
            PointerEvent::HoverLeave { .. } => {
                self.model.borrow_mut().hover = None;
                ctx.request_redraw();
                post(|| { show_tooltip(None); reevaluate_manual_reveal(); });
            }
            PointerEvent::Click { id: HIT_LAUNCHER, .. } => launcher::request_open(),
            PointerEvent::Click { id, .. } => {
                if let Some(key) = item(id).and_then(|i| self.model.borrow().items.get(i).map(|it| it.key.clone())) {
                    post(move || activate(&key));
                }
            }
            _ => {}
        }
    }

    // Resolved from the click point, not `hover`: a worker refresh (`set_items`) clears hover,
    // and a right-click without a mouse move after it used to do nothing.
    fn on_context_menu(&mut self, screen_pt: POINT, ctx: &mut WindowCtx<'_>) {
        let mut pt = screen_pt;
        if !unsafe { ScreenToClient(ctx.hwnd, &mut pt) }.as_bool() {
            return;
        }
        let dip = Point::new(ctx.dpi.px_to_dip(pt.x), ctx.dpi.px_to_dip(pt.y));
        let m = self.model.borrow();
        let layout = m.layout();
        if launcher_at(&layout, dip) {
            // The launcher button gets the bar's menu (Edit widgets, Settings, Quit Margin).
            post(move || {
                if let Some(host) = DOCK.with(|d| d.borrow().as_ref().map(|d| d.host)) {
                    crate::edit_mode::show_bar_menu(host, screen_pt);
                }
            });
            return;
        }
        if let Some(key) = slot_at(&layout, dip).and_then(|i| m.items.get(i)).map(|it| it.key.clone()) {
            post(move || show_menu(key, screen_pt));
        }
    }

    fn on_middle_click(&mut self, hit: u32, _ctx: &mut WindowCtx<'_>) {
        let key = hit
            .checked_sub(HIT_ITEM_BASE)
            .and_then(|i| self.model.borrow().items.get(i as usize).map(|it| it.key.clone()));
        if let Some(key) = key {
            post(move || new_window(&key));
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

struct Dock {
    window: LayeredWindow,
    model: Rc<RefCell<Model>>,
    host: HWND,
    cfg: DockConfig,
    hotkey_window: HWND,
    hotkey: Option<(i32, (u32, u32))>,
    escape_requested: bool,
    escape_registered: bool,
    placement: Option<Placement>,
    autohide: AutoHide,
    visible: bool,
    poll_ms: Option<u32>,
    /// Location-change and show hooks on the taskbar's process (Explorer) and that process id.
    taskbar_hooks: Vec<HWINEVENTHOOK>,
    taskbar_pid: u32,
}

impl Dock {
    fn rebind_hotkey(&mut self) {
        if self.hotkey_window.is_invalid() {
            return;
        }
        let spec = &self.cfg.hotkey;
        let keys = match config::parse_hotkey(spec) {
            Ok(keys) => keys,
            Err(err) => {
                logger::warn(format!("dock: {err}"));
                return;
            }
        };
        if self.hotkey.is_some_and(|(_, bound)| bound == keys) {
            return;
        }
        // Reserve the new shortcut first. A conflicting shortcut leaves the last good binding usable.
        let id = if self.hotkey.is_some_and(|(id, _)| id == DOCK_KEY_IDS[0]) {
            DOCK_KEY_IDS[1]
        } else {
            DOCK_KEY_IDS[0]
        };
        let (mods, vk) = keys;
        match unsafe {
            RegisterHotKey(
                self.hotkey_window,
                id,
                HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT,
                vk,
            )
        } {
            Ok(()) => {
                if let Some((old, _)) = self.hotkey.replace((id, keys)) {
                    let _ = unsafe { UnregisterHotKey(self.hotkey_window, old) };
                }
                logger::info(format!("dock: hotkey {spec} registered"));
            }
            Err(err) => logger::warn(format!("dock: hotkey {spec} unavailable: {err}")),
        }
    }

    fn sync_escape(&mut self, wanted: bool) {
        if self.escape_requested == wanted || self.hotkey_window.is_invalid() {
            return;
        }
        self.escape_requested = wanted;
        if wanted {
            match unsafe {
                RegisterHotKey(
                    self.hotkey_window,
                    DOCK_ESCAPE,
                    MOD_NOREPEAT,
                    u32::from(VK_ESCAPE.0),
                )
            } {
                Ok(()) => self.escape_registered = true,
                Err(err) => logger::warn(format!("dock: Esc hotkey unavailable: {err}")),
            }
        } else if std::mem::take(&mut self.escape_registered) {
            let _ = unsafe { UnregisterHotKey(self.hotkey_window, DOCK_ESCAPE) };
        }
    }
}

impl Drop for Dock {
    fn drop(&mut self) {
        self.sync_escape(false);
        unsafe {
            if let Some((id, _)) = self.hotkey.take() {
                let _ = UnregisterHotKey(self.hotkey_window, id);
            }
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
    static DOCK: RefCell<Option<Dock>> = const { RefCell::new(None) };
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static EVAL_PENDING: AtomicBool = AtomicBool::new(false);
static PLACE_PENDING: AtomicBool = AtomicBool::new(false);
static SHELLHOOK_MSG: AtomicU32 = AtomicU32::new(0);
/// The right-click menu is open: the dock stays shown and keeps its active dot.
static MENU_OPEN: AtomicBool = AtomicBool::new(false);
/// Monitor that has the dock (widgets keep their margin from it while editing).
static RESERVED: Mutex<Option<String>> = Mutex::new(None);
const HOST_CLASS: PCWSTR = w!("MarginDockHost");
const POLL_TIMER: usize = 1;
static REGISTER_HOST: Once = Once::new();

/// Logical height kept free at the bottom of `monitor_name`'s work area for the dock.
pub fn reserved_bottom_dip(monitor_name: &str) -> f64 {
    let guard = RESERVED.lock().unwrap_or_else(|p| p.into_inner());
    if guard.as_deref() == Some(monitor_name) {
        (DOCK_H + EDGE_GAP) as f64
    } else {
        0.0
    }
}

/// Main thread, once at startup.
pub fn init(cfg: &DockConfig) {
    if cfg.enabled {
        enable(cfg.clone());
    }
}

fn enable(cfg: DockConfig) {
    if DOCK.with(|d| d.borrow().is_some()) {
        return;
    }
    let Some(gfx) = shared_graphics() else {
        return;
    };
    let theme = Theme::from_config(&config::current_payload().config);
    let model = Rc::new(RefCell::new(Model {
        theme,
        items: Vec::new(),
        pinned: 0,
        active: None,
        hover: None,
        launcher: cfg.show_launcher_button,
        shown: false,
        from: 1.0,
        static_pulse: false,
    }));
    let wcfg = WindowConfig {
        title: "Margin Dock".to_string(),
        mode: WindowMode::Topmost,
        position_px: POINT::default(),
        logical_size: model.borrow().size(),
        dpi: 96,
        visible: false,
    };
    let window = match LayeredWindow::create(gfx, wcfg, DockHandler { model: model.clone() }) {
        Ok(w) => w,
        Err(e) => {
            logger::error(format!("dock: window failed: {e}"));
            return;
        }
    };
    let host = create_host().unwrap_or_default();
    let hide_taskbar = hides_taskbar(&cfg);
    DOCK.with(|d| {
        let mut dock = Dock {
            window,
            model,
            host,
            cfg,
            hotkey_window: crate::app::dispatcher_window(),
            hotkey: None,
            escape_requested: false,
            escape_registered: false,
            placement: None,
            autohide: AutoHide::default(),
            visible: false,
            poll_ms: None,
            taskbar_hooks: Vec::new(),
            taskbar_pid: 0,
        };
        dock.rebind_hotkey();
        *d.borrow_mut() = Some(dock);
    });
    ENABLED.store(true, Ordering::SeqCst);
    start_worker();
    request_refresh();
    set_taskbar_suppressed(hide_taskbar);
    replace();
    logger::info("dock: enabled");
}

fn disable() {
    // Before the hooks go away with the dock.
    set_taskbar_suppressed(false);
    ENABLED.store(false, Ordering::SeqCst);
    *RESERVED.lock().unwrap_or_else(|p| p.into_inner()) = None;
    show_tooltip(None);
    let dock = DOCK.with(|d| d.borrow_mut().take());
    if dock.is_some() {
        logger::info("dock: disabled");
    }
    drop(dock);
}

/// Exit cleanup.
pub fn destroy() {
    disable();
}

/// Hot-reloaded config (main thread).
pub fn apply_config(payload: &ConfigPayload) {
    let cfg = payload.config.dock.clone();
    let running = DOCK.with(|d| d.borrow().is_some());
    match (running, cfg.enabled) {
        (false, true) => return enable(cfg),
        (true, false) => return disable(),
        (false, false) => return,
        (true, true) => {}
    }
    let theme = Theme::from_config(&payload.config);
    let (moved, pins_changed) = DOCK.with(|d| {
        let mut guard = d.borrow_mut();
        let Some(dock) = guard.as_mut() else {
            return (false, false);
        };
        let moved = dock.cfg.monitor != cfg.monitor
            || dock.cfg.visibility != cfg.visibility
            || dock.cfg.hide_windows_taskbar != cfg.hide_windows_taskbar
            || dock.cfg.show_launcher_button != cfg.show_launcher_button;
        let pins_changed = dock.cfg.pinned != cfg.pinned;
        {
            let mut m = dock.model.borrow_mut();
            m.theme = theme;
            m.launcher = cfg.show_launcher_button;
        }
        if dock.cfg.monitor != cfg.monitor || dock.cfg.visibility != cfg.visibility {
            dock.autohide = AutoHide::default();
        }
        dock.cfg = cfg;
        dock.rebind_hotkey();
        dock.window.request_redraw();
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
            evaluate();
        });
    }
}

/// Monitors, DPI or work areas changed.
pub fn on_display_changed() {
    if ENABLED.load(Ordering::Relaxed) && !PLACE_PENDING.swap(true, Ordering::SeqCst) {
        post(|| {
            PLACE_PENDING.store(false, Ordering::SeqCst);
            replace();
        });
    }
}

/// A new launcher index was published (names and icons of pinned apps).
pub fn index_updated() {
    if ENABLED.load(Ordering::Relaxed) {
        request_refresh();
    }
}

fn set_items(items: Vec<DockItem>, pinned: usize) {
    let changed = DOCK.with(|d| {
        let guard = d.borrow();
        let Some(dock) = guard.as_ref() else {
            return false;
        };
        let mut m = dock.model.borrow_mut();
        m.items = items;
        m.pinned = pinned;
        m.hover = None;
        true
    });
    if changed {
        replace();
    }
}

/// Recomputes the monitor and size, moves the window, then re-evaluates visibility.
fn replace() {
    let monitors: Vec<MonitorSlot> = monitor::enumerate_monitors().iter().map(MonitorSlot::from).collect();
    let suppressed = TASKBAR_SUPPRESSED.load(Ordering::SeqCst);
    if suppressed {
        // Catches a taskbar Explorer re-created or showed while the show hook was not there yet.
        hide_taskbars();
    }
    let (taskbars, tray_pid) = taskbar_rects();
    // A hidden taskbar never pops up: the dock keeps its normal 8px above the bottom.
    let taskbars = if suppressed { Vec::new() } else { taskbars };
    DOCK.with(|d| {
        let mut guard = d.borrow_mut();
        let dock = guard.as_mut()?;
        if tray_pid != dock.taskbar_pid {
            // First run or Explorer restarted: follow the taskbar's moves (auto-hide pop-up) and
            // its show events (re-hide while suppressed).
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
        let (count, pinned) = {
            let m = dock.model.borrow();
            (m.items.len(), m.pinned)
        };
        let which = dock.cfg.monitor;
        let mon_w = select_monitor(&monitors, which).map(|i| {
            let m = &monitors[i];
            DpiScale::from_dpi(m.dpi).px_to_dip(m.work.right - m.work.left)
        });
        // Too many apps for the monitor: keep pinned ones first and drop running ones at the end.
        if let Some(w) = mon_w {
            let launcher = dock.model.borrow().launcher;
            let fit = fit_count(w).saturating_sub(launcher as usize);
            let mut m = dock.model.borrow_mut();
            if count > fit {
                m.items.truncate(fit);
                m.pinned = pinned.min(fit);
            }
        }
        let size = dock.model.borrow().size();
        let placement = place(&monitors, which, size.width, &taskbars);
        *RESERVED.lock().unwrap_or_else(|p| p.into_inner()) = placement.as_ref().map(|p| p.monitor_name.clone());
        if let Some(p) = &placement {
            dock.window.sync_bounds_dip(POINT { x: p.window.left, y: p.window.top }, size, p.dpi, true);
        }
        dock.placement = placement;
        Some(())
    });
    if let Some(dpi) = DOCK.with(|d| d.borrow().as_ref().and_then(|d| d.placement.as_ref().map(|p| p.dpi))) {
        let px = (ICON * dpi.max(96) as f32 / 96.0).round() as u32;
        if ICON_PX.swap(px, Ordering::Relaxed) != px {
            request_refresh();
        }
    }
    evaluate();
}

/// The launcher, Edit Widgets and modal menus have first claim on Escape.
pub fn yield_escape() {
    DOCK.with(|d| {
        if let Some(dock) = d.borrow_mut().as_mut() {
            dock.sync_escape(false);
        }
    });
}

fn note_pointer_entered() {
    DOCK.with(|d| {
        if let Some(dock) = d.borrow_mut().as_mut() {
            if let ManualVisibility::Revealed { entered } = &mut dock.autohide.manual {
                *entered = true;
            }
        }
    });
}

fn reevaluate_manual_reveal() {
    if DOCK.with(|d| {
        d.borrow()
            .as_ref()
            .is_some_and(|dock| matches!(dock.autohide.manual, ManualVisibility::Revealed { .. }))
    }) {
        evaluate();
    }
}

fn dismiss_reveal() {
    if DOCK.with(|d| {
        d.borrow_mut()
            .as_mut()
            .is_some_and(|dock| dock.autohide.dismiss_reveal())
    }) {
        evaluate();
    }
}

/// Main dispatcher only. Validate the key data, since a queued event may predate a rebind.
pub fn on_hotkey(id: i32, data: isize) -> bool {
    if id == DOCK_ESCAPE {
        post(|| {
            if DOCK.with(|d| {
                d.borrow()
                    .as_ref()
                    .is_some_and(|dock| dock.escape_registered)
            }) {
                dismiss_reveal();
            }
        });
        return true;
    }
    if !DOCK_KEY_IDS.contains(&id) {
        return false;
    }
    post(move || toggle_from_hotkey(id, ((data as u32) & 0xF, (data as u32) >> 16)));
    true
}

fn toggle_from_hotkey(id: i32, keys: (u32, u32)) {
    let exclusive = launcher::game_running();
    let action = DOCK.with(|d| {
        let mut guard = d.borrow_mut();
        let dock = guard.as_mut()?;
        let placement = dock.placement.as_ref()?;
        let model = dock.model.borrow();
        if dock.hotkey != Some((id, keys)) || (model.items.is_empty() && !model.launcher) {
            return None;
        }
        let fullscreen = crate::appbar::is_monitor_fullscreen(&placement.monitor_name);
        Some(
            dock.autohide
                .toggle(dock.cfg.visibility, model.shown, exclusive, fullscreen),
        )
    });
    match action {
        Some(HotkeyAction::Reevaluate) => evaluate(),
        Some(HotkeyAction::Pulse) => pulse_indicator(),
        _ => {}
    }
}

fn pulse_indicator() {
    DOCK.with(|d| {
        let guard = d.borrow();
        let Some(dock) = guard.as_ref() else { return };
        if dock.window.is_animations_enabled() {
            dock.window
                .start_transition(PULSE_ANIM, PULSE, Instant::now());
        } else if unsafe { SetTimer(dock.host, PULSE_TIMER, PULSE.as_millis() as u32, None) } != 0 {
            dock.model.borrow_mut().static_pulse = true;
        }
        dock.window.request_redraw();
    });
}

fn finish_static_pulse() {
    DOCK.with(|d| {
        if let Some(dock) = d.borrow().as_ref() {
            let _ = unsafe { KillTimer(dock.host, PULSE_TIMER) };
            dock.model.borrow_mut().static_pulse = false;
            dock.window.request_redraw();
        }
    });
}

fn evaluate() {
    let fg = unsafe { GetForegroundWindow() };
    let root = unsafe { GetAncestor(fg, GA_ROOTOWNER) };
    let mut cursor = POINT::default();
    let cursor = unsafe { GetCursorPos(&mut cursor) }.ok().map(|_| cursor);
    let overlap_rect = crate::appbar::foreground_app_rect();
    let action = DOCK.with(|d| {
        let mut guard = d.borrow_mut();
        let dock = guard.as_mut()?;
        let p = dock.placement.clone()?;
        let menu_open = MENU_OPEN.load(Ordering::SeqCst);
        let empty = {
            let mut m = dock.model.borrow_mut();
            let active = active_index(&m.items, fg.0 as isize, root.0 as isize);
            // While the menu is open its owner (the host) is in front; keep the app's dot.
            if !menu_open && m.active != active {
                m.active = active;
                dock.window.request_redraw();
            }
            m.items.is_empty() && !m.launcher
        };
        let sample = Sample {
            mode: dock.cfg.visibility,
            fullscreen: crate::appbar::is_monitor_fullscreen(&p.monitor_name),
            overlapped: overlap_rect.is_some_and(|r| rects_overlap(r, p.pill)),
            cursor: if menu_open { None } else { cursor },
            strip: p.strip,
            hot: p.hot,
            pill: p.pill,
            needs_dwell: p.needs_dwell,
            was_shown: dock.visible,
        };
        let mut decision = dock.autohide.update(&sample, Instant::now());
        if empty {
            decision = Decision { shown: false, poll_ms: None };
        } else if menu_open && !sample.fullscreen {
            decision.shown = true;
        }
        dock.sync_escape(decision.shown
            && matches!(dock.autohide.manual, ManualVisibility::Revealed { .. })
            && !menu_open
            && !crate::edit_mode::is_active()
            && !crate::ui::launcher_panel::is_open());
        if decision.poll_ms != dock.poll_ms {
            unsafe {
                match decision.poll_ms {
                    Some(ms) => {
                        SetTimer(dock.host, POLL_TIMER, ms, None);
                    }
                    None => {
                        let _ = KillTimer(dock.host, POLL_TIMER);
                    }
                }
            }
            dock.poll_ms = decision.poll_ms;
        }
        Some(decision.shown)
    });
    if let Some(shown) = action {
        set_shown(shown);
    }
}

/// Starts the 160ms slide towards `shown` (instant with Windows animations off).
fn set_shown(shown: bool) {
    let hide_tip = DOCK.with(|d| {
        let mut guard = d.borrow_mut();
        let dock = guard.as_mut()?;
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
            }
        }
        if shown && !dock.visible {
            dock.visible = true;
            dock.window.set_visible(true);
        }
        dock.window.cancel_hover();
        dock.window.start_transition(SLIDE_ANIM, SLIDE, Instant::now());
        dock.window.request_redraw();
        Some(!shown)
    });
    if hide_tip == Some(true) {
        show_tooltip(None);
    }
}

/// The slide-out finished: hide the window so it has no hit area at all.
fn hide_window_if_hidden() {
    DOCK.with(|d| {
        let mut guard = d.borrow_mut();
        let Some(dock) = guard.as_mut() else {
            return;
        };
        let hidden = !dock.model.borrow().shown;
        if hidden && dock.visible && dock.window.eased_progress(SLIDE_ANIM, Instant::now()) >= 1.0 {
            dock.visible = false;
            dock.window.set_visible(false);
        }
    });
}

fn show_tooltip(idx: Option<usize>) {
    let target = DOCK.with(|d| {
        let guard = d.borrow();
        let dock = guard.as_ref()?;
        let p = dock.placement.as_ref()?;
        let m = dock.model.borrow();
        let i = idx.filter(|_| m.shown)?;
        let name = m.items.get(i)?.name.clone();
        let slot = *m.layout().slots.get(i)?;
        let s = DpiScale::from_dpi(p.dpi);
        let to_px = |v: f32| (v * s.factor()).round() as i32;
        let rect = RECT {
            left: p.pill.left + to_px(slot.x),
            top: p.pill.top + to_px(slot.y - RISE),
            right: p.pill.left + to_px(slot.right()),
            bottom: p.pill.top + to_px(slot.bottom()),
        };
        let bounds = monitor::enumerate_monitors().into_iter().find(|m| m.name == p.monitor_name)?.bounds;
        Some((dock.window.hwnd().0 as isize, rect, bounds, s, m.theme, name))
    });
    let owner = DOCK.with(|d| d.borrow().as_ref().map_or(0, |d| d.window.hwnd().0 as isize));
    match target {
        Some((owner, rect, bounds, s, theme, name)) => {
            crate::bar::show_tooltip_on_main_thread(owner, rect, BarEdge::Bottom, bounds, s, theme, &name)
        }
        None if owner != 0 => crate::bar::hide_tooltip_for_bar(owner),
        None => {}
    }
}

fn item_by_key(key: &str) -> Option<(DockItem, bool)> {
    DOCK.with(|d| {
        let guard = d.borrow();
        let m = guard.as_ref()?.model.borrow();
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

/// Brings `h` to the front from the never-activating dock: restore if minimised, then attach
/// to the foreground thread's input for the call so the foreground lock lets it through.
fn focus_window(h: isize) -> bool {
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
        let ok = SetForegroundWindow(hwnd).as_bool();
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        ok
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
fn activate(key: &str) {
    let Some((item, _)) = item_by_key(key) else {
        return;
    };
    dismiss_reveal();
    let (fg, root) = foreground_pair();
    match click_action(&item.windows, fg, root, most_recent(&item.windows), item.entry.is_some()) {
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
fn new_window(key: &str) {
    dismiss_reveal();
    if let Some(entry) = item_by_key(key).and_then(|(item, _)| item.entry) {
        launch_entry(entry);
    }
}

/// Pins or unpins the app `key` (writes `[dock] pinned`).
fn set_pin(key: &str, pin: bool) {
    let info = DOCK.with(|d| {
        let guard = d.borrow();
        let dock = guard.as_ref()?;
        let m = dock.model.borrow();
        let item = m.items.iter().find(|it| it.key == key)?;
        let current: Vec<String> = match &dock.cfg.pinned {
            Some(list) => list.clone(),
            None => m.items[..m.pinned].iter().map(|it| it.name.clone()).collect(),
        };
        Some((item.entry.clone(), current))
    });
    let Some((entry, current)) = info else {
        return;
    };
    let Some(entry) = entry else {
        logger::info("dock: this app is not in the App Launcher index, so it cannot be pinned");
        return;
    };
    let list = edit_pins(current, &entry.name, pin);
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

/// Paint state of the open menu (main thread; read by the host's owner-draw messages).
struct MenuPaint {
    rows: Vec<MenuRow>,
    dpi: u32,
    theme: Theme,
}

thread_local! {
    static MENU_PAINT: RefCell<Option<MenuPaint>> = const { RefCell::new(None) };
}

const MENU_ROW_H: f32 = 28.0;
const MENU_SEP_H: f32 = 9.0;
const MENU_PAD_X: f32 = 11.0;
const MENU_MIN_W: f32 = 168.0;
const MENU_MAX_W: f32 = 320.0;

/// Right-click: the app's menu, run modally here with no `RefCell` borrow held; the result is
/// applied to the app by key, so items changing while it is open are harmless.
fn show_menu(key: String, pt: POINT) {
    let Some((item, pinned)) = item_by_key(&key) else {
        return;
    };
    let Some((host, dpi, theme)) =
        DOCK.with(|d| d.borrow().as_ref().map(|d| (d.host, d.placement.as_ref().map_or(96, |p| p.dpi), d.model.borrow().theme)))
    else {
        return;
    };
    if host.0.is_null() {
        return;
    }
    let prev_fg = unsafe { GetForegroundWindow() };
    let (fg, root) = foreground_pair();
    let front = item.windows.iter().copied().find(|&h| fg != 0 && (h == fg || h == root));
    let target = front.or_else(|| most_recent(&item.windows));
    let titles: Vec<(isize, String)> = item.windows.iter().map(|&h| (h, window_title(h))).collect();
    let rows = menu_rows(&titles, target, pinned, item.entry.is_some());
    if rows.is_empty() {
        return;
    }
    MENU_OPEN.store(true, Ordering::SeqCst);
    yield_escape();
    show_tooltip(None);
    let picked = run_menu(host, dpi, theme, &rows, pt);
    MENU_OPEN.store(false, Ordering::SeqCst);
    let cmd = picked.and_then(|i| match rows.get(i) {
        Some(MenuRow::Item(_, c)) => Some(c.clone()),
        _ => None,
    });
    // The host took the foreground for the menu; unless the pick brings a window up anyway
    // (or an outside click already moved focus), give it back to the app that had it.
    let brings_window = matches!(cmd, Some(MenuCmd::Focus(_) | MenuCmd::NewWindow));
    if !brings_window && unsafe { GetForegroundWindow() } == host && !prev_fg.0.is_null() {
        focus_window(prev_fg.0 as isize);
    }
    match cmd {
        Some(MenuCmd::Focus(h)) => {
            dismiss_reveal();
            if !focus_window(h) {
                request_refresh();
            }
        }
        // Single-instance apps (most Store apps, Spotify, Teams...) only bring their window up.
        Some(MenuCmd::NewWindow) => new_window(&key),
        Some(MenuCmd::Pin) => set_pin(&key, true),
        Some(MenuCmd::Unpin) => set_pin(&key, false),
        Some(MenuCmd::Close(h)) => close_window(h),
        Some(MenuCmd::CloseAll) => item.windows.iter().for_each(|&h| close_window(h)),
        None => {}
    }
    evaluate();
}

fn close_window(h: isize) {
    let hwnd = HWND(h as *mut c_void);
    unsafe {
        if IsWindow(hwnd).as_bool() {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Owner-drawn popup menu in Ink above `pt`; returns the picked row index. Windows supplies the
/// modal loop, keyboard (arrows, Enter, Esc) and outside-click dismissal.
fn run_menu(host: HWND, dpi: u32, theme: Theme, rows: &[MenuRow], pt: POINT) -> Option<usize> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let brush = CreateSolidBrush(colorref(theme.palette.solid));
        let info = MENUINFO {
            cbSize: std::mem::size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: brush,
            ..Default::default()
        };
        let _ = SetMenuInfo(menu, &info);
        for (i, row) in rows.iter().enumerate() {
            let flags = match row {
                MenuRow::Item(..) => MF_OWNERDRAW,
                MenuRow::Separator => MF_OWNERDRAW | MF_SEPARATOR,
            };
            // Owner-drawn: the "string" is the item data, here the row index.
            let _ = AppendMenuW(menu, flags, i + 1, PCWSTR(i as *const u16));
        }
        MENU_PAINT.with(|m| *m.borrow_mut() = Some(MenuPaint { rows: rows.to_vec(), dpi, theme }));
        // Without the foreground the menu would not close on an outside click.
        let _ = SetForegroundWindow(host);
        let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN).0, pt.x, pt.y, host, None);
        let _ = PostMessageW(host, WM_NULL, WPARAM(0), LPARAM(0));
        MENU_PAINT.with(|m| *m.borrow_mut() = None);
        let _ = DestroyMenu(menu);
        let _ = DeleteObject(brush);
        (cmd.0 as usize).checked_sub(1)
    }
}

/// `MEASUREITEMSTRUCT`.
#[repr(C)]
struct MeasureItem {
    ctl_type: u32,
    ctl_id: u32,
    item_id: u32,
    item_width: u32,
    item_height: u32,
    item_data: usize,
}

const ODT_MENU: u32 = 1;

fn measure_menu_item(mi: &mut MeasureItem) {
    MENU_PAINT.with(|m| {
        let guard = m.borrow();
        let Some(st) = guard.as_ref() else {
            return;
        };
        let s = DpiScale::from_dpi(st.dpi);
        let (w, h) = match st.rows.get(mi.item_data) {
            Some(MenuRow::Item(label, _)) => {
                let tw = shared_graphics()
                    .and_then(|g| g.fonts.measure(label, st.theme.text.bar_module, TextOptions::single_line(), MENU_MAX_W, 32.0).ok())
                    .map_or(MENU_MIN_W, |(w, _)| w.ceil() + MENU_PAD_X * 2.0);
                (tw.clamp(MENU_MIN_W, MENU_MAX_W), MENU_ROW_H)
            }
            _ => (MENU_MIN_W, MENU_SEP_H),
        };
        // Windows adds room for a check mark to owner-drawn items; leave it out of the width.
        mi.item_width = s.dip_to_px(w).max(1) as u32;
        mi.item_height = s.dip_to_px(h).max(1) as u32;
    });
}

fn draw_menu_item(di: &crate::settings::DrawItem) {
    const ODS_SELECTED: u32 = 0x0001;
    let Some(gfx) = shared_graphics() else {
        return;
    };
    MENU_PAINT.with(|m| {
        let guard = m.borrow();
        let Some(st) = guard.as_ref() else {
            return;
        };
        let pal = &st.theme.palette;
        let (w, h) = (di.rc_item.right - di.rc_item.left, di.rc_item.bottom - di.rc_item.top);
        let s = DpiScale::from_dpi(st.dpi);
        let (wd, hd) = (s.px_to_dip(w), s.px_to_dip(h));
        let Ok(mut surf) = DibSurface::new_px(gfx, w.max(1), h.max(1), st.dpi) else {
            return;
        };
        let row = st.rows.get(di.item_data).cloned();
        let selected = di.item_state & ODS_SELECTED != 0;
        let ok = surf.render(pal.solid, |p| match &row {
            Some(MenuRow::Item(label, _)) => {
                if selected {
                    p.fill_rounded_rect(Rect::new(4.0, 1.0, wd - 8.0, hd - 2.0), 8.0, pal.line)?;
                }
                let opts = TextOptions { valign: VertAlign::Center, ellipsis: true, ..TextOptions::single_line() };
                p.draw_text(label, Rect::new(MENU_PAD_X, 0.0, wd - MENU_PAD_X * 2.0, hd), st.theme.text.bar_module, pal.ink, opts)
            }
            _ => p.draw_line(Point::new(MENU_PAD_X, (hd / 2.0).floor() + 0.5), Point::new(wd - MENU_PAD_X, (hd / 2.0).floor() + 0.5), 1.0, pal.line),
        });
        if ok.is_ok() {
            let _ = surf.blit_to(di.hdc, di.rc_item.left, di.rc_item.top);
        }
    });
}

fn create_host() -> Option<HWND> {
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
        // A hidden top-level tool window: shell hook messages and the cursor check timer.
        let host = CreateWindowExW(WS_EX_TOOLWINDOW, HOST_CLASS, w!("Margin Dock host"), WS_POPUP, 0, 0, 0, 0, None, None, hinst, None)
            .map_err(|e| logger::warn(format!("dock: host window failed: {e}")))
            .ok()?;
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
        if !TASKBAR_SUPPRESSED.load(Ordering::SeqCst) {
            crate::guard::set_taskbar_hidden(true);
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

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let shell = SHELLHOOK_MSG.load(Ordering::Relaxed);
    if shell != 0 && msg == shell {
        match wparam.0 & 0x7FFF {
            HSHELL_WINDOWCREATED | HSHELL_WINDOWDESTROYED | HSHELL_WINDOWREPLACED => request_refresh(),
            _ => {}
        }
        return LRESULT(0);
    }
    if msg == WM_TIMER && wparam.0 == POLL_TIMER {
        post(evaluate);
        return LRESULT(0);
    }
    if msg == WM_TIMER && wparam.0 == PULSE_TIMER {
        post(finish_static_pulse);
        return LRESULT(0);
    }
    if msg == WM_MEASUREITEM {
        if let Some(mi) = (lparam.0 as *mut MeasureItem).as_mut().filter(|mi| mi.ctl_type == ODT_MENU) {
            measure_menu_item(mi);
            return LRESULT(1);
        }
    }
    if msg == WM_DRAWITEM {
        if let Some(di) = (lparam.0 as *const crate::settings::DrawItem).as_ref().filter(|di| di.ctl_type == ODT_MENU) {
            draw_menu_item(di);
            return LRESULT(1);
        }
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
    fn monitor_selection_primary_and_bottom_most() {
        let m = stacked();
        assert_eq!(select_monitor(&m, DockMonitor::Primary), Some(0));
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
        Sample { mode, fullscreen: false, overlapped: false, cursor: None, strip: p.strip, hot: p.hot, pill: p.pill, needs_dwell: p.needs_dwell, was_shown: false }
    }

    #[test]
    fn manual_reveal_holds_until_pointer_leaves_the_pill_or_is_dismissed() {
        let placement = place(&stacked(), DockMonitor::Primary, 320.0, &[]).unwrap();
        let now = Instant::now();
        for mode in [DockVisibility::SmartHide, DockVisibility::AutoHide] {
            let mut state = AutoHide::default();
            let mut s = sample(mode, &placement);
            s.overlapped = true;
            assert!(!state.update(&s, now).shown);
            assert_eq!(
                state.toggle(mode, false, false, false),
                HotkeyAction::Reevaluate
            );
            s.cursor = Some(POINT {
                x: s.pill.left - 1,
                y: s.pill.top,
            });
            assert!(
                state.update(&s, now).shown,
                "outside before the first entry"
            );
            s.cursor = Some(POINT {
                x: s.pill.left + 4,
                y: s.pill.top + 4,
            });
            assert!(state.update(&s, now).shown);
            s.cursor = Some(POINT {
                x: s.pill.right + 1,
                y: s.pill.top,
            });
            assert!(!state.update(&s, now).shown);
            assert_eq!(
                state.toggle(mode, false, false, false),
                HotkeyAction::Reevaluate
            );
            assert!(state.dismiss_reveal(), "click or Esc");
            assert!(!state.update(&s, now).shown);
        }
    }

    #[test]
    fn toggle_hides_an_already_visible_dock_and_otherwise_gives_always_show_feedback() {
        let placement = place(&stacked(), DockMonitor::Primary, 320.0, &[]).unwrap();
        let now = Instant::now();
        let mut state = AutoHide::default();
        let mut s = sample(DockVisibility::SmartHide, &placement);
        assert!(state.update(&s, now).shown);
        assert_eq!(
            state.toggle(s.mode, true, false, false),
            HotkeyAction::Reevaluate
        );
        assert!(
            !state.update(&s, now).shown,
            "keyboard hiding persists even on an uncovered desktop"
        );
        s.cursor = Some(POINT {
            x: s.strip.left + 1,
            y: s.strip.top + 1,
        });
        state.update(&s, now);
        s.cursor = Some(POINT {
            x: s.strip.left - 1,
            y: s.strip.top,
        });
        state.update(&s, now);
        s.cursor = Some(POINT {
            x: s.strip.left + 1,
            y: s.strip.top + 1,
        });
        assert!(
            state.update(&s, now + DWELL).shown,
            "fresh edge entry restores automatic behavior"
        );
        assert_eq!(
            state.toggle(s.mode, true, false, false),
            HotkeyAction::Reevaluate
        );
        assert!(
            !state.update(&s, now).shown,
            "the cursor already in the strip cannot reopen the Dock"
        );
        assert_eq!(
            state.toggle(s.mode, false, false, false),
            HotkeyAction::Reevaluate
        );
        assert!(
            state.update(&s, now).shown,
            "the shortcut immediately reveals it again"
        );
        assert_eq!(
            state.toggle(s.mode, true, false, false),
            HotkeyAction::Reevaluate
        );
        assert!(!state.update(&s, now).shown);
        assert_eq!(
            state.toggle(DockVisibility::AlwaysShow, true, false, false),
            HotkeyAction::Pulse
        );
    }

    #[test]
    fn fullscreen_guards_prevent_keyboard_reveal_and_clear_existing_holds() {
        let placement = place(&stacked(), DockMonitor::Primary, 320.0, &[]).unwrap();
        let now = Instant::now();
        let mut state = AutoHide::default();
        let mut s = sample(DockVisibility::AutoHide, &placement);
        for (exclusive, fullscreen) in [(true, false), (false, true)] {
            assert_eq!(
                state.toggle(s.mode, false, exclusive, fullscreen),
                HotkeyAction::Ignore
            );
            assert_eq!(
                state.toggle(DockVisibility::AlwaysShow, true, exclusive, fullscreen),
                HotkeyAction::Ignore
            );
            assert!(!state.update(&s, now).shown);
        }
        state.toggle(s.mode, false, false, false);
        assert!(state.update(&s, now).shown);
        s.fullscreen = true;
        assert_eq!(
            state.update(&s, now),
            Decision {
                shown: false,
                poll_ms: None
            }
        );
        s.fullscreen = false;
        assert!(
            !state.update(&s, now).shown,
            "a manual reveal does not survive fullscreen"
        );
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
        assert_eq!(a.update(&s, t), Decision { shown: false, poll_ms: None }, "fullscreen: no cursor timer");

        let mut s = sample(DockVisibility::AutoHide, &p);
        assert_eq!(a.update(&s, t), Decision { shown: false, poll_ms: Some(POLL_MS) });
        s.fullscreen = true;
        s.cursor = Some(POINT { x: 900, y: 1079 });
        assert!(!a.update(&s, t).shown, "the edge does nothing over a fullscreen app");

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
        let mut s = sample(DockVisibility::AutoHide, &p);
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
        assert_eq!(fit_count(1920.0), 24);
        assert_eq!(fit_count(400.0), 9);
        assert!(layout_dock(false, fit_count(400.0) - 1, 1).width <= 400.0 - 2.0 * SIDE_MARGIN_DIP + 0.01);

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
        assert!(pinned_entries(&index, None, &h, None).is_empty(), "no history: nothing pinned");
        for _ in 0..3 {
            h.record(&index[2].id, 10).unwrap();
        }
        h.record(&index[0].id, 20).unwrap();
        assert_eq!(names(pinned_entries(&index, None, &h, None)), ["Gamma", "Alpha"]);
        let cfg = vec!["tieng viet".to_string(), "BETA".to_string(), "Missing".to_string(), "beta".to_string()];
        assert_eq!(names(pinned_entries(&index, Some(&cfg), &h, None)), ["Tiếng Việt", "Beta"]);
        assert!(pinned_entries(&index, Some(&[]), &h, None).is_empty(), "an empty list pins nothing");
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
            names(pinned_entries(&index, None, &h, None)),
            ["File Explorer", "Google Chrome", "Terminal", "Visual Studio Code"],
            "no history: one per category"
        );
        assert_eq!(names(pinned_entries(&index, None, &h, Some("Brave")))[1], "Brave", "the default browser first");
        // History first; a launched browser fills the browser category; no duplicates.
        h.record(&index[1].id, 10).unwrap();
        h.record(&index[4].id, 20).unwrap();
        h.record(&index[2].id, 30).unwrap();
        assert_eq!(
            names(pinned_entries(&index, None, &h, Some("Brave"))),
            ["File Explorer", "Microsoft Edge", "Discord", "Terminal", "Visual Studio Code"]
        );
        // Four or more launched apps: history only.
        h.record(&index[5].id, 40).unwrap();
        assert_eq!(pinned_entries(&index, None, &h, None).len(), 4);
        // An explicit list is used as is.
        assert!(pinned_entries(&index, Some(&[]), &h, None).is_empty());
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
        assert_eq!(click_action(&[], 0, 0, None, true), Launch, "pinned, not running");
        assert_eq!(click_action(&[], 0, 0, None, false), Nothing);
        assert_eq!(click_action(&[3, 4], 9, 9, Some(4), true), Focus(4), "background: its most recent window");
        assert_eq!(click_action(&[3, 4], 0, 0, None, true), Focus(3), "minimised (fg passed as 0)");
        assert_eq!(click_action(&[3, 4], 9, 9, Some(77), true), Focus(3), "a stale recent window is ignored");
        assert_eq!(click_action(&[3], 3, 3, Some(3), true), Minimize(3), "in front with one window");
        assert_eq!(click_action(&[3], 55, 3, Some(3), true), Minimize(3), "its dialog in front counts");
        assert_eq!(click_action(&[3, 4, 5], 4, 4, Some(4), true), Focus(5), "in front with more: the next");
        assert_eq!(click_action(&[3, 4, 5], 5, 5, Some(5), true), Focus(3), "and around");
    }

    #[test]
    fn menu_rows_list_windows_then_actions() {
        let item = |r: &MenuRow| match r {
            MenuRow::Item(l, c) => (l.clone(), Some(c.clone())),
            MenuRow::Separator => ("-".to_string(), None),
        };
        let labels = |rows: Vec<MenuRow>| rows.iter().map(|r| item(r).0).collect::<Vec<_>>();
        let two = vec![(3, "Doc A".to_string()), (4, "Doc B".to_string())];
        let rows = menu_rows(&two, Some(4), true, true);
        assert_eq!(labels(rows.clone()), ["Doc A", "Doc B", "-", "New window", "Unpin from Dock", "-", "Close window", "Close all windows"]);
        assert_eq!(item(&rows[0]).1, Some(MenuCmd::Focus(3)));
        assert_eq!(item(&rows[6]).1, Some(MenuCmd::Close(4)), "closes the active window");
        let one = vec![(7, "Only".to_string())];
        let rows = menu_rows(&one, None, false, true);
        assert_eq!(labels(rows.clone()), ["Only", "-", "New window", "Pin to Dock", "-", "Close window"]);
        assert_eq!(item(&rows[5]).1, Some(MenuCmd::Close(7)));
        assert_eq!(labels(menu_rows(&[], None, true, true)), ["Open", "Unpin from Dock"], "pinned, not running");
        assert_eq!(labels(menu_rows(&one, None, false, false)), ["Only", "-", "Close window"], "unknown to the launcher: no pin");
    }

    #[test]
    fn indicators_and_slot_lookup() {
        let l = layout_dock(false, 1, 1);
        let s = l.slots[0];
        assert!(indicator_dots(s, 0).is_empty(), "not running: no dot");
        let one = indicator_dots(s, 1);
        assert_eq!(one, [Point::new(s.x + 16.0, s.bottom() + 4.0 + 2.0)], "4px dot 4px below the icon, centred");
        let three = indicator_dots(s, 7);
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
        assert!(is_taskbar_window(true, false, false, 0, true));
        assert!(!is_taskbar_window(false, false, false, 0, true), "hidden");
        assert!(!is_taskbar_window(true, true, false, 0, true), "cloaked (suspended Store app, other desktop)");
        assert!(!is_taskbar_window(true, false, false, 0, false), "untitled");
        assert!(!is_taskbar_window(true, false, true, 0, true), "owned dialog");
        assert!(is_taskbar_window(true, false, true, app, true), "owned but WS_EX_APPWINDOW");
        assert!(!is_taskbar_window(true, false, false, tool, true), "tool window");
        assert!(!is_taskbar_window(true, false, false, WS_EX_NOACTIVATE.0, true));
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
}
