//! Floating App Dock (N10, DESIGN_FROZEN "Dock").
//!
//! A 52px pill centred at the bottom of one monitor's work area, 8px above it (so above the
//! Windows taskbar or a bottom bar): pinned apps, a 1px divider, then running apps; 32px icons,
//! 6px apart; a 4px accent dot under the active app. Hover raises the icon 2px and shows its
//! name in the bar's tooltip. Click launches or activates; right-click pins or unpins.
//!
//! - **Pinned apps:** `[dock] pinned` names App Launcher entries. Without the key the dock pins
//!   the most launched apps from the launcher history. A right-click writes the list.
//! - **Running apps:** taskbar-style top-level windows, one icon per app (same identity as the
//!   active-app pill: AUMID or exe path). Kept current by the shell hook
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

use windows::core::{w, Interface, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DeregisterShellHookWindow, DestroyWindow, EnumWindows,
    GetAncestor, GetCursorPos, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, KillTimer, RegisterClassExW,
    RegisterShellHookWindow, RegisterWindowMessageW, SetForegroundWindow, SetTimer, ShowWindow,
    GA_ROOTOWNER, GWL_EXSTYLE, GW_OWNER, SW_RESTORE, WM_TIMER, WNDCLASSEXW, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::app::AppHandle;
use crate::config::{self, BarEdge, ConfigPayload, DockConfig, DockMonitor, DockVisibility, MAX_DOCK_PINNED};
use crate::launcher::{self, Entry, History, Target};
use crate::logger;
use crate::monitor;
use crate::ui::draw::Painter;
use crate::ui::surface::{shared_graphics, ImageData};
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
const RISE: f32 = 2.0;
pub const SLIDE: Duration = Duration::from_millis(160);
pub const DWELL: Duration = Duration::from_millis(150);
/// Trigger strip height without a monitor below (the pointer stops at the edge).
const STRIP_EDGE_DIP: f32 = 2.0;
/// Trigger strip height above a shared edge (the pointer has to rest there for [`DWELL`]).
const STRIP_SHARED_DIP: f32 = 8.0;
const HOT_MARGIN_DIP: f32 = 4.0;
const SIDE_MARGIN_DIP: f32 = 16.0;
pub const POLL_MS: u32 = 100;
pub const POLL_DWELL_MS: u32 = 50;
pub const MAX_ITEMS: usize = 24;
pub const FALLBACK_PINS: usize = 6;

const HIT_PILL: u32 = 1;
const HIT_ITEM_BASE: u32 = 100;
const SLIDE_ANIM: u32 = 1;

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

pub fn place(mons: &[MonitorSlot], which: DockMonitor, width_dip: f32) -> Option<Placement> {
    let idx = select_monitor(mons, which)?;
    let m = &mons[idx];
    let s = DpiScale::from_dpi(m.dpi);
    let w = s.dip_to_px(width_dip).min(m.work.right - m.work.left);
    let h = s.dip_to_px(DOCK_H + EDGE_GAP);
    let left = m.work.left + (m.work.right - m.work.left - w) / 2;
    let window = RECT { left, top: m.work.bottom - h, right: left + w, bottom: m.work.bottom };
    let pill = RECT { bottom: window.top + s.dip_to_px(DOCK_H), ..window };
    let needs_dwell = has_monitor_below(mons, idx, pill.left, pill.right);
    let strip_h = s.dip_to_px(if needs_dwell { STRIP_SHARED_DIP } else { STRIP_EDGE_DIP });
    let strip = RECT { left: pill.left, top: m.bounds.bottom - strip_h, right: pill.right, bottom: m.bounds.bottom };
    let margin = s.dip_to_px(HOT_MARGIN_DIP);
    let hot = RECT { left: pill.left - margin, top: pill.top - margin, right: pill.right + margin, bottom: m.bounds.bottom };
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

#[derive(Debug, Default)]
pub struct AutoHide {
    in_strip_since: Option<Instant>,
    revealed: bool,
}

impl AutoHide {
    pub fn update(&mut self, s: &Sample, now: Instant) -> Decision {
        if s.fullscreen || s.mode == DockVisibility::AlwaysShow {
            *self = Self::default();
            return Decision { shown: !s.fullscreen, poll_ms: None };
        }
        let in_strip = s.cursor.is_some_and(|p| contains(s.strip, p));
        let in_hot = s.cursor.is_some_and(|p| contains(s.hot, p) || contains(s.strip, p));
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
        Decision { shown: !covered || self.revealed, poll_ms }
    }
}

// ---------------------------------------------------------------------------
// Pure layout and painting
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct DockLayout {
    pub width: f32,
    pub slots: Vec<Rect>,
    pub divider_x: Option<f32>,
}

/// Icon slots for `pinned` + `running` items; the divider only when both are present.
pub fn layout_dock(pinned: usize, running: usize) -> DockLayout {
    let mut slots = Vec::with_capacity(pinned + running);
    let mut x = PAD_X;
    let top = (DOCK_H - ICON) / 2.0;
    let mut divider_x = None;
    for i in 0..pinned + running {
        if i == pinned && pinned > 0 {
            divider_x = Some(x);
            x += DIVIDER_W + ICON_GAP;
        }
        slots.push(Rect::new(x, top, ICON, ICON));
        x += ICON + ICON_GAP;
    }
    let width = if slots.is_empty() { 0.0 } else { x - ICON_GAP + PAD_X };
    DockLayout { width, slots, divider_x }
}

/// How many icons fit across a monitor `width_dip` wide (with side margins and a divider).
pub fn fit_count(width_dip: f32) -> usize {
    let avail = width_dip - SIDE_MARGIN_DIP * 2.0 - PAD_X * 2.0 - DIVIDER_W - ICON_GAP + ICON_GAP;
    ((avail / (ICON + ICON_GAP)).floor().max(0.0) as usize).min(MAX_ITEMS)
}

pub struct ItemView<'a> {
    pub icon: Option<&'a ImageData>,
    pub active: bool,
}

/// Paints the pill at the origin (live window and gallery). `hover` raises that icon by 2px
/// when `rise` (Windows animations on).
pub fn paint_dock(p: &Painter<'_>, theme: &Theme, items: &[ItemView<'_>], pinned: usize, hover: Option<usize>, rise: bool) -> Result<()> {
    let pal = &theme.palette;
    let layout = layout_dock(pinned.min(items.len()), items.len().saturating_sub(pinned));
    let pill = Rect::new(0.0, 0.0, layout.width, DOCK_H);
    p.fill_rounded_rect(pill, DOCK_RADIUS, pal.surface)?;
    if let Some(x) = layout.divider_x {
        p.draw_line(Point::new(x + 0.5, 12.0), Point::new(x + 0.5, DOCK_H - 12.0), DIVIDER_W, pal.line)?;
    }
    for (i, (item, slot)) in items.iter().zip(&layout.slots).enumerate() {
        let lift = if rise && hover == Some(i) { RISE } else { 0.0 };
        let r = Rect::new(slot.x, slot.y - lift, slot.width, slot.height);
        match item.icon {
            Some(img) => p.draw_image(img, r, 0.0)?,
            None => p.fill_rounded_rect(r.inset(3.0, 3.0), 7.0, pal.line)?,
        }
        if item.active {
            let cy = slot.bottom() + (DOCK_H - slot.bottom()) / 2.0;
            p.fill_circle(Point::new(slot.x + ICON / 2.0, cy), DOT / 2.0, pal.accent)?;
        }
    }
    p.stroke_rounded_rect(pill, DOCK_RADIUS, spacing::BORDER_WIDTH, pal.line)
}

