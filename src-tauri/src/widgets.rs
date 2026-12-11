use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetCursorPos, GetWindow, GetWindowLongPtrW, IsWindow,
    IsWindowVisible, KillTimer, SetTimer, SetWindowLongPtrW, SetWindowPos, GWLP_HWNDPARENT,
    GWL_EXSTYLE, GW_OWNER, HWND_BOTTOM, SET_WINDOW_POS_FLAGS, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WINDOWPOS, WM_DPICHANGED, WM_NCDESTROY,
    WM_TIMER, WM_WINDOWPOSCHANGING, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};

use crate::{focus, logger, monitor};

pub const WIDGET_LOGICAL_WIDTH: f64 = 320.0;
pub const WIDGET_TOP_OFFSET_LOGICAL: f64 = 120.0;
pub const WIDGET_CARD_RADIUS_LOGICAL: f64 = 20.0;
pub const DEFAULT_CLOCK_LOGICAL_HEIGHT: f64 = 136.0;

const MIN_LOGICAL_WIDTH: f64 = 120.0;
const MAX_LOGICAL_WIDTH: f64 = 640.0;
const MIN_LOGICAL_HEIGHT: f64 = 40.0;
const MAX_LOGICAL_HEIGHT: f64 = 900.0;

const NEAR_MARGIN_LOGICAL: f64 = 40.0;
const POLL_NEAR_MS: u32 = 16;
const POLL_FAR_MS: u32 = 250;

const OWNER_HEALTH_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const SHELL_DEFVIEW_GRACE: Duration = Duration::from_secs(4);
const RECOVERY_POLL_FAST: Duration = Duration::from_millis(200);
const RECOVERY_POLL_SLOW: Duration = Duration::from_millis(1000);
const RECOVERY_FAST_WINDOW: Duration = Duration::from_secs(5);

const WIDGET_SUBCLASS_ID: usize = 5001;
const WIDGET_TIMER_ID: usize = 5002;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct CardHitRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WidgetLayout {
    pub width: f64,
    pub height: f64,
    pub cards: Vec<CardHitRect>,
}

impl WidgetLayout {
    pub fn default_clock_only() -> Self {
        Self {
            width: WIDGET_LOGICAL_WIDTH,
            height: DEFAULT_CLOCK_LOGICAL_HEIGHT,
            cards: vec![CardHitRect {
                x: 0.0,
                y: 0.0,
                width: WIDGET_LOGICAL_WIDTH,
                height: DEFAULT_CLOCK_LOGICAL_HEIGHT,
                radius: WIDGET_CARD_RADIUS_LOGICAL,
            }],
        }
    }
}

/// Validates and normalizes logical card layout reported by the widgets frontend.
pub fn sanitize_layout(width: f64, height: f64, cards: Vec<CardHitRect>) -> Option<WidgetLayout> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }

    let clean_w = width.ceil().clamp(MIN_LOGICAL_WIDTH, MAX_LOGICAL_WIDTH);
    let clean_h = height.ceil().clamp(MIN_LOGICAL_HEIGHT, MAX_LOGICAL_HEIGHT);

    let mut clean_cards = Vec::with_capacity(cards.len().min(4));
    for card in cards.into_iter().take(4) {
        if !card.x.is_finite()
            || !card.y.is_finite()
            || !card.width.is_finite()
            || !card.height.is_finite()
            || card.width <= 0.0
            || card.height <= 0.0
        {
            continue;
        }
        let x = card.x.clamp(0.0, clean_w);
        let y = card.y.clamp(0.0, clean_h);
        let w = card.width.min(clean_w - x);
        let h = card.height.min(clean_h - y);
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        let radius = if card.radius.is_finite() && card.radius >= 0.0 {
            card.radius
        } else {
            WIDGET_CARD_RADIUS_LOGICAL
        };
        clean_cards.push(CardHitRect {
            x,
            y,
            width: w,
            height: h,
            radius,
        });
    }

    if clean_cards.is_empty() {
        return None;
    }

    Some(WidgetLayout {
        width: clean_w,
        height: clean_h,
        cards: clean_cards,
    })
}

/// Computes the physical screen rectangle for the desktop widgets window on the primary monitor:
/// horizontally centered within the work area, and 120 logical px below the top of the work area.
pub fn compute_widgets_rect(mon: &monitor::MonitorInfo, logical_w: f64, logical_h: f64) -> RECT {
    let area = if mon.work.right > mon.work.left && mon.work.bottom > mon.work.top {
        mon.work
    } else {
        mon.bounds
    };
    let width_px = mon.scale_logical(logical_w);
    let height_px = mon.scale_logical(logical_h);
    let top_offset_px = mon.scale_logical(WIDGET_TOP_OFFSET_LOGICAL);
    let center_x = area.left + (area.right - area.left) / 2;
    let left = center_x - width_px / 2;
    let top = area.top + top_offset_px;
    RECT {
        left,
        top,
        right: left + width_px,
        bottom: top + height_px,
    }
}

/// Tests whether physical screen point `pt` falls inside a rounded rectangle card (all four
/// corners rounded with radius `card.radius`) inside window rectangle `wr`.
pub fn point_in_rounded_rect(pt: POINT, wr: RECT, card: CardHitRect, scale: f64) -> bool {
    if card.width <= 0.0 || card.height <= 0.0 || scale <= 0.0 {
        return false;
    }

    let left = wr.left as f64 + card.x * scale;
    let top = wr.top as f64 + card.y * scale;
    let right = wr.left as f64 + (card.x + card.width) * scale;
    let bottom = wr.top as f64 + (card.y + card.height) * scale;

    if pt.x < left.floor() as i32
        || pt.x >= right.ceil() as i32
        || pt.y < top.floor() as i32
        || pt.y >= bottom.ceil() as i32
    {
        return false;
    }

    let r = (card.radius * scale)
        .min((right - left) * 0.5)
        .min((bottom - top) * 0.5)
        .max(0.0);
    if r <= 0.0 {
        return true;
    }

    let px = pt.x as f64 + 0.5;
    let py = pt.y as f64 + 0.5;

    let cx = if px < left + r {
        left + r
    } else if px > right - r {
        right - r
    } else {
        return true;
    };

    let cy = if py < top + r {
        top + r
    } else if py > bottom - r {
        bottom - r
    } else {
        return true;
    };

    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy <= r * r
}

