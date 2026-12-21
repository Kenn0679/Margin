//! Native Direct2D + DirectWrite Island window, media/timer/date state machine, hover controls,
//! spring size easing, equaliser motion, and zero-CPU idle/paused/hidden timer management.
//!
//! All live `LayeredWindow` state and timers live strictly on the main UI thread (`thread_local!`),
//! so no cross-thread mutex is ever held across Win32 calls or main-thread dispatches.

use std::cell::{Cell, RefCell};
use std::f32::consts::PI;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crate::app::AppHandle;
use windows::core::Result;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, IsWindowVisible, KillTimer, SetTimer, SetWindowPos, ShowWindow,
    SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, WINDOWPOS,
    WM_DPICHANGED, WM_NCDESTROY, WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING,
};

use crate::config::{BarEdge, ConfigPayload, MarginConfig, Material};
use crate::media::{MediaAction, MediaControls, MediaPayload, NativeMediaSnapshot, PlaybackState};
use crate::pomodoro::{PomodoroPayload, PomodoroPhase, PomodoroStatus};
use crate::ui::draw::{Icon, Painter};
use crate::ui::fonts::{TextAlign, TextOptions, VertAlign};
use crate::ui::panel::Panel;
use crate::ui::surface::{shared_graphics, ImageData};
use crate::ui::tokens::{radii, rgba, spacing, Theme, TypeStyle};
use crate::ui::window::{
    CursorKind, HitMap, PointerEvent, SurfaceWindow, WindowConfig, WindowCtx, WindowHandler,
    WindowMode,
};
use crate::ui::{Point, Rect, Size};
use crate::{appbar, logger, monitor};

// ---------------------------------------------------------------------------
// Layout, timing, and ID constants
// ---------------------------------------------------------------------------

pub const ISLAND_LOGICAL_WIDTH: f64 = 480.0;
pub const ISLAND_LOGICAL_HEIGHT: f64 = 200.0;
pub const ISLAND_TOP_OFFSET_LOGICAL: f64 = 5.0;

pub const DEFAULT_BAR_HEIGHT: f64 = 38.0;
pub const MIN_BAR_HEIGHT: f64 = 24.0;
pub const MAX_BAR_HEIGHT: f64 = 64.0;

pub const ISLAND_IDLE_WIDTH: f64 = 64.0;
pub const ISLAND_IDLE_HEIGHT: f64 = 18.0;
pub const ISLAND_IDLE_RADIUS: f64 = 9.0;
pub const ISLAND_DATE_WIDTH: f64 = 128.0;
pub const ISLAND_COMPACT_WIDTH: f64 = 190.0;
pub const ISLAND_MAX_RADIUS: f64 = 10.0;

pub const OPEN_LOGICAL_WIDTH: f64 = spacing::ISLAND_OPEN_W as f64;
pub const OPEN_LOGICAL_HEIGHT: f64 = spacing::ISLAND_OPEN_H as f64;
pub const OPEN_LOGICAL_RADIUS: f64 = 22.0;

pub const PILL_WIDTH: f64 = 64.0;
pub const PILL_HEIGHT: f64 = 18.0;
pub const PILL_RADIUS: f64 = 9.0;

/// Internal switch for the collapsed Island shape while playing or paused:
/// - `true` (default): 190px pill aligned with bar modules (cover art, truncated title, equaliser).
/// - `false`: 64x18 equaliser-only pill (reachable for a future user setting).
pub const ISLAND_SHOW_TITLE: bool = true;

pub const IDLE_GRACE_MS: u64 = 2_000;
pub const CONTROL_GRACE_MS: u64 = IDLE_GRACE_MS;
pub const CLOSE_DELAY_MS: u32 = 300;
pub const SIZE_SPRING_DURATION: Duration = Duration::from_millis(320);

const ISLAND_SUBCLASS_ID: usize = 3001;
const CLOSE_DELAY_TIMER_ID: usize = 3003;
const GRACE_TIMER_ID: usize = 3004;
const PROGRESS_TIMER_ID: usize = 3005;
const DATE_TIMER_ID: usize = 3006;

const SIZE_ANIM_ID: u32 = 10;
const EQ_ANIM_ID: u32 = 11;
const PROGRESS_ANIM_ID: u32 = 12;
const SLIDE_ANIM_ID: u32 = 13;

const HIT_COLLAPSED: u32 = 1;
const HIT_HOVER_CARD: u32 = 2;
const HIT_HOVER_INERT: u32 = 3;
pub(crate) const HIT_BTN_PREV: u32 = 10;
pub(crate) const HIT_BTN_PLAY_PAUSE: u32 = 11;
pub(crate) const HIT_BTN_NEXT: u32 = 12;
pub(crate) const HIT_AUDIO: u32 = 13;
const HIT_MUSIC_TAB: u32 = 45;

/// Invisible `alpha = 1/255` premultiplied hit-capture backing so `UpdateLayeredWindow` routes
/// `WM_NCHITTEST` / `WM_MOUSEMOVE` in the 5px top-edge hover bridge and across Hover during its
/// spring expansion without cursor polling.
const HIT_BACKING_COLOR: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F =
    rgba(0, 0, 0, 1.5 / 255.0);

const SHORT_DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const SHORT_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

// ---------------------------------------------------------------------------
// Shared geometry & hit-testing helpers (also reused by `ui/window.rs`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PillRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
}

/// Logical top offset of the Island inside its window: `0.0` (flush top notch) when the Topbar is
/// on the top edge, `5.0` on non-top edges.
pub const fn island_top_offset(flat_top: bool) -> f64 {
    if flat_top {
        0.0
    } else {
        ISLAND_TOP_OFFSET_LOGICAL
    }
}

/// Visible Hover card rect (360x160, radius 22; flush to y = 0 when `flat_top`, y = 5 otherwise).
pub const fn open_visible_rect_for(flat_top: bool) -> PillRect {
    PillRect {
        x: (ISLAND_LOGICAL_WIDTH - OPEN_LOGICAL_WIDTH) / 2.0,
        y: island_top_offset(flat_top),
        width: OPEN_LOGICAL_WIDTH,
        height: OPEN_LOGICAL_HEIGHT,
        radius: OPEN_LOGICAL_RADIUS,
    }
}

/// Visible Hover card rect (360x160, radius 22 on all corners, opening downward from y = 5px).
pub const fn open_visible_rect() -> PillRect {
    open_visible_rect_for(false)
}

/// Top-edge hover bridge above Hover's flat top span (y = 0..6, overlapping 1 logical px into
/// Hover so moving straight down from y = 0 into Hover never crosses a gap at any DPI).
pub const fn open_top_bridge_rect() -> PillRect {
    PillRect {
        x: (ISLAND_LOGICAL_WIDTH - OPEN_LOGICAL_WIDTH) / 2.0 + OPEN_LOGICAL_RADIUS,
        y: 0.0,
        width: OPEN_LOGICAL_WIDTH - 2.0 * OPEN_LOGICAL_RADIUS,
        height: ISLAND_TOP_OFFSET_LOGICAL + 1.0,
        radius: 0.0,
    }
}

/// Tests whether physical screen point `pt` falls inside the logical rounded rectangle `rect`
/// (all four corners rounded with `rect.radius`) inside window `wr`.
pub fn point_in_rounded_rect(pt: POINT, wr: RECT, rect: PillRect, scale: f64) -> bool {
    if rect.width <= 0.0 || rect.height <= 0.0 || scale <= 0.0 {
        return false;
    }

    let left = wr.left as f64 + rect.x * scale;
    let top = wr.top as f64 + rect.y * scale;
    let right = wr.left as f64 + (rect.x + rect.width) * scale;
    let bottom = wr.top as f64 + (rect.y + rect.height) * scale;

    if pt.x < left.floor() as i32
        || pt.x >= right.ceil() as i32
        || pt.y < top.floor() as i32
        || pt.y >= bottom.ceil() as i32
    {
        return false;
    }

    let r = (rect.radius * scale)
        .min((right - left) * 0.5)
        .min((bottom - top) * 0.5)
        .max(0.0);
    if r <= 0.0 {
        return true;
    }

    let px = pt.x as f64 + 0.5;
    let py = pt.y as f64 + 0.5;

    let cx = if px < left + r {
        Some(left + r)
    } else if px > right - r {
        Some(right - r)
    } else {
        None
    };
    let cy = if py < top + r {
        Some(top + r)
    } else if py > bottom - r {
        Some(bottom - r)
    } else {
        None
    };

    if let (Some(cx), Some(cy)) = (cx, cy) {
        let dx = px - cx;
        let dy = py - cy;
        return dx * dx + dy * dy <= r * r;
    }

    true
}

/// Tests whether physical screen point `pt` falls inside the hover hit-box of a collapsed Island
/// pill: spans `pill.x .. pill.x + pill.width` from the very top of the screen (`y = 0`) down to
/// `pill.y + pill.height`, with square top corners and rounded bottom corners matching `pill.radius`.
#[cfg(test)]
pub fn point_in_pill_hover_box(pt: POINT, wr: RECT, pill: PillRect, scale: f64) -> bool {
    if pill.width <= 0.0 || pill.height <= 0.0 || scale <= 0.0 {
        return false;
    }

    let left = wr.left as f64 + pill.x * scale;
    let top = wr.top as f64;
    let right = wr.left as f64 + (pill.x + pill.width) * scale;
    let bottom = wr.top as f64 + (pill.y + pill.height) * scale;

    if pt.x < left.floor() as i32
        || pt.x >= right.ceil() as i32
        || pt.y < top.floor() as i32
        || pt.y >= bottom.ceil() as i32
    {
        return false;
    }

    let r = (pill.radius * scale)
        .min((right - left) * 0.5)
        .min((pill.height * scale) * 0.5)
        .max(0.0);
    if r <= 0.0 {
        return true;
    }

    let px = pt.x as f64 + 0.5;
    let py = pt.y as f64 + 0.5;
    let corner_y = bottom - r;
    if py <= corner_y {
        return true;
    }

    if px < left + r {
        let dx = (left + r) - px;
        let dy = py - corner_y;
        return dx * dx + dy * dy <= r * r;
    }
    if px > right - r {
        let dx = px - (right - r);
        let dy = py - corner_y;
        return dx * dx + dy * dy <= r * r;
    }

    true
}

/// Hover-keep region while Hover is open: the 360x160 rounded Hover card (at y = 5..165) plus
/// the top-edge bridge (y = 0..6) so moving from y = 0 down into Hover never closes it.
pub fn point_in_open_hover_region(pt: POINT, wr: RECT, scale: f64) -> bool {
    point_in_rounded_rect(pt, wr, open_visible_rect(), scale)
        || point_in_rounded_rect(pt, wr, open_top_bridge_rect(), scale)
}

/// Physical rect of the transparent island window: centred horizontally and flush with
/// the very top edge (`bounds.top`) of the primary monitor for every bar edge.
pub fn compute_island_rect(mon: &monitor::MonitorInfo) -> RECT {
    let width_px = mon.scale_logical(ISLAND_LOGICAL_WIDTH);
    let height_px = mon.scale_logical(ISLAND_LOGICAL_HEIGHT);
    let center_x = mon.bounds.left + (mon.bounds.right - mon.bounds.left) / 2;
    let left = center_x - width_px / 2;
    let top = mon.bounds.top;
    RECT {
        left,
        top,
        right: left + width_px,
        bottom: top + height_px,
    }
}

// ---------------------------------------------------------------------------
// Ported Island media / priority / track-skip grace state machine (pure)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IslandViewKind {
    Hidden,
    Date,
    /// Idle capsule hovered: grows via damped spring into the compact date pill.
    DateExpanded,
    Compact,
    Pill,
    Open,
    Timer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IslandViewState {
    pub kind: IslandViewKind,
    pub status: PlaybackState,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IslandHitRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
    pub expands_to_open: bool,
    pub is_open: bool,
}

#[derive(Debug, Clone)]
pub struct PendingFallbackState {
    pub media: MediaPayload,
    pub cover_art: Option<Arc<ImageData>>,
    pub art_revision: u64,
    pub position_synced_at_ms: u64,
    pub needs_resync: bool,
}

#[derive(Debug, Clone)]
pub struct IslandControllerState {
    pub hovered: bool,
    /// True once Hover (360x160) has been entered; remains true until `hovered` becomes false.
    /// Keeps Hover open at full size/hit region even if the media session drops past grace.
    pub hover_open_locked: bool,
    /// Effective media shown in the UI (preserves last active track during the idle grace period).
    pub display_media: MediaPayload,
    /// Effective decoded cover art shown in the UI (preserved during grace, cleared after grace).
    pub display_cover_art: Option<Arc<ImageData>>,
    pub display_art_revision: u64,
    /// Monotonic timestamp (ms) when `display_media.position_ms` was synced.
    pub position_synced_at_ms: u64,
    /// Monotonic timestamp (ms) when session loss / non-playing fallback grace began.
    pub idle_since_ms: Option<u64>,
    /// True when the active grace period also shields the shown session from a fallback
    /// to a different, non-playing app (shown session was playing or just controlled in Hover).
    pub grace_protects_fallback: bool,
    /// Latest backend session (idle or non-playing different app) queued during grace.
    pub pending_fallback: Option<PendingFallbackState>,
    /// Monotonic timestamp (ms) when the user last sent a control to `display_media` from Hover.
    pub last_controlled_at_ms: Option<u64>,
    /// Non-null when an omitted cover-art update had a newer `art_revision` and needs resync.
    pub pending_resync_revision: Option<u64>,
    pub last_resynced_revision: Option<u64>,
}

pub fn idle_media_payload() -> MediaPayload {
    MediaPayload {
        status: PlaybackState::Idle,
        title: String::new(),
        artist: String::new(),
        app_name: String::new(),
        source_app_id: String::new(),
        position_ms: 0,
        duration_ms: 0,
        playback_rate: 1.0,
        controls: MediaControls::default(),
        art_revision: 0,
        cover_art: None,
    }
}

pub fn create_initial_island_state(now_ms: u64) -> IslandControllerState {
    IslandControllerState {
        hovered: false,
        hover_open_locked: false,
        display_media: idle_media_payload(),
        display_cover_art: None,
        display_art_revision: 0,
        position_synced_at_ms: now_ms,
        idle_since_ms: None,
        grace_protects_fallback: false,
        pending_fallback: None,
        last_controlled_at_ms: None,
        pending_resync_revision: None,
        last_resynced_revision: None,
    }
}

/// Computes collapsed Island pill `(height, radius)` from `bar.height` (`24..=64`).
pub fn compute_collapsed_pill_metrics(bar_height: f64) -> (f64, f64) {
    let safe = if bar_height.is_finite() {
        bar_height.clamp(MIN_BAR_HEIGHT, MAX_BAR_HEIGHT)
    } else {
        DEFAULT_BAR_HEIGHT
    };
    let height = safe - ISLAND_TOP_OFFSET_LOGICAL * 2.0;
    let radius = ISLAND_MAX_RADIUS.min(height / 2.0);
    (height, radius)
}

/// Returns true when two active payloads belong to the same media app.
/// Prefers Windows AUMID (`source_app_id`) when both provide it, falling back to `app_name`.
pub fn same_media_app(a: &MediaPayload, b: &MediaPayload) -> bool {
    if a.status == PlaybackState::Idle || b.status == PlaybackState::Idle {
        return false;
    }
    let a_id = a.source_app_id.trim();
    let b_id = b.source_app_id.trim();
    if !a_id.is_empty() && !b_id.is_empty() {
        return a_id == b_id;
    }
    a.app_name.trim() == b.app_name.trim()
}

fn is_recently_controlled(state: &IslandControllerState, now_ms: u64) -> bool {
    let Some(controlled_at) = state.last_controlled_at_ms else {
        return false;
    };
    now_ms >= controlled_at && now_ms - controlled_at < CONTROL_GRACE_MS
}

fn is_protected_session(state: &IslandControllerState, now_ms: u64) -> bool {
    match state.display_media.status {
        PlaybackState::Playing => true,
        PlaybackState::Paused => is_recently_controlled(state, now_ms),
        PlaybackState::Idle => false,
    }
}

pub fn merge_cover_art(
    prev_cover_art: Option<Arc<ImageData>>,
    prev_art_revision: u64,
    payload_art_revision: u64,
    incoming_art: Option<Arc<ImageData>>,
    art_included: bool,
) -> (Option<Arc<ImageData>>, u64, bool) {
    if art_included {
        return (incoming_art, payload_art_revision, false);
    }
    if payload_art_revision == prev_art_revision {
        return (prev_cover_art, prev_art_revision, false);
    }
    (prev_cover_art, prev_art_revision, true)
}

fn update_pending_fallback(
    state: &IslandControllerState,
    payload: MediaPayload,
    incoming_art: Option<Arc<ImageData>>,
    art_included: bool,
    now_ms: u64,
    allow_resync: bool,
) -> PendingFallbackState {
    if payload.status == PlaybackState::Idle {
        let mut idle = idle_media_payload();
        idle.art_revision = payload.art_revision;
        return PendingFallbackState {
            media: idle,
            cover_art: None,
            art_revision: payload.art_revision,
            position_synced_at_ms: now_ms,
            needs_resync: false,
        };
    }

    let (base_art, base_rev) = match &state.pending_fallback {
        Some(fb) => (fb.cover_art.clone(), fb.art_revision),
        None => (state.display_cover_art.clone(), state.display_art_revision),
    };

    let (merged_art, merged_rev, needs_resync) = merge_cover_art(
        base_art,
        base_rev,
        payload.art_revision,
        incoming_art,
        art_included,
    );
    let cover_art = if needs_resync && state.pending_fallback.is_none() {
        None
    } else {
        merged_art
    };

    PendingFallbackState {
        art_revision: merged_rev,
        needs_resync: needs_resync
            && allow_resync
            && state.last_resynced_revision != Some(payload.art_revision),
        media: payload,
        cover_art,
        position_synced_at_ms: now_ms,
    }
}

/// Pure view priority state machine:
/// Priority: media (playing/paused or locked-open Hover) > timer > idle date (top bar) / hidden.
pub fn derive_island_view_state(
    status: PlaybackState,
    hovered: bool,
    hover_open_locked: bool,
    show_title: bool,
    timer_in_island: bool,
    primary_bar_on_top: bool,
) -> IslandViewState {
    if hovered && hover_open_locked {
        return IslandViewState {
            kind: IslandViewKind::Open,
            status,
        };
    }

    if status == PlaybackState::Idle {
        if timer_in_island {
            return IslandViewState {
                kind: IslandViewKind::Timer,
                status,
            };
        }
        return IslandViewState {
            kind: if primary_bar_on_top {
                if hovered {
                    IslandViewKind::DateExpanded
                } else {
                    IslandViewKind::Date
                }
            } else {
                IslandViewKind::Hidden
            },
            status,
        };
    }

    if hovered {
        return IslandViewState {
            kind: IslandViewKind::Open,
            status,
        };
    }

    IslandViewState {
        kind: if show_title {
            IslandViewKind::Compact
        } else {
            IslandViewKind::Pill
        },
        status,
    }
}

/// Advances timed transitions (idle/fallback grace expiry) at `now_ms`.
pub fn advance_island_timers(
    state: IslandControllerState,
    now_ms: u64,
) -> IslandControllerState {
    let Some(idle_since) = state.idle_since_ms else {
        return state;
    };
    if now_ms < idle_since.saturating_add(IDLE_GRACE_MS) {
        return state;
    }

    match state.pending_fallback {
        None => {
            let mut idle = idle_media_payload();
            idle.art_revision = state.display_art_revision;
            IslandControllerState {
                display_media: idle,
                display_cover_art: None,
                position_synced_at_ms: now_ms,
                idle_since_ms: None,
                grace_protects_fallback: false,
                pending_fallback: None,
                last_controlled_at_ms: None,
                pending_resync_revision: None,
                ..state
            }
        }
        Some(fb) if fb.media.status == PlaybackState::Idle => {
            let mut idle = idle_media_payload();
            idle.art_revision = fb.art_revision;
            IslandControllerState {
                display_media: idle,
                display_cover_art: None,
                display_art_revision: fb.art_revision,
                position_synced_at_ms: now_ms,
                idle_since_ms: None,
                grace_protects_fallback: false,
                pending_fallback: None,
                last_controlled_at_ms: None,
                pending_resync_revision: None,
                ..state
            }
        }
        Some(fb) => {
            let pending_resync_revision = if fb.needs_resync
                && state.last_resynced_revision != Some(fb.media.art_revision)
            {
                Some(fb.media.art_revision)
            } else {
                None
            };
            let hover_open_locked = if state.hovered {
                true
            } else {
                state.hover_open_locked
            };
            IslandControllerState {
                hover_open_locked,
                display_media: fb.media,
                display_cover_art: fb.cover_art,
                display_art_revision: fb.art_revision,
                position_synced_at_ms: fb.position_synced_at_ms,
                idle_since_ms: None,
                grace_protects_fallback: false,
                pending_fallback: None,
                last_controlled_at_ms: None,
                pending_resync_revision,
                ..state
            }
        }
    }
}

/// Applies an incoming media payload at `now_ms`.
/// - Short session losses (< IDLE_GRACE_MS) keep showing the last track and cover art.
/// - Track changes while Hover is open update in place.
pub fn reduce_media_payload(
    prev_state: IslandControllerState,
    payload: MediaPayload,
    incoming_art: Option<Arc<ImageData>>,
    art_included: bool,
    now_ms: u64,
    allow_resync: bool,
) -> IslandControllerState {
    let state = advance_island_timers(prev_state, now_ms);

    if payload.status == PlaybackState::Idle {
        if state.display_media.status == PlaybackState::Idle {
            let mut idle = idle_media_payload();
            idle.art_revision = payload.art_revision;
            return IslandControllerState {
                display_media: idle,
                display_cover_art: None,
                display_art_revision: payload.art_revision,
                position_synced_at_ms: now_ms,
                idle_since_ms: None,
                grace_protects_fallback: false,
                pending_fallback: None,
                last_controlled_at_ms: None,
                pending_resync_revision: None,
                ..state
            };
        }

        // Active -> idle: start (or continue) the grace period while keeping the last track visible.
        let grace_protects_fallback = if state.idle_since_ms.is_some() {
            state.grace_protects_fallback
        } else {
            is_protected_session(&state, now_ms)
        };
        let pending_fallback =
            update_pending_fallback(&state, payload, incoming_art, art_included, now_ms, allow_resync);
        return IslandControllerState {
            idle_since_ms: state.idle_since_ms.or(Some(now_ms)),
            grace_protects_fallback,
            pending_fallback: Some(pending_fallback),
            ..state
        };
    }

    // Incoming active (playing or paused) payload.
    let was_in_idle_grace = state.idle_since_ms.is_some();
    let different_app =
        state.display_media.status != PlaybackState::Idle && !same_media_app(&state.display_media, &payload);

    let should_hold_fallback = payload.status != PlaybackState::Playing
        && different_app
        && if was_in_idle_grace {
            state.grace_protects_fallback
        } else {
            is_protected_session(&state, now_ms)
        };

    if should_hold_fallback {
        let pending_fallback =
            update_pending_fallback(&state, payload, incoming_art, art_included, now_ms, allow_resync);
        return IslandControllerState {
            idle_since_ms: state.idle_since_ms.or(Some(now_ms)),
            grace_protects_fallback: true,
            pending_fallback: Some(pending_fallback),
            ..state
        };
    }

    let prev_status = state.display_media.status;

    let reuse_fallback_art = !art_included
        && state.pending_fallback.as_ref().is_some_and(|fb| {
            fb.media.status != PlaybackState::Idle
                && !fb.needs_resync
                && same_media_app(&fb.media, &payload)
                && fb.art_revision == payload.art_revision
        });

    let (merged_art, merged_rev, needs_resync) = if reuse_fallback_art {
        let fb = state.pending_fallback.as_ref().unwrap();
        (fb.cover_art.clone(), fb.art_revision, false)
    } else {
        merge_cover_art(
            state.display_cover_art.clone(),
            state.display_art_revision,
            payload.art_revision,
            incoming_art,
            art_included,
        )
    };

    let resolved_cover_art = if needs_resync && different_app {
        None
    } else {
        merged_art
    };
    let pending_resync_revision = if needs_resync
        && allow_resync
        && state.last_resynced_revision != Some(payload.art_revision)
    {
        Some(payload.art_revision)
    } else {
        None
    };
    let last_resynced_revision = if !allow_resync {
        Some(payload.art_revision)
    } else if pending_resync_revision.is_some() {
        state.last_resynced_revision
    } else {
        None
    };

    let hover_open_locked = if state.hovered {
        true
    } else {
        state.hover_open_locked
    };
    let last_controlled_at_ms = if different_app || prev_status == PlaybackState::Idle {
        None
    } else {
        state.last_controlled_at_ms
    };

    IslandControllerState {
        hover_open_locked,
        display_media: payload,
        display_cover_art: resolved_cover_art,
        display_art_revision: merged_rev,
        position_synced_at_ms: now_ms,
        idle_since_ms: None,
        grace_protects_fallback: false,
        pending_fallback: None,
        last_controlled_at_ms,
        pending_resync_revision,
        last_resynced_revision,
        ..state
    }
}

/// Applies a pointer hover transition (after any close delay) at `now_ms`.
pub fn reduce_hover_change(
    prev_state: IslandControllerState,
    hovered: bool,
    now_ms: u64,
) -> IslandControllerState {
    let state = advance_island_timers(prev_state, now_ms);

    if hovered {
        if state.display_media.status != PlaybackState::Idle {
            return IslandControllerState {
                hovered: true,
                hover_open_locked: true,
                ..state
            };
        }
        return IslandControllerState {
            hovered: true,
            ..state
        };
    }

    if !state.hovered && !state.hover_open_locked {
        return state;
    }

    IslandControllerState {
        hovered: false,
        hover_open_locked: false,
        ..state
    }
}