// ---------------------------------------------------------------------------
// Pure items: pinned resolution, merging, pin edits
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DockItem {
    pub name: String,
    pub icon: Option<Arc<ImageData>>,
    /// The launcher entry (pinned items; running items that the index knows).
    pub entry: Option<Arc<Entry>>,
    /// Open windows in first-seen order.
    pub windows: Vec<isize>,
}

#[derive(Debug, Clone)]
pub struct Running {
    pub key: String,
    pub name: String,
    pub icon: Option<Arc<ImageData>>,
    pub windows: Vec<isize>,
}

fn same_name(a: &str, b: &str) -> bool {
    launcher::fold_query(a) == launcher::fold_query(b)
}

/// Launcher entries to pin: the configured names in order (unknown names skipped, duplicates
/// once), or without a list the most launched apps.
pub fn pinned_entries(index: &[Arc<Entry>], pinned: Option<&[String]>, history: &History) -> Vec<Arc<Entry>> {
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
        None => launcher::rank(index, "", history)
            .into_iter()
            .map(|i| index[i].clone())
            .filter(|e| history.get(&e.id).is_some_and(|r| r.count > 0))
            .take(FALLBACK_PINS)
            .collect(),
    }
}

/// Pinned items first (taking the windows of a running app with the same key), then the other
/// running apps; at most `max` items. Returns the items and the pinned count.
pub fn merge_items(
    pinned: Vec<(Arc<Entry>, String, Option<Arc<ImageData>>)>,
    mut running: Vec<Running>,
    index_by_key: &HashMap<String, Arc<Entry>>,
    max: usize,
) -> (Vec<DockItem>, usize) {
    let mut items: Vec<DockItem> = Vec::new();
    for (entry, key, icon) in pinned.into_iter().take(max) {
        let mut item = DockItem { name: entry.name.clone(), icon, entry: Some(entry), windows: Vec::new() };
        if !key.is_empty() {
            if let Some(pos) = running.iter().position(|r| r.key == key) {
                let r = running.remove(pos);
                item.windows = r.windows;
                if item.icon.is_none() {
                    item.icon = r.icon;
                }
            }
        }
        items.push(item);
    }
    let pinned_count = items.len();
    for r in running.into_iter().take(max - pinned_count) {
        items.push(DockItem {
            entry: index_by_key.get(&r.key).cloned(),
            name: r.name,
            icon: r.icon,
            windows: r.windows,
        });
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

/// The window to focus on a click: the next one when the app's window is already in front.
pub fn window_to_focus(windows: &[isize], fg: isize) -> Option<isize> {
    let pos = windows.iter().position(|&h| h == fg);
    match pos {
        Some(i) if windows.len() > 1 => Some(windows[(i + 1) % windows.len()]),
        _ => windows.first().copied(),
    }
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
    /// Launcher entry id -> app key (`""` when the shortcut does not point at an exe).
    keys: HashMap<String, String>,
    /// (entry id, px) -> icon at the dock's size.
    icons: HashMap<(String, u32), Option<Arc<ImageData>>>,
    /// Last running list, in dock order ([`stable_running`]).
    running: Vec<Running>,
}

fn worker_main(rx: Receiver<()>) {
    let _com = ComGuard::init();
    let mut st = WorkerState {
        resolver: crate::active_window::AppResolver::new(),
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
    let pinned = launcher::with_history(|h| pinned_entries(entries, pinned_cfg.as_deref(), h));

    // App keys of indexed entries, resolved once per entry (shortcut targets need COM).
    st.keys.retain(|id, _| entries.iter().any(|e| &e.id == id));
    let mut index_by_key = HashMap::new();
    for e in entries {
        let key = st.keys.entry(e.id.clone()).or_insert_with(|| entry_key(&e.target)).clone();
        if !key.is_empty() {
            index_by_key.entry(key).or_insert_with(|| e.clone());
        }
    }

    let fresh = enumerate_running(&mut st.resolver, px);
    st.running = stable_running(&st.running, fresh);
    let running = st.running.clone();
    let wic = st.resolver.wic().cloned();
    let pinned: Vec<(Arc<Entry>, String, Option<Arc<ImageData>>)> = pinned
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
    merge_items(pinned, running, &index_by_key, MAX_ITEMS)
}

/// `aumid:<id>` for Store apps, `exe:<path>` for shortcuts to an exe (lowercase), else empty.
fn entry_key(target: &Target) -> String {
    match target {
        Target::Store(aumid) => format!("aumid:{}", aumid.to_ascii_lowercase()),
        Target::Shortcut(path) => shortcut_target(path)
            .filter(|t| t.to_ascii_lowercase().ends_with(".exe"))
            .map(|t| format!("exe:{}", t.to_ascii_lowercase()))
            .unwrap_or_default(),
    }
}

fn shortcut_target(path: &Path) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        file.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 520];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (n > 0).then(|| String::from_utf16_lossy(&buf[..n]))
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
        match out.iter_mut().find(|r| r.key == app.app_key) {
            Some(r) => r.windows.push(raw),
            None => out.push(Running { key: app.app_key, name: app.app_name, icon: app.icon, windows: vec![raw] }),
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
    /// Slide target: on screen.
    shown: bool,
    /// Slide offset at the start of the running transition (0 = in place, 1 = hidden).
    from: f32,
}

impl Model {
    fn layout(&self) -> DockLayout {
        layout_dock(self.pinned, self.items.len() - self.pinned)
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
            .map(|(i, it)| ItemView { icon: it.icon.as_deref(), active: m.active == Some(i) })
            .collect();
        let rise = ctx.animations.animations_enabled();
        p.with_offset_scale(Point::new(0.0, dy), 1.0, |p| paint_dock(p, &m.theme, &views, m.pinned, m.hover, rise))?;
        if m.shown && progress >= 1.0 {
            let layout = m.layout();
            hits.push_rounded(HIT_PILL, Rect::new(0.0, 0.0, layout.width, DOCK_H), DOCK_RADIUS, CursorKind::Arrow);
            for (i, slot) in layout.slots.iter().enumerate() {
                hits.push_rect(HIT_ITEM_BASE + i as u32, slot.inset(-ICON_GAP / 2.0, -(DOCK_H - ICON) / 2.0), CursorKind::Hand);
            }
        }
        Ok(())
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        let item = |id: u32| id.checked_sub(HIT_ITEM_BASE).map(|i| i as usize);
        match event {
            PointerEvent::HoverEnter { id, .. } | PointerEvent::HoverMove { id, .. } => {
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
                post(|| show_tooltip(None));
            }
            PointerEvent::Click { id, .. } => {
                if let Some(i) = item(id) {
                    post(move || activate(i));
                }
            }
            _ => {}
        }
    }

    fn on_context_menu(&mut self, _screen_pt: POINT, _ctx: &mut WindowCtx<'_>) {
        if let Some(i) = self.model.borrow().hover {
            post(move || toggle_pin(i));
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
    placement: Option<Placement>,
    autohide: AutoHide,
    visible: bool,
    poll_ms: Option<u32>,
}

impl Drop for Dock {
    fn drop(&mut self) {
        unsafe {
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
        shown: false,
        from: 1.0,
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
    DOCK.with(|d| {
        *d.borrow_mut() = Some(Dock {
            window,
            model,
            host,
            cfg,
            placement: None,
            autohide: AutoHide::default(),
            visible: false,
            poll_ms: None,
        })
    });
    ENABLED.store(true, Ordering::SeqCst);
    start_worker();
    request_refresh();
    replace();
    logger::info("dock: enabled");
}

fn disable() {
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
        let moved = dock.cfg.monitor != cfg.monitor || dock.cfg.visibility != cfg.visibility;
        let pins_changed = dock.cfg.pinned != cfg.pinned;
        dock.cfg = cfg;
        dock.model.borrow_mut().theme = theme;
        dock.window.request_redraw();
        (moved, pins_changed)
    });
    if pins_changed {
        request_refresh();
    }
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
    DOCK.with(|d| {
        let mut guard = d.borrow_mut();
        let dock = guard.as_mut()?;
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
            let fit = fit_count(w);
            let mut m = dock.model.borrow_mut();
            if count > fit {
                m.items.truncate(fit);
                m.pinned = pinned.min(fit);
            }
        }
        let size = dock.model.borrow().size();
        let placement = place(&monitors, which, size.width);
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
        let empty = {
            let mut m = dock.model.borrow_mut();
            let active = active_index(&m.items, fg.0 as isize, root.0 as isize);
            if m.active != active {
                m.active = active;
                dock.window.request_redraw();
            }
            m.items.is_empty()
        };
        let sample = Sample {
            mode: dock.cfg.visibility,
            fullscreen: crate::appbar::is_monitor_fullscreen(&p.monitor_name),
            overlapped: overlap_rect.is_some_and(|r| rects_overlap(r, p.pill)),
            cursor,
            strip: p.strip,
            hot: p.hot,
            needs_dwell: p.needs_dwell,
            was_shown: dock.visible,
        };
        let mut decision = dock.autohide.update(&sample, Instant::now());
        if empty {
            decision = Decision { shown: false, poll_ms: None };
        }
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

/// Click: activates the app's window (the next one when it is already in front) or launches it.
fn activate(idx: usize) {
    let item = DOCK.with(|d| d.borrow().as_ref().and_then(|d| d.model.borrow().items.get(idx).cloned()));
    let Some(item) = item else {
        return;
    };
    let fg = unsafe { GetForegroundWindow() };
    if let Some(h) = window_to_focus(&item.windows, fg.0 as isize) {
        let hwnd = HWND(h as *mut c_void);
        unsafe {
            if IsWindow(hwnd).as_bool() {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
                return;
            }
        }
    }
    match item.entry {
        Some(entry) => launcher::launch(entry, |ok| {
            if !ok {
                logger::warn("dock: launch failed");
            }
        }),
        None => request_refresh(),
    }
}

/// Right-click: unpins a pinned app, pins a running app the launcher knows.
fn toggle_pin(idx: usize) {
    let info = DOCK.with(|d| {
        let guard = d.borrow();
        let dock = guard.as_ref()?;
        let m = dock.model.borrow();
        let item = m.items.get(idx)?;
        let current: Vec<String> = match &dock.cfg.pinned {
            Some(list) => list.clone(),
            None => m.items[..m.pinned].iter().map(|it| it.name.clone()).collect(),
        };
        Some((item.entry.clone(), idx < m.pinned, current))
    });
    let Some((entry, is_pinned, current)) = info else {
        return;
    };
    let Some(entry) = entry else {
        logger::info("dock: this app is not in the App Launcher index, so it cannot be pinned");
        return;
    };
    let list = edit_pins(current, &entry.name, !is_pinned);
    let array: toml_edit::Array = list.iter().map(String::as_str).collect();
    if let Err(e) = config::update_config_key("dock", "pinned", array) {
        logger::warn(format!("dock: could not save pinned apps: {e}"));
    }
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
        let p = place(&m, DockMonitor::Primary, 300.0).unwrap();
        assert_eq!(p.monitor_name, "DISPLAY1");
        assert_eq!(p.window, r(810, 1032 - 60, 1110, 1032));
        assert_eq!(p.pill, r(810, 972, 1110, 1024));
        assert_eq!(p.window.bottom - p.pill.bottom, 8);
        assert!(p.needs_dwell, "DISPLAY2 starts at the primary's bottom edge");
        assert_eq!(p.strip, r(810, 1072, 1110, 1080));
        assert!(contains(p.hot, POINT { x: 900, y: 1079 }) && contains(p.hot, POINT { x: 900, y: 970 }));

        // The bottom monitor at 125%: 52px -> 65px, no monitor below, a 2px (3px) edge strip.
        let b = place(&m, DockMonitor::BottomMost, 300.0).unwrap();
        assert_eq!(b.dpi, 120);
        assert_eq!(b.window.bottom, 2520);
        assert_eq!(b.pill.bottom - b.pill.top, 65);
        assert_eq!(b.window.right - b.window.left, 375);
        assert_eq!(b.window.left, -320 + (2560 - 375) / 2);
        assert!(!b.needs_dwell);
        assert_eq!(b.strip.bottom - b.strip.top, 3);

        // A monitor below that does not reach under the dock's span needs no dwell.
        let offset = vec![m[0].clone(), mon("DISPLAY2", r(1500, 1080, 3420, 2160), 0, 96, false)];
        assert!(!place(&offset, DockMonitor::Primary, 300.0).unwrap().needs_dwell);
        // A monitor to the right sharing no bottom edge.
        let side = vec![m[0].clone(), mon("R", r(1920, 0, 3840, 1080), 0, 96, false)];
        assert!(!place(&side, DockMonitor::Primary, 300.0).unwrap().needs_dwell);
        assert!(rects_overlap(r(0, 0, 10, 10), r(9, 9, 20, 20)) && !rects_overlap(r(0, 0, 10, 10), r(10, 0, 20, 10)));
    }

    fn sample(mode: DockVisibility, p: &Placement) -> Sample {
        Sample { mode, fullscreen: false, overlapped: false, cursor: None, strip: p.strip, hot: p.hot, needs_dwell: p.needs_dwell, was_shown: false }
    }

    #[test]
    fn modes_follow_overlap_and_fullscreen_per_monitor() {
        let p = place(&stacked(), DockMonitor::Primary, 300.0).unwrap();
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
        let p = place(&m, DockMonitor::Primary, 300.0).unwrap();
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
        let p = place(&stacked(), DockMonitor::Primary, 300.0).unwrap();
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
        assert_eq!(layout_dock(0, 0).width, 0.0);
        let one = layout_dock(1, 0);
        assert_eq!(one.width, 52.0, "a single icon makes a 52x52 pill");
        assert_eq!(one.slots[0], Rect::new(10.0, 10.0, 32.0, 32.0));
        let l = layout_dock(2, 3);
        assert_eq!(l.slots.len(), 5);
        assert_eq!(l.slots[1].x - l.slots[0].right(), 6.0, "6px apart");
        let d = l.divider_x.unwrap();
        assert_eq!(d, l.slots[1].right() + 6.0);
        assert_eq!(l.slots[2].x, d + 1.0 + 6.0);
        assert_eq!(l.width, l.slots[4].right() + 10.0);
        assert!(layout_dock(0, 3).divider_x.is_none() && layout_dock(3, 0).divider_x.is_none());
        assert_eq!(fit_count(1920.0), 24);
        assert_eq!(fit_count(400.0), 9);
        assert!(layout_dock(fit_count(400.0) - 1, 1).width <= 400.0 - 2.0 * SIDE_MARGIN_DIP + 0.01);
        assert_eq!(slide_offset(1.0, true, 0.0), 1.0);
        assert_eq!(slide_offset(1.0, true, 1.0), 0.0);
        assert!((slide_offset(0.4, false, 0.5) - 0.7).abs() < 1e-6);
    }

    fn entry(name: &str) -> Arc<Entry> {
        Arc::new(Entry::new(name, Target::Store(format!("Pub.{}_x!App", name.replace(' ', "")))))
    }

    fn key(e: &Entry) -> String {
        entry_key(&e.target)
    }

    #[test]
    fn pinned_apps_come_from_config_or_the_most_launched() {
        let index: Vec<Arc<Entry>> = ["Alpha", "Beta", "Gamma", "Tiếng Việt"].iter().map(|n| entry(n)).collect();
        let mut h = History::empty();
        let names = |v: Vec<Arc<Entry>>| v.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert!(pinned_entries(&index, None, &h).is_empty(), "no history: nothing pinned");
        for _ in 0..3 {
            h.record(&index[2].id, 10).unwrap();
        }
        h.record(&index[0].id, 20).unwrap();
        assert_eq!(names(pinned_entries(&index, None, &h)), ["Gamma", "Alpha"]);
        let cfg = vec!["tieng viet".to_string(), "BETA".to_string(), "Missing".to_string(), "beta".to_string()];
        assert_eq!(names(pinned_entries(&index, Some(&cfg), &h)), ["Tiếng Việt", "Beta"]);
        assert!(pinned_entries(&index, Some(&[]), &h).is_empty(), "an empty list pins nothing");
    }

    #[test]
    fn merge_puts_pinned_first_and_folds_their_running_windows_in() {
        let (a, b) = (entry("Alpha"), entry("Beta"));
        let run = |k: &str, n: &str, w: &[isize]| Running { key: k.into(), name: n.into(), icon: None, windows: w.to_vec() };
        let running = vec![run("exe:c:\\x.exe", "X", &[7]), run(&key(&b), "Beta", &[3, 4]), run("exe:c:\\y.exe", "Y", &[9])];
        let mut by_key = HashMap::new();
        by_key.insert("exe:c:\\y.exe".to_string(), entry("Why"));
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
        assert_eq!(window_to_focus(&[3, 4], 0), Some(3));
        assert_eq!(window_to_focus(&[3, 4], 3), Some(4), "already in front: the next window");
        assert_eq!(window_to_focus(&[3], 3), Some(3));
        assert_eq!(window_to_focus(&[], 3), None);
    }

    #[test]
    fn running_apps_keep_their_slots_and_window_order_across_focus_changes() {
        let run = |k: &str, w: &[isize]| Running { key: k.into(), name: k.into(), icon: None, windows: w.to_vec() };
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
        assert_eq!(entry_key(&Target::Store("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into())), "aumid:microsoft.windowscalculator_8wekyb3d8bbwe!app");
        assert_eq!(entry_key(&Target::Shortcut("C:\\nope\\missing.lnk".into())), "", "unreadable shortcut: no key");
    }
}
