//! Per-pixel transparent layered Win32 window host for Margin's native UI surfaces.
//!
//! Features:
//! - `WS_EX_LAYERED` + `UpdateLayeredWindow` (`ULW_ALPHA`): unpainted pixels are natively click-through
//! - Never-activate (`WS_EX_NOACTIVATE`, `MA_NOACTIVATE`, `SWP_NOACTIVATE`)
//! - `WindowMode::Topmost` and `WindowMode::DesktopPinned` (reuses `crate::widgets` desktop shell
//!   discovery, owner binding, ex-style computation, and `WM_WINDOWPOSCHANGING` clamping)
//! - Shape hit-testing via [`HitMap`] (reusing `crate::island::point_in_rounded_rect`) so only
//!   painted shapes take pointer input (`WM_NCHITTEST` returns `HTTRANSPARENT` elsewhere)
//! - Hover (`TrackMouseEvent` with `TME_LEAVE`, no cursor polling) and click dispatch
//! - `WM_DPICHANGED` handling, on-demand coalesced redraw (`WM_APP_REDRAW`), device-loss recovery
//! - [`AnimationClock`] that arms a Win32 timer strictly while animations are running and respects
//!   Windows' "Show animations in Windows" (`SPI_GETCLIENTAREAANIMATION` + `WM_SETTINGCHANGE`)

use std::collections::HashMap;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::rc::Rc;
use std::sync::Once;
use std::time::{Duration, Instant};

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, IsWindow, KillTimer,
    LoadCursorW, PostMessageW, RegisterClassExW, SetCursor, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, GWLP_USERDATA, HTCLIENT, HTTRANSPARENT, HWND_BOTTOM, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENWSE, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
    SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE,
    WINDOWPOS, WINDOW_EX_STYLE, WM_APP, WM_CAPTURECHANGED, WM_DPICHANGED, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_RBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCHITTEST,
    WM_POWERBROADCAST, WM_SETCURSOR, WM_SETTINGCHANGE, WM_TIMECHANGE, WM_TIMER, WM_WINDOWPOSCHANGING, WNDCLASSEXW,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::config::Material;
use crate::island::{point_in_rounded_rect, PillRect};
use crate::ui::draw::Painter;
use crate::ui::surface::{DibSurface, Graphics};
use crate::ui::tokens::TRANSPARENT;
use crate::ui::{system_animations_enabled, DpiScale, Point, Rect, Size};
use crate::widgets;

pub use super::comp_window::CompositionWindow;

const WINDOW_CLASS: PCWSTR = w!("MarginNativeUiLayeredWindow");
pub(crate) const ANIM_TIMER_ID: usize = 6101;
pub(crate) const WM_APP_REDRAW: u32 = WM_APP + 1;
pub(crate) const WM_MOUSELEAVE: u32 = 0x02A3;
const DEFAULT_ANIM_FRAME_MS: u32 = 16;

static REGISTER_CLASS_ONCE: Once = Once::new();

/// Z-order and ownership mode for a native layered surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// Always above normal windows (bar, Island, launcher).
    Topmost,
    /// Owned by the desktop shell host (`Progman` / `WorkerW` hosting `SHELLDLL_DefView`) and
    /// pinned to `HWND_BOTTOM`, surviving Win+D without ever covering app windows.
    DesktopPinned,
}

/// Cursor displayed while hovering a [`HitRegion`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CursorKind {
    #[default]
    Arrow,
    Hand,
    Move,
    IBeam,
    /// Diagonal resize (bottom-right handle in Edit Widgets mode).
    ResizeNwse,
}

/// Interactive painted shape in logical DIPs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitRegion {
    pub id: u32,
    pub rect: Rect,
    pub radius: f32,
    pub cursor: CursorKind,
}

/// Ordered collection of painted shapes that accept pointer input.
/// Shapes added later sit visually on top and win hit tests first.
#[derive(Debug, Default, Clone)]
pub struct HitMap {
    regions: Vec<HitRegion>,
}

impl HitMap {
    pub fn clear(&mut self) {
        self.regions.clear();
    }

    pub fn push_rounded(&mut self, id: u32, rect: Rect, radius: f32, cursor: CursorKind) {
        self.regions.push(HitRegion {
            id,
            rect,
            radius,
            cursor,
        });
    }

    pub fn push_rect(&mut self, id: u32, rect: Rect, cursor: CursorKind) {
        self.push_rounded(id, rect, 0.0, cursor);
    }

    /// Tests a physical client-space point `(x_px, y_px)` against the registered shapes,
    /// reusing `crate::island::point_in_rounded_rect` for exact corner geometry.
    pub fn hit_test_px(&self, pt_px: POINT, scale: DpiScale) -> Option<HitRegion> {
        let origin = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let factor = scale.factor() as f64;
        for region in self.regions.iter().rev() {
            let pill = PillRect {
                x: region.rect.x as f64,
                y: region.rect.y as f64,
                width: region.rect.width as f64,
                height: region.rect.height as f64,
                radius: region.radius as f64,
            };
            if point_in_rounded_rect(pt_px, origin, pill, factor) {
                return Some(*region);
            }
        }
        None
    }

    #[cfg(test)]
    /// Tests a logical DIP point against registered shapes at `scale`.
    pub fn hit_test_dip(&self, pt_dip: Point, scale: DpiScale) -> Option<HitRegion> {
        let factor = scale.factor();
        let pt_px = POINT {
            x: (pt_dip.x * factor).floor() as i32,
            y: (pt_dip.y * factor).floor() as i32,
        };
        self.hit_test_px(pt_px, scale)
    }

    pub fn is_empty(&self) -> bool {
        self.regions.is_empty()
    }
}

/// Pointer events dispatched to a [`WindowHandler`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerEvent {
    HoverEnter { id: u32, pos: Point },
    HoverMove { id: u32, pos: Point },
    HoverLeave { id: u32 },
    MouseDown { id: u32, pos: Point },
    MouseUp { id: u32, pos: Point },
    Click { id: u32, pos: Point },
}

/// Pure pointer-state tracker turning raw hit-test results into clean hover/click transitions.
#[derive(Debug, Default)]
pub(crate) struct PointerTracker {
    hovered: Option<u32>,
    pressed: Option<u32>,
}

impl PointerTracker {
    pub(crate) fn on_move(&mut self, hit: Option<u32>, pos: Point, out: &mut Vec<PointerEvent>) {
        if self.hovered != hit {
            if let Some(prev) = self.hovered.take() {
                out.push(PointerEvent::HoverLeave { id: prev });
            }
            if let Some(next) = hit {
                self.hovered = Some(next);
                out.push(PointerEvent::HoverEnter { id: next, pos });
            }
        } else if let Some(cur) = hit {
            out.push(PointerEvent::HoverMove { id: cur, pos });
        }
    }

    pub(crate) fn on_leave(&mut self, out: &mut Vec<PointerEvent>) {
        if let Some(prev) = self.hovered.take() {
            out.push(PointerEvent::HoverLeave { id: prev });
        }
    }

    pub(crate) fn on_down(&mut self, hit: Option<u32>, pos: Point, out: &mut Vec<PointerEvent>) {
        self.on_move(hit, pos, out);
        if let Some(id) = hit {
            self.pressed = Some(id);
            out.push(PointerEvent::MouseDown { id, pos });
        }
    }