/// Returns true when a playback control click from Hover may be dispatched to the backend.
pub fn can_send_media_control(state: &IslandControllerState, now_ms: u64) -> bool {
    let effective = advance_island_timers(state.clone(), now_ms);
    effective.display_media.status != PlaybackState::Idle && effective.idle_since_ms.is_none()
}

/// Records that the user just triggered a playback control in Hover for the shown session.
pub fn reduce_hover_control(
    prev_state: IslandControllerState,
    now_ms: u64,
) -> IslandControllerState {
    let state = advance_island_timers(prev_state, now_ms);
    if state.display_media.status == PlaybackState::Idle || state.idle_since_ms.is_some() {
        return state;
    }
    IslandControllerState {
        last_controlled_at_ms: Some(now_ms),
        ..state
    }
}

/// Selects the current visual view state at `now_ms`.
pub fn select_island_view(
    state: &IslandControllerState,
    now_ms: u64,
    show_title: bool,
    timer_in_island: bool,
    primary_bar_on_top: bool,
) -> IslandViewState {
    let effective = advance_island_timers(state.clone(), now_ms);
    derive_island_view_state(
        effective.display_media.status,
        effective.hovered,
        effective.hover_open_locked,
        show_title,
        timer_in_island,
        primary_bar_on_top,
    )
}

/// Returns the monotonic timestamp (ms) when the idle/fallback grace timer expires, or `None`.
pub fn next_island_deadline_ms(state: &IslandControllerState, now_ms: u64) -> Option<u64> {
    let idle_since = state.idle_since_ms?;
    let deadline = idle_since.saturating_add(IDLE_GRACE_MS);
    Some(deadline.max(now_ms))
}

/// Advances playback position smoothly while playing without high-rate polling.
pub fn interpolate_position_ms(
    position_ms: u64,
    duration_ms: u64,
    elapsed_since_sync_ms: u64,
    status: PlaybackState,
    playback_rate: f64,
) -> u64 {
    let mut current = position_ms;
    if status == PlaybackState::Playing {
        let rate = if playback_rate.is_finite() && playback_rate > 0.0 {
            playback_rate
        } else {
            1.0
        };
        let delta = ((elapsed_since_sync_ms as f64) * rate).floor().max(0.0) as u64;
        current = current.saturating_add(delta);
    }
    if duration_ms > 0 {
        current.min(duration_ms)
    } else {
        current
    }
}

pub fn compute_progress_percent(position_ms: u64, duration_ms: u64) -> f64 {
    if duration_ms == 0 || position_ms == 0 {
        return 0.0;
    }
    ((position_ms as f64 / duration_ms as f64) * 100.0).clamp(0.0, 100.0)
}

pub fn compute_progress_fraction(position_ms: u64, duration_ms: u64) -> f32 {
    (compute_progress_percent(position_ms, duration_ms) / 100.0) as f32
}

/// "artist · app" under `title`; a part that would repeat the title or the other part is left
/// out (media.rs has already removed raw ids from all three).
pub fn format_media_subtitle(title: &str, artist: &str, app_name: &str) -> String {
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b.trim());
    let title = title.trim();
    let clean_artist = Some(artist.trim()).filter(|a| !same(a, title)).unwrap_or("");
    let clean_app = Some(app_name.trim()).filter(|a| !same(a, title) && !same(a, clean_artist)).unwrap_or("");
    match (!clean_artist.is_empty(), !clean_app.is_empty()) {
        (true, true) => format!("{clean_artist} · {clean_app}"),
        (true, false) => clean_artist.to_string(),
        (false, true) => clean_app.to_string(),
        (false, false) => String::new(),
    }
}

pub fn format_media_title(media: &MediaPayload) -> String {
    if media.status == PlaybackState::Idle {
        return "nothing playing".to_string();
    }
    if !media.title.is_empty() {
        media.title.clone()
    } else if !media.app_name.is_empty() {
        media.app_name.clone()
    } else {
        "Now playing".to_string()
    }
}

#[cfg(test)]
pub fn compute_hit_rect_for_view(
    kind: IslandViewKind,
    stage_width: f64,
    bar_height: f64,
) -> IslandHitRect {
    let w = if stage_width.is_finite() && stage_width > 0.0 {
        stage_width
    } else {
        ISLAND_LOGICAL_WIDTH
    };
    let (height, radius) = compute_collapsed_pill_metrics(bar_height);
    match kind {
        IslandViewKind::Hidden => IslandHitRect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            radius: 0.0,
            expands_to_open: false,
            is_open: false,
        },
        IslandViewKind::Date => IslandHitRect {
            x: ((w - ISLAND_IDLE_WIDTH) / 2.0).max(0.0),
            y: 0.0,
            width: ISLAND_IDLE_WIDTH,
            height: ISLAND_IDLE_HEIGHT,
            radius: ISLAND_IDLE_RADIUS,
            expands_to_open: false,
            is_open: false,
        },
        IslandViewKind::DateExpanded => IslandHitRect {
            x: ((w - ISLAND_DATE_WIDTH) / 2.0).max(0.0),
            y: 0.0,
            width: ISLAND_DATE_WIDTH,
            height,
            radius,
            expands_to_open: false,
            is_open: false,
        },
        IslandViewKind::Compact => IslandHitRect {
            x: ((w - ISLAND_COMPACT_WIDTH) / 2.0).max(0.0),
            y: ISLAND_TOP_OFFSET_LOGICAL,
            width: ISLAND_COMPACT_WIDTH,
            height,
            radius,
            expands_to_open: true,
            is_open: false,
        },
        IslandViewKind::Pill => IslandHitRect {
            x: ((w - PILL_WIDTH) / 2.0).max(0.0),
            y: ISLAND_TOP_OFFSET_LOGICAL,
            width: PILL_WIDTH,
            height: PILL_HEIGHT,
            radius: PILL_RADIUS,
            expands_to_open: true,
            is_open: false,
        },
        IslandViewKind::Timer => IslandHitRect {
            x: ((w - ISLAND_COMPACT_WIDTH) / 2.0).max(0.0),
            y: ISLAND_TOP_OFFSET_LOGICAL,
            width: ISLAND_COMPACT_WIDTH,
            height,
            radius,
            expands_to_open: false,
            is_open: false,
        },
        IslandViewKind::Open => IslandHitRect {
            x: ((w - OPEN_LOGICAL_WIDTH) / 2.0).max(0.0),
            y: ISLAND_TOP_OFFSET_LOGICAL,
            width: OPEN_LOGICAL_WIDTH,
            height: OPEN_LOGICAL_HEIGHT,
            radius: OPEN_LOGICAL_RADIUS,
            expands_to_open: true,
            is_open: true,
        },
    }
}

/// Computes wall-clock delay (ms) until the next whole-second playback tick,
/// or `None` when playback has reached the end of the track.
pub fn next_progress_tick_delay_ms(
    position_ms: u64,
    duration_ms: u64,
    playback_rate: f64,
) -> Option<u64> {
    if duration_ms > 0 && position_ms >= duration_ms {
        return None;
    }
    let rate = if playback_rate.is_finite() && playback_rate > 0.0 {
        playback_rate
    } else {
        1.0
    };
    let next_whole_sec_ms = (position_ms / 1000 + 1) * 1000;
    let remaining_media_ms = next_whole_sec_ms.saturating_sub(position_ms).max(1);
    let wall_ms = ((remaining_media_ms as f64) / rate).ceil() as u64 + 16;
    Some(wall_ms.clamp(100, 1000))
}

/// True only when progress bar updates should run: Hover (`Open`) is visible and playing.
pub fn should_run_island_progress_loop(
    view_kind: IslandViewKind,
    view_status: PlaybackState,
    media_status: PlaybackState,
    visible: bool,
) -> bool {
    visible
        && view_kind == IslandViewKind::Open
        && view_status != PlaybackState::Idle
        && media_status == PlaybackState::Playing
}

/// True only when the equaliser loop should run: visible, playing, and showing equaliser bars.
pub fn should_animate_island_equaliser(
    view_kind: IslandViewKind,
    view_status: PlaybackState,
    visible: bool,
) -> bool {
    visible
        && view_status == PlaybackState::Playing
        && matches!(view_kind, IslandViewKind::Compact | IslandViewKind::Pill)
}

/// Formats local date for the idle Island pill (e.g. `"Fri 11 Dec"`, single-digit day `"Mon 5 Jan"`).
pub fn format_island_short_date(st: &SYSTEMTIME) -> String {
    let day_name = SHORT_DAYS[(st.wDayOfWeek as usize).min(6)];
    let month_name = SHORT_MONTHS[(st.wMonth.saturating_sub(1) as usize).min(11)];
    format!("{day_name} {} {month_name}", st.wDay)
}

/// Milliseconds until just past the next local midnight (00:00:00.050), so the idle date pill
/// needs zero periodic wakeups during the day.
pub fn ms_until_next_midnight(st: &SYSTEMTIME) -> u32 {
    let h = (st.wHour as u64).min(23);
    let m = (st.wMinute as u64).min(59);
    let s = (st.wSecond as u64).min(59);
    let ms = (st.wMilliseconds as u64).min(999);
    let elapsed_ms = ((h * 3600 + m * 60 + s) * 1000) + ms;
    let day_ms: u64 = 86_400_000;
    day_ms.saturating_sub(elapsed_ms).saturating_add(50).clamp(50, day_ms) as u32
}

pub fn format_pomodoro_phase(phase: PomodoroPhase) -> &'static str {
    match phase {
        PomodoroPhase::Focus => "Focus",
        PomodoroPhase::Break => "Break",
        PomodoroPhase::LongBreak => "Long break",
    }
}

/// Formats Pomodoro remaining milliseconds as `MM:SS` (rounding up fractional seconds).
pub fn format_pomodoro_time(remaining_ms: u64) -> String {
    let total_secs = remaining_ms.div_ceil(1000);
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

pub fn is_pomodoro_visible_in_island(payload: &PomodoroPayload) -> bool {
    payload.island_visible
        && payload.show_in_island
        && matches!(
            payload.status,
            PomodoroStatus::Running | PomodoroStatus::Finished
        )
}

// ---------------------------------------------------------------------------
// Motion math: spring size ease & 4-bar equaliser waveform (pure, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PillGeometry {
    pub width: f32,
    pub height: f32,
    pub radius: f32,
}

impl PillGeometry {
    pub fn for_view(kind: IslandViewKind, bar_height: f64) -> Self {
        let (h, r) = compute_collapsed_pill_metrics(bar_height);
        match kind {
            IslandViewKind::Hidden | IslandViewKind::Date => Self {
                width: ISLAND_IDLE_WIDTH as f32,
                height: ISLAND_IDLE_HEIGHT as f32,
                radius: ISLAND_IDLE_RADIUS as f32,
            },
            IslandViewKind::DateExpanded => Self {
                width: ISLAND_DATE_WIDTH as f32,
                height: h as f32,
                radius: r as f32,
            },
            IslandViewKind::Compact | IslandViewKind::Timer => Self {
                width: ISLAND_COMPACT_WIDTH as f32,
                height: h as f32,
                radius: r as f32,
            },
            IslandViewKind::Pill => Self {
                width: PILL_WIDTH as f32,
                height: PILL_HEIGHT as f32,
                radius: PILL_RADIUS as f32,
            },
            IslandViewKind::Open => Self {
                width: OPEN_LOGICAL_WIDTH as f32,
                height: OPEN_LOGICAL_HEIGHT as f32,
                radius: OPEN_LOGICAL_RADIUS as f32,
            },
        }
    }

    pub fn lerp(self, other: Self, t: f32) -> Self {
        let c = t.clamp(0.0, 1.0);
        Self {
            width: self.width + (other.width - self.width) * c,
            height: self.height + (other.height - self.height) * c,
            radius: self.radius + (other.radius - self.radius) * c,
        }
    }

    pub fn approx_eq(self, other: Self) -> bool {
        (self.width - other.width).abs() < 0.05
            && (self.height - other.height).abs() < 0.05
            && (self.radius - other.radius).abs() < 0.05
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SizeEaseState {
    from: PillGeometry,
    target: PillGeometry,
    initialized: bool,
    transitioning: bool,
}

impl SizeEaseState {
    pub fn new(initial: PillGeometry) -> Self {
        Self {
            from: initial,
            target: initial,
            initialized: false,
            transitioning: false,
        }
    }

    pub fn is_transitioning(&self) -> bool {
        self.transitioning
    }

    pub fn snap(&mut self, geom: PillGeometry) {
        self.from = geom;
        self.target = geom;
        self.initialized = true;
        self.transitioning = false;
    }

    /// Sets the target pill size. Returns `true` when a spring transition starts.
    pub fn set_target(
        &mut self,
        next: PillGeometry,
        animations_enabled: bool,
        current_progress: f32,
    ) -> bool {
        if !self.initialized || !animations_enabled {
            self.snap(next);
            return false;
        }
        if self.target.approx_eq(next) {
            return false;
        }
        let cur = if self.transitioning {
            self.from.lerp(self.target, spring_progress(current_progress))
        } else {
            self.target
        };
        self.from = cur;
        self.target = next;
        self.transitioning = true;
        true
    }

    pub fn current(&self, animations_enabled: bool, progress: f32) -> PillGeometry {
        if !self.transitioning || !animations_enabled || progress >= 1.0 {
            self.target
        } else {
            self.from.lerp(self.target, spring_progress(progress))
        }
    }

    pub fn finish_if_done(&mut self, animations_enabled: bool, raw_progress: f32) {
        if self.transitioning && (!animations_enabled || raw_progress >= 1.0) {
            self.from = self.target;
            self.transitioning = false;
        }
    }
}

// Normalized step response of a critically damped spring. At the finite
// settling deadline it lands exactly on the target and the animation timer stops.
pub(crate) fn spring_progress(progress: f32) -> f32 {
    let response = |time: f32| 1.0 - (1.0 + time) * (-time).exp();
    response(progress.clamp(0.0, 1.0) * 8.0) / response(8.0)
}

/// Computes the four equaliser bar heights (`0.0..=1.0`) matching `src/styles.css`:
/// - Playing + animations on (`Some(t)`): `0.9s ease-in-out infinite alternate` between `0.25..=1.0`,
///   with phase offsets `[0.0, 0.5, 0.2, 0.7]`.
/// - Playing + reduced motion (`None`): static `[0.55, 0.95, 0.45, 0.75]`.
/// - Paused / idle: still `[0.30, 0.30, 0.30, 0.30]`.
pub fn equaliser_bar_fractions(status: PlaybackState, elapsed_secs: Option<f32>) -> [f32; 4] {
    if status != PlaybackState::Playing {
        return [0.30, 0.30, 0.30, 0.30];
    }
    let Some(t) = elapsed_secs else {
        return [0.55, 0.95, 0.45, 0.75];
    };
    const DELAYS: [f32; 4] = [0.0, 0.5, 0.2, 0.7];
    let mut out = [0.25f32; 4];
    for (slot, &delay) in out.iter_mut().zip(DELAYS.iter()) {
        let phase = ((t.max(0.0) + delay) % 1.8) / 0.9;
        let tri = if phase <= 1.0 { phase } else { 2.0 - phase };
        let eased = 0.5 - 0.5 * (tri * PI).cos();
        *slot = 0.25 + 0.75 * eased;
    }
    out
}

// ---------------------------------------------------------------------------
// Shared Direct2D rendering (used by live native Island AND offscreen gallery)
// ---------------------------------------------------------------------------

pub struct IslandPaintInput<'a> {
    pub view: IslandViewState,
    pub pill_geom: PillGeometry,
    pub flat_top: bool,
    pub is_animating_size: bool,
    pub hover_backing_open: bool,
    pub short_date: &'a str,
    pub media: &'a MediaPayload,
    pub cover_art: Option<&'a ImageData>,
    pub display_position_ms: u64,
    pub pomodoro: &'a PomodoroPayload,
    pub eq_elapsed_secs: Option<f32>,
    pub hovered_button: Option<MediaAction>,
}

/// Paints the Island onto `painter` inside a logical `stage_size` (480x200) and optionally
/// populates `hits` for live Win32 pointer hit-testing.
#[cfg(test)]
pub fn paint_island_scene(
    painter: &Painter<'_>,
    theme: &Theme,
    stage_size: Size,
    input: &IslandPaintInput<'_>,
    hits: Option<&mut HitMap>,
) -> Result<()> {
    paint_island_scene_inner(painter, theme, stage_size, input, hits, false)
}

fn paint_island_scene_inner(
    painter: &Painter<'_>,
    theme: &Theme,
    stage_size: Size,
    input: &IslandPaintInput<'_>,
    mut hits: Option<&mut HitMap>,
    comp_blur: bool,
) -> Result<()> {
    if input.view.kind == IslandViewKind::Hidden {
        return Ok(());
    }

    let pal = &theme.palette;
    let g = input.pill_geom;
    let top_y = island_top_offset(input.flat_top) as f32;
    let pill = Rect::new(
        (stage_size.width - g.width) * 0.5,
        top_y,
        g.width,
        g.height,
    );

    // 1. Live window hit-capture backing (alpha=1/255 in the top-edge bridge and across the full
    //    open Hover region during spring expansion).
    //    Skipped on CompositionWindow where SetWindowRgn provides the hit region directly.
    if let Some(hit_map) = hits.as_deref_mut() {
        if input.hover_backing_open {
            let open_r = open_visible_rect_for(input.flat_top);
            let open_rect = Rect::new(
                open_r.x as f32,
                open_r.y as f32,
                open_r.width as f32,
                open_r.height as f32,
            );
            let bridge_rect = if input.flat_top {
                Rect::new(open_rect.x, 0.0, open_rect.width, open_r.radius as f32)
            } else {
                let bridge_r = open_top_bridge_rect();
                Rect::new(
                    bridge_r.x as f32,
                    bridge_r.y as f32,
                    bridge_r.width as f32,
                    bridge_r.height as f32,
                )
            };
            if !comp_blur {
                painter.fill_rect(bridge_rect, HIT_BACKING_COLOR)?;
                if input.flat_top {
                    painter.fill_bottom_rounded_rect(open_rect, open_r.radius as f32, HIT_BACKING_COLOR)?;
                } else {
                    painter.fill_rounded_rect(open_rect, open_r.radius as f32, HIT_BACKING_COLOR)?;
                }
            }
            let (bridge_id, bridge_cursor) = if input.flat_top {
                (HIT_HOVER_CARD, CursorKind::Hand)
            } else {
                (HIT_HOVER_INERT, CursorKind::Arrow)
            };
            hit_map.push_rect(bridge_id, bridge_rect, bridge_cursor);
            hit_map.push_rounded(
                HIT_HOVER_CARD,
                open_rect,
                open_r.radius as f32,
                CursorKind::Hand,
            );
        } else if matches!(
            input.view.kind,
            IslandViewKind::Compact | IslandViewKind::Pill
        ) {
            let top_strip = Rect::new(
                pill.x,
                0.0,
                pill.width,
                (pill.y + g.radius).min(pill.bottom()),
            );
            if !comp_blur && !input.flat_top {
                painter.fill_rect(
                    Rect::new(pill.x, 0.0, pill.width, pill.y + 1.0),
                    HIT_BACKING_COLOR,
                )?;
            }
            hit_map.push_rect(HIT_COLLAPSED, top_strip, CursorKind::Arrow);
            hit_map.push_rounded(HIT_COLLAPSED, pill, g.radius, CursorKind::Arrow);
        } else if matches!(
            input.view.kind,
            IslandViewKind::Date | IslandViewKind::DateExpanded | IslandViewKind::Timer
        ) && !comp_blur
            && !input.flat_top
        {
            // Keep the 5px top-edge bridge hit-testable in Solid/layered mode on non-top edges.
            painter.fill_rect(
                Rect::new(pill.x, 0.0, pill.width, pill.y + 1.0),
                HIT_BACKING_COLOR,
            )?;
        }
        // Date, DateExpanded and Timer never push HIT_COLLAPSED, so pointing never opens Music Hover.
    }

    // 2. Pill surface fill
    let fill = if comp_blur {
        pal.island_blurred_surface()
    } else {
        pal.surface()
    };
    if input.flat_top {
        painter.fill_bottom_rounded_rect(pill, g.radius, fill)?;
    } else {
        painter.fill_rounded_rect(pill, g.radius, fill)?;
    }

    // 3. Pill interior content (strictly clipped to animated shape during spring motion)
    let mut draw_interior = |p: &Painter<'_>| -> Result<()> {
        match input.view.kind {
            IslandViewKind::Hidden => Ok(()),
            IslandViewKind::Date => paint_date_content(p, theme, pill, input.short_date, false),
            IslandViewKind::DateExpanded => paint_date_content(p, theme, pill, input.short_date, true),
            IslandViewKind::Timer => paint_timer_content(p, theme, pill, input.pomodoro),
            IslandViewKind::Compact => paint_compact_content(p, theme, pill, input),
            IslandViewKind::Pill => paint_eq_pill_content(p, theme, pill, input),
            IslandViewKind::Open => MusicPanel::default().draw(
                p,
                hits.as_deref_mut(),
                MusicScene { theme, pill, input },
            ),
        }
    };

    if input.is_animating_size {
        if input.flat_top {
            painter.with_bottom_rounded_clip(pill, g.radius, draw_interior)?;
        } else {
            painter.with_rounded_clip(pill, g.radius, draw_interior)?;
        }
    } else {
        draw_interior(painter)?;
    }

    // 4. Crisp 1px inside border over content (three visible sides for top-edge notch)
    if input.flat_top {
        painter.stroke_bottom_rounded_rect(pill, g.radius, 1.0, pal.line)?;
    } else {
        painter.stroke_rounded_rect(pill, g.radius, 1.0, pal.line)?;
    }

    Ok(())
}

fn paint_date_content(
    painter: &Painter<'_>,
    theme: &Theme,
    pill: Rect,
    short_date: &str,
    show_text: bool,
) -> Result<()> {
    // Idle capsule (64x18): plain empty notch (no red dot, no text).
    if !show_text && pill.width <= 80.0 {
        return Ok(());
    }
    let pal = &theme.palette;
    let dot_d = spacing::ISLAND_DOT_SIZE;
    if short_date.is_empty() {
        return painter.fill_circle(
            Point::new(pill.x + pill.width * 0.5, pill.y + pill.height * 0.5),
            dot_d * 0.5,
            pal.accent,
        );
    }
    let pad_x = 11.0;
    let gap = 8.0;
    let max_text_w = (pill.width - pad_x * 2.0 - dot_d - gap).max(0.0);
    let (measured_w, _) = painter
        .measure_text(
            short_date,
            theme.text.island_pill,
            TextOptions::single_line(),
            max_text_w.max(1.0),
            pill.height,
        )
        .unwrap_or((64.0, 14.0));
    let text_w = measured_w.ceil().min(max_text_w);
    let total_w = dot_d + gap + text_w;
    let start_x = pill.x + ((pill.width - total_w) * 0.5).max(pad_x);

    painter.fill_circle(
        Point::new(start_x + dot_d * 0.5, pill.y + pill.height * 0.5),
        dot_d * 0.5,
        pal.accent,
    )?;
    painter.draw_text(
        short_date,
        Rect::new(start_x + dot_d + gap, pill.y, max_text_w, pill.height),
        theme.text.island_pill,
        pal.ink,
        TextOptions::single_line(),
    )
}

fn paint_timer_content(
    painter: &Painter<'_>,
    theme: &Theme,
    pill: Rect,
    pomodoro: &PomodoroPayload,
) -> Result<()> {
    let pal = &theme.palette;
    let pad_x = 11.0;
    let dot_d = spacing::ISLAND_DOT_SIZE;
    let gap = 8.0;
    let phase_label = format_pomodoro_phase(pomodoro.phase);
    let time_text = format_pomodoro_time(pomodoro.remaining_ms);
    let timer_mono = TypeStyle::mono(11.0_f32.min(theme.bar.island_font_size), 1.0);

    let (time_measured_w, _) = painter
        .measure_text(
            &time_text,
            timer_mono,
            TextOptions::single_line(),
            80.0,
            pill.height,
        )
        .unwrap_or((36.0, 12.0));
    let time_w = (time_measured_w.ceil() + 2.0).min((pill.width - pad_x * 2.0).max(0.0));
    let time_x = pill.right() - pad_x - time_w;

    painter.fill_circle(
        Point::new(pill.x + pad_x + dot_d * 0.5, pill.y + pill.height * 0.5),
        dot_d * 0.5,
        pal.accent,
    )?;

    let phase_x = pill.x + pad_x + dot_d + gap;
    let phase_w = (time_x - gap - phase_x).max(0.0);
    if phase_w > 1.0 {
        painter.draw_text(
            phase_label,
            Rect::new(phase_x, pill.y, phase_w, pill.height),
            theme.text.island_pill,
            pal.ink,
            TextOptions::single_line(),
        )?;
    }

    painter.draw_text(
        &time_text,
        Rect::new(time_x, pill.y, time_w, pill.height),
        timer_mono,
        pal.ink,
        TextOptions {
            align: TextAlign::End,
            valign: VertAlign::Center,
            ..TextOptions::single_line()
        },
    )
}