pub fn point_in_any_card(pt: POINT, wr: RECT, cards: &[CardHitRect], scale: f64) -> bool {
    cards
        .iter()
        .any(|card| point_in_rounded_rect(pt, wr, *card, scale))
}

/// Decides `(in_card, click_through)` for the current cursor sample.
/// Passes through transparent gaps/corners and does not intercept a desktop marquee drag
/// that started outside the cards.
pub fn decide_click_through(
    was_in_card: bool,
    pt: POINT,
    wr: RECT,
    cards: &[CardHitRect],
    scale: f64,
    near: bool,
    lbutton_down: bool,
) -> (bool, bool) {
    let raw_in_card = near && point_in_any_card(pt, wr, cards, scale);
    let effective_in_card = if !was_in_card && raw_in_card && lbutton_down {
        false
    } else {
        raw_in_card
    };
    (effective_in_card, !effective_in_card)
}

/// Computes the desired `GWL_EXSTYLE` for the desktop widgets window:
/// - Always `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` (no taskbar/Alt+Tab, never activates).
/// - Never `WS_EX_APPWINDOW` or `WS_EX_TOPMOST`.
/// - Toggles `WS_EX_TRANSPARENT | WS_EX_LAYERED` for click-through on transparent regions.
pub fn compute_widget_ex_style(ex_style: isize, click_through: bool) -> isize {
    let always_on = (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize;
    let always_off = (WS_EX_APPWINDOW.0 | WS_EX_TOPMOST.0) as isize;
    let ct_bits = (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize;

    let base = (ex_style | always_on) & !always_off;
    if click_through {
        base | ct_bits
    } else {
        base & !ct_bits
    }
}

/// Pure clamp applied on `WM_WINDOWPOSCHANGING`: keeps the widget non-activating and pins
/// any Z-order move to `HWND_BOTTOM` (above its desktop shell owner, below normal app windows).
pub fn clamp_widget_windowpos(
    flags: SET_WINDOW_POS_FLAGS,
    insert_after: HWND,
) -> (SET_WINDOW_POS_FLAGS, HWND) {
    let clamped_flags = flags | SWP_NOACTIVATE;
    let clamped_insert_after = if (clamped_flags & SWP_NOZORDER) == SET_WINDOW_POS_FLAGS(0) {
        HWND_BOTTOM
    } else {
        insert_after
    };
    (clamped_flags, clamped_insert_after)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryAction {
    WaitForShell,
    Healthy,
    ReownExisting,
    RecreateWindow,
}

/// Decides how to recover (or verify) the widgets window given current window/owner state
/// and the resolved desktop shell host.
pub fn decide_recovery_action(
    window_alive: bool,
    current_owner: isize,
    shell_host: isize,
    reown_succeeded: Option<bool>,
) -> RecoveryAction {
    if shell_host == 0 {
        return RecoveryAction::WaitForShell;
    }
    if !window_alive {
        return RecoveryAction::RecreateWindow;
    }
    if current_owner == shell_host {
        return RecoveryAction::Healthy;
    }
    if reown_succeeded == Some(false) {
        return RecoveryAction::RecreateWindow;
    }
    RecoveryAction::ReownExisting
}

pub fn make_widgets_label(seq: u64) -> String {
    format!("widgets-{seq}")
}

#[derive(Debug, Clone, Copy)]
struct DesktopShellHost {
    hwnd: HWND,
    has_defview: bool,
    desc: &'static str,
}

/// Resolves the top-level desktop shell window that currently hosts `SHELLDLL_DefView`.
///
/// Read-only: never sends `0x052C`, never calls `SetParent`, and never modifies Explorer windows.
unsafe fn find_desktop_shell_host() -> Option<DesktopShellHost> {
    let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok();
    if let Some(pm) = progman {
        if !pm.0.is_null()
            && FindWindowExW(pm, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok()
        {
            return Some(DesktopShellHost {
                hwnd: pm,
                has_defview: true,
                desc: "Progman (direct SHELLDLL_DefView host)",
            });
        }
    }

    let mut worker = HWND::default();
    while let Ok(w) = FindWindowExW(HWND::default(), worker, w!("WorkerW"), PCWSTR::null()) {
        if w.0.is_null() {
            break;
        }
        if FindWindowExW(w, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok() {
            return Some(DesktopShellHost {
                hwnd: w,
                has_defview: true,
                desc: "WorkerW (top-level SHELLDLL_DefView host)",
            });
        }
        worker = w;
    }

    progman
        .filter(|pm| !pm.0.is_null())
        .map(|pm| DesktopShellHost {
            hwnd: pm,
            has_defview: false,
            desc: "Progman (fallback; SHELLDLL_DefView not yet found)",
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WidgetCmd {
    Startup,
    SetEnabled(bool),
    Reposition { force: bool },
    ShellRestarted,
    WindowDestroyed,
    CheckOwnership,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerAction {
    Idle,
    DestroyWindow,
    Recover,
    Reposition { force: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WorkerState {
    started: bool,
    enabled: bool,
    needs_recovery: bool,
}

impl WorkerState {
    fn new(initial_enabled: bool) -> Self {
        Self {
            started: false,
            enabled: initial_enabled,
            needs_recovery: false,
        }
    }

    /// Processes a batch of queued commands and decides the next worker action.
    /// Returns `None` when shutdown was requested.
    fn apply_batch(&mut self, cmds: &[WidgetCmd], has_window: bool) -> Option<WorkerAction> {
        let was_enabled = self.enabled;
        let mut run_recovery = self.needs_recovery;
        let mut reposition_requested = false;
        let mut force_reposition = false;

        for cmd in cmds {
            match *cmd {
                WidgetCmd::Shutdown => return None,
                WidgetCmd::Startup => {
                    self.started = true;
                    if self.enabled {
                        run_recovery = true;
                    }
                }
                WidgetCmd::SetEnabled(next) => {
                    self.enabled = next;
                    if next {
                        if self.started {
                            run_recovery = true;
                        }
                    } else {
                        self.needs_recovery = false;
                        run_recovery = false;
                        reposition_requested = false;
                        force_reposition = false;
                    }
                }
                WidgetCmd::ShellRestarted
                | WidgetCmd::WindowDestroyed
                | WidgetCmd::CheckOwnership => {
                    if self.enabled && self.started {
                        run_recovery = true;
                    }
                }
                WidgetCmd::Reposition { force } => {
                    if self.enabled && self.started {
                        reposition_requested = true;
                        force_reposition |= force;
                    }
                }
            }
        }

        if !self.enabled {
            self.needs_recovery = false;
            return Some(if has_window {
                WorkerAction::DestroyWindow
            } else {
                WorkerAction::Idle
            });
        }

        if !self.started {
            return Some(WorkerAction::Idle);
        }

        if run_recovery || !was_enabled || !has_window {
            Some(WorkerAction::Recover)
        } else if reposition_requested {
            Some(WorkerAction::Reposition {
                force: force_reposition,
            })
        } else {
            Some(WorkerAction::Idle)
        }
    }
}

struct WidgetState {
    label: Option<String>,
    expected_owner: isize,
    window_rect: RECT,
    dpi: u32,
    layout: WidgetLayout,
    is_near: bool,
    in_card: bool,
    click_through: bool,
    last_owner_check: Instant,
}

impl WidgetState {
    fn new() -> Self {
        Self {
            label: None,
            expected_owner: 0,
            window_rect: RECT::default(),
            dpi: 96,
            layout: WidgetLayout::default_clock_only(),
            is_near: false,
            in_card: false,
            click_through: true,
            last_owner_check: Instant::now(),
        }
    }
}

static CMD_TX: OnceLock<mpsc::Sender<WidgetCmd>> = OnceLock::new();
static STATE: OnceLock<Mutex<WidgetState>> = OnceLock::new();
static WIDGET_HWND: AtomicIsize = AtomicIsize::new(0);
static ENABLED: AtomicBool = AtomicBool::new(true);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static INITIAL_TRIGGERED: AtomicBool = AtomicBool::new(false);
static LABEL_SEQ: AtomicU64 = AtomicU64::new(0);

fn state_lock() -> &'static Mutex<WidgetState> {
    STATE.get_or_init(|| Mutex::new(WidgetState::new()))
}

fn send_cmd(cmd: WidgetCmd) {
    if SHUTTING_DOWN.load(Ordering::SeqCst) && !matches!(cmd, WidgetCmd::Shutdown) {
        return;
    }
    if let Some(tx) = CMD_TX.get() {
        let _ = tx.send(cmd);
    }
}

pub fn init(app: AppHandle, initial_enabled: bool) {
    ENABLED.store(initial_enabled, Ordering::SeqCst);

    let (tx, rx) = mpsc::channel::<WidgetCmd>();
    if CMD_TX.set(tx).is_err() {
        return;
    }

    if let Err(e) = thread::Builder::new()
        .name("margin-widgets".to_string())
        .spawn(move || {
            run_widgets_worker(app, rx, initial_enabled);
        })
    {
        logger::error(format!("widgets: failed to spawn worker thread: {e}"));
    }
}

pub fn set_enabled(enabled: bool) {
    let prev = ENABLED.swap(enabled, Ordering::SeqCst);
    if prev != enabled {
        logger::info(format!(
            "widgets: {}",
            if enabled { "enabled" } else { "disabled" }
        ));
        send_cmd(WidgetCmd::SetEnabled(enabled));
    }
}

pub fn trigger_initial_create() {
    if INITIAL_TRIGGERED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        send_cmd(WidgetCmd::Startup);
    }
}

pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    send_cmd(WidgetCmd::Shutdown);
}

pub fn window_label() -> Option<String> {
    if !ENABLED.load(Ordering::SeqCst) || WIDGET_HWND.load(Ordering::SeqCst) == 0 {
        return None;
    }
    let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard.label.clone()
}

pub fn hwnd_raw() -> isize {
    WIDGET_HWND.load(Ordering::SeqCst)
}

pub fn request_reposition() {
    if !ENABLED.load(Ordering::SeqCst) {
        return;
    }
    send_cmd(WidgetCmd::Reposition { force: false });
}

pub fn on_display_or_workarea_changed() {
    if !ENABLED.load(Ordering::SeqCst) {
        return;
    }
    send_cmd(WidgetCmd::Reposition { force: true });
}

pub fn on_shell_restarted() {
    if !ENABLED.load(Ordering::SeqCst) {
        return;
    }
    send_cmd(WidgetCmd::ShellRestarted);
}

pub fn update_layout(width: f64, height: f64, cards: Vec<CardHitRect>) {
    if !ENABLED.load(Ordering::SeqCst) {
        return;
    }
    let Some(next) = sanitize_layout(width, height, cards) else {
        return;
    };

    let changed = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        if guard.layout == next {
            false
        } else {
            guard.layout = next;
            true
        }
    };

    if changed {
        request_reposition();
    }
}

fn run_on_main_thread_sync<T, F>(app: &AppHandle, f: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    if SHUTTING_DOWN.load(Ordering::SeqCst) {
        return None;
    }
    let (tx, rx) = mpsc::sync_channel::<T>(1);
    if let Err(e) = app.run_on_main_thread(move || {
        let result = f();
        let _ = tx.send(result);
    }) {
        logger::warn(format!("widgets: run_on_main_thread failed: {e}"));
        return None;
    }
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(val) => Some(val),
        Err(e) => {
            logger::warn(format!("widgets: main thread dispatch did not complete: {e}"));
            None
        }
    }
}

fn build_widgets_window(
    app: &AppHandle,
    label: &str,
    logical_w: f64,
    logical_h: f64,
) -> Result<tauri::WebviewWindow, tauri::Error> {
    let url = format!("index.html?view=widgets&label={label}");
    WebviewWindowBuilder::new(app, label, WebviewUrl::App(url.into()))
        .title("Margin Widgets")
        .inner_size(logical_w, logical_h)
        .position(0.0, 0.0)
        .decorations(false)
        .resizable(false)
        .skip_taskbar(true)
        .always_on_top(false)
        .focused(false)
        .focusable(false)
        .transparent(true)
        .visible(false)
        .shadow(false)
        .build()
}

fn apply_widget_ex_style(hwnd: HWND, click_through: bool, frame_changed: bool) {
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let new_style = compute_widget_ex_style(ex_style, click_through);
        if new_style != ex_style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_style);
            if frame_changed {
                let _ = SetWindowPos(
                    hwnd,
                    HWND::default(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
    }
}

fn current_owner_raw(hwnd: HWND) -> isize {
    unsafe { GetWindow(hwnd, GW_OWNER) }
        .map(|h| h.0 as isize)
        .unwrap_or(0)
}

fn bind_owner_on_main_thread(hwnd: HWND, host: HWND) -> bool {
    unsafe {
        if host.0.is_null() || !IsWindow(host).as_bool() {
            return false;
        }
        if current_owner_raw(hwnd) != host.0 as isize {
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, host.0 as isize);
        }
        current_owner_raw(hwnd) == host.0 as isize
    }
}

fn reposition_on_main_thread(hwnd: HWND, force: bool) {
    if SHUTTING_DOWN.load(Ordering::SeqCst)
        || !ENABLED.load(Ordering::SeqCst)
        || hwnd.0.is_null()
        || !unsafe { IsWindow(hwnd).as_bool() }
    {
        return;
    }

    let Some(mon) = monitor::resolve_primary_monitor(hwnd) else {
        logger::warn("widgets::reposition: primary monitor unavailable");
        return;
    };

    let (prev_rect, prev_dpi, logical_w, logical_h) = {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        (
            guard.window_rect,
            guard.dpi,
            guard.layout.width,
            guard.layout.height,
        )
    };

    let new_rect = compute_widgets_rect(&mon, logical_w, logical_h);
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };

    if !force && visible && new_rect == prev_rect && mon.dpi == prev_dpi {
        sync_cursor_click_through(hwnd);
        return;
    }

    let width_px = (new_rect.right - new_rect.left).max(1);
    let height_px = (new_rect.bottom - new_rect.top).max(1);
    let flags = if visible {
        SWP_NOACTIVATE
    } else {
        SWP_NOACTIVATE | SWP_SHOWWINDOW
    };

    if let Err(e) = unsafe {
        SetWindowPos(
            hwnd,
            HWND_BOTTOM,
            new_rect.left,
            new_rect.top,
            width_px,
            height_px,
            flags,
        )
    } {
        logger::error(format!("widgets::reposition: SetWindowPos failed: {e}"));
        return;
    }

    {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.window_rect = new_rect;
        guard.dpi = mon.dpi;
    }

    sync_cursor_click_through(hwnd);

    logger::info(format!(
        "Widgets positioned: primary={} rect=({}, {}, {}, {}) size={}x{} dpi={}",
        mon.name,
        new_rect.left,
        new_rect.top,
        new_rect.right,
        new_rect.bottom,
        width_px,
        height_px,
        mon.dpi
    ));
}

fn sync_cursor_click_through(hwnd: HWND) {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }

    let lbutton_down = (unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000) != 0;

    let (timer_change, ct_change) = {
        let Ok(mut state) = state_lock().lock() else {
            return;
        };

        let wr = state.window_rect;
        if wr.right <= wr.left || wr.bottom <= wr.top {
            return;
        }

        let scale = state.dpi as f64 / 96.0;
        let pad = (NEAR_MARGIN_LOGICAL * scale).round() as i32;

        let near = pt.x >= wr.left - pad
            && pt.x <= wr.right + pad
            && pt.y >= wr.top - pad
            && pt.y <= wr.bottom + pad;

        let timer_change = if near != state.is_near {
            state.is_near = near;
            Some(if near { POLL_NEAR_MS } else { POLL_FAR_MS })
        } else {
            None
        };

        let (in_card, want_click_through) = decide_click_through(
            state.in_card,
            pt,
            wr,
            &state.layout.cards,
            scale,
            near,
            lbutton_down,
        );
        state.in_card = in_card;

        let ct_change = if want_click_through != state.click_through {
            state.click_through = want_click_through;
            Some(want_click_through)
        } else {
            None
        };

        (timer_change, ct_change)
    };

    if let Some(interval_ms) = timer_change {
        let res = unsafe { SetTimer(hwnd, WIDGET_TIMER_ID, interval_ms, None) };
        if res == 0 {
            logger::warn(format!("widgets: SetTimer({interval_ms}ms) failed"));
        }
    }

    if let Some(enable_ct) = ct_change {
        apply_widget_ex_style(hwnd, enable_ct, false);
    }
}

fn check_owner_health_if_due(hwnd: HWND) {
    let (should_check, expected_owner) = {
        let Ok(mut state) = state_lock().lock() else {
            return;
        };
        if state.last_owner_check.elapsed() < OWNER_HEALTH_CHECK_INTERVAL {
            (false, 0)
        } else {
            state.last_owner_check = Instant::now();
            (true, state.expected_owner)
        }
    };

    if !should_check {
        return;
    }

    let owner = unsafe { GetWindow(hwnd, GW_OWNER) }.unwrap_or_default();
    let owner_valid = !owner.0.is_null() && unsafe { IsWindow(owner).as_bool() };
    let owner_matches = expected_owner == 0 || owner.0 as isize == expected_owner;

    if !owner_valid || !owner_matches {
        logger::info(format!(
            "widgets: owner health check detected drift (owner={:#x}, valid={owner_valid}, expected={:#x}); scheduling recovery",
            owner.0 as usize, expected_owner as usize
        ));
        send_cmd(WidgetCmd::CheckOwnership);
    }
}

fn on_timer_tick(hwnd: HWND) {
    if SHUTTING_DOWN.load(Ordering::SeqCst)
        || !ENABLED.load(Ordering::SeqCst)
        || WIDGET_HWND.load(Ordering::SeqCst) != hwnd.0 as isize
    {
        let _ = unsafe { KillTimer(hwnd, WIDGET_TIMER_ID) };
        return;
    }
    sync_cursor_click_through(hwnd);
    check_owner_health_if_due(hwnd);
}

unsafe extern "system" fn widget_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    _dwrefdata: usize,
) -> LRESULT {
    match msg {
        WM_WINDOWPOSCHANGING => {
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            if lparam.0 != 0 {
                let wp = &mut *(lparam.0 as *mut WINDOWPOS);
                let (flags, insert_after) = clamp_widget_windowpos(wp.flags, wp.hwndInsertAfter);
                wp.flags = flags;
                wp.hwndInsertAfter = insert_after;
            }
            return res;
        }
        WM_DPICHANGED => {
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            logger::info(format!(
                "WM_DPICHANGED received for widgets HWND {:#x}; scheduling reposition",
                hwnd.0 as usize
            ));
            request_reposition();
            return res;
        }
        WM_TIMER if wparam.0 == WIDGET_TIMER_ID => {
            on_timer_tick(hwnd);
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, WIDGET_TIMER_ID);
            let _ = RemoveWindowSubclass(hwnd, Some(widget_subclass_proc), uidsubclass);
            let raw = hwnd.0 as isize;
            let was_active = WIDGET_HWND
                .compare_exchange(raw, 0, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok();
            if was_active {
                if let Ok(mut guard) = state_lock().lock() {
                    guard.label = None;
                    guard.expected_owner = 0;
                    guard.window_rect = RECT::default();
                    guard.is_near = false;
                    guard.in_card = false;
                    guard.click_through = true;
                }
                if !SHUTTING_DOWN.load(Ordering::SeqCst) && ENABLED.load(Ordering::SeqCst) {
                    logger::info(format!(
                        "widgets: HWND {:#x} destroyed (likely Explorer restart); scheduling recreation",
                        raw as usize
                    ));
                    send_cmd(WidgetCmd::WindowDestroyed);
                }
            }
        }
        _ => {}
    }

    DefSubclassProc(hwnd, msg, wparam, lparam)
}

fn has_existing_window() -> bool {
    if WIDGET_HWND.load(Ordering::SeqCst) != 0 {
        return true;
    }
    state_lock()
        .lock()
        .map(|g| g.label.is_some())
        .unwrap_or(false)
}

fn destroy_existing_window(app: &AppHandle, reason: &str) {
    let old_hwnd = WIDGET_HWND.swap(0, Ordering::SeqCst);
    let old_label = {
        let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.expected_owner = 0;
        guard.window_rect = RECT::default();
        guard.layout = WidgetLayout::default_clock_only();
        guard.is_near = false;
        guard.in_card = false;
        guard.click_through = true;
        guard.label.take()
    };

    if old_hwnd != 0 {
        let _ = run_on_main_thread_sync(app, move || {
            let hwnd = HWND(old_hwnd as *mut c_void);
            if unsafe { IsWindow(hwnd).as_bool() } {
                let _ = unsafe { KillTimer(hwnd, WIDGET_TIMER_ID) };
            }
        });
    }

    if let Some(label) = old_label {
        if let Some(win) = app.get_webview_window(&label) {
            logger::info(format!(
                "widgets: destroying window '{label}' (hwnd={:#x}, reason={reason})",
                old_hwnd as usize
            ));
            if let Err(e) = win.destroy() {
                logger::warn(format!("widgets: failed to destroy '{label}': {e}"));
            }
        }
    }
}

/// Ensures the widgets window exists, is owned by `host`, is pinned at `HWND_BOTTOM`,
/// and is positioned on the primary monitor. Returns `true` when fully healthy.
fn ensure_widgets_pinned(app: &AppHandle, host: DesktopShellHost) -> bool {
    if SHUTTING_DOWN.load(Ordering::SeqCst) || !ENABLED.load(Ordering::SeqCst) {
        return true;
    }

    let existing_raw = WIDGET_HWND.load(Ordering::SeqCst);
    let window_alive = existing_raw != 0
        && unsafe { IsWindow(HWND(existing_raw as *mut c_void)).as_bool() };

    if window_alive {
        let host_raw = host.hwnd.0 as isize;
        let check_res = run_on_main_thread_sync(app, move || {
            let hwnd = HWND(existing_raw as *mut c_void);
            let owner_before = current_owner_raw(hwnd);
            let action = decide_recovery_action(true, owner_before, host_raw, None);
            let click_through = state_lock()
                .lock()
                .map(|g| g.click_through)
                .unwrap_or(true);
            match action {
                RecoveryAction::Healthy => {
                    apply_widget_ex_style(hwnd, click_through, true);
                    reposition_on_main_thread(hwnd, true);
                    (true, owner_before)
                }
                RecoveryAction::ReownExisting => {
                    let ok = bind_owner_on_main_thread(hwnd, HWND(host_raw as *mut c_void));
                    let owner_after = current_owner_raw(hwnd);
                    if ok {
                        apply_widget_ex_style(hwnd, click_through, true);
                        reposition_on_main_thread(hwnd, true);
                    }
                    (ok, owner_after)
                }
                _ => (false, owner_before),
            }
        });

        match check_res {
            Some((true, owner_after)) => {
                if let Ok(mut guard) = state_lock().lock() {
                    guard.expected_owner = owner_after;
                    guard.last_owner_check = Instant::now();
                }
                logger::info(format!(
                    "widgets: pinned existing HWND {:#x} to shell host {:#x} ({})",
                    existing_raw as usize,
                    host.hwnd.0 as usize,
                    host.desc
                ));
                return true;
            }
            Some((false, owner_after)) => {
                logger::warn(format!(
                    "widgets: failed to re-own existing HWND {:#x} to host {:#x} (effective owner={:#x}); recreating window",
                    existing_raw as usize,
                    host.hwnd.0 as usize,
                    owner_after as usize
                ));
                destroy_existing_window(app, "re-own failed");
            }
            None => {
                return false;
            }
        }
    } else if existing_raw != 0 {
        destroy_existing_window(app, "stale handle");
    }

    if SHUTTING_DOWN.load(Ordering::SeqCst) || !ENABLED.load(Ordering::SeqCst) {
        return true;
    }

    // Create a fresh widgets window on the worker thread (never inside a Win32 message handler
    // and never holding any lock).
    let (logical_w, logical_h) = {
        let guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
        (guard.layout.width, guard.layout.height)
    };

    let seq = LABEL_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let label = make_widgets_label(seq);

    let win = match build_widgets_window(app, &label, logical_w, logical_h) {
        Ok(w) => w,
        Err(e) => {
            logger::error(format!("widgets: failed to build window '{label}': {e}"));
            return false;
        }
    };

    if SHUTTING_DOWN.load(Ordering::SeqCst) || !ENABLED.load(Ordering::SeqCst) {
        let _ = win.destroy();
        return true;
    }

    let raw_hwnd = match win.hwnd() {
        Ok(h) => h.0 as isize,
        Err(e) => {
            logger::error(format!("widgets: failed to get HWND for '{label}': {e}"));
            let _ = win.destroy();
            return false;
        }
    };

    let host_raw = host.hwnd.0 as isize;
    let label_for_main = label.clone();
    let setup_res = run_on_main_thread_sync(app, move || {
        if SHUTTING_DOWN.load(Ordering::SeqCst) || !ENABLED.load(Ordering::SeqCst) {
            return (false, 0, true);
        }

        let hwnd = HWND(raw_hwnd as *mut c_void);
        let host_hwnd = HWND(host_raw as *mut c_void);

        focus::apply_no_activate(hwnd);
        apply_widget_ex_style(hwnd, true, true);

        let owned = bind_owner_on_main_thread(hwnd, host_hwnd);
        let effective_owner = current_owner_raw(hwnd);

        let installed = unsafe {
            SetWindowSubclass(hwnd, Some(widget_subclass_proc), WIDGET_SUBCLASS_ID, 0).as_bool()
        };
        if !installed {
            logger::error(format!(
                "widgets: SetWindowSubclass failed on '{label_for_main}' HWND {:#x}",
                raw_hwnd as usize
            ));
        }

        let timer_res = unsafe { SetTimer(hwnd, WIDGET_TIMER_ID, POLL_FAR_MS, None) };
        if timer_res == 0 {
            logger::warn(format!(
                "widgets: SetTimer failed on '{label_for_main}' HWND {:#x}",
                raw_hwnd as usize
            ));
        }

        WIDGET_HWND.store(raw_hwnd, Ordering::SeqCst);
        {
            let mut guard = state_lock().lock().unwrap_or_else(|p| p.into_inner());
            guard.label = Some(label_for_main.clone());
            guard.expected_owner = effective_owner;
            guard.is_near = false;
            guard.in_card = false;
            guard.click_through = true;
            guard.last_owner_check = Instant::now();
        }

        reposition_on_main_thread(hwnd, true);
        (owned, effective_owner, false)
    });

    match setup_res {
        Some((_, _, true)) => {
            let _ = win.destroy();
            true
        }
        Some((owned, effective_owner, false)) => {
            if owned {
                logger::info(format!(
                    "widgets: created '{label}' HWND {:#x}, owned by {:#x} ({})",
                    raw_hwnd as usize,
                    effective_owner as usize,
                    host.desc
                ));
            } else {
                logger::warn(format!(
                    "widgets: created '{label}' HWND {:#x}, requested owner {:#x} but effective GW_OWNER={:#x}",
                    raw_hwnd as usize,
                    host_raw as usize,
                    effective_owner as usize
                ));
            }
            owned
        }
        None => {
            let _ = win.destroy();
            false
        }
    }
}

fn run_widgets_worker(app: AppHandle, rx: mpsc::Receiver<WidgetCmd>, initial_enabled: bool) {
    let mut worker_state = WorkerState::new(initial_enabled);
    let mut recovery_started_at: Option<Instant> = None;
    let mut batch: Vec<WidgetCmd> = Vec::with_capacity(8);

    loop {
        let first = if worker_state.needs_recovery {
            let elapsed = recovery_started_at
                .map(|t| t.elapsed())
                .unwrap_or(Duration::ZERO);
            let poll = if elapsed < RECOVERY_FAST_WINDOW {
                RECOVERY_POLL_FAST
            } else {
                RECOVERY_POLL_SLOW
            };
            match rx.recv_timeout(poll) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };

        batch.clear();
        if let Some(cmd) = first {
            batch.push(cmd);
        }
        while let Ok(next) = rx.try_recv() {
            batch.push(next);
        }

        let Some(action) = worker_state.apply_batch(&batch, has_existing_window()) else {
            break;
        };

        if SHUTTING_DOWN.load(Ordering::SeqCst) {
            break;
        }

        match action {
            WorkerAction::Idle => {
                if !worker_state.enabled {
                    recovery_started_at = None;
                }
            }
            WorkerAction::DestroyWindow => {
                destroy_existing_window(&app, "disabled");
                recovery_started_at = None;
            }
            WorkerAction::Recover => {
                let started = *recovery_started_at.get_or_insert_with(Instant::now);
                let host_opt = unsafe { find_desktop_shell_host() };
                match host_opt {
                    Some(host) if host.has_defview || started.elapsed() >= SHELL_DEFVIEW_GRACE => {
                        if !host.has_defview {
                            logger::warn(format!(
                                "widgets: SHELLDLL_DefView not found after {:?}; proceeding with {}",
                                started.elapsed(),
                                host.desc
                            ));
                        }
                        if ensure_widgets_pinned(&app, host) {
                            worker_state.needs_recovery = false;
                            recovery_started_at = None;
                        } else {
                            worker_state.needs_recovery = true;
                        }
                    }
                    Some(host) => {
                        logger::info(format!(
                            "widgets: waiting for SHELLDLL_DefView before pinning (saw {:#x}: {})",
                            host.hwnd.0 as usize, host.desc
                        ));
                        worker_state.needs_recovery = true;
                    }
                    None => {
                        worker_state.needs_recovery = true;
                    }
                }
            }
            WorkerAction::Reposition { force } => {
                let raw = WIDGET_HWND.load(Ordering::SeqCst);
                if raw != 0 {
                    let _ = run_on_main_thread_sync(&app, move || {
                        reposition_on_main_thread(HWND(raw as *mut c_void), force);
                    });
                }
            }
        }
    }

    logger::info("widgets: worker stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn primary_mon(left: i32, top: i32, right: i32, bottom: i32, work: RECT, dpi: u32) -> monitor::MonitorInfo {
        monitor::MonitorInfo {
            name: "DISPLAY1".to_string(),
            bounds: RECT { left, top, right, bottom },
            work,
            dpi,
            is_primary: true,
        }
    }

    #[test]
    fn compute_widgets_rect_centers_in_work_area_and_offsets_120px_below_work_top() {
        // 1920x1080 at 100% DPI with a 38px top Margin bar and 48px bottom taskbar.
        let mon = primary_mon(
            0,
            0,
            1920,
            1080,
            RECT {
                left: 0,
                top: 38,
                right: 1920,
                bottom: 1032,
            },
            96,
        );

        let clock_only = compute_widgets_rect(&mon, 320.0, 136.0);
        assert_eq!(
            clock_only,
            RECT {
                left: 800,
                top: 158, // 38 + 120
                right: 1120,
                bottom: 294, // 158 + 136
            }
        );

        // When Now playing appears, top and left stay fixed; only bottom grows.
        let both_cards = compute_widgets_rect(&mon, 320.0, 336.0);
        assert_eq!(both_cards.left, clock_only.left);
        assert_eq!(both_cards.top, clock_only.top);
        assert_eq!(both_cards.right, clock_only.right);
        assert_eq!(both_cards.bottom, 158 + 336);
    }

    #[test]
    fn compute_widgets_rect_handles_side_bar_work_area_high_dpi_and_negative_origin() {
        // Primary monitor with negative coordinates at 150% DPI (144) and left Margin bar (57px).
        let mon = primary_mon(
            -1920,
            -1080,
            0,
            0,
            RECT {
                left: -1863, // -1920 + 57
                top: -1080,
                right: 0,
                bottom: -72,
            },
            144,
        );

        // At 150% DPI: width=480, height=204, offset=180.
        // work width = 1863 -> center_x = -1863 + 931 = -932 -> left = -932 - 240 = -1172.
        let rc = compute_widgets_rect(&mon, 320.0, 136.0);
        assert_eq!(
            rc,
            RECT {
                left: -1172,
                top: -900, // -1080 + 180
                right: -692,
                bottom: -696,
            }
        );
    }

    #[test]
    fn compute_widgets_rect_falls_back_to_bounds_when_work_area_is_degenerate() {
        let mon = primary_mon(0, 0, 1920, 1080, RECT::default(), 96);
        assert_eq!(
            compute_widgets_rect(&mon, 320.0, 136.0),
            RECT {
                left: 800,
                top: 120,
                right: 1120,
                bottom: 256,
            }
        );
    }

    #[test]
    fn rounded_card_hit_test_passes_through_corners_and_16px_gap() {
        let wr = RECT {
            left: 800,
            top: 158,
            right: 1120,
            bottom: 158 + 336,
        };
        let cards = [
            CardHitRect {
                x: 0.0,
                y: 0.0,
                width: 320.0,
                height: 136.0,
                radius: 20.0,
            },
            CardHitRect {
                x: 0.0,
                y: 152.0, // 136 + 16px gap
                width: 320.0,
                height: 184.0,
                radius: 20.0,
            },
        ];

        // Inside Clock card center -> hit.
        assert!(point_in_any_card(POINT { x: 960, y: 158 + 68 }, wr, &cards, 1.0));
        // Outside top-left 20px rounded corner of Clock card -> transparent (miss).
        assert!(!point_in_any_card(POINT { x: 801, y: 158 + 1 }, wr, &cards, 1.0));
        // Outside bottom-right 20px rounded corner of Clock card -> transparent (miss).
        assert!(!point_in_any_card(POINT { x: 1118, y: 158 + 134 }, wr, &cards, 1.0));
        // Inside the 16px transparent gap between cards -> miss!
        assert!(!point_in_any_card(POINT { x: 960, y: 158 + 144 }, wr, &cards, 1.0));
        // Inside Now playing card -> hit.
        assert!(point_in_any_card(POINT { x: 960, y: 158 + 200 }, wr, &cards, 1.0));
        // Outside top-right 20px corner of Now playing card -> miss.
        assert!(!point_in_any_card(POINT { x: 1118, y: 158 + 153 }, wr, &cards, 1.0));
        // Outside bottom-left 20px corner of Now playing card -> miss.
        assert!(!point_in_any_card(POINT { x: 801, y: 158 + 334 }, wr, &cards, 1.0));
    }

    #[test]
    fn decide_click_through_does_not_steal_desktop_drag_entering_card() {
        let wr = RECT {
            left: 800,
            top: 158,
            right: 1120,
            bottom: 294,
        };
        let cards = [CardHitRect {
            x: 0.0,
            y: 0.0,
            width: 320.0,
            height: 136.0,
            radius: 20.0,
        }];
        let inside = POINT { x: 960, y: 200 };

        // Dragging from desktop into card while mouse button is already down -> stays click-through.
        assert_eq!(
            decide_click_through(false, inside, wr, &cards, 1.0, true, true),
            (false, true)
        );
        // Hovering into card normally -> becomes clickable.
        assert_eq!(
            decide_click_through(false, inside, wr, &cards, 1.0, true, false),
            (true, false)
        );
        // Clicking while already inside card -> remains clickable.
        assert_eq!(
            decide_click_through(true, inside, wr, &cards, 1.0, true, true),
            (true, false)
        );
    }

    #[test]
    fn widget_ex_style_sets_toolwindow_noactivate_and_never_appwindow_or_topmost() {
        let initial = (WS_EX_APPWINDOW.0 | WS_EX_TOPMOST.0) as isize;

        let ct_on = compute_widget_ex_style(initial, true) as u32;
        assert_ne!(ct_on & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(ct_on & WS_EX_NOACTIVATE.0, 0);
        assert_ne!(ct_on & WS_EX_TRANSPARENT.0, 0);
        assert_ne!(ct_on & WS_EX_LAYERED.0, 0);
        assert_eq!(ct_on & WS_EX_APPWINDOW.0, 0);
        assert_eq!(ct_on & WS_EX_TOPMOST.0, 0);

        let ct_off = compute_widget_ex_style(ct_on as isize, false) as u32;
        assert_ne!(ct_off & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(ct_off & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(ct_off & WS_EX_TRANSPARENT.0, 0);
        assert_eq!(ct_off & WS_EX_LAYERED.0, 0);
        assert_eq!(ct_off & WS_EX_APPWINDOW.0, 0);
        assert_eq!(ct_off & WS_EX_TOPMOST.0, 0);
    }

    #[test]
    fn clamp_widget_windowpos_forces_noactivate_and_hwnd_bottom_on_zorder_changes() {
        let fake_top = HWND(0x1234 as *mut c_void);

        let (flags, after) = clamp_widget_windowpos(SET_WINDOW_POS_FLAGS(0), fake_top);
        assert_ne!((flags & SWP_NOACTIVATE).0, 0);
        assert_eq!(after, HWND_BOTTOM);

        // When SWP_NOZORDER is set, preserve hwndInsertAfter while still enforcing SWP_NOACTIVATE.
        let (flags2, after2) = clamp_widget_windowpos(SWP_NOZORDER, fake_top);
        assert_ne!((flags2 & SWP_NOACTIVATE).0, 0);
        assert_eq!(after2, fake_top);
    }

    #[test]
    fn decide_recovery_action_handles_both_reown_and_recreate_paths() {
        // Shell not ready yet -> wait regardless of window state.
        assert_eq!(
            decide_recovery_action(false, 0, 0, None),
            RecoveryAction::WaitForShell
        );
        assert_eq!(
            decide_recovery_action(true, 0, 0, None),
            RecoveryAction::WaitForShell
        );

        // Window destroyed with owner -> recreate once new shell host is ready.
        assert_eq!(
            decide_recovery_action(false, 0, 0x100, None),
            RecoveryAction::RecreateWindow
        );

        // Window survived and already owned by current shell host -> healthy.
        assert_eq!(
            decide_recovery_action(true, 0x100, 0x100, None),
            RecoveryAction::Healthy
        );

        // Window survived but ownership was lost or stale -> re-own existing window first.
        assert_eq!(
            decide_recovery_action(true, 0, 0x200, None),
            RecoveryAction::ReownExisting
        );
        assert_eq!(
            decide_recovery_action(true, 0x100, 0x200, None),
            RecoveryAction::ReownExisting
        );

        // If re-owning failed -> fall back to recreating the window.
        assert_eq!(
            decide_recovery_action(true, 0, 0x200, Some(false)),
            RecoveryAction::RecreateWindow
        );
    }

    #[test]
    fn sanitize_layout_rejects_invalid_and_normalizes_cards() {
        assert!(sanitize_layout(0.0, 100.0, vec![]).is_none());
        assert!(sanitize_layout(f64::NAN, 100.0, vec![]).is_none());
        assert!(sanitize_layout(320.0, 136.0, vec![]).is_none());

        let layout = sanitize_layout(
            320.0,
            135.4,
            vec![CardHitRect {
                x: 0.0,
                y: 0.0,
                width: 320.0,
                height: 135.4,
                radius: 20.0,
            }],
        )
        .expect("valid layout");
        assert_eq!(layout.width, 320.0);
        assert_eq!(layout.height, 136.0);
        assert_eq!(layout.cards.len(), 1);
    }

    #[test]
    fn worker_state_handles_disable_enable_and_events_while_off() {
        // Startup with widgets disabled -> stays idle, no recovery polling.
        let mut st = WorkerState::new(false);
        assert_eq!(
            st.apply_batch(&[WidgetCmd::Startup], false),
            Some(WorkerAction::Idle)
        );
        assert!(!st.needs_recovery);

        // Explorer restart and display/workarea changes while off -> ignored, no polling.
        assert_eq!(
            st.apply_batch(
                &[
                    WidgetCmd::ShellRestarted,
                    WidgetCmd::Reposition { force: true },
                    WidgetCmd::CheckOwnership,
                ],
                false
            ),
            Some(WorkerAction::Idle)
        );
        assert!(!st.needs_recovery);

        // Turning widgets on later triggers full recovery (fresh shell host + current monitor).
        assert_eq!(
            st.apply_batch(&[WidgetCmd::SetEnabled(true)], false),
            Some(WorkerAction::Recover)
        );

        // Once created and healthy, reposition works normally.
        assert_eq!(
            st.apply_batch(&[WidgetCmd::Reposition { force: false }], true),
            Some(WorkerAction::Reposition { force: false })
        );

        // Turning widgets off while running destroys the window and clears recovery state.
        st.needs_recovery = true;
        assert_eq!(
            st.apply_batch(&[WidgetCmd::SetEnabled(false)], true),
            Some(WorkerAction::DestroyWindow)
        );
        assert!(!st.needs_recovery);

        // Turning off while in recovery with no window stops polling immediately.
        let mut st_rec = WorkerState::new(true);
        assert_eq!(
            st_rec.apply_batch(&[WidgetCmd::Startup], false),
            Some(WorkerAction::Recover)
        );
        st_rec.needs_recovery = true;
        assert_eq!(
            st_rec.apply_batch(&[WidgetCmd::SetEnabled(false)], false),
            Some(WorkerAction::Idle)
        );
        assert!(!st_rec.needs_recovery);

        // Rapid toggle off -> on in one batch re-verifies/recovers; on -> off destroys.
        let mut st_rapid = WorkerState::new(true);
        assert_eq!(
            st_rapid.apply_batch(&[WidgetCmd::Startup], false),
            Some(WorkerAction::Recover)
        );
        assert_eq!(
            st_rapid.apply_batch(
                &[WidgetCmd::SetEnabled(false), WidgetCmd::SetEnabled(true)],
                true
            ),
            Some(WorkerAction::Recover)
        );
        assert_eq!(
            st_rapid.apply_batch(
                &[WidgetCmd::SetEnabled(true), WidgetCmd::SetEnabled(false)],
                true
            ),
            Some(WorkerAction::DestroyWindow)
        );

        // Enabling before Startup waits until Startup arrives.
        let mut st_early = WorkerState::new(false);
        assert_eq!(
            st_early.apply_batch(&[WidgetCmd::SetEnabled(true)], false),
            Some(WorkerAction::Idle)
        );
        assert_eq!(
            st_early.apply_batch(&[WidgetCmd::Startup], false),
            Some(WorkerAction::Recover)
        );

        // Shutdown exits the worker.
        assert_eq!(st_early.apply_batch(&[WidgetCmd::Shutdown], true), None);
    }
}