    pub(crate) fn on_up(&mut self, hit: Option<u32>, pos: Point, out: &mut Vec<PointerEvent>) {
        if let Some(pressed_id) = self.pressed.take() {
            out.push(PointerEvent::MouseUp {
                id: pressed_id,
                pos,
            });
            if hit == Some(pressed_id) {
                out.push(PointerEvent::Click {
                    id: pressed_id,
                    pos,
                });
            }
        }
    }

    pub(crate) fn on_cancel(&mut self) {
        self.pressed = None;
    }
}

#[derive(Debug, Clone, Copy)]
struct FiniteAnim {
    started_at: Instant,
    duration: Duration,
}

/// Demand-driven animation clock that only ticks while at least one animation is active and
/// respects Windows' "Show animations in Windows" setting (`animations_enabled`).
#[derive(Debug)]
pub struct AnimationClock {
    animations_enabled: bool,
    frame_interval_ms: u32,
    finite: HashMap<u32, FiniteAnim>,
    loops: HashMap<u32, Instant>,
    timer_armed: bool,
}

impl AnimationClock {
    pub fn new(animations_enabled: bool) -> Self {
        Self {
            animations_enabled,
            frame_interval_ms: DEFAULT_ANIM_FRAME_MS,
            finite: HashMap::new(),
            loops: HashMap::new(),
            timer_armed: false,
        }
    }

    pub fn animations_enabled(&self) -> bool {
        self.animations_enabled
    }

    /// Updates the cached OS animation preference (e.g. on `WM_SETTINGCHANGE`).
    /// When animations are turned off, active finite transitions complete immediately and the
    /// clock stops running so idle CPU drops to zero.
    pub fn set_animations_enabled(&mut self, enabled: bool) {
        self.animations_enabled = enabled;
        if !enabled {
            self.finite.clear();
        }
    }

    /// Starts (or restarts) a finite transition (e.g. Island 220ms resize).
    /// When Windows animations are disabled, nothing is scheduled and [`Self::progress`] snaps to `1.0`.
    pub fn start_transition(&mut self, id: u32, duration: Duration, now: Instant) {
        if !self.animations_enabled || duration.is_zero() {
            self.finite.remove(&id);
            return;
        }
        self.finite.insert(
            id,
            FiniteAnim {
                started_at: now,
                duration,
            },
        );
    }

    /// Cancels an active finite transition (e.g. when the animated element is hidden).
    pub fn stop_transition(&mut self, id: u32) {
        self.finite.remove(&id);
    }

    /// Enables or disables a looping animation (e.g. Island equaliser bars while playing).
    pub fn set_loop(&mut self, id: u32, active: bool, now: Instant) {
        if active {
            self.loops.entry(id).or_insert(now);
        } else {
            self.loops.remove(&id);
        }
    }

    /// Returns linear progress `0.0..=1.0` for transition `id` (or `1.0` if finished / animations off).
    pub fn progress(&self, id: u32, now: Instant) -> f32 {
        if !self.animations_enabled {
            return 1.0;
        }
        let Some(anim) = self.finite.get(&id) else {
            return 1.0;
        };
        let elapsed = now.saturating_duration_since(anim.started_at);
        (elapsed.as_secs_f32() / anim.duration.as_secs_f32()).clamp(0.0, 1.0)
    }

    /// Cubic ease-out progress `0.0..=1.0` for transition `id`.
    pub fn eased_progress(&self, id: u32, now: Instant) -> f32 {
        let t = self.progress(id, now);
        let inv = 1.0 - t;
        1.0 - inv * inv * inv
    }

    /// Returns elapsed seconds for looping animation `id`, or `None` when inactive or animations are off.
    pub fn loop_elapsed_secs(&self, id: u32, now: Instant) -> Option<f32> {
        if !self.animations_enabled {
            return None;
        }
        self.loops
            .get(&id)
            .map(|&start| now.saturating_duration_since(start).as_secs_f32())
    }

    /// Retires finished finite animations at `now` and returns whether any animation is still active.
    pub fn tick(&mut self, now: Instant) -> bool {
        if !self.animations_enabled {
            self.finite.clear();
            return false;
        }
        self.finite
            .retain(|_, a| now.saturating_duration_since(a.started_at) < a.duration);
        self.is_running()
    }

    /// Returns `true` only when animations are enabled AND at least one transition or loop is active.
    pub fn is_running(&self) -> bool {
        self.animations_enabled && (!self.finite.is_empty() || !self.loops.is_empty())
    }

    pub(crate) fn sync_timer(&mut self, hwnd: HWND) {
        let want = self.is_running();
        if want && !self.timer_armed {
            unsafe {
                let _ = SetTimer(hwnd, ANIM_TIMER_ID, self.frame_interval_ms, None);
            }
            self.timer_armed = true;
        } else if !want && self.timer_armed {
            unsafe {
                let _ = KillTimer(hwnd, ANIM_TIMER_ID);
            }
            self.timer_armed = false;
        }
    }
}

/// Computes the Win32 extended window style for `mode`, reusing `crate::widgets` style helpers.
pub fn compute_layered_ex_style(mode: WindowMode) -> WINDOW_EX_STYLE {
    let base = match mode {
        WindowMode::DesktopPinned => {
            // Reuses widgets.rs: WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, strips APPWINDOW & TOPMOST.
            widgets::compute_widget_ex_style_for(0, false, false) | (WS_EX_LAYERED.0 as isize)
        }
        WindowMode::Topmost => {
            let raw = (WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) as isize
                & !(WS_EX_APPWINDOW.0 as isize);
            // Reuses widgets.rs no-activate bit rule.
            widgets::compute_no_activate_ex_style(raw, false)
        }
    };
    WINDOW_EX_STYLE(base as u32)
}

/// Z-order band of a desktop-pinned card: the bottom, or topmost while Edit Widgets is on so the
/// cards can be arranged over fullscreen and maximised windows.
pub fn pinned_insert_after(editing: bool) -> HWND {
    if editing {
        HWND_TOPMOST
    } else {
        HWND_BOTTOM
    }
}

/// Applies `WM_WINDOWPOSCHANGING` invariants for `mode`, reusing `widgets::clamp_widget_windowpos_for`
/// for desktop-pinned windows (whose band follows [`pinned_insert_after`]).
pub fn clamp_windowpos_for_mode(
    mode: WindowMode,
    editing: bool,
    flags: SET_WINDOW_POS_FLAGS,
    insert_after: HWND,
) -> (SET_WINDOW_POS_FLAGS, HWND) {
    match mode {
        WindowMode::DesktopPinned => {
            let (flags, after) = widgets::clamp_widget_windowpos_for(flags, insert_after, false);
            if after == HWND_BOTTOM {
                (flags, pinned_insert_after(editing))
            } else {
                (flags, after)
            }
        }
        WindowMode::Topmost => (flags | SWP_NOACTIVATE, insert_after),
    }
}

/// Creation configuration for [`LayeredWindow`].
#[derive(Debug, Clone)]
pub struct WindowConfig {
    pub title: String,
    pub mode: WindowMode,
    pub position_px: POINT,
    pub logical_size: Size,
    pub dpi: u32,
    pub visible: bool,
}