fn paint_compact_content(
    painter: &Painter<'_>,
    theme: &Theme,
    pill: Rect,
    input: &IslandPaintInput<'_>,
) -> Result<()> {
    let pal = &theme.palette;
    let m = &theme.bar;
    let pad_x = 10.0;
    let gap = 8.0;

    let art_sz = m.island_art_size.min((pill.height - 4.0).max(6.0));
    let art_r = m.island_art_radius;
    let art_rect = Rect::new(
        pill.x + pad_x,
        pill.y + (pill.height - art_sz) * 0.5,
        art_sz,
        art_sz,
    );
    painter.fill_rounded_rect(art_rect, art_r, pal.line)?;
    if input.view.status != PlaybackState::Idle {
        if let Some(img) = input.cover_art {
            painter.draw_image(img, art_rect, art_r)?;
        }
    }

    let eq_w = spacing::ISLAND_EQ_BAR_W * 4.0 + spacing::ISLAND_EQ_BAR_GAP * 3.0; // 21px
    let eq_h = m.island_eq_height.min((pill.height - 4.0).max(4.0));
    let eq_rect = Rect::new(
        pill.right() - pad_x - eq_w,
        pill.y + (pill.height - eq_h) * 0.5,
        eq_w,
        eq_h,
    );
    let eq_color = if input.view.status == PlaybackState::Playing {
        pal.accent
    } else {
        pal.muted
    };
    let bars = equaliser_bar_fractions(input.view.status, input.eq_elapsed_secs);
    painter.draw_equaliser(eq_rect, bars, eq_color)?;

    let title_x = art_rect.right() + gap;
    let title_w = (eq_rect.x - gap - title_x).max(0.0);
    if title_w > 1.0 {
        let title = if input.view.status == PlaybackState::Idle {
            "nothing playing".to_string()
        } else {
            format_media_title(input.media)
        };
        painter.draw_text(
            &title,
            Rect::new(title_x, pill.y, title_w, pill.height),
            theme.text.island_pill,
            pal.ink,
            TextOptions::single_line(),
        )?;
    }
    Ok(())
}

fn paint_eq_pill_content(
    painter: &Painter<'_>,
    theme: &Theme,
    pill: Rect,
    input: &IslandPaintInput<'_>,
) -> Result<()> {
    let pal = &theme.palette;
    let eq_w = spacing::ISLAND_EQ_BAR_W * 4.0 + spacing::ISLAND_EQ_BAR_GAP * 3.0;
    let eq_h = theme.bar.island_eq_height.min((pill.height - 4.0).max(4.0));
    let eq_rect = Rect::new(
        pill.x + (pill.width - eq_w) * 0.5,
        pill.y + (pill.height - eq_h) * 0.5,
        eq_w,
        eq_h,
    );
    let eq_color = if input.view.status == PlaybackState::Playing {
        pal.accent
    } else {
        pal.muted
    };
    let bars = equaliser_bar_fractions(input.view.status, input.eq_elapsed_secs);
    painter.draw_equaliser(eq_rect, bars, eq_color)
}


#[derive(Default)]
struct MusicPanel {
    open: bool,
    latched: bool,
    watch: Option<crate::rail::DismissHooks>,
}

struct MusicScene<'a> {
    theme: &'a Theme,
    pill: Rect,
    input: &'a IslandPaintInput<'a>,
}

impl Panel for MusicPanel {
    type Scene<'a> = MusicScene<'a>;

    fn open(&mut self) {
        self.open = true;
    }

    fn close(&mut self) {
        self.open = false;
        self.latched = false;
        self.watch = None;
    }

    fn draw(&self, painter: &Painter<'_>, hits: Option<&mut HitMap>, scene: MusicScene<'_>) -> Result<()> {
        let pal = scene.theme.palette;
        // The same icon row and tooltip as the Island Panel, so hover and click look alike.
        let tabs = active_tabs();
        let hovered = HOVERED_TAB.with(|h| h.get());
        let cells: Vec<(crate::ui::panel::PanelId, Rect)> = tabs
            .iter()
            .enumerate()
            .map(|(slot, tab)| {
                let cell = tab_cell_in(slot, tabs.len(), scene.pill.width);
                (*tab, Rect::new(scene.pill.x + cell.x, scene.pill.y + cell.y, cell.width, cell.height))
            })
            .collect();
        for (tab, cell) in &cells {
            let selected = *tab == crate::ui::panel::PanelId::Music;
            painter.draw_glyph(
                tab.glyph(),
                Rect::new(cell.x, cell.y, cell.width, 24.0),
                15.0,
                if selected || hovered == Some(*tab) { pal.ink } else { pal.text_muted },
            )?;
            if selected {
                painter.fill_rounded_rect(Rect::new(cell.x + cell.width / 2.0 - 2.0, cell.bottom() - 4.0, 4.0, 4.0), 2.0, pal.accent)?;
            }
        }
        let open_hits = paint_open_content(painter, scene.theme, scene.pill, scene.input)?;
        if let Some(hits) = hits {
            let visible = |rect: Rect| rect.x >= scene.pill.x
                && rect.right() <= scene.pill.right() && rect.bottom() <= scene.pill.bottom();
            for (tab, cell) in &cells {
                let index = crate::ui::panel::PanelId::ALL.iter().position(|x| x == tab).unwrap_or(0);
                if visible(*cell) {
                    hits.push_rect(TAB_ID + index as u32, *cell, CursorKind::Hand);
                }
            }
            if visible(open_hits.progress) {
                hits.push_rect(HIT_HOVER_INERT, open_hits.progress, CursorKind::Arrow);
            }
            for (id, rect, enabled) in open_hits.controls {
                if !visible(rect) {
                    continue;
                }
                if enabled {
                    hits.push_rounded(id, rect, radii::CONTROL_BTN, CursorKind::Hand);
                } else if id != HIT_AUDIO {
                    hits.push_rounded(HIT_HOVER_INERT, rect, radii::CONTROL_BTN, CursorKind::Arrow);
                }
            }
        }
        if let Some((tab, cell)) = cells.iter().find(|(tab, _)| Some(*tab) == hovered) {
            let label = tab.label();
            let text_w = painter
                .measure_text(label, scene.theme.text.tooltip, TextOptions::single_line(), scene.pill.width, 24.0)
                .map_or(72.0, |(w, _)| w);
            let local = Rect::new(cell.x - scene.pill.x, cell.y - scene.pill.y, cell.width, cell.height);
            let tip = tab_tooltip_rect(local, text_w, scene.pill.width);
            let tip = Rect::new(scene.pill.x + tip.x, scene.pill.y + tip.y, tip.width, tip.height);
            painter.fill_rounded_rect(tip, 8.0, pal.solid)?;
            painter.stroke_rounded_rect(tip, 8.0, 1.0, pal.line)?;
            let opts = TextOptions { align: TextAlign::Center, valign: VertAlign::Center, ..TextOptions::single_line() };
            painter.draw_text(label, tip, scene.theme.text.tooltip, pal.ink, opts)?;
        }
        Ok(())
    }

    fn action(&mut self, id: u32) {
        if self.open && id == HIT_MUSIC_TAB {
            self.latched = true;
        }
    }

    fn event(&mut self, event: PointerEvent) {
        if let PointerEvent::Click { id, .. } = event {
            self.action(id);
        }
    }

    fn holds_open(&self) -> bool {
        self.latched
    }
}

pub(crate) fn dismiss_panel() {
    close_tab();
    ISLAND_HOST.with(|slot| {
        if let Some(host) = slot.borrow().as_ref() {
            let mut state = host.state.borrow_mut();
            state.music_panel.close();
            state.controller = reduce_hover_change(state.controller.clone(), false, monotonic_now_ms());
        }
    });
    sync_island_state_on_main_thread();
}

struct OpenContentHits {
    controls: [(u32, Rect, bool); 4],
    progress: Rect,
}

fn paint_open_content(
    painter: &Painter<'_>,
    theme: &Theme,
    pill: Rect,
    input: &IslandPaintInput<'_>,
) -> Result<OpenContentHits> {
    let pal = &theme.palette;
    let is_idle = input.view.status == PlaybackState::Idle;
    let is_playing = input.view.status == PlaybackState::Playing;

    // Anchor internal layout to the full 360x160 Hover coordinates centred on `pill` so the spring
    // ease clips cleanly into/out of Hover without squashing text or buttons.
    let card_w = OPEN_LOGICAL_WIDTH as f32;
    let card_x = pill.x + (pill.width - card_w) * 0.5;
    let inner_x = card_x + 16.0;
    let inner_w = card_w - 32.0; // 328px
    let top_y = pill.y + 42.0;

    // 1. Header row: 46px cover art + title (13/600) & "artist · app" (12/400 muted)
    let art_sz = spacing::ISLAND_COVER_LG;
    let art_rect = Rect::new(inner_x, top_y, art_sz, art_sz);
    painter.fill_rounded_rect(art_rect, radii::COVER_LG, pal.line)?;
    if !is_idle {
        if let Some(img) = input.cover_art {
            painter.draw_image(img, art_rect, radii::COVER_LG)?;
        }
    }

    let meta_x = inner_x + art_sz + 12.0;
    let meta_w = (inner_w - art_sz - 12.0).max(0.0);
    let title = if is_idle {
        "nothing playing".to_string()
    } else {
        format_media_title(input.media)
    };
    let subtitle = if is_idle {
        String::new()
    } else {
        format_media_subtitle(&title, &input.media.artist, &input.media.app_name)
    };

    if subtitle.is_empty() {
        let title_h = 18.0;
        let title_y = top_y + (art_sz - title_h) * 0.5;
        painter.draw_text(
            &title,
            Rect::new(meta_x, title_y, meta_w, title_h),
            theme.text.island_title,
            pal.ink,
            TextOptions::single_line(),
        )?;
    } else {
        let title_h = 18.0;
        let sub_h = 16.5;
        let total_h = title_h + sub_h;
        let start_y = top_y + (art_sz - total_h) * 0.5;
        painter.draw_text(
            &title,
            Rect::new(meta_x, start_y, meta_w, title_h),
            theme.text.island_title,
            pal.ink,
            TextOptions::single_line(),
        )?;
        painter.draw_text(
            &subtitle,
            Rect::new(meta_x, start_y + title_h, meta_w, sub_h),
            theme.text.island_subtitle,
            pal.text_muted,
            TextOptions::single_line(),
        )?;
    }

    // 2. Progress row: elapsed mono + 3px accent line + total mono
    let bar_y = top_y + art_sz + 10.0;
    let bar_h = 14.0;
    let elapsed_text = if is_idle {
        "--:--".to_string()
    } else {
        crate::media::format_media_time(input.display_position_ms)
    };
    let total_text = if !is_idle && input.media.duration_ms > 0 {
        crate::media::format_media_time(input.media.duration_ms)
    } else {
        "--:--".to_string()
    };

    let (el_w, _) = painter
        .measure_text(
            &elapsed_text,
            theme.text.island_mono,
            TextOptions::single_line(),
            80.0,
            bar_h,
        )
        .unwrap_or((34.0, 12.0));
    let (tot_w, _) = painter
        .measure_text(
            &total_text,
            theme.text.island_mono,
            TextOptions::single_line(),
            80.0,
            bar_h,
        )
        .unwrap_or((34.0, 12.0));
    let left_w = el_w.ceil().max(28.0);
    let right_w = tot_w.ceil().max(28.0);

    painter.draw_text(
        &elapsed_text,
        Rect::new(inner_x, bar_y, left_w, bar_h),
        theme.text.island_mono,
        pal.text_muted,
        TextOptions::single_line(),
    )?;
    painter.draw_text(
        &total_text,
        Rect::new(inner_x + inner_w - right_w, bar_y, right_w, bar_h),
        theme.text.island_mono,
        pal.text_muted,
        TextOptions {
            align: TextAlign::End,
            valign: VertAlign::Center,
            ..TextOptions::single_line()
        },
    )?;

    let track_x = inner_x + left_w + 8.0;
    let track_w = (inner_w - left_w - right_w - 16.0).max(8.0);
    let track_y = bar_y + (bar_h - spacing::PROGRESS_HEIGHT) * 0.5;
    let progress_frac = if is_idle {
        0.0
    } else {
        compute_progress_fraction(input.display_position_ms, input.media.duration_ms)
    };
    painter.draw_progress_line(
        Rect::new(track_x, track_y, track_w, spacing::PROGRESS_HEIGHT),
        progress_frac,
        pal.line,
        pal.accent,
    )?;

    // 3. Control buttons row: Prev / Play-Pause / Next (32x28 targets, 20px gap, 14x14 icons)
    let ctl_y = bar_y + bar_h + 6.0;
    let btn_w = 32.0;
    let btn_h = 28.0;
    let btn_gap = 20.0;
    let total_ctl_w = btn_w * 3.0 + btn_gap * 2.0;
    let ctl_x = card_x + (card_w - total_ctl_w) * 0.5;

    let specs = [
        (
            HIT_BTN_PREV,
            MediaAction::Previous,
            Icon::Prev,
            Rect::new(ctl_x, ctl_y, btn_w, btn_h),
            !is_idle && input.media.controls.can_previous,
        ),
        (
            HIT_BTN_PLAY_PAUSE,
            MediaAction::PlayPause,
            if is_playing { Icon::Pause } else { Icon::Play },
            Rect::new(ctl_x + btn_w + btn_gap, ctl_y, btn_w, btn_h),
            !is_idle && input.media.controls.can_play_pause,
        ),
        (
            HIT_BTN_NEXT,
            MediaAction::Next,
            Icon::Next,
            Rect::new(ctl_x + (btn_w + btn_gap) * 2.0, ctl_y, btn_w, btn_h),
            !is_idle && input.media.controls.can_next,
        ),
    ];

    for &(_, action, icon, rect, enabled) in &specs {
        if enabled && input.hovered_button == Some(action) {
            painter.fill_rounded_rect(rect, radii::CONTROL_BTN, pal.line)?;
        }
        let icon_color = if enabled { pal.ink } else { pal.disabled_ink() };
        let icon_rect = Rect::new(
            rect.x + (rect.width - 14.0) * 0.5,
            rect.y + (rect.height - 14.0) * 0.5,
            14.0,
            14.0,
        );
        painter.draw_icon(icon, icon_rect, icon_color)?;
    }

    let audio_rect = Rect::new(card_x + card_w - 81.0, ctl_y, 67.0, 28.0);
    if is_playing {
        #[cfg(not(test))]
        let audio = crate::audio_devices::snapshot();
        #[cfg(test)]
        let audio = crate::audio_popup::preview();
        crate::audio_popup::pill(painter, theme, audio_rect, false, &audio)?;
    }
    Ok(OpenContentHits {
        controls: [
            (specs[0].0, specs[0].3, specs[0].4),
            (specs[1].0, specs[1].3, specs[1].4),
            (specs[2].0, specs[2].3, specs[2].4),
            (HIT_AUDIO, audio_rect, is_playing && !input.is_animating_size),
        ],
        progress: Rect::new(inner_x, bar_y, inner_w, bar_h),
    })
}

// ---------------------------------------------------------------------------
// Positioning & work-area anti-nudge logic (pure, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IslandPosClamp {
    x: i32,
    y: i32,
    cx: i32,
    cy: i32,
}

fn is_valid_rect(rc: RECT) -> bool {
    rc.right > rc.left && rc.bottom > rc.top
}

pub fn should_island_be_visible(
    suspended: bool,
    primary_fullscreen: bool,
    content_visible: bool,
) -> bool {
    !suspended && !primary_fullscreen && content_visible
}

fn should_reposition_island(
    force: bool,
    prev_rect: RECT,
    prev_dpi: u32,
    target_rect: RECT,
    target_dpi: u32,
    actual_rect: Option<RECT>,
) -> bool {
    force || target_rect != prev_rect || target_dpi != prev_dpi || actual_rect != Some(target_rect)
}

fn clamp_island_windowpos(
    expected_rect: RECT,
    in_dpi_change: bool,
    flags: SET_WINDOW_POS_FLAGS,
    x: i32,
    y: i32,
    cx: i32,
    cy: i32,
) -> Option<IslandPosClamp> {
    if in_dpi_change || !is_valid_rect(expected_rect) {
        return None;
    }

    let moving = (flags & SWP_NOMOVE).0 == 0;
    let sizing = (flags & SWP_NOSIZE).0 == 0;
    if !moving && !sizing {
        return None;
    }

    let exp_x = expected_rect.left;
    let exp_y = expected_rect.top;
    let exp_cx = expected_rect.right - expected_rect.left;
    let exp_cy = expected_rect.bottom - expected_rect.top;

    let next_x = if moving { exp_x } else { x };
    let next_y = if moving { exp_y } else { y };
    let next_cx = if sizing { exp_cx } else { cx };
    let next_cy = if sizing { exp_cy } else { cy };

    if next_x == x && next_y == y && next_cx == cx && next_cy == cy {
        None
    } else {
        Some(IslandPosClamp {
            x: next_x,
            y: next_y,
            cx: next_cx,
            cy: next_cy,
        })
    }
}

fn should_restore_island_rect_after_change(
    expected_rect: RECT,
    in_dpi_change: bool,
    pos_fixing: bool,
    actual_rect: Option<RECT>,
) -> bool {
    if in_dpi_change || pos_fixing || !is_valid_rect(expected_rect) {
        return false;
    }
    actual_rect.is_some_and(|actual| actual != expected_rect)
}

fn get_window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rc = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rc) }.ok().map(|()| rc)
}

fn monotonic_now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

fn current_local_time() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}

fn is_lbutton_down() -> bool {
    (unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000) != 0
}

// ---------------------------------------------------------------------------
// Live native Island runtime state (strictly main UI thread)
// ---------------------------------------------------------------------------

static ISLAND_HWND: AtomicIsize = AtomicIsize::new(0);
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

/// Returns the live native Island HWND (0 when not created).
pub fn hwnd() -> isize {
    ISLAND_HWND.load(Ordering::SeqCst)
}

struct IslandRuntimeState {
    config: MarginConfig,
    primary_edge: BarEdge,
    theme: Theme,
    short_date: String,
    controller: IslandControllerState,
    pomodoro: PomodoroPayload,
    music_panel: MusicPanel,
    size_ease: SizeEaseState,
    window_rect: RECT,
    dpi: u32,
    suspended: bool,
    smart_hide_shown: bool,
    slide_from: f32,
    visible: bool,
    hovered_region: Option<u32>,
    close_timer_armed: bool,
    grace_timer_armed: bool,
    progress_timer_armed: bool,
    date_timer_armed: bool,
}

impl IslandRuntimeState {
    fn new(payload: &ConfigPayload, now_ms: u64) -> Self {
        let theme = Theme::from_config(&payload.config);
        let st = current_local_time();
        let short_date = format_island_short_date(&st);
        let initial_geom = PillGeometry::for_view(
            if payload.primary_edge == BarEdge::Top {
                IslandViewKind::Date
            } else {
                IslandViewKind::Hidden
            },
            payload.config.bar.height as f64,
        );
        Self {
            config: payload.config.clone(),
            primary_edge: payload.primary_edge,
            theme,
            short_date,
            controller: create_initial_island_state(now_ms),
            pomodoro: crate::pomodoro::current_payload(),
            music_panel: MusicPanel::default(),
            size_ease: SizeEaseState::new(initial_geom),
            window_rect: RECT::default(),
            dpi: 96,
            suspended: false,
            smart_hide_shown: true,
            slide_from: 0.0,
            visible: false,
            hovered_region: None,
            close_timer_armed: false,
            grace_timer_armed: false,
            progress_timer_armed: false,
            date_timer_armed: false,
        }
    }

    fn current_view(&self, now_ms: u64) -> IslandViewState {
        let timer_in_island = is_pomodoro_visible_in_island(&self.pomodoro);
        let primary_bar_on_top = self.primary_edge == BarEdge::Top;
        select_island_view(
            &self.controller,
            now_ms,
            ISLAND_SHOW_TITLE,
            timer_in_island,
            primary_bar_on_top,
        )
    }

    fn current_display_position_ms(&self, now_ms: u64) -> u64 {
        let media = &self.controller.display_media;
        if media.status == PlaybackState::Idle {
            return 0;
        }
        let elapsed = now_ms.saturating_sub(self.controller.position_synced_at_ms);
        interpolate_position_ms(
            media.position_ms,
            media.duration_ms,
            elapsed,
            media.status,
            media.playback_rate,
        )
    }

    fn hovered_button_action(&self) -> Option<MediaAction> {
        match self.hovered_region {
            Some(HIT_BTN_PREV) => Some(MediaAction::Previous),
            Some(HIT_BTN_PLAY_PAUSE) => Some(MediaAction::PlayPause),
            Some(HIT_BTN_NEXT) => Some(MediaAction::Next),
            _ => None,
        }
    }

    fn refresh_short_date(&mut self) -> bool {
        let next = format_island_short_date(&current_local_time());
        if next != self.short_date {
            self.short_date = next;
            true
        } else {
            false
        }
    }

    fn arm_close_timer(&mut self, hwnd: HWND) {
        if !self.music_panel.holds_open() && !self.close_timer_armed
            && unsafe { SetTimer(hwnd, CLOSE_DELAY_TIMER_ID, CLOSE_DELAY_MS, None) } != 0
        {
            self.close_timer_armed = true;
        }
    }

    fn kill_close_timer(&mut self, hwnd: HWND) {
        if self.close_timer_armed {
            unsafe {
                let _ = KillTimer(hwnd, CLOSE_DELAY_TIMER_ID);
            }
            self.close_timer_armed = false;
        }
    }

    fn kill_all_timers(&mut self, hwnd: HWND) {
        self.kill_close_timer(hwnd);
        self.music_panel.close();
        crate::ui::panels::music::reset_motion();
        unsafe {
            let _ = KillTimer(hwnd, MUSIC_FRAME_TIMER_ID);
        }
        if self.grace_timer_armed {
            unsafe {
                let _ = KillTimer(hwnd, GRACE_TIMER_ID);
            }
            self.grace_timer_armed = false;
        }
        if self.progress_timer_armed {
            unsafe {
                let _ = KillTimer(hwnd, PROGRESS_TIMER_ID);
            }
            self.progress_timer_armed = false;
        }
        if self.date_timer_armed {
            unsafe {
                let _ = KillTimer(hwnd, DATE_TIMER_ID);
            }
            self.date_timer_armed = false;
        }
    }
}

struct NativeIslandHost {
    window: SurfaceWindow,
    state: Rc<RefCell<IslandRuntimeState>>,
}

thread_local! {
    static ISLAND_HOST: RefCell<Option<NativeIslandHost>> = const { RefCell::new(None) };
    static EXPECTED_RECT: Cell<RECT> = Cell::new(RECT::default());
    static DPI_CHANGE_DEPTH: Cell<u32> = const { Cell::new(0) };
    static POS_FIXING: Cell<bool> = const { Cell::new(false) };
}

struct DpiChangeGuard;

impl DpiChangeGuard {
    fn enter() -> Self {
        DPI_CHANGE_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
        Self
    }
}

impl Drop for DpiChangeGuard {
    fn drop(&mut self) {
        DPI_CHANGE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

struct PosFixGuard;

impl PosFixGuard {
    fn try_enter() -> Option<Self> {
        POS_FIXING.with(|flag| {
            if flag.get() {
                None
            } else {
                flag.set(true);
                Some(Self)
            }
        })
    }
}

impl Drop for PosFixGuard {
    fn drop(&mut self) {
        POS_FIXING.with(|flag| flag.set(false));
    }
}

struct IslandWindowHandler {
    state: Rc<RefCell<IslandRuntimeState>>,
}

impl IslandWindowHandler {
    fn sync_animations_in_ctx(&self, st: &mut IslandRuntimeState, ctx: &mut WindowCtx<'_>, now_ms: u64, now_inst: Instant) {
        let view = st.current_view(now_ms);
        let anim_enabled = ctx.animations.animations_enabled();
        let visible = st.visible && view.kind != IslandViewKind::Hidden;

        let want_eq = should_animate_island_equaliser(view.kind, view.status, visible);
        ctx.animations.set_loop(EQ_ANIM_ID, want_eq, now_inst);

        let cur_pos = st.current_display_position_ms(now_ms);
        let dur = st.controller.display_media.duration_ms;
        let want_progress = should_run_island_progress_loop(
            view.kind,
            view.status,
            st.controller.display_media.status,
            visible,
        ) && (dur == 0 || cur_pos < dur);

        if want_progress && anim_enabled {
            ctx.animations.set_loop(PROGRESS_ANIM_ID, true, now_inst);
            if st.progress_timer_armed {
                unsafe {
                    let _ = KillTimer(ctx.hwnd, PROGRESS_TIMER_ID);
                }
                st.progress_timer_armed = false;
            }
        } else {
            ctx.animations.set_loop(PROGRESS_ANIM_ID, false, now_inst);
            if want_progress {
                if let Some(delay) =
                    next_progress_tick_delay_ms(cur_pos, dur, st.controller.display_media.playback_rate)
                {
                    if unsafe { SetTimer(ctx.hwnd, PROGRESS_TIMER_ID, delay as u32, None) } != 0 {
                        st.progress_timer_armed = true;
                    }
                }
            } else if st.progress_timer_armed {
                unsafe {
                    let _ = KillTimer(ctx.hwnd, PROGRESS_TIMER_ID);
                }
                st.progress_timer_armed = false;
            }
        }
    }

    fn verify_cursor_inside_hover(&self, ctx: &mut WindowCtx<'_>) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        let mut st = self.state.borrow_mut();
        if !st.controller.hover_open_locked {
            return;
        }
        let wr = st.window_rect;
        let scale = st.dpi.max(96) as f64 / 96.0;
        if !point_in_open_hover_region(pt, wr, scale) {
            st.hovered_region = None;
            st.arm_close_timer(ctx.hwnd);
            ctx.request_redraw();
        }
    }
}

impl WindowHandler for IslandWindowHandler {
    fn supports_liquid_glass(&self) -> bool { true }

    fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        hits: &mut HitMap,
        ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        let now_ms = monotonic_now_ms();
        let now_inst = Instant::now();
        let mut st = self.state.borrow_mut();
        let anim_enabled = ctx.animations.animations_enabled();
        let raw_size_prog = ctx.animations.progress(SIZE_ANIM_ID, now_inst);
        st.size_ease.finish_if_done(anim_enabled, raw_size_prog);

        let toast = TOAST.with(|toast| toast.borrow().clone());
        let mut view = st.current_view(now_ms);
        if toast.is_some() && tab_active().is_none() { view.kind = IslandViewKind::Date; }
        let target_geom = PillGeometry::for_view(view.kind, st.config.bar.height as f64);
        let eased_size_prog = ctx.animations.progress(SIZE_ANIM_ID, now_inst);
        let pill_geom = if toast.is_some() && tab_active().is_none() {
            let (h, r) = compute_collapsed_pill_metrics(st.config.bar.height as f64);
            PillGeometry {
                width: 320.0,
                height: h as f32,
                radius: r as f32,
            }
        } else if view.kind == IslandViewKind::Hidden {
            target_geom
        } else {
            st.size_ease.current(anim_enabled, eased_size_prog)
        };
        let display_pos = st.current_display_position_ms(now_ms);
        let eq_elapsed = if should_animate_island_equaliser(view.kind, view.status, st.visible) {
            ctx.animations.loop_elapsed_secs(EQ_ANIM_ID, now_inst)
        } else {
            None
        };

        // Stop smooth progress loop once playback reaches track end.
        if st.controller.display_media.duration_ms > 0
            && display_pos >= st.controller.display_media.duration_ms
        {
            ctx.animations.set_loop(PROGRESS_ANIM_ID, false, now_inst);
        }

        let flat_top = st.primary_edge == BarEdge::Top;
        let input = IslandPaintInput {
            view,
            pill_geom,
            flat_top,
            is_animating_size: st.size_ease.is_transitioning(),
            hover_backing_open: st.controller.hover_open_locked,
            short_date: toast.as_deref().unwrap_or(&st.short_date),
            media: &st.controller.display_media,
            cover_art: st.controller.display_cover_art.as_deref(),
            display_position_ms: display_pos,
            pomodoro: &st.pomodoro,
            eq_elapsed_secs: eq_elapsed,
            hovered_button: st.hovered_button_action(),
        };

        let comp_blur = ctx.has_composition_backdrop();
        if let Some(result) = paint_tab(painter, hits, &st, ctx) {
            return result;
        }
        let slide_progress = ctx.animations.eased_progress(SLIDE_ANIM_ID, now_inst);
        let slide_off = crate::bar::slide_offset(st.slide_from, st.smart_hide_shown, slide_progress);
        if !st.smart_hide_shown && slide_progress >= 1.0 {
            let _ = AppHandle.run_on_main_thread(hide_island_if_slid_out);
            return Ok(());
        }
        let top_y = island_top_offset(flat_top) as f32;
        let slide_y = -slide_off * (top_y + pill_geom.height);
        let interactive = st.smart_hide_shown && slide_off < 0.5;
        if notification_geometry().is_some() {
            let geom = st.size_ease.current(anim_enabled, eased_size_prog);
            let rect = Rect::new((ctx.logical_size.width - geom.width) * 0.5,
                top_y - slide_off * (top_y + geom.height), geom.width, geom.height);
            if comp_blur {
                if flat_top {
                    ctx.set_backdrop_shape_flat_top(rect, geom.radius);
                    if interactive {
                        ctx.set_region_spec(rect, geom.radius, Some(Rect::new(rect.x, rect.y,
                            rect.width, geom.radius.min(rect.height))));
                    }
                } else {
                    ctx.set_backdrop_shape(rect, geom.radius);
                    if interactive { ctx.set_region_spec(rect, geom.radius, None); }
                }
            }
            let tabs = active_tabs();
            return crate::ui::panels::notifications::with_toast(|toast| {
                let Some((entry, image, expanded)) = toast else { return Ok(()); };
                paint_notification_island(painter, hits, &st.theme, entry, image, NotificationPaint {
                    rect, radius: geom.radius, expanded, flat_top, comp_blur, interactive,
                }, &tabs)
            });
        }
        painter.with_offset_scale(Point::new(0.0, slide_y), 1.0, |p| {
            paint_island_scene_inner(
                p,
                &st.theme,
                ctx.logical_size,
                &input,
                if interactive { Some(hits) } else { None },
                comp_blur,
            )
        })?;
        if interactive && matches!(view.kind, IslandViewKind::Date | IslandViewKind::DateExpanded | IslandViewKind::Timer) {
            let x = (ctx.logical_size.width - pill_geom.width) * 0.5;
            let top_strip = Rect::new(
                x,
                0.0,
                pill_geom.width,
                (top_y + pill_geom.radius + slide_y).clamp(0.0, top_y + pill_geom.height),
            );
            if top_strip.height > 0.0 {
                hits.push_rect(TAB_OPEN, top_strip, CursorKind::Hand);
            }
            hits.push_rounded(
                TAB_OPEN,
                Rect::new(x, top_y + slide_y, pill_geom.width, pill_geom.height),
                pill_geom.radius,
                CursorKind::Hand,
            );
        }
        if comp_blur && view.kind != IslandViewKind::Hidden {
            let pill = Rect::new(
                (ctx.logical_size.width - pill_geom.width) * 0.5,
                top_y + slide_y,
                pill_geom.width,
                pill_geom.height,
            );
            if st.theme.palette.material == Material::Glass {
                if flat_top {
                    ctx.set_backdrop_shape_flat_top(pill, pill_geom.radius);
                } else {
                    ctx.set_backdrop_shape(pill, pill_geom.radius);
                }
            }
            if !interactive {
                // While sliding out, keep no hit region so clicks pass straight through.
            } else if input.hover_backing_open || (input.is_animating_size && view.kind == IslandViewKind::Open) {
                let open_r = open_visible_rect_for(flat_top);
                let bridge_rect = if flat_top {
                    Rect::new(open_r.x as f32, 0.0, open_r.width as f32, open_r.radius as f32)
                } else {
                    let bridge_r = open_top_bridge_rect();
                    Rect::new(
                        bridge_r.x as f32,
                        bridge_r.y as f32,
                        bridge_r.width as f32,
                        bridge_r.height as f32,
                    )
                };
                ctx.set_region_spec(
                    Rect::new(
                        open_r.x as f32,
                        open_r.y as f32 + slide_y,
                        open_r.width as f32,
                        open_r.height as f32,
                    ),
                    open_r.radius as f32,
                    Some(bridge_rect),
                );
            } else {
                let bridge = if flat_top {
                    Some(Rect::new(pill.x, 0.0, pill.width, (pill_geom.radius + slide_y).clamp(0.0, pill.height)))
                } else {
                    matches!(
                        view.kind,
                        IslandViewKind::Compact | IslandViewKind::Pill | IslandViewKind::Date | IslandViewKind::DateExpanded | IslandViewKind::Timer
                    )
                    .then_some(Rect::new(
                        pill.x,
                        0.0,
                        pill.width,
                        ISLAND_TOP_OFFSET_LOGICAL as f32 + 1.0,
                    ))
                };
                ctx.set_region_spec(pill, pill_geom.radius, bridge);
            }
        }
        Ok(())
    }

    fn on_wheel(&mut self, delta: i32, hit: u32, _ctx: &mut WindowCtx<'_>) {
        let Some(tab) = tab_active() else { return };
        if hit < TAB_ID {
            crate::ui::panels::wheel(tab, delta);
            return;
        }
        // Over the icon row the wheel moves between tabs.
        let tabs = active_tabs();
        let active = tabs.iter().position(|t| *t == tab).unwrap_or(0);
        let next = tabs.get(step_tab(active, tabs.len(), delta < 0)).copied().filter(|t| *t != tab);
        let Some(next) = next else { return };
        let index = crate::ui::panel::PanelId::ALL.iter().position(|x| *x == next).unwrap_or(0);
        let _ = AppHandle.run_on_main_thread(move || activate_tab(TAB_ID + index as u32));
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        use crate::ui::panels::notifications;
        if let PointerEvent::Click { id: notifications::TOAST_HIT, .. } = event {
            let _ = AppHandle.run_on_main_thread(notifications::activate_toast);
            return;
        }
        if let PointerEvent::Click { id, .. } = event {
            if let Some(target) = tab_target_for_click(id) {
                let _ = AppHandle.run_on_main_thread(move || activate_tab(target));
                return;
            }
        }
        if tab_active().is_none() && notifications::toast_expanded().is_some() {
            match event {
                PointerEvent::HoverEnter { id, .. } if id == notifications::TOAST_HIT || tab_from_hit(id).is_some() => {
                    if !is_lbutton_down() { notifications::toast_hover(true); }
                }
                PointerEvent::HoverLeave { .. } => notifications::toast_hover(false),
                _ => {}
            }
            return;
        }
        if tab_active().is_some() || self.state.borrow().music_panel.open {
            let next_hover = match event {
                PointerEvent::HoverEnter { id, .. } | PointerEvent::HoverMove { id, .. } => {
                    Some(tab_from_hit(id))
                }
                PointerEvent::HoverLeave { .. } => Some(None),
                _ => None,
            };
            if let Some(next) = next_hover {
                let changed = HOVERED_TAB.with(|h| {
                    if h.get() != next {
                        h.set(next);
                        true
                    } else {
                        false
                    }
                });
                if changed {
                    ctx.request_redraw();
                }
            }
        }
        if let Some(tab) = tab_active() {
            crate::ui::panels::pointer(tab, event);
            if tab != crate::ui::panel::PanelId::Music { return; }
        }
        let now_ms = monotonic_now_ms();
        let now_inst = Instant::now();
        let mut control_to_send: Option<(MediaAction, Option<String>)> = None;

        match event {
            PointerEvent::HoverEnter { id, .. } => {
                let mut st = self.state.borrow_mut();
                st.hovered_region = Some(id);
                st.kill_close_timer(ctx.hwnd);

                // Do not snap open if the user is dragging a window across the top edge.
                if !st.controller.hover_open_locked && is_lbutton_down() {
                    return;
                }

                if st.controller.display_media.status != PlaybackState::Idle
                    && !st.config.island.tabs.contains(&crate::ui::panel::PanelId::Music)
                {
                    return;
                }
                let prev_view = st.current_view(now_ms);
                let next_ctrl = reduce_hover_change(st.controller.clone(), true, now_ms);
                st.controller = next_ctrl;
                let next_view = st.current_view(now_ms);

                if next_view.kind != prev_view.kind {
                    if next_view.kind == IslandViewKind::Open {
                        st.music_panel.open();
                    }
                    let target =
                        PillGeometry::for_view(next_view.kind, st.config.bar.height as f64);
                    let cur_eased = ctx.animations.progress(SIZE_ANIM_ID, now_inst);
                    if st
                        .size_ease
                        .set_target(target, ctx.animations.animations_enabled(), cur_eased)
                    {
                        ctx.animations
                            .start_transition(SIZE_ANIM_ID, SIZE_SPRING_DURATION, now_inst);
                    }
                    self.sync_animations_in_ctx(&mut st, ctx, now_ms, now_inst);
                    ctx.request_redraw();
                } else if matches!(id, HIT_BTN_PREV | HIT_BTN_PLAY_PAUSE | HIT_BTN_NEXT) {
                    ctx.request_redraw();
                }
            }
            PointerEvent::HoverLeave { id } => {
                let mut st = self.state.borrow_mut();
                if st.hovered_region == Some(id) {
                    st.hovered_region = None;
                }
                if st.controller.hover_open_locked {
                    st.arm_close_timer(ctx.hwnd);
                } else if st.controller.hovered {
                    let prev_view = st.current_view(now_ms);
                    st.controller = reduce_hover_change(st.controller.clone(), false, now_ms);
                    let next_view = st.current_view(now_ms);
                    if next_view.kind != prev_view.kind {
                        let target =
                            PillGeometry::for_view(next_view.kind, st.config.bar.height as f64);
                        let cur_eased = ctx.animations.progress(SIZE_ANIM_ID, now_inst);
                        if st
                            .size_ease
                            .set_target(target, ctx.animations.animations_enabled(), cur_eased)
                        {
                            ctx.animations
                                .start_transition(SIZE_ANIM_ID, SIZE_SPRING_DURATION, now_inst);
                        }
                        self.sync_animations_in_ctx(&mut st, ctx, now_ms, now_inst);
                        ctx.request_redraw();
                    }
                }
                if matches!(id, HIT_BTN_PREV | HIT_BTN_PLAY_PAUSE | HIT_BTN_NEXT) {
                    ctx.request_redraw();
                }
            }
            PointerEvent::Click { id: HIT_MUSIC_TAB, .. } => {
                let mut st = self.state.borrow_mut();
                st.kill_close_timer(ctx.hwnd);
                st.music_panel.open();
                st.music_panel.event(event);
                if let Some(rect) = get_window_rect(ctx.hwnd).filter(|_| st.music_panel.watch.is_none()) {
                    let card = open_visible_rect();
                    let card = RECT {
                        left: rect.left + ctx.dpi.dip_to_px(card.x as f32),
                        top: rect.top,
                        right: rect.left + ctx.dpi.dip_to_px((card.x + card.width) as f32),
                        bottom: rect.top + ctx.dpi.dip_to_px((card.y + card.height) as f32),
                    };
                    st.music_panel.watch = Some(crate::rail::DismissHooks::new(card, card, dismiss_panel));
                }
            }
            PointerEvent::Click { id: HIT_AUDIO, .. } => {
                let st = self.state.borrow();
                let Some(mon) = monitor::monitor_for_window(ctx.hwnd) else { return };
                let Some(bounds) = get_window_rect(ctx.hwnd) else { return };
                let card = open_visible_rect();
                // The Music tab's output chip, else the pill on the hover card.
                let chip = if tab_active() == Some(crate::ui::panel::PanelId::Music) {
                    crate::ui::panels::music::output_chip()
                } else {
                    Rect::new((card.x + card.width - 81.0) as f32, (card.y + card.height - 45.0) as f32, 67.0, 45.0)
                };
                let anchor = crate::rail::ChipAnchor {
                    chip_rect: RECT {
                        left: bounds.left + ctx.dpi.dip_to_px(chip.x),
                        top: bounds.top + ctx.dpi.dip_to_px(chip.y),
                        right: bounds.left + ctx.dpi.dip_to_px(chip.right()),
                        bottom: bounds.top + ctx.dpi.dip_to_px(chip.bottom()),
                    },
                    edge: BarEdge::Top,
                    monitor_bounds: mon.bounds,
                    dpi: ctx.dpi.dpi(),
                };
                let theme = st.theme;
                let _ = AppHandle.run_on_main_thread(move || {
                    crate::audio_popup::toggle(crate::audio_popup::Source::Island, anchor, theme);
                });
            }
            PointerEvent::Click { id, .. } => {
                let action = match id {
                    HIT_BTN_PREV => Some(MediaAction::Previous),
                    HIT_BTN_PLAY_PAUSE => Some(MediaAction::PlayPause),
                    HIT_BTN_NEXT => Some(MediaAction::Next),
                    _ => None,
                };
                if let Some(act) = action {
                    let mut st = self.state.borrow_mut();
                    if can_send_media_control(&st.controller, now_ms) {
                        let expected_app = {
                            let s = st.controller.display_media.source_app_id.trim();
                            if s.is_empty() {
                                None
                            } else {
                                Some(s.to_string())
                            }
                        };
                        st.controller = reduce_hover_control(st.controller.clone(), now_ms);
                        control_to_send = Some((act, expected_app));
                    }
                }
            }
            PointerEvent::MouseUp { .. } => {
                self.verify_cursor_inside_hover(ctx);
            }
            PointerEvent::HoverMove { .. } | PointerEvent::MouseDown { .. } => {}
        }

        // Dispatch media control after dropping the RefCell borrow.
        if let Some((action, expected_app)) = control_to_send {
            crate::media::send_control(action, expected_app);
        }
    }

    fn on_capture_changed(&mut self, ctx: &mut WindowCtx<'_>) {
        self.verify_cursor_inside_hover(ctx);
    }

    fn on_animation_tick(&mut self, now: Instant, ctx: &mut WindowCtx<'_>) {
        let mut st = self.state.borrow_mut();
        let raw = ctx.animations.progress(SIZE_ANIM_ID, now);
        st.size_ease
            .finish_if_done(ctx.animations.animations_enabled(), raw);
    }

    fn on_animations_changed(&mut self, enabled: bool, ctx: &mut WindowCtx<'_>) {
        let now_ms = monotonic_now_ms();
        let now_inst = Instant::now();
        let mut st = self.state.borrow_mut();
        if !enabled {
            let view = st.current_view(now_ms);
            let target = PillGeometry::for_view(view.kind, st.config.bar.height as f64);
            st.size_ease.snap(target);
        }
        self.sync_animations_in_ctx(&mut st, ctx, now_ms, now_inst);
        ctx.request_redraw();
    }

    fn on_timer(&mut self, timer_id: usize, ctx: &mut WindowCtx<'_>) {
        let now_ms = monotonic_now_ms();
        match timer_id {
            CLOSE_DELAY_TIMER_ID => {
                let should_sync = {
                    let mut st = self.state.borrow_mut();
                    st.kill_close_timer(ctx.hwnd);
                    if !crate::audio_popup::is_open(crate::audio_popup::Source::Island)
                        && !st.music_panel.holds_open() && st.hovered_region.is_none() && (st.controller.hovered || st.controller.hover_open_locked) {
                        st.controller = reduce_hover_change(st.controller.clone(), false, now_ms);
                        true
                    } else {
                        false
                    }
                };
                if should_sync {
                    sync_island_state_on_main_thread();
                }
            }
            GRACE_TIMER_ID => {
                {
                    let mut st = self.state.borrow_mut();
                    unsafe {
                        let _ = KillTimer(ctx.hwnd, GRACE_TIMER_ID);
                    }
                    st.grace_timer_armed = false;
                }
                sync_island_state_on_main_thread();
            }
            PROGRESS_TIMER_ID => {
                let mut st = self.state.borrow_mut();
                unsafe {
                    let _ = KillTimer(ctx.hwnd, PROGRESS_TIMER_ID);
                }
                st.progress_timer_armed = false;
                self.sync_animations_in_ctx(&mut st, ctx, now_ms, Instant::now());
                ctx.request_redraw();
            }
            MUSIC_FRAME_TIMER_ID => {
                unsafe {
                    let _ = KillTimer(ctx.hwnd, MUSIC_FRAME_TIMER_ID);
                }
                if tab_active() == Some(crate::ui::panel::PanelId::Music) {
                    ctx.request_redraw();
                }
            }
            DATE_TIMER_ID => {
                let mut st = self.state.borrow_mut();
                unsafe {
                    let _ = KillTimer(ctx.hwnd, DATE_TIMER_ID);
                }
                st.date_timer_armed = false;
                let changed = st.refresh_short_date();
                let view = st.current_view(now_ms);
                if st.visible && matches!(view.kind, IslandViewKind::Date | IslandViewKind::DateExpanded) {
                    let delay = ms_until_next_midnight(&current_local_time());
                    if unsafe { SetTimer(ctx.hwnd, DATE_TIMER_ID, delay, None) } != 0 {
                        st.date_timer_armed = true;
                    }
                }
                if changed && st.visible {
                    ctx.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn on_time_change(&mut self, ctx: &mut WindowCtx<'_>) {
        let now_ms = monotonic_now_ms();
        let mut st = self.state.borrow_mut();
        let changed = st.refresh_short_date();
        if st.date_timer_armed {
            unsafe {
                let _ = KillTimer(ctx.hwnd, DATE_TIMER_ID);
            }
            st.date_timer_armed = false;
        }
        let view = st.current_view(now_ms);
        if st.visible && matches!(view.kind, IslandViewKind::Date | IslandViewKind::DateExpanded) {
            let delay = ms_until_next_midnight(&current_local_time());
            if unsafe { SetTimer(ctx.hwnd, DATE_TIMER_ID, delay, None) } != 0 {
                st.date_timer_armed = true;
            }
        }
        if changed && st.visible {
            ctx.request_redraw();
        }
    }
}

// ---------------------------------------------------------------------------
// Central main-thread state reconciler (never holds RefCell across Win32 calls)
// ---------------------------------------------------------------------------

fn sync_island_state_on_main_thread() {
    let now_ms = monotonic_now_ms();
    let now_inst = Instant::now();
    let summoned = tab_active() == Some(crate::ui::panel::PanelId::Search);
    let fullscreen = !summoned && island_fullscreen();

    let (
        hwnd,
        want_visible,
        was_visible,
        start_size_anim,
        stop_size_anim,
        want_eq_loop,
        want_progress_loop,
        progress_timer_delay,
        grace_timer_delay,
        date_timer_delay,
    ) = ISLAND_HOST.with(|slot| {
        let borrow = slot.borrow();
        let Some(host) = borrow.as_ref() else {
            return (
                HWND::default(),
                false,
                false,
                false,
                false,
                false,
                false,
                None,
                None,
                None,
            );
        };
        let hwnd = host.window.hwnd();
        let anim_enabled = host.window.is_animations_enabled();
        let cur_size_eased = host.window.progress(SIZE_ANIM_ID, now_inst);

        let mut st = host.state.borrow_mut();
        st.controller = advance_island_timers(st.controller.clone(), now_ms);

        // If an omitted cover-art update had a newer revision, resync immediately in-memory.
        if st.controller.pending_resync_revision.is_some() {
            let snap = crate::media::current_native_snapshot();
            st.controller = reduce_media_payload(
                st.controller.clone(),
                snap.payload,
                snap.cover_art_image,
                true,
                now_ms,
                false,
            );
        }

        let view = st.current_view(now_ms);
        if view.kind == IslandViewKind::Open {
            st.music_panel.open();
        } else {
            st.music_panel.close();
        }
        let notice = notification_geometry();
        let content_visible = tab_active().is_some() || notice.is_some() || TOAST.with(|toast| toast.borrow().is_some()) || view.kind != IslandViewKind::Hidden;
        let allow_smart = tab_active().is_some() || st.smart_hide_shown;
        let want_visible = allow_smart && should_island_be_visible(st.suspended && !summoned, fullscreen, content_visible);
        let was_visible = st.visible;
        st.visible = want_visible;
        let bar_height = st.config.bar.height as f64;

        if !want_visible {
            st.hovered_region = None;
            st.controller = reduce_hover_change(st.controller.clone(), false, now_ms);
            st.size_ease.snap(PillGeometry::for_view(view.kind, bar_height));
            return (
                hwnd, false, was_visible, false, true, false, false, None, None, None,
            );
        }

        if matches!(view.kind, IslandViewKind::Date | IslandViewKind::DateExpanded) {
            st.refresh_short_date();
        }

        let target_geom = notice.unwrap_or_else(|| PillGeometry::for_view(view.kind, bar_height));
        let start_size_anim = if !was_visible {
            st.size_ease.snap(target_geom);
            false
        } else {
            st.size_ease
                .set_target(target_geom, anim_enabled, cur_size_eased)
        };

        let want_eq_loop = should_animate_island_equaliser(view.kind, view.status, true);

        let cur_pos = st.current_display_position_ms(now_ms);
        let dur = st.controller.display_media.duration_ms;
        let want_progress = should_run_island_progress_loop(
            view.kind,
            view.status,
            st.controller.display_media.status,
            true,
        ) && (dur == 0 || cur_pos < dur);

        let (want_progress_loop, progress_timer_delay) = if want_progress && anim_enabled {
            (true, None)
        } else if want_progress {
            (
                false,
                next_progress_tick_delay_ms(cur_pos, dur, st.controller.display_media.playback_rate)
                    .map(|ms| ms as u32),
            )
        } else {
            (false, None)
        };

        let grace_timer_delay = next_island_deadline_ms(&st.controller, now_ms)
            .map(|dl| dl.saturating_sub(now_ms).saturating_add(16).max(16) as u32);

        let date_timer_delay = if matches!(view.kind, IslandViewKind::Date | IslandViewKind::DateExpanded) {
            Some(ms_until_next_midnight(&current_local_time()))
        } else {
            None
        };

        (
            hwnd,
            true,
            was_visible,
            start_size_anim,
            false,
            want_eq_loop,
            want_progress_loop,
            progress_timer_delay,
            grace_timer_delay,
            date_timer_delay,
        )
    });

    if hwnd.0.is_null() {
        return;
    }

    // Apply animation clock & Win32 timers with RefCell released.
    ISLAND_HOST.with(|slot| {
        let borrow = slot.borrow();
        let Some(host) = borrow.as_ref() else {
            return;
        };

        if !want_visible {
            host.window.cancel_hover();
            host.window.stop_transition(SIZE_ANIM_ID);
            host.window.set_loop(EQ_ANIM_ID, false, now_inst);
            host.window.set_loop(PROGRESS_ANIM_ID, false, now_inst);
            host.state.borrow_mut().kill_all_timers(hwnd);
            return;
        }

        if stop_size_anim {
            host.window.stop_transition(SIZE_ANIM_ID);
        } else if start_size_anim {
            host.window
                .start_transition(SIZE_ANIM_ID, SIZE_SPRING_DURATION, now_inst);
        }
        host.window.set_loop(EQ_ANIM_ID, want_eq_loop, now_inst);
        host.window
            .set_loop(PROGRESS_ANIM_ID, want_progress_loop, now_inst);

        let mut st = host.state.borrow_mut();
        match progress_timer_delay {
            Some(ms) => {
                if unsafe { SetTimer(hwnd, PROGRESS_TIMER_ID, ms, None) } != 0 {
                    st.progress_timer_armed = true;
                }
            }
            None if st.progress_timer_armed => {
                unsafe {
                    let _ = KillTimer(hwnd, PROGRESS_TIMER_ID);
                }
                st.progress_timer_armed = false;
            }
            None => {}
        }

        match grace_timer_delay {
            Some(ms) => {
                if unsafe { SetTimer(hwnd, GRACE_TIMER_ID, ms, None) } != 0 {
                    st.grace_timer_armed = true;
                }
            }
            None if st.grace_timer_armed => {
                unsafe {
                    let _ = KillTimer(hwnd, GRACE_TIMER_ID);
                }
                st.grace_timer_armed = false;
            }
            None => {}
        }

        match date_timer_delay {
            Some(ms) if !st.date_timer_armed => {
                if unsafe { SetTimer(hwnd, DATE_TIMER_ID, ms, None) } != 0 {
                    st.date_timer_armed = true;
                }
            }
            None if st.date_timer_armed => {
                unsafe {
                    let _ = KillTimer(hwnd, DATE_TIMER_ID);
                }
                st.date_timer_armed = false;
            }
            _ => {}
        }
    });

    if !want_visible {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        return;
    }

    if !was_visible {
        reposition_inner(true);
    } else {
        ISLAND_HOST.with(|slot| {
            if let Some(host) = slot.borrow().as_ref() {
                host.window.request_redraw();
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Public lifecycle & notification API
// ---------------------------------------------------------------------------

/// Creates the native Direct2D Island layered window on the main UI thread and returns its HWND
/// so `appbar::init` can install the global broadcast host subclass and z-order clamping on it.
pub fn init(app: AppHandle, initial_payload: &ConfigPayload) -> HWND {
    let _ = APP_HANDLE.set(app);

    let Some(gfx) = shared_graphics() else {
        logger::error("island::init: Graphics context unavailable");
        return HWND::default();
    };

    let mon = monitor::resolve_primary_monitor(HWND::default());
    let (init_pos, init_dpi) = match &mon {
        Some(m) => {
            let rc = compute_island_rect(m);
            (POINT { x: rc.left, y: rc.top }, m.dpi)
        }
        None => (POINT { x: 0, y: 0 }, 96),
    };

    let now_ms = monotonic_now_ms();
    let mut initial_state = IslandRuntimeState::new(initial_payload, now_ms);
    let snap = crate::media::current_native_snapshot();
    initial_state.controller = reduce_media_payload(
        initial_state.controller,
        snap.payload,
        snap.cover_art_image,
        true,
        now_ms,
        false,
    );
    let state = Rc::new(RefCell::new(initial_state));

    let cfg = WindowConfig {
        title: "Margin Island".to_string(),
        mode: WindowMode::Topmost,
        position_px: init_pos,
        logical_size: Size::new(ISLAND_LOGICAL_WIDTH as f32, ISLAND_LOGICAL_HEIGHT as f32),
        dpi: init_dpi,
        visible: false,
    };

    let window = match SurfaceWindow::create_for_material(
        initial_payload.config.appearance.material,
        gfx,
        cfg,
        || IslandWindowHandler {
            state: state.clone(),
        },
    ) {
        Ok(w) => w,
        Err(e) => {
            logger::error(format!("island::init: window create failed: {e}"));
            return HWND::default();
        }
    };

    let hwnd = window.hwnd();
    ISLAND_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

    let installed = unsafe {
        SetWindowSubclass(hwnd, Some(island_subclass_proc), ISLAND_SUBCLASS_ID, 0).as_bool()
    };
    if !installed {
        logger::error("island::init: SetWindowSubclass failed");
    }

    ISLAND_HOST.with(|slot| {
        *slot.borrow_mut() = Some(NativeIslandHost { window, state });
    });

    configure_number_hotkeys(true, &initial_payload.config);
    sync_island_state_on_main_thread();
    reposition();

    logger::info(format!(
        "Native Island initialized on HWND {:#x}",
        hwnd.0 as usize
    ));
    hwnd
}

/// Destroys the native Island window cleanly on the main UI thread (called on app exit).
pub fn redraw_audio() {
    ISLAND_HOST.with(|slot| {
        if let Some(host) = slot.borrow().as_ref() {
            host.window.request_redraw();
        }
    });
}

/// Requests a coalesced repaint for the Island (idle notch, pill, card, or open Island Panel)
/// when visible and using Glass (main thread).
pub(crate) fn redraw_glass() -> bool {
    ISLAND_HOST.with(|slot| {
        let Ok(guard) = slot.try_borrow() else {
            return false;
        };
        let Some(host) = guard.as_ref() else {
            return false;
        };
        if host.state.try_borrow().is_ok_and(|st| {
            st.visible && st.config.appearance.material == crate::config::Material::Glass
        }) {
            host.window.request_redraw();
            true
        } else {
            false
        }
    })
}

pub fn audio_popup_closed() {
    ISLAND_HOST.with(|slot| {
        if let Some(host) = slot.borrow().as_ref() {
            let mut st = host.state.borrow_mut();
            if st.visible && st.hovered_region.is_none() {
                st.arm_close_timer(host.window.hwnd());
            }
        }
    });
}

pub fn destroy() {
    configure_number_hotkeys(false, &crate::config::MarginConfig::default());
    close_tab();
    ISLAND_HWND.store(0, Ordering::SeqCst);
    EXPECTED_RECT.with(|r| r.set(RECT::default()));
    if let Some(host) = ISLAND_HOST.with(|slot| slot.borrow_mut().take()) {
        let hwnd = host.window.hwnd();
        host.state.borrow_mut().kill_all_timers(hwnd);
    }
}

pub fn reposition() {
    reposition_inner(true);
}

/// Repositions the island only when its computed rect or DPI changed (or drifted).
pub fn reposition_if_moved() {
    reposition_inner(false);
}

pub(crate) const TOAST_TIMER: usize = 0x4e16;
thread_local! { static TOAST: RefCell<Option<String>> = const { RefCell::new(None) }; }

pub(crate) fn announce(message: String) {
    TOAST.with(|toast| *toast.borrow_mut() = Some(message));
    unsafe { SetTimer(crate::app::dispatcher_window(), TOAST_TIMER, 4500, None); }
    sync_island_state_on_main_thread();
}

pub(crate) fn clear_toast() {
    let _ = unsafe { KillTimer(crate::app::dispatcher_window(), TOAST_TIMER) };
    TOAST.with(|toast| toast.borrow_mut().take());
    sync_island_state_on_main_thread();
}

fn notification_geometry() -> Option<PillGeometry> {
    if tab_active().is_some() { return None; }
    crate::ui::panels::notifications::toast_expanded().map(|expanded| {
        if expanded {
            PillGeometry { width: 360.0, height: 160.0, radius: 22.0 }
        } else {
            PillGeometry { width: 270.0, height: 34.0, radius: 13.0 }
        }
    })
}

pub(crate) fn notification_toast_changed() {
    sync_island_state_on_main_thread();
}

pub(crate) fn notification_availability(has_bar_host: bool) -> crate::ui::panels::notifications::IslandAvailability {
    use crate::ui::panels::notifications::IslandAvailability;
    if crate::app::dispatcher_window().0.is_null() {
        return IslandAvailability::Unavailable;
    }
    ISLAND_HOST.with(|slot| {
        let host = slot.borrow();
        let Some(host) = host.as_ref() else { return IslandAvailability::Unavailable; };
        let state = host.state.borrow();
        match (state.suspended, state.smart_hide_shown, has_bar_host) {
            (false, true, _) => IslandAvailability::Shown,
            (false, false, true) => IslandAvailability::SmartHidden,
            _ => IslandAvailability::Unavailable,
        }
    })
}

pub(crate) fn notification_toast_visibility_changed() {
    appbar::evaluate_bar_smart_hide();
    // When the hold ends behind a maximized window, let the shared slide finish
    // instead of synchronizing visibility to hidden before its first frame.
    let shown = ISLAND_HOST.with(|slot| slot.borrow().as_ref()
        .is_some_and(|host| host.state.borrow().smart_hide_shown));
    if shown {
        sync_island_state_on_main_thread();
    }
}

fn island_fullscreen() -> bool {
    if tab_active() == Some(crate::ui::panel::PanelId::Notifications) {
        return TAB_SESSION.with(|slot| slot.borrow().as_ref()
            .is_some_and(|tab| appbar::is_monitor_fullscreen(&tab.monitor)));
    }
    appbar::primary_is_fullscreen()
}

pub(crate) const TAB_HEADER: f32 = 34.0;
const TAB_ID: u32 = 1000;
const TAB_OPEN: u32 = 1098;
const TAB_W: f32 = 540.0;

struct TabSession {
    id: crate::ui::panel::PanelId,
    monitor: String,
    dismiss: Option<crate::rail::DismissHooks>,
}

thread_local! {
    static TAB_SESSION: RefCell<Option<TabSession>> = const { RefCell::new(None) };
    static HOVERED_TAB: std::cell::Cell<Option<crate::ui::panel::PanelId>> = const { std::cell::Cell::new(None) };
}

fn tab_from_hit(id: u32) -> Option<crate::ui::panel::PanelId> {
    let idx = id.checked_sub(TAB_ID)? as usize;
    crate::ui::panel::PanelId::ALL.get(idx).copied()
}

pub(crate) fn tab_active() -> Option<crate::ui::panel::PanelId> {
    TAB_SESSION.with(|s| s.borrow().as_ref().map(|tab| tab.id))
}

pub(crate) fn tab_origin() -> Option<(POINT, u32)> {
    ISLAND_HOST.with(|h| {
        let h = h.borrow();
        let state = h.as_ref()?.state.borrow();
        Some((POINT { x: state.window_rect.left, y: state.window_rect.top }, state.dpi))
    })
}

pub(crate) fn redraw_tab() {
    let height = tab_active().map(crate::ui::panels::height);
    ISLAND_HOST.with(|h| {
        if let Some(host) = h.borrow().as_ref() {
            let stale = height.zip(host.state.try_borrow().ok()).is_some_and(|(height, st)| {
                st.window_rect.bottom - st.window_rect.top != tab_height_px(height, st.dpi)
            });
            // Posted: the caller may be inside one of this window's own callbacks.
            if stale { let _ = AppHandle.run_on_main_thread(fit_tab); }
            host.window.request_redraw();
        }
    });
}

fn tab_height_px(height: f32, dpi: u32) -> i32 {
    let scale = crate::ui::DpiScale::from_dpi(dpi);
    scale.dip_to_px(height + 5.0) - scale.dip_to_px(5.0)
}

/// Resizes the open panel to its content, and moves the outside-click area with it.
fn fit_tab() {
    if tab_active().is_none() { return; }
    reposition_inner(false);
    let Some(rect) = get_window_rect(HWND(hwnd() as *mut c_void)) else { return };
    TAB_SESSION.with(|s| {
        if let Some(dismiss) = s.borrow().as_ref().and_then(|tab| tab.dismiss.as_ref()) {
            dismiss.set_bounds(rect);
        }
    });
}

pub(crate) fn show_tab(id: crate::ui::panel::PanelId, mon: &monitor::MonitorInfo) {
    use crate::ui::panel::PanelId;
    if id != PanelId::Search && !crate::config::current_payload().config.island.tabs.contains(&id) {
        return;
    }
    if tab_active() != Some(id) {
        crate::ui::panels::close(tab_active());
    }
    HOVERED_TAB.with(|h| h.set(None));
    TAB_SESSION.with(|s| *s.borrow_mut() = Some(TabSession {
        id, monitor: mon.name.clone(), dismiss: None,
    }));
    crate::ui::panels::notifications::clear_toast();
    reposition_inner(true);
    if let Some(rect) = get_window_rect(HWND(hwnd() as *mut c_void)) {
        let dismiss = if matches!(id, PanelId::Search | PanelId::NotesTodo | PanelId::Calendar | PanelId::Clipboard | PanelId::Tools | PanelId::Notifications) {
            crate::rail::DismissHooks::pointer_only(rect, close_tab)
        } else {
            crate::rail::DismissHooks::new(rect, rect, close_tab)
        };
        TAB_SESSION.with(|s| {
            if let Some(tab) = s.borrow_mut().as_mut() { tab.dismiss = Some(dismiss); }
        });
    }
    crate::ui::panels::open(id);
    redraw_tab();
    appbar::evaluate_bar_smart_hide();
}

pub(crate) fn close_tab() {
    HOVERED_TAB.with(|h| h.set(None));
    let prev = TAB_SESSION.with(|s| s.borrow_mut().take());
    if let Some(tab) = prev {
        crate::ui::panels::close(Some(tab.id));
        reposition_inner(true);
        sync_island_state_on_main_thread();
        appbar::evaluate_bar_smart_hide();
    }
}

/// True while the Island Panel, Island Audio popover, or Music hover card is open and must hold
/// BOTH the Topbar and the Island shown under `smart_hide`.
pub fn has_open_popover_or_panel() -> bool {
    if tab_active().is_some()
        || crate::audio_popup::is_open(crate::audio_popup::Source::Island)
    {
        return true;
    }
    ISLAND_HOST.with(|slot| {
        slot.borrow().as_ref().is_some_and(|host| {
            host.state
                .try_borrow()
                .is_ok_and(|st| st.controller.hover_open_locked || st.music_panel.open)
        })
    })
}

/// Slides the Island in or out together with its host Topbar from the single shared `smart_hide`
/// decision (same duration; snaps immediately when `slide_ms == 0` or animations are off).
pub fn set_smart_hide_shown(shown: bool, slide_ms: u64) {
    if !shown && crate::audio_popup::is_open(crate::audio_popup::Source::Island) {
        crate::audio_popup::close();
    }
    let now = Instant::now();
    let now_ms = monotonic_now_ms();
    let (needs_sync, instant_hide) = ISLAND_HOST.with(|slot| {
        let borrow = slot.borrow();
        let Some(host) = borrow.as_ref() else {
            return (false, false);
        };
        let mut st = host.state.borrow_mut();
        if st.smart_hide_shown == shown && st.visible == shown {
            return (false, false);
        }
        let progress = host.window.eased_progress(SLIDE_ANIM_ID, now);
        let current = crate::bar::slide_offset(st.slide_from, st.smart_hide_shown, progress);
        st.slide_from = current;
        st.smart_hide_shown = shown;
        if !shown {
            st.hovered_region = None;
            st.controller = reduce_hover_change(st.controller.clone(), false, now_ms);
            st.music_panel.close();
        }
        let animate = slide_ms > 0 && host.window.is_animations_enabled();
        if !shown && !animate {
            st.slide_from = 1.0;
            return (false, true);
        }
        let was_visible = st.visible;
        crate::ui::comp_window::trace_glass_reveal(host.window.hwnd(), "Island", shown);
        // cancel_hover synchronously dispatches HoverLeave to IslandWindowHandler.
        drop(st);
        if shown {
            host.window
                .start_transition(SLIDE_ANIM_ID, Duration::from_millis(slide_ms), now);
            host.window.request_redraw();
            (!was_visible, false)
        } else {
            host.window.cancel_hover();
            host.window
                .start_transition(SLIDE_ANIM_ID, Duration::from_millis(slide_ms), now);
            host.window.request_redraw();
            (false, false)
        }
    });
    if needs_sync {
        sync_island_state_on_main_thread();
    } else if instant_hide {
        hide_island_if_slid_out();
    }
}

fn hide_island_if_slid_out() {
    let now = Instant::now();
    ISLAND_HOST.with(|slot| {
        let borrow = slot.borrow();
        let Some(host) = borrow.as_ref() else {
            return;
        };
        {
            let mut st = host.state.borrow_mut();
            let done = !st.smart_hide_shown
                && tab_active().is_none()
                && (host.window.eased_progress(SLIDE_ANIM_ID, now) >= 1.0 || st.slide_from >= 1.0);
            if !done || !st.visible {
                return;
            }
            st.visible = false;
            st.hovered_region = None;
        }
        host.window.cancel_hover();
        host.window.set_visible(false);
    });
}

fn active_tabs() -> Vec<crate::ui::panel::PanelId> {
    use crate::ui::panel::PanelId;
    let config = crate::config::current_payload();
    PanelId::ALL.iter().copied().filter(|id| {
        *id == PanelId::Search || config.config.island.tabs.contains(id)
    }).collect()
}

fn choose_island_monitor_name<'a>(
    tab_session_monitor: Option<&'a str>,
    configured_island_monitor: Option<&'a str>,
) -> Option<&'a str> {
    tab_session_monitor.or(configured_island_monitor)
}

fn tab_target_for_click(id: u32) -> Option<u32> {
    if id >= TAB_ID {
        Some(id)
    } else if matches!(id, HIT_MUSIC_TAB | HIT_HOVER_CARD) {
        Some(TAB_ID)
    } else {
        None
    }
}

fn activate_tab(id: u32) {
    use crate::ui::panel::PanelId;
    let tab = if id == TAB_OPEN {
        active_tabs().first().copied()
    } else {
        PanelId::ALL.get((id - TAB_ID) as usize).copied()
    };
    let Some(tab) = tab else { return };
    let name = TAB_SESSION.with(|s| s.borrow().as_ref().map(|t| t.monitor.clone()));
    let owner = HWND(hwnd() as *mut c_void);
    let mon = if tab == PanelId::Search && name.is_none() {
        crate::edit_mode::target_monitor()
    } else {
        name.and_then(|name| monitor::resolve_monitor_by_name(&name, owner))
            .or_else(|| {
                appbar::island_monitor_name()
                    .and_then(|name| monitor::resolve_monitor_by_name(&name, owner))
            })
            .or_else(|| monitor::resolve_primary_monitor(owner))
    };
    let Some(mon) = mon else { return };
    if tab == PanelId::Search {
        let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        show_tab(tab, &mon);
        crate::ui::panels::search::start(fg);
    } else {
        show_tab(tab, &mon);
    }
}

/// The icon row: one 32px cell per tab, centred.
fn tab_cell(slot: usize, count: usize) -> Rect {
    tab_cell_in(slot, count, TAB_W)
}

/// The icon row of a panel `width` DIPs wide (the hover card is narrower than the full panel).
fn tab_cell_in(slot: usize, count: usize, width: f32) -> Rect {
    let step = ((width - 16.0) / count.max(1) as f32).min(36.0);
    Rect::new((width - step * count as f32) / 2.0 + step * slot as f32, 4.0, step, 30.0)
}

pub(crate) struct NotificationPaint {
    pub rect: Rect,
    pub radius: f32,
    pub expanded: bool,
    pub flat_top: bool,
    pub comp_blur: bool,
    pub interactive: bool,
}

pub(crate) fn paint_notification_island(
    p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, entry: &crate::notification_feed::Entry,
    image: Option<&crate::ui::surface::ImageData>, paint: NotificationPaint, tabs: &[crate::ui::panel::PanelId],
) -> Result<()> {
    use crate::ui::panel::PanelId;
    use crate::ui::panels::notifications;
    let rect = paint.rect;
    let pal = &theme.palette;
    let fill = pal.glass_surface(paint.comp_blur);
    if paint.flat_top { p.fill_bottom_rounded_rect(rect, paint.radius, fill)?; }
    else { p.fill_rounded_rect(rect, paint.radius, fill)?; }
    if paint.interactive {
        hits.push_rounded(notifications::TOAST_HIT, rect, paint.radius, CursorKind::Hand);
        if paint.flat_top {
            hits.push_rect(notifications::TOAST_HIT, Rect::new(rect.x, rect.y, rect.width,
                paint.radius.min(rect.height)), CursorKind::Hand);
        }
    }
    let interior = |p: &Painter<'_>| -> Result<()> {
        if paint.expanded {
            for (slot, tab) in tabs.iter().enumerate() {
                let cell = tab_cell_in(slot, tabs.len(), rect.width);
                let cell = Rect::new(rect.x + cell.x, rect.y + cell.y, cell.width, cell.height);
                let selected = *tab == PanelId::Notifications;
                p.draw_glyph(tab.glyph(), Rect::new(cell.x, cell.y, cell.width, 24.0), 15.0,
                    if selected { pal.ink } else { pal.text_muted })?;
                if selected {
                    p.fill_rounded_rect(Rect::new(cell.x + cell.width / 2.0 - 2.0,
                        cell.bottom() - 4.0, 4.0, 4.0), 2.0, pal.accent)?;
                }
                if paint.interactive && cell.bottom() <= rect.bottom() && !selected {
                    if let Some(index) = PanelId::ALL.iter().position(|candidate| candidate == tab) {
                        hits.push_rect(TAB_ID + index as u32, cell, CursorKind::Hand);
                    }
                }
            }
        }
        notifications::paint_toast_content(p, theme, entry, image, rect, paint.expanded)
    };
    if paint.flat_top {
        p.with_bottom_rounded_clip(rect, paint.radius, interior)?;
        p.stroke_bottom_rounded_rect(rect, paint.radius, 1.0, pal.line)
    } else {
        p.with_rounded_clip(rect, paint.radius, interior)?;
        p.stroke_rounded_rect(rect, paint.radius, 1.0, pal.line)
    }
}

/// The tab one wheel notch away, stopping at both ends.
fn step_tab(active: usize, count: usize, down: bool) -> usize {
    if down { (active + 1).min(count.saturating_sub(1)) } else { active.saturating_sub(1) }
}

/// Places the hover tooltip pill centred below `cell`, clamped inside the panel's horizontal bounds.
pub(crate) fn tab_tooltip_rect(cell: Rect, text_w: f32, panel_w: f32) -> Rect {
    const PAD_X: f32 = 8.0;
    const H: f32 = 24.0;
    const GAP: f32 = 4.0;
    const MARGIN: f32 = 8.0;
    let max_w = (panel_w - MARGIN * 2.0).max(0.0);
    let w = (text_w.ceil() + PAD_X * 2.0).min(max_w);
    let raw_x = cell.x + (cell.width - w) / 2.0;
    let max_x = (panel_w - MARGIN - w).max(MARGIN);
    let x = raw_x.clamp(MARGIN, max_x);
    Rect::new(x, cell.bottom() + GAP, w, H)
}

fn paint_tab(
    painter: &Painter<'_>,
    hits: &mut HitMap,
    state: &IslandRuntimeState,
    ctx: &mut WindowCtx<'_>,
) -> Option<Result<()>> {
    let id = tab_active()?;
    let tabs = active_tabs();
    let hovered = HOVERED_TAB.with(|h| h.get());
    let theme = &state.theme;
    let comp_blur = ctx.has_composition_backdrop();
    let height = crate::ui::panels::height(id);
    let background = Rect::new(0.0, 0.0, TAB_W, height);
    if comp_blur {
        if theme.palette.material == Material::Glass {
            ctx.set_backdrop_shape(background, 14.0);
        }
        ctx.set_region_spec(background, 14.0, None);
    }
    let paint = || -> Result<()> {
        let fill = if comp_blur {
            theme.palette.island_panel_blurred_surface()
        } else {
            crate::ui::panels::search::launcher_fill(&theme.palette)
        };
        painter.fill_rounded_rect(background, 14.0, fill)?;
        painter.stroke_rounded_rect(background, 14.0, 1.0, theme.palette.line)?;
        for (slot, tab) in tabs.iter().enumerate() {
            let cell = tab_cell(slot, tabs.len());
            let selected = *tab == id;
            let is_hovered = hovered == Some(*tab);
            painter.draw_glyph(
                tab.glyph(),
                Rect::new(cell.x, cell.y, cell.width, 24.0),
                15.0,
                if selected || is_hovered { theme.palette.ink } else { theme.palette.text_muted },
            )?;
            if selected {
                painter.fill_rounded_rect(Rect::new(cell.x + cell.width / 2.0 - 2.0, cell.bottom() - 4.0, 4.0, 4.0), 2.0, theme.palette.accent)?;
            }
            if *tab == crate::ui::panel::PanelId::Notifications && crate::ui::panels::notifications::unread() {
                painter.fill_rounded_rect(Rect::new(cell.x + cell.width * 0.5 + 7.0, cell.y + 4.0,
                    4.0, 4.0), 2.0, theme.palette.accent)?;
            }
        }
        Ok(())
    };
    Some(paint().and_then(|()| {
        hits.push_rounded(0, background, 14.0, CursorKind::Arrow);
        for (slot, tab) in tabs.iter().enumerate() {
            let index = crate::ui::panel::PanelId::ALL.iter().position(|x| x == tab).unwrap();
            hits.push_rect(TAB_ID + index as u32, tab_cell(slot, tabs.len()), CursorKind::Hand);
        }
        if id == crate::ui::panel::PanelId::Music {
            paint_music_tab(painter, hits, state)?;
        }
        crate::ui::panels::paint(id, painter, hits, theme)?;
        if let Some(tab) = hovered {
            if let Some(slot) = tabs.iter().position(|t| *t == tab) {
                let label = tab.label();
                let opts = TextOptions {
                    align: TextAlign::Center,
                    valign: VertAlign::Center,
                    ..TextOptions::single_line()
                };
                let text_w = painter
                    .measure_text(label, theme.text.tooltip, TextOptions::single_line(), TAB_W, 24.0)
                    .map_or(72.0, |(w, _)| w);
                let tip = tab_tooltip_rect(tab_cell(slot, tabs.len()), text_w, TAB_W);
                painter.fill_rounded_rect(tip, 8.0, theme.palette.solid)?;
                painter.stroke_rounded_rect(tip, 8.0, 1.0, theme.palette.line)?;
                painter.draw_text(label, tip, theme.text.tooltip, theme.palette.ink, opts)?;
            }
        }
        Ok(())
    }))
}

/// One-shot repaint timer for the open Music tab's wave and clock.
const MUSIC_FRAME_TIMER_ID: usize = 3099;

fn paint_music_tab(painter: &Painter<'_>, hits: &mut HitMap, state: &IslandRuntimeState) -> Result<()> {
    use crate::ui::panels::music;
    let now_ms = monotonic_now_ms();
    let media = &state.controller.display_media;
    music::remember(media, state.controller.display_cover_art.clone());
    let audio = crate::audio_devices::snapshot();
    let output = audio.output.iter().find(|d| d.selected).map_or("", |d| d.label.as_str());
    let index = crate::launcher::snapshot();
    let places = music::places(|name| index.as_ref().is_some_and(|i| i.iter().any(|e| e.name.eq_ignore_ascii_case(name))));
    let last = music::last();
    let position_ms = state.current_display_position_ms(now_ms);
    let input = music::Input {
        media,
        art: state.controller.display_cover_art.as_deref(),
        position_ms,
        lyric: crate::lyrics::current(position_ms),
        volume: audio.app.as_ref().map(|app| (app.level, app.muted))
            .or_else(|| audio.volume.map(|level| (level, audio.muted))),
        output_label: output,
        last: last.as_ref(),
        places: &places,
        now_ms,
        animate: crate::ui::system_animations_enabled(),
        lyric_progress_override: None,
    };
    music::paint(painter, hits, &state.theme, &input)?;
    let hwnd = ISLAND_HWND.load(Ordering::SeqCst);
    if let Some(delay) = music::frame_ms(&input).filter(|_| hwnd != 0) {
        unsafe { SetTimer(HWND(hwnd as *mut c_void), MUSIC_FRAME_TIMER_ID, delay, None); }
    }
    Ok(())
}

fn reposition_inner(force: bool) {
    let raw = ISLAND_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);

    let tab_monitor = TAB_SESSION.with(|s| s.borrow().as_ref().map(|tab| tab.monitor.clone()));
    let configured_monitor = appbar::island_monitor_name();
    let Some(mon) = choose_island_monitor_name(tab_monitor.as_deref(), configured_monitor.as_deref())
        .and_then(|name| monitor::resolve_monitor_by_name(name, hwnd))
        .or_else(|| monitor::resolve_primary_monitor(hwnd)) else {
        logger::warn("island::reposition: primary monitor unavailable");
        return;
    };

    let now_ms = monotonic_now_ms();
    let summoned = tab_active() == Some(crate::ui::panel::PanelId::Search);
    let fullscreen = !summoned && island_fullscreen();

    let (prev_rect, prev_dpi, prev_visible, want_visible) = ISLAND_HOST.with(|slot| {
        let borrow = slot.borrow();
        let Some(host) = borrow.as_ref() else {
            return (RECT::default(), 0, false, false);
        };
        let mut st = host.state.borrow_mut();
        let was_vis = st.visible;
        st.controller = advance_island_timers(st.controller.clone(), now_ms);
        let view = st.current_view(now_ms);
        let content_visible = tab_active().is_some() || notification_geometry().is_some() || TOAST.with(|toast| toast.borrow().is_some()) || view.kind != IslandViewKind::Hidden;
        let want = should_island_be_visible(st.suspended && !summoned, fullscreen, content_visible);
        st.visible = want;
        (st.window_rect, st.dpi, was_vis, want)
    });

    if prev_visible && !want_visible {
        if crate::audio_popup::is_open(crate::audio_popup::Source::Island) {
            crate::audio_popup::close();
        }
        let now_inst = Instant::now();
        ISLAND_HOST.with(|slot| {
            if let Some(host) = slot.borrow().as_ref() {
                host.window.cancel_hover();
                host.window.stop_transition(SIZE_ANIM_ID);
                host.window.set_loop(EQ_ANIM_ID, false, now_inst);
                host.window.set_loop(PROGRESS_ANIM_ID, false, now_inst);
                let mut st = host.state.borrow_mut();
                st.hovered_region = None;
                st.controller = reduce_hover_change(st.controller.clone(), false, now_ms);
                st.kill_all_timers(hwnd);
            }
        });
    }

    let new_rect = if tab_monitor.is_some() {
        let scale = crate::ui::DpiScale::from_dpi(mon.dpi);
        let width = scale.dip_to_px(TAB_W);
        let left = mon.bounds.left + (mon.bounds.right - mon.bounds.left - width) / 2;
        let top = mon.bounds.top + scale.dip_to_px(5.0);
        let height = tab_height_px(tab_active().map_or(470.0, crate::ui::panels::height), mon.dpi);
        if tab_active() == Some(crate::ui::panel::PanelId::Notifications) {
            let left = left.clamp(mon.work.left, (mon.work.right - width).max(mon.work.left));
            let top = top.clamp(mon.work.top, (mon.work.bottom - height).max(mon.work.top));
            RECT { left, top, right: left + width, bottom: top + height }
        } else {
            RECT { left, top, right: left + width, bottom: top + height }
        }
    } else {
        compute_island_rect(&mon)
    };
    let actual_rect = get_window_rect(hwnd);
    let currently_visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    let needs_reposition =
        should_reposition_island(force, prev_rect, prev_dpi, new_rect, mon.dpi, actual_rect);

    if !needs_reposition && currently_visible == want_visible {
        if want_visible {
            appbar::ensure_bars_below_island();
        }
        return;
    }

    // Publish target rect BEFORE SetWindowPos / UpdateLayeredWindow so WM_WINDOWPOSCHANGING
    // accepts our own move without fighting it.
    EXPECTED_RECT.with(|r| r.set(new_rect));
    ISLAND_HOST.with(|slot| {
        if let Some(host) = slot.borrow().as_ref() {
            let mut st = host.state.borrow_mut();
            st.window_rect = new_rect;
            st.dpi = mon.dpi;
        }
    });

    // Paint the layered surface at the exact physical bounds & DPI BEFORE revealing the window.
    if want_visible {
        ISLAND_HOST.with(|slot| {
            if let Some(host) = slot.borrow().as_ref() {
                host.window.set_bounds_px(new_rect, mon.dpi);
            }
        });
    }

    let width_px = new_rect.right - new_rect.left;
    let height_px = new_rect.bottom - new_rect.top;
    let (insert_after, flags) = appbar::island_window_pos_params(hwnd, !want_visible);

    if let Err(e) = unsafe {
        SetWindowPos(
            hwnd,
            insert_after,
            new_rect.left,
            new_rect.top,
            width_px,
            height_px,
            flags,
        )
    } {
        EXPECTED_RECT.with(|r| r.set(prev_rect));
        ISLAND_HOST.with(|slot| {
            if let Some(host) = slot.borrow().as_ref() {
                let mut st = host.state.borrow_mut();
                st.window_rect = prev_rect;
                st.dpi = prev_dpi;
            }
        });
        logger::error(format!("island::reposition: SetWindowPos failed: {e}"));
        return;
    }

    if want_visible {
        appbar::ensure_bars_below_island();
    } else {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }

    logger::info(format!(
        "Island positioned: primary={} rect=({}, {}, {}, {}) size={}x{} dpi={}",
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

/// Suspends (hides and stops all animations/timers) while a fullscreen app covers the primary
/// monitor; restores cleanly on exit. Called on the main UI thread by `appbar.rs`.
pub fn set_suspended(suspend: bool) {
    if suspend {
        crate::ui::panels::notifications::discard_toast_fullscreen();
    }
    if suspend && tab_active().is_some_and(|id| id != crate::ui::panel::PanelId::Search) {
        close_tab();
    }

    let changed = ISLAND_HOST.with(|slot| {
        let borrow = slot.borrow();
        let Some(host) = borrow.as_ref() else {
            return false;
        };
        let mut st = host.state.borrow_mut();
        if st.suspended == suspend {
            return false;
        }
        st.suspended = suspend;
        true
    });
    if !suspend {
        let _ = AppHandle.run_on_main_thread(crate::reminders::poll);
    }
    if changed {
        sync_island_state_on_main_thread();
    }
}

/// Applies hot-reloaded config or primary monitor edge changes on the main UI thread.
const ISLAND_NUMBER_BASE: i32 = 0x4d60;
const ISLAND_NUMBER_MODS: u32 = 0x1; // Alt

thread_local! {
    static ISLAND_NUMBERS_WANTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ISLAND_NUMBERS_SUSPENDED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ISLAND_NUMBERS_REGISTERED: std::cell::Cell<[bool; 9]> = const { std::cell::Cell::new([false; 9]) };
}

/// Maps `Alt+<digit>` (1..=9) to the Nth enabled Island Panel tab (in icon-strip order).
/// Digits beyond the enabled tab count return `None`.
pub fn number_tab(digit: u8, tabs: &[crate::ui::panel::PanelId]) -> Option<crate::ui::panel::PanelId> {
    let slot = usize::from(digit.checked_sub(1)?);
    (digit <= 9).then(|| tabs.get(slot).copied()).flatten()
}

/// Decodes a `WM_HOTKEY` id belonging to Island's `Alt+1..9` range into its 1..=9 digit.
pub fn number_hotkey(id: i32) -> Option<u8> {
    let i = id.checked_sub(ISLAND_NUMBER_BASE).filter(|i| (0..9).contains(i))?;
    Some(i as u8 + 1)
}

/// Computes which `Alt+1..9` digits should be registered, yielding to any user-configured shortcut.
fn desired_number_digits(enabled: bool, conflicts: &[(u32, u32)]) -> [bool; 9] {
    let mut want = [false; 9];
    if !enabled {
        return want;
    }
    for digit in 1..=9usize {
        let vk = 0x30 + digit as u32;
        if !conflicts.contains(&(ISLAND_NUMBER_MODS, vk)) {
            want[digit - 1] = true;
        }
    }
    want
}

fn sync_number_hotkeys(on: bool, conflicts: &[(u32, u32)]) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_NOREPEAT,
    };
    let want = desired_number_digits(on && !ISLAND_NUMBERS_SUSPENDED.get(), conflicts);
    let mut reg = ISLAND_NUMBERS_REGISTERED.get();
    let hwnd = crate::app::dispatcher_window();
    let mut taken = 0;
    for (idx, &should_reg) in want.iter().enumerate() {
        if reg[idx] == should_reg {
            continue;
        }
        let id = ISLAND_NUMBER_BASE + idx as i32;
        unsafe {
            if !should_reg {
                let _ = UnregisterHotKey(hwnd, id);
                reg[idx] = false;
            } else if RegisterHotKey(hwnd, id, MOD_ALT | MOD_NOREPEAT, 0x31 + idx as u32).is_ok() {
                reg[idx] = true;
            } else {
                taken += 1;
            }
        }
    }
    ISLAND_NUMBERS_REGISTERED.set(reg);
    if taken > 0 {
        logger::warn("island: some Alt+1..9 shortcuts are taken by another app");
    }
}

/// Registers (or releases) global `Alt+1..9` shortcuts while the Island is active.
pub fn configure_number_hotkeys(on: bool, cfg: &crate::config::MarginConfig) {
    ISLAND_NUMBERS_WANTED.set(on);
    let conflicts = if on { cfg.user_hotkey_bindings() } else { Vec::new() };
    sync_number_hotkeys(on, &conflicts);
}

/// Temporarily releases (or restores) Island's `Alt+1..9` hotkeys, e.g. while recording a shortcut.
pub fn suspend_number_hotkeys(suspended: bool) {
    ISLAND_NUMBERS_SUSPENDED.set(suspended);
    let on = ISLAND_NUMBERS_WANTED.get();
    let conflicts = if on && !suspended {
        crate::config::current_payload().config.user_hotkey_bindings()
    } else {
        Vec::new()
    };
    sync_number_hotkeys(on, &conflicts);
}

/// Opens the Island Panel on the Nth enabled tab (1..=9), or switches to it if already open.
pub fn open_number_tab(digit: u8) {
    let active = ISLAND_HOST.with(|slot| slot.borrow().is_some());
    if !active {
        return;
    }
    let Some(tab) = number_tab(digit, &active_tabs()) else {
        return;
    };
    let index = crate::ui::panel::PanelId::ALL
        .iter()
        .position(|x| *x == tab)
        .unwrap_or(0);
    activate_tab(TAB_ID + index as u32);
}

pub fn apply_config(payload: &ConfigPayload) {
    if tab_active().is_some_and(|id| id != crate::ui::panel::PanelId::Search && !payload.config.island.tabs.contains(&id)) {
        close_tab();
    }
    let island_active = ISLAND_HOST.with(|slot| slot.borrow().is_some());
    configure_number_hotkeys(island_active, &payload.config);

    let theme = Theme::from_config(&payload.config);
    let changed = ISLAND_HOST.with(|slot| {
        let borrow = slot.borrow();
        let Some(host) = borrow.as_ref() else {
            return false;
        };
        let mut st = host.state.borrow_mut();
        let diff = st.theme != theme
            || st.config != payload.config
            || st.primary_edge != payload.primary_edge;
        if !payload.config.island.tabs.contains(&crate::ui::panel::PanelId::Music) {
            st.music_panel.close();
            st.controller = reduce_hover_change(st.controller.clone(), false, monotonic_now_ms());
        }
        st.config = payload.config.clone();
        st.primary_edge = payload.primary_edge;
        st.theme = theme;
        diff
    });
    if changed {
        sync_island_state_on_main_thread();
    }
}

/// Thread-safe entry point called from the background media worker thread.
/// Never holds any lock across main-thread dispatch.
pub fn notify_media_updated(snapshot: NativeMediaSnapshot) {
    let Some(app) = APP_HANDLE.get() else {
        return;
    };
    if let Err(e) = app.run_on_main_thread(move || {
        crate::lyrics::refresh(&snapshot.payload);
        if tab_active() == Some(crate::ui::panel::PanelId::Music) {
            crate::audio_devices::follow(snapshot.payload.source_app_id.clone());
        }
        let now_ms = monotonic_now_ms();
        ISLAND_HOST.with(|slot| {
            if let Some(host) = slot.borrow().as_ref() {
                let mut st = host.state.borrow_mut();
                st.controller = reduce_media_payload(
                    st.controller.clone(),
                    snapshot.payload,
                    snapshot.cover_art_image,
                    snapshot.art_included,
                    now_ms,
                    true,
                );
            }
        });
        sync_island_state_on_main_thread();
    }) {
        logger::warn(format!("island: run_on_main_thread(media) failed: {e}"));
    }
}

/// Thread-safe entry point called from the Pomodoro worker/command path.
/// Never holds any lock across main-thread dispatch.
pub fn notify_pomodoro_updated(payload: PomodoroPayload) {
    let Some(app) = APP_HANDLE.get() else {
        return;
    };
    if let Err(e) = app.run_on_main_thread(move || {
        ISLAND_HOST.with(|slot| {
            if let Some(host) = slot.borrow().as_ref() {
                host.state.borrow_mut().pomodoro = payload;
            }
        });
        sync_island_state_on_main_thread();
    }) {
        logger::warn(format!("island: run_on_main_thread(pomodoro) failed: {e}"));
    }
}

// ---------------------------------------------------------------------------
// Subclass proc: anti-workarea-nudge clamp + DPI repositioning
// ---------------------------------------------------------------------------

fn clamp_island_windowpos_changing(lparam: LPARAM) {
    if lparam.0 == 0 {
        return;
    }
    let expected = EXPECTED_RECT.with(|r| r.get());
    let in_dpi_change = DPI_CHANGE_DEPTH.with(|d| d.get() > 0);
    let wp = unsafe { &mut *(lparam.0 as *mut WINDOWPOS) };

    if let Some(clamped) =
        clamp_island_windowpos(expected, in_dpi_change, wp.flags, wp.x, wp.y, wp.cx, wp.cy)
    {
        let (orig_x, orig_y, orig_cx, orig_cy) = (wp.x, wp.y, wp.cx, wp.cy);
        wp.x = clamped.x;
        wp.y = clamped.y;
        wp.cx = clamped.cx;
        wp.cy = clamped.cy;
        logger::info(format!(
            "island: clamped external move/resize from ({orig_x}, {orig_y}, {orig_cx}x{orig_cy}) to ({}, {}, {}x{})",
            clamped.x, clamped.y, clamped.cx, clamped.cy
        ));
    }
}

fn restore_island_rect_if_drifted(hwnd: HWND) {
    let expected = EXPECTED_RECT.with(|r| r.get());
    let in_dpi_change = DPI_CHANGE_DEPTH.with(|d| d.get() > 0);
    let pos_fixing = POS_FIXING.with(|f| f.get());
    let actual = get_window_rect(hwnd);

    if !should_restore_island_rect_after_change(expected, in_dpi_change, pos_fixing, actual) {
        return;
    }
    let Some(_guard) = PosFixGuard::try_enter() else {
        return;
    };

    let width_px = expected.right - expected.left;
    let height_px = expected.bottom - expected.top;
    if let Err(e) = unsafe {
        SetWindowPos(
            hwnd,
            HWND::default(),
            expected.left,
            expected.top,
            width_px,
            height_px,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    } {
        logger::warn(format!("island: failed to restore drifted rect: {e}"));
    } else if let Some(actual_rc) = actual {
        logger::info(format!(
            "island: restored drifted rect ({}, {}, {}, {}) -> ({}, {}, {}, {})",
            actual_rc.left,
            actual_rc.top,
            actual_rc.right,
            actual_rc.bottom,
            expected.left,
            expected.top,
            expected.right,
            expected.bottom
        ));
    }
}

unsafe extern "system" fn island_subclass_proc(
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
            clamp_island_windowpos_changing(lparam);
            return res;
        }
        WM_WINDOWPOSCHANGED => {
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            restore_island_rect_if_drifted(hwnd);
            return res;
        }
        WM_DPICHANGED => {
            let _dpi_guard = DpiChangeGuard::enter();
            let res = DefSubclassProc(hwnd, msg, wparam, lparam);
            drop(_dpi_guard);
            reposition_if_moved();
            return res;
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, CLOSE_DELAY_TIMER_ID);
            let _ = KillTimer(hwnd, GRACE_TIMER_ID);
            let _ = KillTimer(hwnd, PROGRESS_TIMER_ID);
            let _ = KillTimer(hwnd, DATE_TIMER_ID);
            let _ = RemoveWindowSubclass(hwnd, Some(island_subclass_proc), uidsubclass);
        }
        _ => {}
    }

    DefSubclassProc(hwnd, msg, wparam, lparam)
}

// ---------------------------------------------------------------------------
// Comprehensive unit tests (ported from tests/media.test.mjs + native UI)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ColorMode, Material};
    use crate::ui::surface::{DibSurface, Graphics};
    use crate::ui::tokens::TRANSPARENT;
    use crate::ui::DpiScale;

    fn test_window_rect() -> RECT {
        RECT {
            left: 720,
            top: 0,
            right: 1200,
            bottom: 200,
        }
    }

    fn compact_hit_rect(bar_height: f64) -> PillRect {
        let (h, r) = compute_collapsed_pill_metrics(bar_height);
        PillRect {
            x: (ISLAND_LOGICAL_WIDTH - 190.0) / 2.0,
            y: ISLAND_TOP_OFFSET_LOGICAL,
            width: 190.0,
            height: h,
            radius: r,
        }
    }

    fn make_art(tag: u8) -> Arc<ImageData> {
        Arc::new(
            ImageData::from_rgba(2, 2, &[tag, 10, 20, 255, tag, 10, 20, 255, tag, 10, 20, 255, tag, 10, 20, 255])
                .unwrap(),
        )
    }

    fn make_track_payload(
        status: PlaybackState,
        title: &str,
        artist: &str,
        app_name: &str,
        source_app_id: &str,
        art_revision: u64,
    ) -> MediaPayload {
        MediaPayload {
            status,
            title: title.to_string(),
            artist: artist.to_string(),
            app_name: app_name.to_string(),
            source_app_id: source_app_id.to_string(),
            position_ms: 15_000,
            duration_ms: 210_000,
            playback_rate: 1.0,
            controls: MediaControls {
                can_previous: true,
                can_play_pause: true,
                can_next: true,
                can_seek: false,
            },
            art_revision,
            cover_art: None,
        }
    }

    fn default_pomodoro() -> PomodoroPayload {
        PomodoroPayload {
            phase: PomodoroPhase::Focus,
            round: 1,
            total_rounds: 4,
            status: PomodoroStatus::Idle,
            remaining_ms: 25 * 60 * 1000,
            phase_duration_ms: 25 * 60 * 1000,
            show_in_island: true,
            island_visible: false,
        }
    }

    #[test]
    fn island_sits_flush_at_primary_monitor_top_center() {
        let mon = monitor::MonitorInfo {
            name: "DISPLAY1".to_string(),
            bounds: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            work: RECT {
                left: 38,
                top: 48,
                right: 1920,
                bottom: 1032,
            },
            dpi: 96,
            is_primary: true,
        };
        assert_eq!(
            compute_island_rect(&mon),
            RECT {
                left: 720,
                top: 0,
                right: 1200,
                bottom: 200
            }
        );
    }

    #[test]
    fn island_handles_negative_monitor_origin_and_high_dpi() {
        let mon = monitor::MonitorInfo {
            name: "DISPLAY2".to_string(),
            bounds: RECT {
                left: -1920,
                top: -1080,
                right: 0,
                bottom: 0,
            },
            work: RECT {
                left: -1920,
                top: -1042,
                right: -38,
                bottom: -48,
            },
            dpi: 144,
            is_primary: true,
        };
        assert_eq!(
            compute_island_rect(&mon),
            RECT {
                left: -1320,
                top: -1080,
                right: -600,
                bottom: -780
            }
        );
    }

    #[test]
    fn rounded_rect_and_pill_hover_box_respect_5px_offset_all_four_corners_and_top_edge() {
        let wr = test_window_rect();
        let open = open_visible_rect();

        assert!(!point_in_rounded_rect(POINT { x: 960, y: 0 }, wr, open, 1.0));
        assert!(!point_in_rounded_rect(POINT { x: 960, y: 4 }, wr, open, 1.0));
        assert!(point_in_rounded_rect(POINT { x: 960, y: 5 }, wr, open, 1.0));
        assert!(point_in_rounded_rect(POINT { x: 960, y: 164 }, wr, open, 1.0));
        assert!(!point_in_rounded_rect(POINT { x: 960, y: 165 }, wr, open, 1.0));
        assert!(!point_in_rounded_rect(POINT { x: 781, y: 6 }, wr, open, 1.0));
        assert!(!point_in_rounded_rect(POINT { x: 1138, y: 6 }, wr, open, 1.0));
        assert!(!point_in_rounded_rect(POINT { x: 781, y: 163 }, wr, open, 1.0));
        assert!(!point_in_rounded_rect(POINT { x: 1138, y: 163 }, wr, open, 1.0));

        assert!(point_in_open_hover_region(POINT { x: 960, y: 0 }, wr, 1.0));
        assert!(point_in_open_hover_region(POINT { x: 865, y: 0 }, wr, 1.0));
        assert!(point_in_open_hover_region(POINT { x: 1054, y: 4 }, wr, 1.0));
        assert!(!point_in_open_hover_region(POINT { x: 781, y: 2 }, wr, 1.0));
        assert!(!point_in_open_hover_region(POINT { x: 1138, y: 163 }, wr, 1.0));

        let compact = compact_hit_rect(38.0);
        assert!(point_in_pill_hover_box(POINT { x: 865, y: 0 }, wr, compact, 1.0));
        assert!(point_in_pill_hover_box(POINT { x: 960, y: 0 }, wr, compact, 1.0));
        assert!(point_in_pill_hover_box(POINT { x: 1054, y: 0 }, wr, compact, 1.0));
        assert!(point_in_pill_hover_box(POINT { x: 960, y: 32 }, wr, compact, 1.0));
        assert!(!point_in_pill_hover_box(POINT { x: 864, y: 0 }, wr, compact, 1.0));
        assert!(!point_in_pill_hover_box(POINT { x: 1055, y: 0 }, wr, compact, 1.0));
        assert!(!point_in_pill_hover_box(POINT { x: 960, y: 33 }, wr, compact, 1.0));
        assert!(!point_in_pill_hover_box(POINT { x: 866, y: 32 }, wr, compact, 1.0));
    }

    #[test]
    fn clamp_island_windowpos_blocks_workarea_nudges_without_fighting_legitimate_moves() {
        let expected = test_window_rect();

        assert_eq!(
            clamp_island_windowpos(
                expected,
                false,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                720,
                38,
                0,
                0,
            ),
            Some(IslandPosClamp {
                x: 720,
                y: 0,
                cx: 0,
                cy: 0,
            })
        );
        assert_eq!(
            clamp_island_windowpos(expected, false, SWP_NOACTIVATE, 720, 0, 480, 200),
            None
        );
        assert_eq!(
            clamp_island_windowpos(
                expected,
                false,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                0,
                38,
                0,
                0,
            ),
            None
        );
        assert_eq!(
            clamp_island_windowpos(expected, true, SWP_NOZORDER, 720, 38, 720, 300),
            None
        );
    }

    #[test]
    fn reposition_and_post_change_backstop_detect_workarea_drift_without_looping() {
        let target = test_window_rect();
        let nudged = RECT {
            left: 720,
            top: 38,
            right: 1200,
            bottom: 238,
        };
        assert!(!should_reposition_island(false, target, 96, target, 96, Some(target)));
        assert!(should_reposition_island(false, target, 96, target, 96, Some(nudged)));
        assert!(should_reposition_island(false, target, 96, target, 96, None));
        assert!(should_restore_island_rect_after_change(target, false, false, Some(nudged)));
        assert!(!should_restore_island_rect_after_change(target, false, false, Some(target)));
        assert!(!should_restore_island_rect_after_change(target, true, false, Some(nudged)));
        assert!(!should_restore_island_rect_after_change(target, false, true, Some(nudged)));
    }

    #[test]
    fn derive_island_view_state_priority_idle_edges_and_open_lock() {
        const { assert!(ISLAND_SHOW_TITLE) };

        // Idle on top bar: idle capsule; hovering grows into compact date pill.
        assert_eq!(
            derive_island_view_state(PlaybackState::Idle, false, false, true, false, true),
            IslandViewState {
                kind: IslandViewKind::Date,
                status: PlaybackState::Idle,
            }
        );
        assert_eq!(
            derive_island_view_state(PlaybackState::Idle, true, false, true, false, true),
            IslandViewState {
                kind: IslandViewKind::DateExpanded,
                status: PlaybackState::Idle,
            }
        );

        // Idle on non-top bar: hidden.
        assert_eq!(
            derive_island_view_state(PlaybackState::Idle, false, false, true, false, false),
            IslandViewState {
                kind: IslandViewKind::Hidden,
                status: PlaybackState::Idle,
            }
        );

        // Locked-open Hover stays open even on idle.
        assert_eq!(
            derive_island_view_state(PlaybackState::Idle, true, true, true, false, false),
            IslandViewState {
                kind: IslandViewKind::Open,
                status: PlaybackState::Idle,
            }
        );

        // Timer beats date/hidden, media beats timer.
        assert_eq!(
            derive_island_view_state(PlaybackState::Idle, false, false, true, true, false),
            IslandViewState {
                kind: IslandViewKind::Timer,
                status: PlaybackState::Idle,
            }
        );
        assert_eq!(
            derive_island_view_state(PlaybackState::Paused, false, false, true, true, true),
            IslandViewState {
                kind: IslandViewKind::Compact,
                status: PlaybackState::Paused,
            }
        );
        assert_eq!(
            derive_island_view_state(PlaybackState::Playing, false, false, false, true, true),
            IslandViewState {
                kind: IslandViewKind::Pill,
                status: PlaybackState::Playing,
            }
        );
        assert_eq!(
            derive_island_view_state(PlaybackState::Playing, true, false, true, true, true),
            IslandViewState {
                kind: IslandViewKind::Open,
                status: PlaybackState::Playing,
            }
        );
    }

    #[test]
    fn skipping_in_hover_across_idle_gap_stays_open_updates_in_place_and_collapses_on_leave() {
        let art_a = make_art(1);
        let art_b = make_art(2);
        let track_a = make_track_payload(
            PlaybackState::Playing,
            "Song A",
            "Artist A",
            "YouTube Music",
            "MSEdge",
            1,
        );
        let mut idle_gap = idle_media_payload();
        idle_gap.art_revision = 2;
        let track_b = make_track_payload(
            PlaybackState::Playing,
            "Song B",
            "Artist B",
            "YouTube Music",
            "MSEdge",
            3,
        );

        let mut s = create_initial_island_state(0);
        s = reduce_media_payload(s, track_a, Some(art_a.clone()), true, 0, true);
        assert_eq!(
            select_island_view(&s, 0, true, false, true),
            IslandViewState {
                kind: IslandViewKind::Compact,
                status: PlaybackState::Playing,
            }
        );

        s = reduce_hover_change(s, true, 1000);
        assert_eq!(
            select_island_view(&s, 1000, true, false, true),
            IslandViewState {
                kind: IslandViewKind::Open,
                status: PlaybackState::Playing,
            }
        );

        // Idle gap for 950ms inside 2s grace.
        s = reduce_media_payload(s, idle_gap, None, true, 1200, true);
        assert_eq!(
            select_island_view(&s, 2100, true, false, true),
            IslandViewState {
                kind: IslandViewKind::Open,
                status: PlaybackState::Playing,
            }
        );
        assert_eq!(s.display_media.title, "Song A");
        assert!(Arc::ptr_eq(s.display_cover_art.as_ref().unwrap(), &art_a));
        assert_eq!(next_island_deadline_ms(&s, 1500), Some(1200 + IDLE_GRACE_MS));

        // Song B arrives inside grace -> updates in place, stays Open.
        s = reduce_media_payload(s, track_b, Some(art_b.clone()), true, 2150, true);
        assert_eq!(
            select_island_view(&s, 2150, true, false, true),
            IslandViewState {
                kind: IslandViewKind::Open,
                status: PlaybackState::Playing,
            }
        );
        assert_eq!(s.display_media.title, "Song B");
        assert!(Arc::ptr_eq(s.display_cover_art.as_ref().unwrap(), &art_b));
        assert_eq!(s.idle_since_ms, None);

        // Pointer leaves -> collapses back to Compact.
        s = reduce_hover_change(s, false, 2650);
        assert_eq!(
            select_island_view(&s, 2650, true, false, true),
            IslandViewState {
                kind: IslandViewKind::Compact,
                status: PlaybackState::Playing,
            }
        );
    }

    #[test]
    fn real_session_loss_past_grace_keeps_hover_open_with_nothing_playing_then_exits_to_idle_or_timer() {
        let art_a = make_art(1);
        let track_a = make_track_payload(
            PlaybackState::Playing,
            "Song A",
            "Artist A",
            "YouTube Music",
            "MSEdge",
            1,
        );
        let mut idle_p = idle_media_payload();
        idle_p.art_revision = 2;

        let mut s = create_initial_island_state(0);
        s = reduce_media_payload(s, track_a, Some(art_a), true, 0, true);
        s = reduce_hover_change(s, true, 500);
        s = reduce_media_payload(s, idle_p.clone(), None, true, 1000, true);
        // Repeated idle during grace must not push back deadline.
        s = reduce_media_payload(s, idle_p, None, true, 1800, true);
        assert_eq!(s.idle_since_ms, Some(1000));

        let expired_at = 1000 + IDLE_GRACE_MS;
        s = advance_island_timers(s, expired_at);
        assert_eq!(
            select_island_view(&s, expired_at, true, true, true),
            IslandViewState {
                kind: IslandViewKind::Open,
                status: PlaybackState::Idle,
            }
        );
        assert_eq!(format_media_title(&s.display_media), "nothing playing");
        assert!(s.display_cover_art.is_none());
        assert_eq!(s.display_media.controls, MediaControls::default());

        // Pointer leaves -> timer wins if active, otherwise date (top) / hidden (other edges).
        s = reduce_hover_change(s, false, expired_at + 500);
        assert_eq!(
            select_island_view(&s, expired_at + 500, true, true, true),
            IslandViewState {
                kind: IslandViewKind::Timer,
                status: PlaybackState::Idle,
            }
        );
        assert_eq!(
            select_island_view(&s, expired_at + 500, true, false, true),
            IslandViewState {
                kind: IslandViewKind::Date,
                status: PlaybackState::Idle,
            }
        );
        assert_eq!(
            select_island_view(&s, expired_at + 500, true, false, false),
            IslandViewState {
                kind: IslandViewKind::Hidden,
                status: PlaybackState::Idle,
            }
        );
    }

    #[test]
    fn fallback_to_paused_second_player_is_held_during_grace_and_playing_second_player_takes_over_immediately() {
        let art_a1 = make_art(1);
        let art_a2 = make_art(2);
        let art_b = make_art(3);
        let track_a1 = make_track_payload(
            PlaybackState::Playing,
            "A Song 1",
            "Artist A",
            "YouTube Music",
            "MSEdge",
            1,
        );
        let mut idle_gap = idle_media_payload();
        idle_gap.art_revision = 2;
        let paused_b = make_track_payload(
            PlaybackState::Paused,
            "B Song",
            "Artist B",
            "Spotify",
            "SpotifyAB.SpotifyMusic!Spotify",
            3,
        );
        let track_a2 = make_track_payload(
            PlaybackState::Playing,
            "A Song 2",
            "Artist A",
            "YouTube Music",
            "MSEdge",
            4,
        );

        let mut s = create_initial_island_state(0);
        s = reduce_media_payload(s, track_a1.clone(), Some(art_a1.clone()), true, 0, true);
        s = reduce_hover_change(s, true, 500);
        assert!(can_send_media_control(&s, 500));

        // Skip -> idle -> 3ms later paused B: still shows A, controls blocked.
        s = reduce_media_payload(s, idle_gap.clone(), None, true, 1000, true);
        s = reduce_media_payload(s, paused_b.clone(), Some(art_b.clone()), true, 1003, true);
        assert_eq!(s.display_media.title, "A Song 1");
        assert!(!can_send_media_control(&s, 1500));
        assert_eq!(s.idle_since_ms, Some(1000));

        // A returns within grace -> updates in place, controls re-enabled.
        s = reduce_media_payload(s, track_a2, Some(art_a2.clone()), true, 1900, true);
        assert_eq!(s.display_media.title, "A Song 2");
        assert!(Arc::ptr_eq(s.display_cover_art.as_ref().unwrap(), &art_a2));
        assert!(can_send_media_control(&s, 1900));

        // If A never returns, fallback B takes over on expiry with its art.
        let mut fb = create_initial_island_state(0);
        fb = reduce_media_payload(fb, track_a1.clone(), Some(art_a1.clone()), true, 0, true);
        fb = reduce_hover_change(fb, true, 500);
        fb = reduce_media_payload(fb, idle_gap.clone(), None, true, 1000, true);
        fb = reduce_media_payload(fb, paused_b.clone(), Some(art_b.clone()), true, 1003, true);
        let mut paused_b_tick = paused_b.clone();
        paused_b_tick.position_ms = 20_000;
        fb = reduce_media_payload(fb, paused_b_tick, None, false, 1500, true);
        fb = advance_island_timers(fb, 1000 + IDLE_GRACE_MS);
        assert_eq!(fb.display_media.title, "B Song");
        assert_eq!(fb.display_media.position_ms, 20_000);
        assert!(Arc::ptr_eq(fb.display_cover_art.as_ref().unwrap(), &art_b));
        assert!(can_send_media_control(&fb, 1000 + IDLE_GRACE_MS));

        // If B starts playing during fallback grace, B takes over immediately with its cached art!
        let mut takeover = create_initial_island_state(0);
        takeover = reduce_media_payload(takeover, track_a1, Some(art_a1), true, 0, true);
        takeover = reduce_hover_change(takeover, true, 100);
        takeover = reduce_media_payload(takeover, idle_gap, None, true, 1000, true);
        takeover = reduce_media_payload(takeover, paused_b.clone(), Some(art_b.clone()), true, 1003, true);
        let mut playing_b = paused_b;
        playing_b.status = PlaybackState::Playing;
        takeover = reduce_media_payload(takeover, playing_b, None, false, 1400, true);
        assert_eq!(takeover.display_media.title, "B Song");
        assert!(Arc::ptr_eq(takeover.display_cover_art.as_ref().unwrap(), &art_b));
        assert_eq!(takeover.pending_resync_revision, None);
        assert!(can_send_media_control(&takeover, 1400));
    }

    #[test]
    fn paused_session_controlled_in_hover_is_shielded_and_uncontrolled_switch_is_immediate() {
        let art_a = make_art(1);
        let art_b = make_art(2);
        let paused_a = make_track_payload(
            PlaybackState::Paused,
            "A Song",
            "Artist A",
            "YouTube Music",
            "MSEdge",
            1,
        );
        let paused_b = make_track_payload(
            PlaybackState::Paused,
            "B Song",
            "Artist B",
            "Spotify",
            "SpotifyAB.SpotifyMusic!Spotify",
            3,
        );

        // Recently controlled paused A is shielded from paused B during grace.
        let mut s = create_initial_island_state(0);
        s = reduce_media_payload(s, paused_a.clone(), Some(art_a.clone()), true, 0, true);
        s = reduce_hover_change(s, true, 500);
        s = reduce_hover_control(s, 1000);
        s = reduce_media_payload(s, paused_b.clone(), Some(art_b.clone()), true, 1500, true);
        assert_eq!(s.display_media.title, "A Song");
        assert!(!can_send_media_control(&s, 1600));
        s = advance_island_timers(s, 1500 + IDLE_GRACE_MS);
        assert_eq!(s.display_media.title, "B Song");

        // Deliberate switch from uncontrolled paused A to paused B is immediate.
        let mut direct = create_initial_island_state(0);
        direct = reduce_media_payload(direct, paused_a, Some(art_a), true, 0, true);
        direct = reduce_media_payload(direct, paused_b, Some(art_b), true, 5000, true);
        assert_eq!(direct.display_media.title, "B Song");
        assert_eq!(direct.idle_since_ms, None);
        assert!(can_send_media_control(&direct, 5000));
    }

    #[test]
    fn cover_art_resync_triggers_when_track_without_art_recovers_after_idle_gap() {
        let art_a = make_art(1);
        let track_a = make_track_payload(PlaybackState::Playing, "Song A", "A", "App", "A", 1);
        let mut idle_p = idle_media_payload();
        idle_p.art_revision = 2;
        let track_b = make_track_payload(PlaybackState::Playing, "Song B", "B", "App", "A", 2);

        let mut s = create_initial_island_state(0);
        s = reduce_media_payload(s, track_a, Some(art_a), true, 0, true);
        s = reduce_media_payload(s, idle_p, None, true, 1000, true);
        s = reduce_media_payload(s, track_b.clone(), None, false, 1500, true);
        assert_eq!(s.pending_resync_revision, Some(2));

        // Resync with explicit None clears stale art.
        s = reduce_media_payload(s, track_b, None, true, 1550, false);
        assert!(s.display_cover_art.is_none());
        assert_eq!(s.pending_resync_revision, None);
    }

    #[test]
    fn formatting_interpolation_tick_delays_date_and_pomodoro_helpers_match_spec() {
        assert_eq!(interpolate_position_ms(30_000, 120_000, 5_000, PlaybackState::Playing, 1.0), 35_000);
        assert_eq!(interpolate_position_ms(30_000, 120_000, 5_000, PlaybackState::Playing, 1.5), 37_500);
        assert_eq!(interpolate_position_ms(30_000, 120_000, 5_000, PlaybackState::Paused, 1.0), 30_000);
        assert_eq!(interpolate_position_ms(118_000, 120_000, 5_000, PlaybackState::Playing, 1.0), 120_000);

        assert_eq!(compute_progress_percent(60_000, 120_000), 50.0);
        assert_eq!(compute_progress_percent(10_000, 0), 0.0);

        assert_eq!(format_media_subtitle("Song", "Sample Artist", "YouTube Music"), "Sample Artist · YouTube Music");
        assert_eq!(format_media_subtitle("Song", "Sample Artist", ""), "Sample Artist");
        assert_eq!(format_media_subtitle("Song", "", "Spotify"), "Spotify");
        assert_eq!(format_media_subtitle("Song", "  ", "  "), "");
        // Title fallback is the app name (no title, raw artist removed): no repeat underneath.
        assert_eq!(format_media_subtitle("Riot Client", "", "Riot Client"), "");
        assert_eq!(format_media_subtitle("Song", "Riot Client", "riot client"), "Riot Client");

        assert_eq!(next_progress_tick_delay_ms(1000, 60_000, 1.0), Some(1000));
        assert_eq!(next_progress_tick_delay_ms(1400, 60_000, 1.0), Some(616));
        assert_eq!(next_progress_tick_delay_ms(1500, 60_000, 2.0), Some(266));
        assert_eq!(next_progress_tick_delay_ms(60_000, 60_000, 1.0), None);
        assert_eq!(next_progress_tick_delay_ms(12_250, 0, 1.0), Some(766));

        let fri = SYSTEMTIME {
            wYear: 2026,
            wMonth: 12,
            wDayOfWeek: 5,
            wDay: 11,
            wHour: 23,
            wMinute: 59,
            wSecond: 59,
            wMilliseconds: 950,
        };
        assert_eq!(format_island_short_date(&fri), "Fri 11 Dec");
        assert_eq!(ms_until_next_midnight(&fri), 100);

        let mon5 = SYSTEMTIME {
            wYear: 2026,
            wMonth: 1,
            wDayOfWeek: 1,
            wDay: 5,
            wHour: 8,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        assert_eq!(format_island_short_date(&mon5), "Mon 5 Jan");

        assert_eq!(format_pomodoro_phase(PomodoroPhase::Focus), "Focus");
        assert_eq!(format_pomodoro_phase(PomodoroPhase::Break), "Break");
        assert_eq!(format_pomodoro_phase(PomodoroPhase::LongBreak), "Long break");
        assert_eq!(format_pomodoro_time(25 * 60 * 1000), "25:00");
        assert_eq!(format_pomodoro_time(1001), "00:02");
        assert_eq!(format_pomodoro_time(1), "00:01");
        assert_eq!(format_pomodoro_time(0), "00:00");

        let mut pom = default_pomodoro();
        assert!(!is_pomodoro_visible_in_island(&pom));
        pom.status = PomodoroStatus::Running;
        pom.island_visible = true;
        assert!(is_pomodoro_visible_in_island(&pom));
        pom.status = PomodoroStatus::Finished;
        assert!(is_pomodoro_visible_in_island(&pom));
        pom.status = PomodoroStatus::Paused;
        assert!(!is_pomodoro_visible_in_island(&pom));
    }

    #[test]
    fn motion_gates_size_ease_and_equaliser_respect_visibility_status_and_reduced_motion() {
        let all_views = [
            IslandViewKind::Hidden,
            IslandViewKind::Date,
            IslandViewKind::Compact,
            IslandViewKind::Pill,
            IslandViewKind::Open,
            IslandViewKind::Timer,
        ];
        for kind in all_views {
            assert_eq!(
                should_run_island_progress_loop(kind, PlaybackState::Playing, PlaybackState::Playing, true),
                kind == IslandViewKind::Open
            );
            assert!(!should_run_island_progress_loop(
                kind,
                PlaybackState::Playing,
                PlaybackState::Playing,
                false
            ));
            assert!(!should_run_island_progress_loop(
                kind,
                PlaybackState::Paused,
                PlaybackState::Paused,
                true
            ));
            assert_eq!(
                should_animate_island_equaliser(kind, PlaybackState::Playing, true),
                matches!(kind, IslandViewKind::Compact | IslandViewKind::Pill)
            );
            assert!(!should_animate_island_equaliser(kind, PlaybackState::Playing, false));
            assert!(!should_animate_island_equaliser(kind, PlaybackState::Paused, true));
        }

        // The spring settles with animations on and snaps immediately when they are off.
        let compact = PillGeometry::for_view(IslandViewKind::Compact, 38.0);
        let open = PillGeometry::for_view(IslandViewKind::Open, 38.0);
        let mut ease = SizeEaseState::new(compact);
        ease.snap(compact);
        assert!(ease.set_target(open, true, 0.0));
        assert!(ease.is_transitioning());
        let mid = ease.current(true, 0.5);
        assert!(mid.width > 275.0 && mid.width < open.width);
        assert!(ease.set_target(compact, true, 0.5));
        assert_eq!(ease.current(true, 0.0), mid);
        assert!(ease.set_target(open, true, 0.0));
        ease.finish_if_done(true, 1.0);
        assert!(!ease.is_transitioning());
        assert_eq!(ease.current(true, 1.0), open);

        // Reduced motion snaps with zero transition.
        assert!(!ease.set_target(compact, false, 0.0));
        assert!(!ease.is_transitioning());
        assert_eq!(ease.current(false, 0.2), compact);

        // Equaliser waveforms: paused=still 0.30, reduced-motion=static, playing=0.25..=1.0.
        assert_eq!(
            equaliser_bar_fractions(PlaybackState::Paused, Some(0.4)),
            [0.30, 0.30, 0.30, 0.30]
        );
        assert_eq!(
            equaliser_bar_fractions(PlaybackState::Playing, None),
            [0.55, 0.95, 0.45, 0.75]
        );
        let animated = equaliser_bar_fractions(PlaybackState::Playing, Some(0.35));
        for v in animated {
            assert!((0.25..=1.0).contains(&v), "bar frac out of range: {v}");
        }
    }

    #[test]
    fn collapsed_hit_box_reaches_screen_edge_and_date_timer_stay_click_through() {
        let gfx = Graphics::new().expect("Graphics::new failed");
        let theme = Theme::new(ColorMode::Dark, Material::Glass, 38);
        let stage = Size::new(ISLAND_LOGICAL_WIDTH as f32, ISLAND_LOGICAL_HEIGHT as f32);
        let track = make_track_payload(PlaybackState::Playing, "Track A", "Artist", "App", "A", 1);
        let pom = default_pomodoro();

        // 1. Compact playing: y=0 directly above pill hits HIT_COLLAPSED and has alpha >= 1 backing.
        let mut surf = DibSurface::new(gfx.clone(), stage.width, stage.height, 96).unwrap();
        let mut hits = HitMap::default();
        surf.render(TRANSPARENT, |p| {
            paint_island_scene(
                p,
                &theme,
                stage,
                &IslandPaintInput {
                    view: IslandViewState {
                        kind: IslandViewKind::Compact,
                        status: PlaybackState::Playing,
                    },
                    pill_geom: PillGeometry::for_view(IslandViewKind::Compact, 38.0),
                    flat_top: false,
                    is_animating_size: false,
                    hover_backing_open: false,
                    short_date: "Fri 11 Dec",
                    media: &track,
                    cover_art: None,
                    display_position_ms: 15_000,
                    pomodoro: &pom,
                    eq_elapsed_secs: None,
                    hovered_button: None,
                },
                Some(&mut hits),
            )
        })
        .unwrap();

        assert_eq!(
            hits.hit_test_dip(Point::new(240.0, 0.0), DpiScale::STANDARD)
                .map(|r| r.id),
            Some(HIT_COLLAPSED)
        );
        assert!(hits
            .hit_test_dip(Point::new(100.0, 0.0), DpiScale::STANDARD)
            .is_none());
        let top_center_alpha = surf.pixels_pbgra()[240 * 4 + 3];
        assert!(
            (1..=2).contains(&top_center_alpha),
            "top-edge hover bridge must have alpha=1..2 for layered hit-test, got {top_center_alpha}"
        );
        let outside_alpha = surf.pixels_pbgra()[100 * 4 + 3];
        assert_eq!(outside_alpha, 0, "area outside pill must remain alpha=0");

        // 2. Idle capsule: does not push HIT_COLLAPSED (hover does not expand), top-edge bridge
        //    reaches y=0 for click-to-open, and area outside the 64px capsule stays alpha=0.
        let mut date_hits = HitMap::default();
        surf.render(TRANSPARENT, |p| {
            paint_island_scene(
                p,
                &theme,
                stage,
                &IslandPaintInput {
                    view: IslandViewState {
                        kind: IslandViewKind::Date,
                        status: PlaybackState::Idle,
                    },
                    pill_geom: PillGeometry::for_view(IslandViewKind::Date, 38.0),
                    flat_top: false,
                    is_animating_size: false,
                    hover_backing_open: false,
                    short_date: "",
                    media: &idle_media_payload(),
                    cover_art: None,
                    display_position_ms: 0,
                    pomodoro: &pom,
                    eq_elapsed_secs: None,
                    hovered_button: None,
                },
                Some(&mut date_hits),
            )
        })
        .unwrap();
        assert!(date_hits.is_empty(), "idle capsule must not push hover-expand HIT_COLLAPSED");
        let idle_top_alpha = surf.pixels_pbgra()[240 * 4 + 3];
        assert!(
            (1..=2).contains(&idle_top_alpha),
            "idle capsule top-edge bridge must have alpha=1..2 for layered hit-test, got {idle_top_alpha}"
        );
        assert_eq!(surf.pixels_pbgra()[100 * 4 + 3], 0, "outside 64px idle capsule stays alpha=0");

        // 3. Open Hover: enabled buttons get Hand cursor on top of card; disabled buttons fall through to card.
        let mut partial_track = track.clone();
        partial_track.controls.can_previous = false;
        let mut open_hits = HitMap::default();
        surf.render(TRANSPARENT, |p| {
            paint_island_scene(
                p,
                &theme,
                stage,
                &IslandPaintInput {
                    view: IslandViewState {
                        kind: IslandViewKind::Open,
                        status: PlaybackState::Playing,
                    },
                    pill_geom: PillGeometry::for_view(IslandViewKind::Open, 38.0),
                    flat_top: false,
                    is_animating_size: false,
                    hover_backing_open: true,
                    short_date: "Fri 11 Dec",
                    media: &partial_track,
                    cover_art: None,
                    display_position_ms: 15_000,
                    pomodoro: &pom,
                    eq_elapsed_secs: None,
                    hovered_button: Some(MediaAction::PlayPause),
                },
                Some(&mut open_hits),
            )
        })
        .unwrap();
        // Top bridge at y=0 (non-top bar) stays inside Hover without opening the panel.
        let bridge = open_hits
            .hit_test_dip(Point::new(240.0, 0.0), DpiScale::STANDARD)
            .expect("top bridge stays inside hover");
        assert_eq!(bridge.id, HIT_HOVER_INERT);
        assert_eq!(bridge.cursor, CursorKind::Arrow);
        assert_eq!(tab_target_for_click(bridge.id), None);
        // Card background (cover/title area) opens the Music tab with Hand cursor.
        let bg = open_hits
            .hit_test_dip(Point::new(140.0, 70.0), DpiScale::STANDARD)
            .expect("card background hit");
        assert_eq!(bg.id, HIT_HOVER_CARD);
        assert_eq!(bg.cursor, CursorKind::Hand);
        assert_eq!(tab_target_for_click(bg.id), Some(TAB_ID));
        // Progress/seek row stays inert so clicking to seek never opens the panel.
        let seek = open_hits
            .hit_test_dip(Point::new(240.0, 108.0), DpiScale::STANDARD)
            .expect("progress row stays inside hover");
        assert_eq!(seek.id, HIT_HOVER_INERT);
        assert_eq!(seek.cursor, CursorKind::Arrow);
        assert_eq!(tab_target_for_click(seek.id), None);
        // Play/Pause button (centre x=240, y=137) is enabled -> HIT_BTN_PLAY_PAUSE with Hand cursor.
        let pp = open_hits
            .hit_test_dip(Point::new(240.0, 137.0), DpiScale::STANDARD)
            .expect("play/pause hit");
        assert_eq!(pp.id, HIT_BTN_PLAY_PAUSE);
        assert_eq!(pp.cursor, CursorKind::Hand);
        assert_eq!(tab_target_for_click(pp.id), None);
        // Previous button (x=188, y=137) is disabled -> blocked as HIT_HOVER_INERT (Arrow), never opens panel.
        let prev = open_hits
            .hit_test_dip(Point::new(188.0, 137.0), DpiScale::STANDARD)
            .expect("disabled prev stays inside hover card");
        assert_eq!(prev.id, HIT_HOVER_INERT);
        assert_eq!(prev.cursor, CursorKind::Arrow);
        assert_eq!(tab_target_for_click(prev.id), None);
    }

    #[test]
    fn hover_card_background_click_opens_music_and_blocks_disabled_controls() {
        let gfx = Graphics::new().expect("d2d graphics");
        let theme = Theme::new(ColorMode::Dark, Material::Solid, 38);
        let stage = Size::new(ISLAND_LOGICAL_WIDTH as f32, ISLAND_LOGICAL_HEIGHT as f32);
        let mut surf = DibSurface::new(gfx, stage.width, stage.height, 96).expect("dib");
        let pom = default_pomodoro();
        let mut paused_track = make_track_payload(PlaybackState::Paused, "Night Owl", "Artist", "Spotify", "N", 1);
        paused_track.controls = MediaControls {
            can_play_pause: true,
            can_next: false,
            can_previous: false,
            can_seek: true,
        };

        let mut hits = HitMap::default();
        surf.render(TRANSPARENT, |p| {
            paint_island_scene(
                p,
                &theme,
                stage,
                &IslandPaintInput {
                    view: IslandViewState {
                        kind: IslandViewKind::Open,
                        status: PlaybackState::Paused,
                    },
                    pill_geom: PillGeometry::for_view(IslandViewKind::Open, 38.0),
                    flat_top: true,
                    is_animating_size: false,
                    hover_backing_open: true,
                    short_date: "Wed 16 Dec",
                    media: &paused_track,
                    cover_art: None,
                    display_position_ms: 15_000,
                    pomodoro: &pom,
                    eq_elapsed_secs: None,
                    hovered_button: None,
                },
                Some(&mut hits),
            )
        })
        .unwrap();

        // Card background (cover/title, empty padding, and hidden audio slot while paused) opens Music tab.
        for pt in [Point::new(110.0, 64.0), Point::new(260.0, 64.0), Point::new(370.0, 132.0)] {
            let hit = hits.hit_test_dip(pt, DpiScale::STANDARD).expect("card background hit");
            assert_eq!(hit.id, HIT_HOVER_CARD, "point {pt:?} should hit card background");
            assert_eq!(hit.cursor, CursorKind::Hand);
            assert_eq!(tab_target_for_click(hit.id), Some(TAB_ID));
        }

        // Disabled Previous (x=188) and Next (x=292) buttons stay inert (Arrow, no panel open).
        for pt in [Point::new(188.0, 132.0), Point::new(292.0, 132.0)] {
            let hit = hits.hit_test_dip(pt, DpiScale::STANDARD).expect("disabled button hit");
            assert_eq!(hit.id, HIT_HOVER_INERT, "disabled button at {pt:?} must not open panel");
            assert_eq!(hit.cursor, CursorKind::Arrow);
            assert_eq!(tab_target_for_click(hit.id), None);
        }

        // Progress/seek row stays inert.
        let seek = hits.hit_test_dip(Point::new(240.0, 104.0), DpiScale::STANDARD).expect("seek row hit");
        assert_eq!(seek.id, HIT_HOVER_INERT);
        assert_eq!(seek.cursor, CursorKind::Arrow);
        assert_eq!(tab_target_for_click(seek.id), None);

        // Enabled Play/Pause button still dispatches media control, not tab activation.
        let play = hits.hit_test_dip(Point::new(240.0, 132.0), DpiScale::STANDARD).expect("play hit");
        assert_eq!(play.id, HIT_BTN_PLAY_PAUSE);
        assert_eq!(play.cursor, CursorKind::Hand);
        assert_eq!(tab_target_for_click(play.id), None);
    }

    #[test]
    fn closing_music_releases_the_hold_and_dismiss_watch() {
        let mut music = MusicPanel::default();
        music.action(HIT_MUSIC_TAB);
        assert!(!music.holds_open());
        music.open();
        music.action(HIT_MUSIC_TAB);
        assert!(music.holds_open());
        music.close();
        assert!(!music.open);
        assert!(!music.holds_open());
        assert!(music.watch.is_none());
    }

    #[test]
    fn compute_hit_rect_for_view_matches_bar_height_range() {
        assert_eq!(compute_collapsed_pill_metrics(24.0), (14.0, 7.0));
        assert_eq!(compute_collapsed_pill_metrics(30.0), (20.0, 10.0));
        assert_eq!(compute_collapsed_pill_metrics(38.0), (28.0, 10.0));
        assert_eq!(compute_collapsed_pill_metrics(64.0), (54.0, 10.0));
        assert_eq!(compute_collapsed_pill_metrics(10.0), (14.0, 7.0));
        assert_eq!(compute_collapsed_pill_metrics(99.0), (54.0, 10.0));

        let timer_rect = compute_hit_rect_for_view(IslandViewKind::Timer, 480.0, 38.0);
        assert_eq!(timer_rect.x, 145.0);
        assert_eq!(timer_rect.y, 5.0);
        assert_eq!(timer_rect.width, 190.0);
        assert_eq!(timer_rect.height, 28.0);
        assert_eq!(timer_rect.radius, 10.0);
        assert!(!timer_rect.expands_to_open);
        assert!(!timer_rect.is_open);

        let open_rect = compute_hit_rect_for_view(IslandViewKind::Open, 480.0, 38.0);
        assert_eq!(open_rect.x, 60.0);
        assert_eq!(open_rect.width, 360.0);
        assert_eq!(open_rect.height, OPEN_LOGICAL_HEIGHT);
        assert_eq!(open_rect.radius, 22.0);
        assert!(open_rect.expands_to_open);
        assert!(open_rect.is_open);
    }

    #[test]
    fn tab_tooltip_rect_centres_under_cell_and_clamps_inside_panel() {
        // Middle tab: centred directly under cell, 4px gap, 24px tall.
        let mid = tab_tooltip_rect(Rect::new(252.0, 4.0, 36.0, 30.0), 60.0, TAB_W);
        assert_eq!(mid.y, 38.0);
        assert_eq!(mid.height, 24.0);
        assert_eq!(mid.width, 76.0);
        assert_eq!(mid.x, 252.0 + (36.0 - 76.0) / 2.0);

        // Far-left tab: clamped to 8px left margin.
        let left = tab_tooltip_rect(Rect::new(4.0, 4.0, 36.0, 30.0), 80.0, TAB_W);
        assert_eq!(left.x, 8.0);

        // Far-right tab: clamped to 8px right margin.
        let right = tab_tooltip_rect(Rect::new(TAB_W - 40.0, 4.0, 36.0, 30.0), 90.0, TAB_W);
        assert_eq!(right.right(), TAB_W - 8.0);

        // Hit id mapping.
        assert_eq!(tab_from_hit(TAB_ID), Some(crate::ui::panel::PanelId::Music));
        assert_eq!(tab_from_hit(TAB_ID - 1), None);
        assert_eq!(tab_from_hit(TAB_ID + 99), None);
    }

    #[test]
    fn the_hover_card_icon_row_fits_inside_its_width_for_every_tab_count() {
        for count in 1..=11 {
            let first = tab_cell_in(0, count, 360.0);
            let last = tab_cell_in(count - 1, count, 360.0);
            assert!(first.x >= 8.0 && last.right() <= 352.01, "{count} tabs");
        }
    }

    #[test]
    fn short_tabs_are_shorter_and_every_tab_fits_a_laptop_screen() {
        use crate::ui::panel::PanelId;
        assert!(PanelId::Music.height() < PanelId::Widgets.height());
        assert!(PanelId::Widgets.height() < 470.0);
        // 1080p at 150%: 720 DIP minus the Topbar and the 5 DIP anchor.
        assert!(PanelId::ALL.iter().all(|t| t.height() + 5.0 + 40.0 <= 720.0));
    }

    #[test]
    fn search_session_follows_active_display_and_restores_configured_anchor_on_close() {
        // While Search is open on DISPLAY2, the Island temporarily anchors to DISPLAY2.
        assert_eq!(
            choose_island_monitor_name(Some("DISPLAY2"), Some("DISPLAY1")),
            Some("DISPLAY2")
        );
        // Once Search closes (TAB_SESSION cleared), the Island returns to its configured monitor.
        assert_eq!(
            choose_island_monitor_name(None, Some("DISPLAY1")),
            Some("DISPLAY1")
        );
        assert_eq!(
            choose_island_monitor_name(None, Some("DISPLAY2")),
            Some("DISPLAY2")
        );
        // No configured override falls back cleanly to None (primary monitor).
        assert_eq!(choose_island_monitor_name(None, None), None);
    }

    #[test]
    fn smart_hide_cancels_native_hover_after_releasing_state_at_each_dpi() {
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_MOUSEMOVE};

        struct HoverFixture(IslandWindowHandler);

        impl WindowHandler for HoverFixture {
            fn paint(
                &mut self,
                _painter: &mut Painter<'_>,
                hits: &mut HitMap,
                _ctx: &mut WindowCtx<'_>,
            ) -> Result<()> {
                hits.push_rounded(HIT_BTN_NEXT, Rect::new(0.0, 0.0, 48.0, 28.0), 0.0, CursorKind::Hand);
                Ok(())
            }

            fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
                self.0.on_pointer(event, ctx);
            }
        }

        let state = Rc::new(RefCell::new(IslandRuntimeState::new(
            &crate::config::current_payload(), monotonic_now_ms(),
        )));
        let window = SurfaceWindow::create_layered(
            Graphics::new().expect("Graphics"),
            WindowConfig {
                title: "Margin Island Smart Hide Test".into(),
                mode: WindowMode::Topmost,
                position_px: POINT { x: 0, y: 0 },
                logical_size: Size::new(48.0, 28.0),
                dpi: 96,
                visible: false,
            },
            HoverFixture(IslandWindowHandler { state: state.clone() }),
        ).expect("native hover fixture");
        let hwnd = window.hwnd();
        ISLAND_HOST.with(|slot| {
            assert!(slot.replace(Some(NativeIslandHost { window, state: state.clone() })).is_none());
        });

        for (dpi, slide_ms) in [(120, 160), (96, 0)] {
            let scale = DpiScale::from_dpi(dpi);
            let rect = RECT { left: 0, top: 0, right: scale.dip_to_px(48.0), bottom: scale.dip_to_px(28.0) };
            {
                let mut st = state.borrow_mut();
                st.dpi = dpi;
                st.window_rect = rect;
                st.visible = true;
                st.smart_hide_shown = true;
            }
            ISLAND_HOST.with(|slot| {
                slot.borrow().as_ref().unwrap().window.set_bounds_px(rect, dpi);
            });
            unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), LPARAM((10 << 16) | 10)); }
            assert_eq!(state.borrow().hovered_region, Some(HIT_BTN_NEXT));
            set_smart_hide_shown(false, slide_ms);
            assert!(!state.borrow().smart_hide_shown);
            assert!(state.borrow().hovered_region.is_none());
        }

        let host = ISLAND_HOST.with(|slot| slot.borrow_mut().take());
        state.borrow_mut().kill_all_timers(hwnd);
        drop(host);
    }