/// Logical rounded-rect geometry for `CompositionWindow`'s `HostBackdropBrush` clip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BackdropShape {
    pub(crate) pill: Rect,
    pub(crate) radius: f32,
    pub(crate) flat_top: bool,
}

/// Logical click-through region geometry for `CompositionWindow`'s hybrid `SetWindowRgn`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RegionSpec {
    pub(crate) pill: Rect,
    pub(crate) radius: f32,
    pub(crate) bridge: Option<Rect>,
}

/// Frame context handed to [`WindowHandler`] during `paint` and event callbacks.
pub struct WindowCtx<'a> {
    pub hwnd: HWND,
    pub dpi: DpiScale,
    pub logical_size: Size,
    pub animations: &'a mut AnimationClock,
    pub(crate) dirty: &'a mut bool,
    pub(crate) composition_backdrop: bool,
    pub(crate) backdrop_shapes: Option<&'a mut Vec<BackdropShape>>,
    pub(crate) region_specs: Option<&'a mut Vec<RegionSpec>>,
}

impl<'a> WindowCtx<'a> {
    pub fn request_redraw(&mut self) {
        *self.dirty = true;
    }

    pub(crate) fn has_composition_backdrop(&self) -> bool {
        self.composition_backdrop
    }

    #[allow(dead_code)]
    pub(crate) fn push_backdrop_shape(&mut self, pill: Rect, radius: f32) {
        if let Some(list) = self.backdrop_shapes.as_deref_mut() {
            list.push(BackdropShape { pill, radius, flat_top: false });
        }
    }

    pub(crate) fn set_backdrop_shape(&mut self, pill: Rect, radius: f32) {
        if let Some(list) = self.backdrop_shapes.as_deref_mut() {
            list.clear();
            list.push(BackdropShape { pill, radius, flat_top: false });
        }
    }

    pub(crate) fn set_backdrop_shape_flat_top(&mut self, pill: Rect, radius: f32) {
        if let Some(list) = self.backdrop_shapes.as_deref_mut() {
            list.clear();
            list.push(BackdropShape { pill, radius, flat_top: true });
        }
    }

    #[allow(dead_code)]
    pub(crate) fn push_region_spec(&mut self, pill: Rect, radius: f32, bridge: Option<Rect>) {
        if let Some(list) = self.region_specs.as_deref_mut() {
            list.push(RegionSpec {
                pill,
                radius,
                bridge,
            });
        }
    }

    pub(crate) fn set_region_spec(&mut self, pill: Rect, radius: f32, bridge: Option<Rect>) {
        if let Some(list) = self.region_specs.as_deref_mut() {
            list.clear();
            list.push(RegionSpec {
                pill,
                radius,
                bridge,
            });
        }
    }
}

/// Surface callback implemented by each native UI surface (Bar, Island, Widget, etc.).
pub trait WindowHandler {
    fn supports_liquid_glass(&self) -> bool { false }