    #[test]
    fn date_pill_composition_window_clicks_open_panel_and_margins_stay_click_through() {
        use std::cell::Cell;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            SendMessageW, HTCLIENT, HTTRANSPARENT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_NCHITTEST,
        };
        use crate::ui::window::{
            CompositionWindow, CursorKind, HitMap, PointerEvent, WindowConfig, WindowCtx,
            WindowHandler, WindowMode,
        };

        struct DatePillTestHandler {
            pill: Rect,
            clicked: Rc<Cell<Option<u32>>>,
        }
        impl WindowHandler for DatePillTestHandler {
            fn paint(
                &mut self,
                p: &mut Painter<'_>,
                hits: &mut HitMap,
                ctx: &mut WindowCtx<'_>,
            ) -> windows::core::Result<()> {
                p.fill_rounded_rect(self.pill, 10.0, crate::ui::tokens::rgb(17, 17, 20))?;
                hits.push_rounded(TAB_OPEN, self.pill, 10.0, CursorKind::Hand);
                if ctx.has_composition_backdrop() {
                    ctx.set_backdrop_shape(self.pill, 10.0);
                    ctx.set_region_spec(self.pill, 10.0, None);
                }
                Ok(())
            }
            fn on_pointer(&mut self, event: PointerEvent, _ctx: &mut WindowCtx<'_>) {
                if let PointerEvent::Click { id, .. } = event {
                    self.clicked.set(Some(id));
                }
            }
        }

        let gfx = Graphics::new().expect("Graphics");
        let pill = Rect::new((480.0 - 128.0) * 0.5, 5.0, 128.0, 28.0);
        let clicked = Rc::new(Cell::new(None));
        let cfg = WindowConfig {
            title: "Margin Island Date Pill Test".into(),
            mode: WindowMode::Topmost,
            position_px: POINT { x: 0, y: 0 },
            logical_size: Size::new(480.0, 200.0),
            dpi: 96,
            visible: false,
        };
        let Ok(win) = CompositionWindow::create(
            gfx,
            cfg,
            DatePillTestHandler {
                pill,
                clicked: clicked.clone(),
            },
        ) else {
            return;
        };
        let hwnd = win.hwnd();
        let pack = |x: i16, y: i16| LPARAM(((y as u16 as usize) << 16 | (x as u16 as usize)) as isize);

        // Center of date pill receives HTCLIENT and dispatches TAB_OPEN on click.
        let cx = (pill.x + pill.width * 0.5) as i16;
        let cy = (pill.y + pill.height * 0.5) as i16;
        unsafe {
            assert_eq!(SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), pack(cx, cy)).0, HTCLIENT as isize);
            // Outer margins and area below pill stay click-through (HTTRANSPARENT).
            assert_eq!(SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), pack(10, cy)).0, HTTRANSPARENT as isize);
            assert_eq!(SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), pack(470, cy)).0, HTTRANSPARENT as isize);
            assert_eq!(SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), pack(cx, 120)).0, HTTRANSPARENT as isize);

            let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(0), pack(cx, cy));
            let _ = SendMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), pack(cx, cy));
        }
        assert_eq!(clicked.get(), Some(TAB_OPEN));
    }

    #[test]
    fn idle_capsule_notch_geometry_hit_box_morph_and_non_top_edge_rules() {
        use crate::ui::surface::{DibSurface, Graphics};
        use crate::ui::tokens::{Theme, TRANSPARENT};

        // 1. Top-edge idle capsule is 64x18 with bottom radius 9, flush at y = 0.
        let idle = PillGeometry::for_view(IslandViewKind::Date, 38.0);
        let date_expanded = PillGeometry::for_view(IslandViewKind::DateExpanded, 38.0);
        assert_eq!(idle, PillGeometry { width: 64.0, height: 18.0, radius: 9.0 });
        assert_eq!(date_expanded, PillGeometry { width: 128.0, height: 28.0, radius: 10.0 });
        assert_eq!(island_top_offset(true), 0.0, "top-edge notch touches y = 0");
        assert_eq!(island_top_offset(false), 5.0, "non-top bar keeps 5px offset");
        assert_eq!(open_visible_rect_for(true).y, 0.0, "top-edge card touches y = 0");

        let hit = compute_hit_rect_for_view(IslandViewKind::Date, ISLAND_LOGICAL_WIDTH, 38.0);
        assert_eq!((hit.y, hit.width, hit.height, hit.radius), (0.0, 64.0, 18.0, 9.0));
        assert!(!hit.expands_to_open && !hit.is_open);

        // 2. Hit-box reaches top screen edge (y = 0) through bottom of 64x18 capsule (y = 17).
        let wr = RECT { left: 720, top: 0, right: 1200, bottom: 200 };
        let pr = PillRect { x: hit.x, y: hit.y, width: hit.width, height: hit.height, radius: hit.radius };
        let cx = 720 + (hit.x + hit.width * 0.5) as i32;
        assert!(point_in_pill_hover_box(POINT { x: cx, y: 0 }, wr, pr, 1.0), "top edge counts");
        assert!(point_in_pill_hover_box(POINT { x: cx, y: 14 }, wr, pr, 1.0), "capsule interior counts");
        assert!(!point_in_pill_hover_box(POINT { x: cx, y: 19 }, wr, pr, 1.0), "below capsule is outside");
        assert!(!point_in_pill_hover_box(POINT { x: 720 + (hit.x as i32) - 2, y: 0 }, wr, pr, 1.0), "outside span");

        // 3. Offscreen flat-top pixel check: square top corners at y = 0, no 5px gap, transparent outside.
        let gfx = Graphics::new().expect("Graphics");
        let theme = Theme::new(ColorMode::Dark, Material::Solid, 38);
        let stage = Size::new(480.0, 48.0);
        let pom = PomodoroPayload {
            phase: PomodoroPhase::Focus,
            round: 1,
            total_rounds: 4,
            status: PomodoroStatus::Idle,
            remaining_ms: 0,
            phase_duration_ms: 0,
            show_in_island: false,
            island_visible: false,
        };
        let mut surf = DibSurface::new(gfx, stage.width, stage.height, 96).expect("DibSurface");
        surf.render(TRANSPARENT, |p| {
            paint_island_scene(
                p,
                &theme,
                stage,
                &IslandPaintInput {
                    view: IslandViewState { kind: IslandViewKind::Date, status: PlaybackState::Idle },
                    pill_geom: idle,
                    flat_top: true,
                    is_animating_size: false,
                    hover_backing_open: false,
                    short_date: "Wed 16 Dec",
                    media: &idle_media_payload(),
                    cover_art: None,
                    display_position_ms: 0,
                    pomodoro: &pom,
                    eq_elapsed_secs: None,
                    hovered_button: None,
                },
                None,
            )
        })
        .expect("render notch");
        let px_alpha = |x: usize, y: usize| surf.pixels_pbgra()[(y * 480 + x) * 4 + 3];
        let px_rgb = |x: usize, y: usize| {
            let off = (y * 480 + x) * 4;
            let p = surf.pixels_pbgra();
            (p[off + 2], p[off + 1], p[off])
        };
        // Notch spans x = 208..272, y = 0..18: square top corners at y = 0 must be opaque!
        assert_eq!(px_alpha(208, 0), 255, "square top-left corner at y = 0");
        assert_eq!(px_alpha(240, 0), 255, "top-center flush at y = 0");
        assert_eq!(px_alpha(271, 0), 255, "square top-right corner at y = 0");
        assert_eq!(px_alpha(200, 0), 0, "left of notch is transparent");
        assert_eq!(px_alpha(280, 0), 0, "right of notch is transparent");
        assert_eq!(px_alpha(208, 17), 0, "bottom-left corner is rounded");
        assert_eq!(px_alpha(271, 17), 0, "bottom-right corner is rounded");
        // Plain idle capsule: NO red dot and NO text — every interior pixel equals Dark Solid fill (#121215).
        for y in 2..15 {
            for x in 212..268 {
                assert_eq!(
                    px_rgb(x, y),
                    (0x12, 0x12, 0x15),
                    "idle capsule interior at ({x}, {y}) must be plain surface with no red dot or text"
                );
            }
        }

        // Hover-expanded DateExpanded pill (128x28) keeps the Ink Red dot (#EF4444) + date text.
        surf.render(TRANSPARENT, |p| {
            paint_island_scene(
                p,
                &theme,
                stage,
                &IslandPaintInput {
                    view: IslandViewState { kind: IslandViewKind::DateExpanded, status: PlaybackState::Idle },
                    pill_geom: date_expanded,
                    flat_top: true,
                    is_animating_size: false,
                    hover_backing_open: false,
                    short_date: "Wed 16 Dec",
                    media: &idle_media_payload(),
                    cover_art: None,
                    display_position_ms: 0,
                    pomodoro: &pom,
                    eq_elapsed_secs: None,
                    hovered_button: None,
                },
                None,
            )
        })
        .expect("render date expanded");
        let has_red_dot = (0..28usize).any(|y| {
            (176..304usize).any(|x| {
                let off = (y * 480 + x) * 4;
                let p = surf.pixels_pbgra();
                p[off + 2] > 200 && p[off + 1] < 100 && p[off] < 100 && p[off + 3] == 255
            })
        });
        assert!(has_red_dot, "DateExpanded hover pill must retain the Ink Red dot");

        // 4. Hover on idle capsule grows via damped spring into DateExpanded (128x28) and shrinks back.
        let compact = PillGeometry::for_view(IslandViewKind::Compact, 38.0);
        let open = PillGeometry::for_view(IslandViewKind::Open, 38.0);
        let mut ease = SizeEaseState::new(idle);
        assert!(!ease.set_target(idle, true, 0.0));
        assert!(ease.set_target(date_expanded, true, 0.0), "hover grows idle capsule to DateExpanded");
        let mid_date = ease.current(true, 0.4);
        assert!(mid_date.width > idle.width && mid_date.height > idle.height);
        assert_eq!(ease.current(false, 0.1), date_expanded, "animations off snaps to DateExpanded");
        assert!(ease.set_target(idle, true, 1.0), "leave shrinks DateExpanded back to idle capsule");
        assert_eq!(ease.current(false, 0.0), idle, "animations off snaps back to idle capsule");

        // 5. Media / Hover card morph from idle capsule -> Compact -> Open -> idle capsule.
        assert!(ease.set_target(compact, true, 0.0), "growing to Compact starts spring");
        assert_eq!(ease.current(false, 0.1), compact);
        assert!(ease.set_target(open, true, 1.0), "growing to Music card starts spring");
        assert_eq!(ease.current(false, 0.0), open);
        assert!(ease.set_target(idle, true, 1.0), "collapsing back to idle capsule starts spring");
        assert_eq!(ease.current(false, 0.0), idle);

        // 6. Non-top edge keeps hidden idle (no notch invented there).
        assert_eq!(
            derive_island_view_state(PlaybackState::Idle, false, false, true, false, false),
            IslandViewState { kind: IslandViewKind::Hidden, status: PlaybackState::Idle }
        );
        assert_eq!(
            derive_island_view_state(PlaybackState::Idle, true, false, true, false, false),
            IslandViewState { kind: IslandViewKind::Hidden, status: PlaybackState::Idle }
        );
    }

    #[test]
    fn island_number_hotkeys_map_enabled_tabs_and_skip_user_conflicts() {
        use crate::ui::panel::PanelId;

        // 1. Hotkey ID decoding covers 1..=9 only.
        assert_eq!(number_hotkey(ISLAND_NUMBER_BASE), Some(1));
        assert_eq!(number_hotkey(ISLAND_NUMBER_BASE + 8), Some(9));
        assert_eq!(number_hotkey(ISLAND_NUMBER_BASE - 1), None);
        assert_eq!(number_hotkey(ISLAND_NUMBER_BASE + 9), None);

        // 2. Digit -> Nth enabled tab in icon-strip order; out-of-range digits are ignored.
        let tabs = [PanelId::Music, PanelId::Search, PanelId::Widgets];
        assert_eq!(number_tab(1, &tabs), Some(PanelId::Music));
        assert_eq!(number_tab(2, &tabs), Some(PanelId::Search));
        assert_eq!(number_tab(3, &tabs), Some(PanelId::Widgets));
        assert_eq!(number_tab(4, &tabs), None);
        assert_eq!(number_tab(0, &tabs), None);
        assert_eq!(number_tab(10, &tabs), None);

        // 3. Yield to user-configured summon, search, screenshot hotkeys; disable all when Island is off.
        let mut cfg = crate::config::MarginConfig::default();
        cfg.overlay.summon_hotkey = Some("Alt+1".into());
        cfg.launcher.hotkey = "Alt+3".into();
        cfg.tools.screenshot_hotkey = "Alt+9".into();
        let conflicts = cfg.user_hotkey_bindings();

        assert_eq!(desired_number_digits(false, &conflicts), [false; 9]);
        let want = desired_number_digits(true, &conflicts);
        assert!(!want[0], "Alt+1 yields to summon hotkey");
        assert!(want[1], "Alt+2 remains enabled");
        assert!(!want[2], "Alt+3 yields to search hotkey");
        assert!(want[3], "Alt+4 remains enabled");
        assert!(!want[8], "Alt+9 yields to screenshot hotkey");
    }
}