    /// Paints the surface and populates `hits` with the interactive painted shapes.
    fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        hits: &mut HitMap,
        ctx: &mut WindowCtx<'_>,
    ) -> Result<()>;

    fn on_pointer(&mut self, _event: PointerEvent, _ctx: &mut WindowCtx<'_>) {}

    /// Client coordinates are delivered even outside the painted shapes during capture.
    fn on_mouse_move(&mut self, _pos: Point) {}

    fn on_dpi_changed(&mut self, _dpi: DpiScale, _ctx: &mut WindowCtx<'_>) {}

    fn on_animation_tick(&mut self, _now: Instant, _ctx: &mut WindowCtx<'_>) {}

    fn on_timer(&mut self, _timer_id: usize, _ctx: &mut WindowCtx<'_>) {}

    fn on_time_change(&mut self, _ctx: &mut WindowCtx<'_>) {}

    fn on_power_resume(&mut self, _ctx: &mut WindowCtx<'_>) {}

    fn on_animations_changed(&mut self, _enabled: bool, _ctx: &mut WindowCtx<'_>) {}

    fn on_capture_changed(&mut self, _ctx: &mut WindowCtx<'_>) {}

    /// Mouse wheel over a painted shape: `delta` in `WHEEL_DELTA` units (120 per notch,
    /// positive = away from the user).
    fn on_wheel(&mut self, _delta: i32, _hit: u32, _ctx: &mut WindowCtx<'_>) {}

    /// Right-button release over a painted shape, at `screen_pt` (physical screen px). A handler
    /// that opens a menu must defer it: a modal menu loop here would re-enter this window.
    fn on_context_menu(&mut self, _screen_pt: POINT, _ctx: &mut WindowCtx<'_>) {}

    /// Middle-button release over the painted shape `hit` (no capture, no press tracking).
    fn on_middle_click(&mut self, _hit: u32, _ctx: &mut WindowCtx<'_>) {}

    fn on_destroy(&mut self, _hwnd: HWND) {}
}

struct WindowInner {
    mode: WindowMode,
    surface: DibSurface,
    logical_size: Size,
    physical_size: Option<(i32, i32)>,
    dpi: DpiScale,
    hits: HitMap,
    pointer: PointerTracker,
    tracking_mouse: bool,
    animations: AnimationClock,
    redraw_pending: bool,
    handler: Box<dyn WindowHandler>,
}

impl WindowInner {
    fn redraw(&mut self, hwnd: HWND, new_pos: Option<POINT>) -> Result<()> {
        self.redraw_pending = false;
        if let Some((w_px, h_px)) = self.physical_size {
            self.surface.resize_px(w_px, h_px, self.dpi.dpi())?;
            self.logical_size = Size::new(self.dpi.px_to_dip(w_px), self.dpi.px_to_dip(h_px));
        } else {
            self.surface
                .resize_dip(self.logical_size.width, self.logical_size.height, self.dpi.dpi())?;
        }

        self.hits.clear();
        let dpi = self.dpi;
        let logical_size = self.logical_size;
        let mut dirty_during_paint = false;
        let hits = &mut self.hits;
        let animations = &mut self.animations;
        let handler = &mut self.handler;

        self.surface.render(TRANSPARENT, |painter| {
            hits.clear();
            let mut ctx = WindowCtx {
                hwnd,
                dpi,
                logical_size,
                animations,
                dirty: &mut dirty_during_paint,
                composition_backdrop: false,
                backdrop_shapes: None,
                region_specs: None,
            };
            handler.paint(painter, hits, &mut ctx)
        })?;

        self.surface.present_layered(hwnd, new_pos)?;
        self.animations.sync_timer(hwnd);
        if dirty_during_paint {
            self.schedule_redraw(hwnd);
        }
        Ok(())
    }

    fn schedule_redraw(&mut self, hwnd: HWND) {
        if !self.redraw_pending {
            self.redraw_pending = true;
            unsafe {
                let _ = PostMessageW(hwnd, WM_APP_REDRAW, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn dispatch_pointer_events(&mut self, hwnd: HWND, events: &[PointerEvent]) {
        if events.is_empty() {
            return;
        }
        let mut dirty = false;
        let mut ctx = WindowCtx {
            hwnd,
            dpi: self.dpi,
            logical_size: self.logical_size,
            animations: &mut self.animations,
            dirty: &mut dirty,
            composition_backdrop: false,
            backdrop_shapes: None,
            region_specs: None,
        };
        for &ev in events {
            self.handler.on_pointer(ev, &mut ctx);
        }
        self.animations.sync_timer(hwnd);
        if dirty {
            self.schedule_redraw(hwnd);
        }
    }
}

/// Handle to a live per-pixel transparent layered window.
/// Dropping `LayeredWindow` destroys the OS window if still alive.
pub struct LayeredWindow {
    hwnd: HWND,
}

impl LayeredWindow {
    pub fn create<H: WindowHandler + 'static>(
        gfx: Rc<Graphics>,
        cfg: WindowConfig,
        handler: H,
    ) -> Result<Self> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            REGISTER_CLASS_ONCE.call_once(|| {
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinst.into(),
                    lpszClassName: WINDOW_CLASS,
                    ..Default::default()
                };
                RegisterClassExW(&wc);
            });

            let dpi = DpiScale::from_dpi(cfg.dpi);
            let w_px = dpi.dip_to_px(cfg.logical_size.width);
            let h_px = dpi.dip_to_px(cfg.logical_size.height);
            let surface = DibSurface::new(gfx, cfg.logical_size.width, cfg.logical_size.height, dpi.dpi())?;

            let inner = Box::new(WindowInner {
                mode: cfg.mode,
                surface,
                logical_size: cfg.logical_size,
                physical_size: None,
                dpi,
                hits: HitMap::default(),
                pointer: PointerTracker::default(),
                tracking_mouse: false,
                animations: AnimationClock::new(system_animations_enabled()),
                redraw_pending: false,
                handler: Box::new(handler),
            });
            let inner_ptr = Box::into_raw(inner);

            let title_w: Vec<u16> = std::ffi::OsStr::new(&cfg.title)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let ex_style = compute_layered_ex_style(cfg.mode);

            let hwnd = match CreateWindowExW(
                ex_style,
                WINDOW_CLASS,
                PCWSTR(title_w.as_ptr()),
                WS_POPUP,
                cfg.position_px.x,
                cfg.position_px.y,
                w_px,
                h_px,
                None,
                None,
                hinst,
                None,
            ) {
                Ok(h) => h,
                Err(e) => {
                    drop(Box::from_raw(inner_ptr));
                    return Err(e);
                }
            };

            if cfg.mode == WindowMode::DesktopPinned {
                if let Some(host) = widgets::find_desktop_shell_host() {
                    widgets::bind_owner_on_main_thread(hwnd, host.hwnd);
                }
            }

            SetWindowLongPtrW(hwnd, GWLP_USERDATA, inner_ptr as isize);

            let inner_ref = &mut *inner_ptr;
            inner_ref.redraw(hwnd, Some(cfg.position_px))?;

            let z_after = match cfg.mode {
                WindowMode::Topmost => HWND_TOPMOST,
                WindowMode::DesktopPinned => HWND_BOTTOM,
            };
            let show_flags = if cfg.visible {
                SWP_NOACTIVATE | SWP_SHOWWINDOW
            } else {
                SWP_NOACTIVATE
            };
            let _ = SetWindowPos(
                hwnd,
                z_after,
                cfg.position_px.x,
                cfg.position_px.y,
                w_px,
                h_px,
                show_flags,
            );

            Ok(Self { hwnd })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Requests a coalesced on-demand redraw on the window's thread.
    pub fn request_redraw(&self) {
        unsafe {
            if let Some(inner) = inner_mut(self.hwnd) {
                inner.schedule_redraw(self.hwnd);
            }
        }
    }

    /// Updates exact physical pixel bounds and DPI (e.g. from `ABM_SETPOS`) and immediately
    /// repaints & commits the layered surface at the new position and pixel dimensions.
    pub fn set_bounds_px(&self, rect: RECT, dpi: u32) {
        let w_px = (rect.right - rect.left).max(1);
        let h_px = (rect.bottom - rect.top).max(1);
        let scale = DpiScale::from_dpi(dpi);
        unsafe {
            if let Some(inner) = inner_mut(self.hwnd) {
                inner.dpi = scale;
                inner.physical_size = Some((w_px, h_px));
                inner.logical_size = Size::new(scale.px_to_dip(w_px), scale.px_to_dip(h_px));
                let _ = inner.redraw(
                    self.hwnd,
                    Some(POINT {
                        x: rect.left,
                        y: rect.top,
                    }),
                );
            }
        }
    }

    /// Updates logical DIP size, physical origin, and DPI and immediately commits the surface.
    pub fn set_bounds_dip(&self, pos_px: POINT, size_dip: Size, dpi: u32) {
        let scale = DpiScale::from_dpi(dpi);
        unsafe {
            if let Some(inner) = inner_mut(self.hwnd) {
                inner.dpi = scale;
                inner.physical_size = None;
                inner.logical_size = size_dip;
                let _ = inner.redraw(self.hwnd, Some(pos_px));
            }
        }
    }

    /// Moves and/or resizes the window to `(pos_px, size_dip, dpi)`, only re-rendering the
    /// Direct2D surface when DPI, logical size, or `force_redraw` changed (so dragging on the same
    /// monitor moves with zero redraw overhead, while crossing DPI boundaries re-renders crisply).
    pub fn sync_bounds_dip(&self, pos_px: POINT, size_dip: Size, dpi: u32, force_redraw: bool) {
        let scale = DpiScale::from_dpi(dpi);
        unsafe {
            if let Some(inner) = inner_mut(self.hwnd) {
                let needs_render = force_redraw
                    || inner.dpi.dpi() != scale.dpi()
                    || inner.physical_size.is_some()
                    || (inner.logical_size.width - size_dip.width).abs() > 0.01
                    || (inner.logical_size.height - size_dip.height).abs() > 0.01;
                if needs_render {
                    inner.dpi = scale;
                    inner.physical_size = None;
                    inner.logical_size = size_dip;
                    let _ = inner.redraw(self.hwnd, Some(pos_px));
                } else {
                    let z = match inner.mode {
                        WindowMode::Topmost => HWND_TOPMOST,
                        WindowMode::DesktopPinned => HWND_BOTTOM,
                    };
                    let _ = SetWindowPos(
                        self.hwnd,
                        z,
                        pos_px.x,
                        pos_px.y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    /// Starts a finite animation on this window's `AnimationClock`, arming the frame timer only
    /// when Windows animations are enabled.
    pub fn start_transition(&self, id: u32, duration: Duration, now: Instant) {
        unsafe {
            if let Some(inner) = inner_mut(self.hwnd) {
                inner.animations.start_transition(id, duration, now);
                inner.animations.sync_timer(self.hwnd);
                inner.schedule_redraw(self.hwnd);
            }
        }
    }

    /// Cancels an active finite animation and disarms the animation timer if idle.
    pub fn stop_transition(&self, id: u32) {
        unsafe {
            if let Some(inner) = inner_mut(self.hwnd) {
                inner.animations.stop_transition(id);
                inner.animations.sync_timer(self.hwnd);
            }
        }
    }

    /// Enables or disables a looping animation on this window's `AnimationClock`, syncing the
    /// Win32 animation timer immediately so stopping all loops drops idle CPU to zero.
    pub fn set_loop(&self, id: u32, active: bool, now: Instant) {
        unsafe {
            if let Some(inner) = inner_mut(self.hwnd) {
                inner.animations.set_loop(id, active, now);
                inner.animations.sync_timer(self.hwnd);
            }
        }
    }

    pub fn is_animations_enabled(&self) -> bool {
        unsafe {
            inner_mut(self.hwnd)
                .map(|inner| inner.animations.animations_enabled())
                .unwrap_or(false)
        }
    }

    pub fn eased_progress(&self, id: u32, now: Instant) -> f32 {
        unsafe {
            inner_mut(self.hwnd)
                .map(|inner| inner.animations.eased_progress(id, now))
                .unwrap_or(1.0)
        }
    }

    pub fn progress(&self, id: u32, now: Instant) -> f32 {
        unsafe {
            inner_mut(self.hwnd)
                .map(|inner| inner.animations.progress(id, now))
                .unwrap_or(1.0)
        }
    }

    /// Clears hover tracking state (e.g. when hiding the window for fullscreen).
    pub fn cancel_hover(&self) {
        unsafe {
            if let Some(inner) = inner_mut(self.hwnd) {
                inner.tracking_mouse = false;
                let mut events = Vec::with_capacity(1);
                inner.pointer.on_leave(&mut events);
                inner.pointer.on_cancel();
                inner.dispatch_pointer_events(self.hwnd, &events);
            }
        }
    }

    pub fn set_visible(&self, visible: bool) {
        unsafe {
            if visible {
                if let Some(inner) = inner_mut(self.hwnd) {
                    let z = match inner.mode {
                        WindowMode::Topmost => HWND_TOPMOST,
                        WindowMode::DesktopPinned => HWND_BOTTOM,
                    };
                    let _ = SetWindowPos(
                        self.hwnd,
                        z,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
            } else {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }
}

impl Drop for LayeredWindow {
    fn drop(&mut self) {
        unsafe {
            if !self.hwnd.0.is_null() && IsWindow(self.hwnd).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// Window host abstraction allowing a surface (currently the Island) to run on either the
/// `UpdateLayeredWindow` backend or the `Windows.UI.Composition` frosted-glass backend.
pub enum SurfaceWindow {
    Layered(LayeredWindow),
    Composition(CompositionWindow),
}

impl SurfaceWindow {
    pub(crate) fn create_for_material<H: WindowHandler + 'static>(
        material: Material,
        gfx: Rc<Graphics>,
        cfg: WindowConfig,
        make_handler: impl Fn() -> H,
    ) -> Result<Self> {
        if material == Material::Glass {
            Self::create_composition_or_layered(gfx, cfg, make_handler)
        } else {
            Self::create_layered(gfx, cfg, make_handler())
        }
    }

    pub(crate) fn create_layered<H: WindowHandler + 'static>(
        gfx: Rc<Graphics>,
        cfg: WindowConfig,
        handler: H,
    ) -> Result<Self> {
        Ok(Self::Layered(LayeredWindow::create(gfx, cfg, handler)?))
    }

    pub(crate) fn create_composition_or_layered<H: WindowHandler + 'static>(
        gfx: Rc<Graphics>,
        cfg: WindowConfig,
        make_handler: impl Fn() -> H,
    ) -> Result<Self> {
        if let Ok(win) = CompositionWindow::create(gfx.clone(), cfg.clone(), make_handler()) {
            return Ok(Self::Composition(win));
        }
        Self::create_layered(gfx, cfg, make_handler())
    }

    pub fn hwnd(&self) -> HWND {
        match self {
            Self::Layered(w) => w.hwnd(),
            Self::Composition(w) => w.hwnd(),
        }
    }

    pub fn request_redraw(&self) {
        match self {
            Self::Layered(w) => w.request_redraw(),
            Self::Composition(w) => w.request_redraw(),
        }
    }

    pub fn set_bounds_px(&self, rect: RECT, dpi: u32) {
        match self {
            Self::Layered(w) => w.set_bounds_px(rect, dpi),
            Self::Composition(w) => w.set_bounds_px(rect, dpi),
        }
    }

    #[allow(dead_code)]
    pub fn set_bounds_dip(&self, pos_px: POINT, size_dip: Size, dpi: u32) {
        match self {
            Self::Layered(w) => w.set_bounds_dip(pos_px, size_dip, dpi),
            Self::Composition(w) => w.set_bounds_dip(pos_px, size_dip, dpi),
        }
    }

    #[allow(dead_code)]
    pub fn sync_bounds_dip(&self, pos_px: POINT, size_dip: Size, dpi: u32, force_redraw: bool) {
        match self {
            Self::Layered(w) => w.sync_bounds_dip(pos_px, size_dip, dpi, force_redraw),
            Self::Composition(w) => w.sync_bounds_dip(pos_px, size_dip, dpi, force_redraw),
        }
    }

    pub fn start_transition(&self, id: u32, duration: Duration, now: Instant) {
        match self {
            Self::Layered(w) => w.start_transition(id, duration, now),
            Self::Composition(w) => w.start_transition(id, duration, now),
        }
    }

    pub fn stop_transition(&self, id: u32) {
        match self {
            Self::Layered(w) => w.stop_transition(id),
            Self::Composition(w) => w.stop_transition(id),
        }
    }

    pub fn set_loop(&self, id: u32, active: bool, now: Instant) {
        match self {
            Self::Layered(w) => w.set_loop(id, active, now),
            Self::Composition(w) => w.set_loop(id, active, now),
        }
    }

    pub fn is_animations_enabled(&self) -> bool {
        match self {
            Self::Layered(w) => w.is_animations_enabled(),
            Self::Composition(w) => w.is_animations_enabled(),
        }
    }

    pub fn eased_progress(&self, id: u32, now: Instant) -> f32 {
        match self {
            Self::Layered(w) => w.eased_progress(id, now),
            Self::Composition(w) => w.eased_progress(id, now),
        }
    }

    pub fn progress(&self, id: u32, now: Instant) -> f32 {
        match self {
            Self::Layered(w) => w.progress(id, now),
            Self::Composition(w) => w.progress(id, now),
        }
    }

    pub fn cancel_hover(&self) {
        match self {
            Self::Layered(w) => w.cancel_hover(),
            Self::Composition(w) => w.cancel_hover(),
        }
    }

    #[allow(dead_code)]
    pub fn set_visible(&self, visible: bool) {
        match self {
            Self::Layered(w) => w.set_visible(visible),
            Self::Composition(w) => w.set_visible(visible),
        }
    }
}

unsafe fn inner_mut<'a>(hwnd: HWND) -> Option<&'a mut WindowInner> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowInner;
    if ptr.is_null() {
        None
    } else {
        Some(&mut *ptr)
    }
}

pub(crate) fn lparam_point(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => {
            // Reuses widgets.rs MA_NOACTIVATE policy.
            if let Some(code) = widgets::notes_mouse_activate_override(false) {
                return LRESULT(code as isize);
            }
        }
        WM_WINDOWPOSCHANGING => {
            if lparam.0 != 0 {
                if let Some(inner) = inner_mut(hwnd) {
                    let wp = &mut *(lparam.0 as *mut WINDOWPOS);
                    let (flags, after) =
                        clamp_windowpos_for_mode(
                            inner.mode,
                            crate::edit_mode::is_active(),
                            wp.flags,
                            wp.hwndInsertAfter,
                        );
                    wp.flags = flags;
                    wp.hwndInsertAfter = after;
                }
            }
            return LRESULT(0);
        }
        WM_NCHITTEST => {
            if let Some(inner) = inner_mut(hwnd) {
                let mut pt = lparam_point(lparam);
                if ScreenToClient(hwnd, &mut pt).as_bool()
                    && inner.hits.hit_test_px(pt, inner.dpi).is_some()
                {
                    return LRESULT(HTCLIENT as isize);
                }
                return LRESULT(HTTRANSPARENT as isize);
            }
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                if let Some(inner) = inner_mut(hwnd) {
                    let mut pt = POINT::default();
                    let kind = if windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt)
                        .is_ok()
                        && ScreenToClient(hwnd, &mut pt).as_bool()
                    {
                        inner
                            .hits
                            .hit_test_px(pt, inner.dpi)
                            .map(|r| r.cursor)
                            .unwrap_or(CursorKind::Arrow)
                    } else {
                        CursorKind::Arrow
                    };
                    let id = match kind {
                        CursorKind::Arrow => IDC_ARROW,
                        CursorKind::Hand => IDC_HAND,
                        CursorKind::Move => IDC_SIZEALL,
                        CursorKind::IBeam => IDC_IBEAM,
                        CursorKind::ResizeNwse => IDC_SIZENWSE,
                    };
                    if let Ok(cur) = LoadCursorW(None, id) {
                        SetCursor(cur);
                        return LRESULT(1);
                    }
                }
            }
        }
        WM_MOUSEMOVE => {
            if let Some(inner) = inner_mut(hwnd) {
                if !inner.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    if TrackMouseEvent(&mut tme).is_ok() {
                        inner.tracking_mouse = true;
                    }
                }
                let pt_px = lparam_point(lparam);
                let hit = inner.hits.hit_test_px(pt_px, inner.dpi).map(|r| r.id);
                let pos = Point::new(inner.dpi.px_to_dip(pt_px.x), inner.dpi.px_to_dip(pt_px.y));
                let mut events = Vec::with_capacity(2);
                inner.pointer.on_move(hit, pos, &mut events);
                inner.handler.on_mouse_move(pos);
                inner.dispatch_pointer_events(hwnd, &events);
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            if let Some(inner) = inner_mut(hwnd) {
                inner.tracking_mouse = false;
                let mut events = Vec::with_capacity(1);
                inner.pointer.on_leave(&mut events);
                inner.dispatch_pointer_events(hwnd, &events);
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            if let Some(inner) = inner_mut(hwnd) {
                let pt_px = lparam_point(lparam);
                let hit = inner.hits.hit_test_px(pt_px, inner.dpi).map(|r| r.id);
                let pos = Point::new(inner.dpi.px_to_dip(pt_px.x), inner.dpi.px_to_dip(pt_px.y));
                if hit.is_some() {
                    SetCapture(hwnd);
                }
                let mut events = Vec::with_capacity(2);
                inner.pointer.on_down(hit, pos, &mut events);
                inner.dispatch_pointer_events(hwnd, &events);
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            if let Some(inner) = inner_mut(hwnd) {
                let pt_px = lparam_point(lparam);
                let hit = inner.hits.hit_test_px(pt_px, inner.dpi).map(|r| r.id);
                let pos = Point::new(inner.dpi.px_to_dip(pt_px.x), inner.dpi.px_to_dip(pt_px.y));
                let mut events = Vec::with_capacity(2);
                inner.pointer.on_up(hit, pos, &mut events);
                inner.dispatch_pointer_events(hwnd, &events);
            }
            // Release after on_up: the WM_CAPTURECHANGED it sends cancels the press, and runs
            // outside the borrow above.
            let _ = ReleaseCapture();
            return LRESULT(0);
        }
        WM_RBUTTONUP => {
            if let Some(inner) = inner_mut(hwnd) {
                let pt_px = lparam_point(lparam);
                if inner.hits.hit_test_px(pt_px, inner.dpi).is_some() {
                    let mut screen = pt_px;
                    let _ = ClientToScreen(hwnd, &mut screen);
                    let mut dirty = false;
                    let mut ctx = WindowCtx {
                        hwnd,
                        dpi: inner.dpi,
                        logical_size: inner.logical_size,
                        animations: &mut inner.animations,
                        dirty: &mut dirty,
                        composition_backdrop: false,
                        backdrop_shapes: None,
                        region_specs: None,
                    };
                    inner.handler.on_context_menu(screen, &mut ctx);
                    if dirty {
                        inner.schedule_redraw(hwnd);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_MBUTTONUP => {
            if let Some(inner) = inner_mut(hwnd) {
                if let Some(hit) = inner.hits.hit_test_px(lparam_point(lparam), inner.dpi).map(|r| r.id) {
                    let mut dirty = false;
                    let mut ctx = WindowCtx {
                        hwnd,
                        dpi: inner.dpi,
                        logical_size: inner.logical_size,
                        animations: &mut inner.animations,
                        dirty: &mut dirty,
                        composition_backdrop: false,
                        backdrop_shapes: None,
                        region_specs: None,
                    };
                    inner.handler.on_middle_click(hit, &mut ctx);
                    if dirty {
                        inner.schedule_redraw(hwnd);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_MOUSEWHEEL => {
            if let Some(inner) = inner_mut(hwnd) {
                let mut pt = lparam_point(lparam);
                let hit = if ScreenToClient(hwnd, &mut pt).as_bool() {
                    inner.hits.hit_test_px(pt, inner.dpi).map(|r| r.id)
                } else {
                    None
                };
                if let Some(id) = hit {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                    let mut dirty = false;
                    let mut ctx = WindowCtx {
                        hwnd,
                        dpi: inner.dpi,
                        logical_size: inner.logical_size,
                        animations: &mut inner.animations,
                        dirty: &mut dirty,
                        composition_backdrop: false,
                        backdrop_shapes: None,
                        region_specs: None,
                    };
                    inner.handler.on_wheel(delta, id, &mut ctx);
                    if dirty {
                        inner.schedule_redraw(hwnd);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_CAPTURECHANGED => {
            if let Some(inner) = inner_mut(hwnd) {
                inner.pointer.on_cancel();
                let mut dirty = false;
                let mut ctx = WindowCtx {
                    hwnd,
                    dpi: inner.dpi,
                    logical_size: inner.logical_size,
                    animations: &mut inner.animations,
                    dirty: &mut dirty,
                    composition_backdrop: false,
                    backdrop_shapes: None,
                    region_specs: None,
                };
                inner.handler.on_capture_changed(&mut ctx);
                inner.animations.sync_timer(hwnd);
                if dirty {
                    inner.schedule_redraw(hwnd);
                }
            }
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            if let Some(inner) = inner_mut(hwnd) {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                if new_dpi > 0 && new_dpi != inner.dpi.dpi() {
                    inner.dpi = DpiScale::from_dpi(new_dpi);
                    let suggested = if lparam.0 != 0 {
                        let rc = *(lparam.0 as *const RECT);
                        Some(POINT {
                            x: rc.left,
                            y: rc.top,
                        })
                    } else {
                        None
                    };
                    let mut dirty = false;
                    let mut ctx = WindowCtx {
                        hwnd,
                        dpi: inner.dpi,
                        logical_size: inner.logical_size,
                        animations: &mut inner.animations,
                        dirty: &mut dirty,
                        composition_backdrop: false,
                        backdrop_shapes: None,
                        region_specs: None,
                    };
                    inner.handler.on_dpi_changed(inner.dpi, &mut ctx);
                    let _ = inner.redraw(hwnd, suggested);
                }
            }
            return LRESULT(0);
        }
        WM_SETTINGCHANGE => {
            super::tokens::refresh_transparency();
            if let Some(inner) = inner_mut(hwnd) {
                inner.schedule_redraw(hwnd);
                let enabled = system_animations_enabled();
                if enabled != inner.animations.animations_enabled() {
                    inner.animations.set_animations_enabled(enabled);
                    let mut dirty = true;
                    let mut ctx = WindowCtx {
                        hwnd,
                        dpi: inner.dpi,
                        logical_size: inner.logical_size,
                        animations: &mut inner.animations,
                        dirty: &mut dirty,
                        composition_backdrop: false,
                        backdrop_shapes: None,
                        region_specs: None,
                    };
                    inner.handler.on_animations_changed(enabled, &mut ctx);
                    inner.animations.sync_timer(hwnd);
                    if dirty {
                        inner.schedule_redraw(hwnd);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_TIMECHANGE => {
            if let Some(inner) = inner_mut(hwnd) {
                let mut dirty = false;
                let mut ctx = WindowCtx {
                    hwnd,
                    dpi: inner.dpi,
                    logical_size: inner.logical_size,
                    animations: &mut inner.animations,
                    dirty: &mut dirty,
                    composition_backdrop: false,
                    backdrop_shapes: None,
                    region_specs: None,
                };
                inner.handler.on_time_change(&mut ctx);
                inner.animations.sync_timer(hwnd);
                if dirty {
                    inner.schedule_redraw(hwnd);
                }
            }
            return LRESULT(0);
        }
        WM_POWERBROADCAST => {
            let ev = wparam.0 as u32;
            if ev == PBT_APMRESUMEAUTOMATIC || ev == PBT_APMRESUMESUSPEND {
                if let Some(inner) = inner_mut(hwnd) {
                    let mut dirty = false;
                    let mut ctx = WindowCtx {
                        hwnd,
                        dpi: inner.dpi,
                        logical_size: inner.logical_size,
                        animations: &mut inner.animations,
                        dirty: &mut dirty,
                        composition_backdrop: false,
                        backdrop_shapes: None,
                        region_specs: None,
                    };
                    inner.handler.on_power_resume(&mut ctx);
                    inner.animations.sync_timer(hwnd);
                    if dirty {
                        inner.schedule_redraw(hwnd);
                    }
                }
            }
        }
        WM_TIMER if wparam.0 == ANIM_TIMER_ID => {
            if let Some(inner) = inner_mut(hwnd) {
                let now = Instant::now();
                let still_running = inner.animations.tick(now);
                let mut dirty = true;
                let mut ctx = WindowCtx {
                    hwnd,
                    dpi: inner.dpi,
                    logical_size: inner.logical_size,
                    animations: &mut inner.animations,
                    dirty: &mut dirty,
                    composition_backdrop: false,
                    backdrop_shapes: None,
                    region_specs: None,
                };
                inner.handler.on_animation_tick(now, &mut ctx);
                if !still_running {
                    inner.animations.sync_timer(hwnd);
                }
                if dirty {
                    let _ = inner.redraw(hwnd, None);
                }
            }
            return LRESULT(0);
        }
        WM_TIMER => {
            if let Some(inner) = inner_mut(hwnd) {
                let mut dirty = false;
                let mut ctx = WindowCtx {
                    hwnd,
                    dpi: inner.dpi,
                    logical_size: inner.logical_size,
                    animations: &mut inner.animations,
                    dirty: &mut dirty,
                    composition_backdrop: false,
                    backdrop_shapes: None,
                    region_specs: None,
                };
                inner.handler.on_timer(wparam.0, &mut ctx);
                inner.animations.sync_timer(hwnd);
                if dirty {
                    inner.schedule_redraw(hwnd);
                }
            }
            return LRESULT(0);
        }
        WM_APP_REDRAW => {
            if let Some(inner) = inner_mut(hwnd) {
                let _ = inner.redraw(hwnd, None);
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, ANIM_TIMER_ID);
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut WindowInner;
            if !ptr.is_null() {
                let mut boxed = Box::from_raw(ptr);
                boxed.handler.on_destroy(hwnd);
                drop(boxed);
            }
        }
        _ => {}
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        SWP_NOZORDER, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
    };

    #[test]
    fn layered_ex_styles_enforce_never_activate_and_mode_specific_bits() {
        let top = compute_layered_ex_style(WindowMode::Topmost);
        assert_ne!(top.0 & WS_EX_LAYERED.0, 0);
        assert_ne!(top.0 & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(top.0 & WS_EX_NOACTIVATE.0, 0);
        assert_ne!(top.0 & WS_EX_TOPMOST.0, 0);
        assert_eq!(top.0 & WS_EX_APPWINDOW.0, 0);
        assert_eq!(top.0 & WS_EX_TRANSPARENT.0, 0);

        let pinned = compute_layered_ex_style(WindowMode::DesktopPinned);
        assert_ne!(pinned.0 & WS_EX_LAYERED.0, 0);
        assert_ne!(pinned.0 & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(pinned.0 & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(pinned.0 & WS_EX_TOPMOST.0, 0);
        assert_eq!(pinned.0 & WS_EX_APPWINDOW.0, 0);
        assert_eq!(pinned.0 & WS_EX_TRANSPARENT.0, 0);
    }

    #[test]
    fn windowpos_clamp_reuses_desktop_pinning_and_always_forces_noactivate() {
        let (flags_d, after_d) =
            clamp_windowpos_for_mode(WindowMode::DesktopPinned, false, SET_WINDOW_POS_FLAGS(0), HWND_TOPMOST);
        assert_ne!(flags_d.0 & SWP_NOACTIVATE.0, 0);
        assert_eq!(after_d, HWND_BOTTOM);

        let (flags_t, after_t) =
            clamp_windowpos_for_mode(WindowMode::Topmost, false, SWP_NOZORDER, HWND_TOPMOST);
        assert_ne!(flags_t.0 & SWP_NOACTIVATE.0, 0);
        assert_eq!(after_t, HWND_TOPMOST);
    }

    #[test]
    fn edit_mode_promotes_pinned_cards_to_topmost_and_restores_bottom_on_exit() {
        // Entering edit mode: any Z-order move of a card lands in the topmost band, no activation.
        let (flags, after) =
            clamp_windowpos_for_mode(WindowMode::DesktopPinned, true, SET_WINDOW_POS_FLAGS(0), HWND_BOTTOM);
        assert_ne!(flags.0 & SWP_NOACTIVATE.0, 0);
        assert_eq!(after, HWND_TOPMOST);
        assert_eq!(pinned_insert_after(true), HWND_TOPMOST);
        // Leaving it: back to the bottom, even when something asks for topmost.
        let (_, after) =
            clamp_windowpos_for_mode(WindowMode::DesktopPinned, false, SET_WINDOW_POS_FLAGS(0), HWND_TOPMOST);
        assert_eq!(after, HWND_BOTTOM);
        assert_eq!(pinned_insert_after(false), HWND_BOTTOM);
        // SWP_NOZORDER keeps the caller's (ignored) value in both modes.
        let fake = HWND(0x1234 as *mut core::ffi::c_void);
        let (_, after) = clamp_windowpos_for_mode(WindowMode::DesktopPinned, true, SWP_NOZORDER, fake);
        assert_eq!(after, fake);
    }

    #[test]
    fn hit_map_matches_only_painted_shapes_including_rounded_corners_and_z_order() {
        let mut map = HitMap::default();
        // Background pill (id=1) with 10px radius, plus an inner button (id=2) on top.
        map.push_rounded(1, Rect::new(10.0, 5.0, 100.0, 28.0), 10.0, CursorKind::Arrow);
        map.push_rounded(2, Rect::new(80.0, 9.0, 20.0, 20.0), 6.0, CursorKind::Hand);

        let s100 = DpiScale::from_dpi(96);
        // Outside pill -> transparent pass-through
        assert!(map.hit_test_dip(Point::new(2.0, 2.0), s100).is_none());
        // Rounded top-left corner cutout (10.5, 5.5) is outside 10px radius circle!
        assert!(map.hit_test_dip(Point::new(10.5, 5.5), s100).is_none());
        // Inside pill body -> id 1
        assert_eq!(map.hit_test_dip(Point::new(30.0, 18.0), s100).unwrap().id, 1);
        // Inside inner button -> top-most id 2 wins
        let btn = map.hit_test_dip(Point::new(90.0, 18.0), s100).unwrap();
        assert_eq!(btn.id, 2);
        assert_eq!(btn.cursor, CursorKind::Hand);

        // Also verify at 125% DPI (120 DPI)
        let s125 = DpiScale::from_dpi(120);
        assert!(map.hit_test_dip(Point::new(10.5, 5.5), s125).is_none());
        assert_eq!(map.hit_test_dip(Point::new(90.0, 18.0), s125).unwrap().id, 2);
    }

    #[test]
    fn pointer_tracker_emits_clean_hover_and_click_sequences() {
        let mut tracker = PointerTracker::default();
        let mut evs = Vec::new();
        let p = Point::new(50.0, 15.0);

        tracker.on_move(Some(1), p, &mut evs);
        assert_eq!(evs, vec![PointerEvent::HoverEnter { id: 1, pos: p }]);
        evs.clear();

        tracker.on_down(Some(1), p, &mut evs);
        assert_eq!(
            evs,
            vec![
                PointerEvent::HoverMove { id: 1, pos: p },
                PointerEvent::MouseDown { id: 1, pos: p }
            ]
        );
        evs.clear();

        // Release on same id emits MouseUp + Click.
        tracker.on_up(Some(1), p, &mut evs);
        assert_eq!(
            evs,
            vec![
                PointerEvent::MouseUp { id: 1, pos: p },
                PointerEvent::Click { id: 1, pos: p }
            ]
        );
        evs.clear();

        // Down on id 1, drag off to id 2, release -> MouseUp without Click.
        tracker.on_down(Some(1), p, &mut evs);
        evs.clear();
        tracker.on_up(Some(2), p, &mut evs);
        assert_eq!(evs, vec![PointerEvent::MouseUp { id: 1, pos: p }]);
        evs.clear();

        tracker.on_leave(&mut evs);
        assert_eq!(evs, vec![PointerEvent::HoverLeave { id: 1 }]);
    }

    struct ClickProbe(Rc<std::cell::RefCell<Vec<PointerEvent>>>);

    impl WindowHandler for ClickProbe {
        fn paint(&mut self, _: &mut Painter<'_>, hits: &mut HitMap, ctx: &mut WindowCtx<'_>) -> Result<()> {
            let s = ctx.logical_size;
            hits.push_rect(1, Rect::new(0.0, 0.0, s.width, s.height), CursorKind::Hand);
            Ok(())
        }

        fn on_pointer(&mut self, event: PointerEvent, _: &mut WindowCtx<'_>) {
            self.0.borrow_mut().push(event);
        }
    }

    #[test]
    fn left_click_through_the_window_procedure_emits_click() {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetCapture;
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let cfg = WindowConfig {
            title: "click-probe".to_string(),
            mode: WindowMode::Topmost,
            position_px: POINT { x: 0, y: 0 },
            logical_size: Size::new(40.0, 40.0),
            dpi: 96,
            visible: false,
        };
        let gfx = Graphics::new().expect("Graphics::new failed");
        let win = LayeredWindow::create(gfx, cfg, ClickProbe(events.clone())).expect("create");
        let at = LPARAM((10 << 16) | 10);
        unsafe {
            SendMessageW(win.hwnd(), WM_LBUTTONDOWN, WPARAM(1), at);
            assert_eq!(GetCapture(), win.hwnd(), "press captures the mouse");
            SendMessageW(win.hwnd(), WM_LBUTTONUP, WPARAM(0), at);
            assert!(GetCapture().0.is_null(), "release frees the capture");
        }
        let p = Point::new(10.0, 10.0);
        assert!(events.borrow().contains(&PointerEvent::Click { id: 1, pos: p }));
    }

    #[test]
    fn animation_clock_runs_only_while_active_and_respects_reduced_motion() {
        let t0 = Instant::now();
        let mut clock = AnimationClock::new(true);
        assert!(!clock.is_running(), "idle clock must not run");

        // Start a 220ms Island resize transition.
        clock.start_transition(1, Duration::from_millis(220), t0);
        assert!(clock.is_running());
        assert!(clock.progress(1, t0 + Duration::from_millis(110)) > 0.45);
        assert!(clock.tick(t0 + Duration::from_millis(110)));

        // Once elapsed >= 220ms, tick retires it and clock returns to zero-CPU idle.
        assert!(!clock.tick(t0 + Duration::from_millis(220)));
        assert!(!clock.is_running());
        assert_eq!(clock.progress(1, t0 + Duration::from_millis(220)), 1.0);

        // Looping animation (e.g. equaliser) keeps clock running until disabled.
        clock.set_loop(2, true, t0);
        assert!(clock.is_running());
        assert!(clock.loop_elapsed_secs(2, t0 + Duration::from_millis(500)).is_some());

        // Turning off Windows animations immediately stops the clock and snaps transitions to 1.0.
        clock.start_transition(3, Duration::from_millis(220), t0);
        clock.set_animations_enabled(false);
        assert!(!clock.is_running());
        assert_eq!(clock.progress(3, t0 + Duration::from_millis(50)), 1.0);
        assert!(clock.loop_elapsed_secs(2, t0 + Duration::from_millis(500)).is_none());

        // Turning animations back on resumes the active loop cleanly; stopping it returns to idle.
        clock.set_animations_enabled(true);
        assert!(clock.is_running());
        clock.set_loop(2, false, t0);
        assert!(!clock.is_running());
    }
}
