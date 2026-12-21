//! Windows.UI.Composition frosted-glass window host (`HostBackdropBrush` + `CompositionDrawingSurface`)
//! behind the shared [`WindowHandler`] trait.
//!
//! Used by the Island when `Material::Glass` is active on Windows 10 1903+ (build >= 18362).
//! Falls back to [`super::window::LayeredWindow`] on older Windows or if Composition init fails.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::rc::Rc;
use std::sync::{mpsc, Once};
use std::time::{Duration, Instant};

use windows::core::{s, w, Interface, Result, PCWSTR};
use windows::Foundation::Numerics::{Matrix3x2, Vector2, Vector3};
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::System::DispatcherQueueController;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionBackdropBrush, CompositionDrawingSurface, CompositionGeometricClip,
    CompositionGraphicsDevice, CompositionRoundedRectangleGeometry, CompositionStretch, Compositor,
    ContainerVisual, SpriteVisual,
};
use windows::Win32::Foundation::{
    D2DERR_RECREATE_TARGET, E_FAIL, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{
    ID2D1Device, ID2D1DeviceContext, ID2D1Factory, ID2D1Factory1, ID2D1RenderTarget, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, ScreenToClient,
    SetWindowRgn, HRGN, RGN_OR,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::System::WinRT::Composition::{
    ICompositionDrawingSurfaceInterop, ICompositorDesktopInterop, ICompositorInterop,
};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassNameW, GetWindowLongPtrW, GetWindowTextW, IsWindow, KillTimer,
    LoadCursorW, PostMessageW, RegisterClassExW, SetCursor, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, IsWindowVisible, SetTimer, GWL_EXSTYLE, GWLP_USERDATA, HTCLIENT, HTTRANSPARENT, HWND_BOTTOM, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENWSE, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, WINDOWPOS, WINDOW_EX_STYLE, WM_CAPTURECHANGED, WM_DPICHANGED, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY,
    WM_NCHITTEST, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WM_TIMECHANGE,
    WM_TIMER, WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WM_APP, WNDCLASSEXW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::logger;
use crate::ui::draw::Painter;
use crate::ui::surface::Graphics;
use crate::ui::tokens::{transparency_enabled, TRANSPARENT};
use crate::ui::window::{
    clamp_windowpos_for_mode, lparam_point, AnimationClock, BackdropShape, CursorKind, HitMap,
    PointerEvent, PointerTracker, RegionSpec, WindowConfig, WindowCtx, WindowHandler, WindowMode,
    ANIM_TIMER_ID, WM_APP_REDRAW, WM_MOUSELEAVE,
};
use crate::ui::{system_animations_enabled, DpiScale, Point, Size};
use crate::widgets;
use crate::ui::liquid_capture::{self, Scene};
use crate::ui::liquid_glass::{Lens, LensShape};

const LIQUID_TIMER: usize = 6134;
pub(super) const WM_APP_LIQUID: u32 = WM_APP + 81;

const COMP_WINDOW_CLASS: PCWSTR = w!("MarginNativeUiCompWindow");
const DWMWA_USE_HOSTBACKDROPBRUSH: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(17);
const MIN_HOSTBACKDROP_BUILD: u32 = 18362; // Windows 10 1903

struct RevealSample {
    started: Instant,
    surface: &'static str,
    effect: &'static str,
}

thread_local! {
    static REVEALS: RefCell<std::collections::HashMap<usize, RevealSample>> = RefCell::default();
}

pub(super) fn glass_diagnostics_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("MARGIN_GLASS_TIMING").is_some())
}

pub(crate) fn trace_glass_reveal(hwnd: HWND, surface: &'static str, shown: bool) {
    if !glass_diagnostics_enabled() {
        return;
    }
    REVEALS.with_borrow_mut(|samples| {
        if shown {
            let effect = if crate::config::liquid_glass_selected() { "liquid" } else { "frosted" };
            samples.insert(hwnd.0 as usize, RevealSample { started: Instant::now(), surface, effect });
            logger::info(format!("glass-timing start surface={surface} hwnd={:p} effect={effect}", hwnd.0));
        } else {
            samples.remove(&(hwnd.0 as usize));
        }
    });
}

fn trace_glass_frame(hwnd: HWND, shapes: &[BackdropShape], size: Size) {
    if !glass_diagnostics_enabled() || !unsafe { IsWindowVisible(hwnd) }.as_bool()
        || !shapes.iter().any(|shape| {
            shape.pill.width > 0.0 && shape.pill.height > 0.0
                && shape.pill.x < size.width && shape.pill.right() > 0.0
                && shape.pill.y < size.height && shape.pill.bottom() > 0.0
        })
    {
        return;
    }
    if let Some(sample) = REVEALS.with_borrow_mut(|samples| samples.remove(&(hwnd.0 as usize))) {
        let elapsed_ms = sample.started.elapsed().as_secs_f64() * 1_000.0;
        logger::info(format!(
            "glass-timing submitted surface={} hwnd={:p} effect={} elapsed_ms={elapsed_ms:.3}",
            sample.surface, hwnd.0, sample.effect,
        ));
    }
}
static REGISTER_COMP_CLASS_ONCE: Once = Once::new();
static LOG_FALLBACK_ONCE: Once = Once::new();

fn log_fallback_once(reason: impl std::fmt::Display) {
    LOG_FALLBACK_ONCE.call_once(|| {
        logger::warn(format!(
            "comp_window: falling back to LayeredWindow ({reason})"
        ));
    });
}

/// Queries the real OS build number via `ntdll!RtlGetVersion` (unaffected by compatibility shims).
pub(crate) fn os_build_number() -> Option<u32> {
    unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let proc = GetProcAddress(ntdll, s!("RtlGetVersion"))?;
        let rtl_get_version: extern "system" fn(*mut OSVERSIONINFOW) -> i32 =
            std::mem::transmute(proc);
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        if rtl_get_version(&mut info) == 0 {
            Some(info.dwBuildNumber)
        } else {
            None
        }
    }
}

pub(crate) fn is_os_supported() -> bool {
    os_build_number().is_some_and(|b| b >= MIN_HOSTBACKDROP_BUILD)
}

/// Physical-pixel geometry for the hybrid `SetWindowRgn` click-through mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RegionPx {
    /// Rounded-rect bounds expanded by +1 physical px on each side for AA headroom.
    pub(crate) pill: RECT,
    /// Corner ellipse diameter in physical pixels for `CreateRoundRectRgn`.
    pub(crate) ellipse_diam: i32,
    /// Optional 5px top-edge hover bridge rectangle in physical pixels.
    pub(crate) bridge: Option<RECT>,
}

/// Converts a logical [`RegionSpec`] to physical pixels with a +1px anti-aliasing margin on the
/// rounded pill so `SetWindowRgn`'s 1-bit mask never clips DComp's anti-aliased corner edge.
pub(crate) fn compute_region_px(spec: RegionSpec, scale: DpiScale) -> RegionPx {
    let f = scale.factor();
    let left = ((spec.pill.x * f).floor() as i32 - 1).max(0);
    let top = ((spec.pill.y * f).floor() as i32 - 1).max(0);
    let right = (spec.pill.right() * f).ceil() as i32 + 1;
    let bottom = (spec.pill.bottom() * f).ceil() as i32 + 1;
    let ellipse_diam = ((spec.radius * f).round() as i32 * 2).max(0);

    let bridge = spec.bridge.and_then(|b| {
        if b.width <= 0.0 || b.height <= 0.0 {
            return None;
        }
        let bl = ((b.x * f).floor() as i32).max(0);
        let bt = ((b.y * f).floor() as i32).max(0);
        let br = (b.right() * f).ceil() as i32;
        let bb = (b.bottom() * f).ceil() as i32;
        if br > bl && bb > bt {
            Some(RECT {
                left: bl,
                top: bt,
                right: br,
                bottom: bb,
            })
        } else {
            None
        }
    });

    RegionPx {
        pill: RECT {
            left,
            top,
            right: right.max(left + 1),
            bottom: bottom.max(top + 1),
        },
        ellipse_diam,
        bridge,
    }
}

/// Converts a list of logical [`RegionSpec`] entries to physical pixels.
pub(crate) fn compute_regions_px(specs: &[RegionSpec], scale: DpiScale) -> Vec<RegionPx> {
    specs
        .iter()
        .filter(|s| s.pill.width > 0.0 && s.pill.height > 0.0)
        .map(|&s| compute_region_px(s, scale))
        .collect()
}

/// Applies one or more regions to `hwnd` via `CombineRgn(RGN_OR)` + `SetWindowRgn(hwnd, rgn, false)`.
/// Ownership of the final HRGN transfers to Windows on success; on failure it is deleted.
unsafe fn apply_window_regions(hwnd: HWND, regions: &[RegionPx]) {
    if regions.is_empty() {
        clear_window_region(hwnd);
        return;
    }

    let mut acc: Option<HRGN> = None;
    let mut merge = |rgn: HRGN| {
        if rgn.0.is_null() {
            return;
        }
        match acc {
            None => acc = Some(rgn),
            Some(prev) => {
                let combined = CreateRectRgn(0, 0, 0, 0);
                if !combined.0.is_null() {
                    let _ = CombineRgn(combined, prev, rgn, RGN_OR);
                    let _ = DeleteObject(prev);
                    let _ = DeleteObject(rgn);
                    acc = Some(combined);
                } else {
                    let _ = DeleteObject(rgn);
                }
            }
        }
    };

    for region in regions {
        let pill_rgn = CreateRoundRectRgn(
            region.pill.left,
            region.pill.top,
            region.pill.right + 1,
            region.pill.bottom + 1,
            region.ellipse_diam,
            region.ellipse_diam,
        );
        merge(pill_rgn);

        if let Some(b) = region.bridge {
            let bridge_rgn = CreateRectRgn(b.left, b.top, b.right, b.bottom);
            merge(bridge_rgn);
        }
    }

    if let Some(final_rgn) = acc {
        if SetWindowRgn(hwnd, final_rgn, false) == 0 {
            let _ = DeleteObject(final_rgn);
        }
    }
}

unsafe fn clear_window_region(hwnd: HWND) {
    let _ = SetWindowRgn(hwnd, HRGN::default(), false);
}

unsafe fn sync_click_through_style(hwnd: HWND, click_through: bool) {
    let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    let bit = WS_EX_TRANSPARENT.0 as isize;
    let next = if click_through { cur | bit } else { cur & !bit };
    if next != cur {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
    }
}

struct CompDevices {
    _d3d: ID3D11Device,
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    graphics_device: CompositionGraphicsDevice,
}

impl CompDevices {
    /// Creates the D3D11/D2D1/Composition graphics device using the **same** `ID2D1Factory`
    /// owned by `Graphics` (`gfx.d2d`) so stroke styles and geometries created by `Painter`
    /// never fail with `D2DERR_WRONG_FACTORY` (`0x88990012`).
    fn new(compositor: &Compositor, shared_d2d: &ID2D1Factory) -> Result<Self> {
        Self::with_device(compositor, shared_d2d, Self::create_d3d()?)
    }

    fn create_d3d() -> Result<ID3D11Device> {
        let mut device = None;
        unsafe {
            D3D11CreateDevice(
                None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION,
                Some(&mut device), None, None,
            )?;
        }
        device.ok_or_else(|| E_FAIL.into())
    }

    fn with_device(compositor: &Compositor, shared_d2d: &ID2D1Factory, d3d: ID3D11Device) -> Result<Self> {
        unsafe {
            let dxgi: IDXGIDevice = d3d.cast()?;
            let d2d_factory: ID2D1Factory1 = shared_d2d.cast()?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi)?;
            let interop: ICompositorInterop = compositor.cast()?;
            let graphics_device = interop.CreateGraphicsDevice(&d2d_device)?;
            Ok(Self {
                _d3d: d3d,
                _d2d_factory: d2d_factory,
                _d2d_device: d2d_device,
                graphics_device,
            })
        }
    }
}

/// Lazy shared `Windows.UI.Composition` + D3D11/D2D1 graphics context on the main UI thread.
struct CompGraphics {
    _dq: Option<DispatcherQueueController>,
    compositor: Compositor,
    d2d_factory: ID2D1Factory,
    devices: RefCell<CompDevices>,
    reset: RefCell<Option<mpsc::Receiver<Result<ID3D11Device>>>>,
    liquid_contexts: Cell<usize>,
}

impl CompGraphics {
    fn new(shared_d2d: &ID2D1Factory) -> Result<Rc<Self>> {
        let dq = unsafe {
            // A DispatcherQueue may already be attached to the UI thread; try creating
            // Compositor directly if this fails.
            CreateDispatcherQueueController(DispatcherQueueOptions {
                dwSize: size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_NONE,
            })
            .ok()
        };
        let compositor = Compositor::new()?;
        let devices = CompDevices::new(&compositor, shared_d2d)?;
        Ok(Rc::new(Self {
            _dq: dq,
            compositor,
            d2d_factory: shared_d2d.clone(),
            devices: RefCell::new(devices),
            reset: RefCell::new(None),
            liquid_contexts: Cell::new(0),
        }))
    }

    fn release_liquid_context(&self) {
        let remaining = self.liquid_contexts.get() - 1;
        self.liquid_contexts.set(remaining);
        if remaining != 0 {
            return;
        }
        // D3D defers texture destruction and the shared device outlives the last lens.
        let devices = self.devices.borrow();
        let _ = devices.graphics_device.Trim();
        unsafe {
            devices._d2d_device.ClearResources(0);
            if let Ok(context) = devices._d3d.GetImmediateContext() {
                context.ClearState();
                context.Flush();
            }
            if let Ok(dxgi) = devices._d3d.cast::<IDXGIDevice3>() {
                dxgi.Trim();
            }
        }
    }

    fn create_drawing_surface(&self, w_px: i32, h_px: i32) -> Result<CompositionDrawingSurface> {
        self.devices.borrow().graphics_device.CreateDrawingSurface(
            windows::Foundation::Size {
                Width: w_px.max(1) as f32,
                Height: h_px.max(1) as f32,
            },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )
    }

    fn start_liquid_reset(&self) -> Result<()> {
        let mut reset = self.reset.borrow_mut();
        if reset.is_none() {
            let (tx, rx) = mpsc::sync_channel(1);
            std::thread::Builder::new().name("margin glass device reset".into())
                .spawn(move || { let _ = tx.send(CompDevices::create_d3d()); })
                .map_err(|_| E_FAIL)?;
            *reset = Some(rx);
        }
        Ok(())
    }

    fn poll_liquid_reset(&self) -> Result<bool> {
        let mut reset = self.reset.borrow_mut();
        let Some(rx) = reset.as_ref() else { return Ok(true); };
        let device = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => Err(E_FAIL.into()),
        };
        *reset = None;
        let fresh = CompDevices::with_device(&self.compositor, &self.d2d_factory, device?)?;
        *self.devices.borrow_mut() = fresh;
        Ok(true)
    }
    fn recreate_devices(&self) -> Result<()> {
        let fresh = CompDevices::new(&self.compositor, &self.d2d_factory)?;
        *self.devices.borrow_mut() = fresh;
        Ok(())
    }
}

thread_local! {
    static SHARED_COMP: RefCell<Option<Rc<CompGraphics>>> = const { RefCell::new(None) };
}

pub(crate) fn release_shared_graphics() {
    drop(SHARED_COMP.with(RefCell::take));
}

fn shared_comp_graphics(shared_d2d: &ID2D1Factory) -> Result<Rc<CompGraphics>> {
    SHARED_COMP.with(|slot| {
        if let Some(cg) = slot.borrow().as_ref() {
            return Ok(cg.clone());
        }
        let cg = CompGraphics::new(shared_d2d)?;
        *slot.borrow_mut() = Some(cg.clone());
        Ok(cg)
    })
}

pub(super) fn is_device_lost(err: &windows::core::Error) -> bool {
    let code = err.code();
    code == D2DERR_RECREATE_TARGET
        || code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_RESET
}

fn compute_comp_ex_style(mode: WindowMode) -> WINDOW_EX_STYLE {
    let base = match mode {
        WindowMode::Topmost => {
            (WS_EX_NOREDIRECTIONBITMAP.0
                | WS_EX_TOOLWINDOW.0
                | WS_EX_TOPMOST.0
                | WS_EX_NOACTIVATE.0)
                & !WS_EX_APPWINDOW.0
        }
        WindowMode::DesktopPinned => {
            (WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0)
                & !(WS_EX_APPWINDOW.0 | WS_EX_TOPMOST.0)
        }
    };
    WINDOW_EX_STYLE(base)
}

struct BackdropSlot {
    visual: SpriteVisual,
    geom: CompositionRoundedRectangleGeometry,
    _clip: CompositionGeometricClip,
    layout: Option<(RECT, LensShape)>,
    liquid: Option<(Lens, Scene)>,
}

impl BackdropSlot {
    fn new(compositor: &Compositor, brush: &CompositionBackdropBrush) -> Result<Self> {
        let visual = compositor.CreateSpriteVisual()?;
        visual.SetBrush(brush)?;
        visual.SetIsVisible(false)?;
        let geom = compositor.CreateRoundedRectangleGeometry()?;
        let clip = compositor.CreateGeometricClipWithGeometry(&geom)?;
        visual.SetClip(&clip)?;
        Ok(Self {
            visual,
            geom,
            _clip: clip,
            layout: None,
            liquid: None,
        })
    }
}

struct CompWindowInner {
    mode: WindowMode,
    gfx: Rc<Graphics>,
    comp: Rc<CompGraphics>,
    _target: DesktopWindowTarget,
    _root: ContainerVisual,
    backdrop_layer: ContainerVisual,
    backdrop_brush: CompositionBackdropBrush,
    backdrop_slots: Vec<BackdropSlot>,
    glass_context: Option<ID2D1DeviceContext>,
    content_device: usize,
    glass_preload: Option<Scene>,
    glass_epoch: u64,
    glass_retry_epoch: u64,
    glass_timer: bool,
    glass_retry: bool,
    glass_reset_pending: bool,
    glass_failed: bool,
    content: SpriteVisual,
    surface: CompositionDrawingSurface,
    width_px: i32,
    height_px: i32,
    logical_size: Size,
    physical_size: Option<(i32, i32)>,
    dpi: DpiScale,
    hits: HitMap,
    pointer: PointerTracker,
    tracking_mouse: bool,
    animations: AnimationClock,
    redraw_pending: bool,
    last_regions: Option<Vec<RegionPx>>,
    handler: Box<dyn WindowHandler>,
}

impl CompWindowInner {
    fn resize_surface_if_needed(&mut self, w_px: i32, h_px: i32) -> Result<bool> {
        let w = w_px.max(1);
        let h = h_px.max(1);
        if w == self.width_px && h == self.height_px {
            return Ok(false);
        }
        let interop: ICompositionDrawingSurfaceInterop = self.surface.cast()?;
        unsafe {
            interop.Resize(SIZE { cx: w, cy: h })?;
        }
        self.content.SetSize(Vector2 {
            X: w as f32,
            Y: h as f32,
        })?;
        self.width_px = w;
        self.height_px = h;
        Ok(true)
    }

    fn recreate_surface(&mut self) -> Result<()> {
        self.comp.recreate_devices()?;
        self.replace_content_surface()
    }

    fn replace_content_surface(&mut self) -> Result<()> {
        let fresh = self.comp.create_drawing_surface(self.width_px, self.height_px)?;
        let brush = self.comp.compositor.CreateSurfaceBrushWithSurface(&fresh)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        self.content.SetBrush(&brush)?;
        self.surface = fresh;
        self.content_device = self.comp.devices.borrow()._d3d.as_raw() as usize;
        Ok(())
    }

    fn render_surface_once(
        &mut self,
        hwnd: HWND,
        backdrop_shapes: &mut Vec<BackdropShape>,
        region_specs: &mut Vec<RegionSpec>,
        dirty_during_paint: &mut bool,
    ) -> Result<()> {
        let interop: ICompositionDrawingSurfaceInterop = self.surface.cast()?;
        let mut off = POINT::default();
        let dc: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut off)? };

        let scale = self.dpi;
        let logical_size = self.logical_size;
        let dpi_f = scale.dpi() as f32;
        let tx = scale.px_to_dip(off.x);
        let ty = scale.px_to_dip(off.y);
        let clip_rc = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: logical_size.width,
            bottom: logical_size.height,
        };

        let draw_res = unsafe {
            dc.SetDpi(dpi_f, dpi_f);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            dc.SetTransform(&Matrix3x2::translation(tx, ty));
            dc.PushAxisAlignedClip(&clip_rc, D2D1_ANTIALIAS_MODE_ALIASED);
            dc.Clear(Some(&TRANSPARENT));

            let base_rt: ID2D1RenderTarget = dc.cast()?;
            let mut painter = Painter::new(&base_rt, &self.gfx, scale);
            self.hits.clear();
            backdrop_shapes.clear();
            region_specs.clear();
            let mut ctx = WindowCtx {
                hwnd,
                dpi: scale,
                logical_size,
                animations: &mut self.animations,
                dirty: dirty_during_paint,
                composition_backdrop: true,
                backdrop_shapes: Some(backdrop_shapes),
                region_specs: Some(region_specs),
            };
            let r = super::tokens::with_composition_paint(|| {
                self.handler.paint(&mut painter, &mut self.hits, &mut ctx)
            });
            dc.PopAxisAlignedClip();
            dc.SetTransform(&Matrix3x2::identity());
            let flush = dc.Flush(None, None);
            r.and(flush)
        };

        let end_res = unsafe { interop.EndDraw() };
        end_res?;
        draw_res
    }

    fn update_backdrop_visuals(&mut self, hwnd: HWND, shapes: &[BackdropShape]) -> Result<()> {
        if shapes.is_empty() || !transparency_enabled() {
            for slot in &mut self.backdrop_slots {
                slot.layout = None;
            }
            self.stop_liquid(hwnd);
            self.backdrop_layer.SetIsVisible(false)?;
            return Ok(());
        }

        while self.backdrop_slots.len() < shapes.len() {
            let slot = BackdropSlot::new(&self.comp.compositor, &self.backdrop_brush)?;
            self.backdrop_layer.Children()?.InsertAtTop(&slot.visual)?;
            self.backdrop_slots.push(slot);
        }

        let f = self.dpi.factor();
        for (i, slot) in self.backdrop_slots.iter_mut().enumerate() {
            if let Some(s) = shapes.get(i) {
                let x = (s.pill.x * f).round();
                let y = (s.pill.y * f).round();
                let w = (s.pill.width * f).round().max(1.0);
                let h = (s.pill.height * f).round().max(1.0);
                slot.visual.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 })?;
                slot.visual.SetSize(Vector2 { X: w, Y: h })?;
                if s.flat_top {
                    let r = (s.radius * f).min(w * 0.5).min(h).max(0.0);
                    slot.geom.SetOffset(Vector2 { X: 0.0, Y: -r })?;
                    slot.geom.SetSize(Vector2 { X: w, Y: h + r })?;
                    slot.geom.SetCornerRadius(Vector2 { X: r, Y: r })?;
                } else {
                    let r = (s.radius * f).min(w * 0.5).min(h * 0.5).max(0.0);
                    slot.geom.SetOffset(Vector2 { X: 0.0, Y: 0.0 })?;
                    slot.geom.SetSize(Vector2 { X: w, Y: h })?;
                    slot.geom.SetCornerRadius(Vector2 { X: r, Y: r })?;
                }
                let radius = (s.radius * f).min(w * 0.5).min(if s.flat_top { h } else { h * 0.5 });
                slot.layout = Some((
                    RECT { left: x as i32, top: y as i32, right: (x + w) as i32, bottom: (y + h) as i32 },
                    LensShape {
                        width: w as u32, height: h as u32, radius: radius.round() as u32,
                        dpi: self.dpi.dpi(), flat_top: s.flat_top,
                    },
                ));
                slot.visual.SetIsVisible(true)?;
            } else {
                slot.layout = None;
                slot.visual.SetIsVisible(false)?;
            }
        }
        self.backdrop_layer.SetIsVisible(true)?;
        Ok(())
    }

    fn request_liquid(&mut self, hwnd: HWND) {
        if !self.glass_timer && self.handler.supports_liquid_glass()
            && (self.glass_failed || crate::config::liquid_glass_selected())
        {
            unsafe { let _ = PostMessageW(hwnd, WM_APP_LIQUID, WPARAM(0), LPARAM(0)); }
        }
    }

    fn discard_liquid(&mut self) {
        if let Ok(children) = self.backdrop_layer.Children() {
            for slot in &mut self.backdrop_slots {
                if let Some((lens, _)) = slot.liquid.take() {
                    let _ = lens.visual.SetIsVisible(false);
                    let _ = children.Remove(&lens.visual);
                }
            }
        } else {
            for slot in &mut self.backdrop_slots {
                slot.liquid = None;
            }
        }
        if let Some(context) = self.glass_context.take() {
            drop(context);
            self.comp.release_liquid_context();
        }
    }

    fn stop_liquid(&mut self, hwnd: HWND) {
        if self.glass_timer {
            unsafe { let _ = KillTimer(hwnd, LIQUID_TIMER); }
            self.glass_timer = false;
        }
        self.discard_liquid();
    }

    fn update_liquid(&mut self, hwnd: HWND, timer_tick: bool) -> Result<()> {
        let (active_session, epoch, retry_epoch) = liquid_capture::session_state();
        if self.glass_epoch != epoch {
            self.discard_liquid();
            self.glass_epoch = epoch;
            self.glass_preload = None;
            self.glass_reset_pending = false;
        }
        if self.glass_retry_epoch != retry_epoch {
            self.glass_retry_epoch = retry_epoch;
            self.glass_failed = false;
            self.glass_retry = false;
        }
        let selected = self.handler.supports_liquid_glass() && crate::config::liquid_glass_selected();
        if !selected {
            self.glass_preload = None;
            self.glass_failed = false;
            self.glass_retry = false;
        }
        if !active_session || !transparency_enabled() {
            self.glass_preload = None;
        }
        if !selected || !active_session || !transparency_enabled() || self.glass_failed
            || self.backdrop_slots.iter().all(|slot| slot.layout.is_none())
            || !unsafe { IsWindowVisible(hwnd) }.as_bool()
        {
            self.stop_liquid(hwnd);
            return Ok(());
        }
        if !self.glass_timer {
            self.glass_timer = unsafe { SetTimer(hwnd, LIQUID_TIMER, 34, None) } != 0;
        }
        // Window-position messages can arrive ahead of the posted foreground redraw.
        // Leave refraction work to the lower-priority timer so Frosted can appear first.
        if !timer_tick {
            return Ok(());
        }

        if self.glass_reset_pending {
            if !self.comp.poll_liquid_reset()? {
                return Ok(());
            }
            self.glass_reset_pending = false;
            self.replace_content_surface()?;
            self.schedule_redraw(hwnd);
        }
        let mut origin = POINT::default();
        if !unsafe { ClientToScreen(hwnd, &mut origin) }.as_bool() {
            return Ok(());
        }
        let comp = self.comp.clone();
        let current_device = comp.devices.borrow()._d3d.as_raw() as usize;
        if current_device != self.content_device {
            self.discard_liquid();
            self.replace_content_surface()?;
            self.schedule_redraw(hwnd);
        }
        let devices = comp.devices.borrow();
        if self.glass_context.is_none() {
            self.glass_context = Some(unsafe {
                devices._d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?
            });
            comp.liquid_contexts.set(comp.liquid_contexts.get() + 1);
        }
        let Some(dc) = self.glass_context.as_ref() else { return Ok(()); };
        let children = self.backdrop_layer.Children()?;

        for slot in &mut self.backdrop_slots {
            if slot.liquid.as_ref().is_some_and(|(lens, _)| {
                slot.layout.is_none_or(|(_, shape)| shape != lens.shape())
            }) {
                if let Some((lens, _)) = slot.liquid.take() {
                    lens.visual.SetIsVisible(false)?;
                    children.Remove(&lens.visual)?;
                }
            }
            let Some((bounds, shape)) = slot.layout else { continue; };
            if slot.liquid.is_none() {
                let clip = self.comp.compositor.CreateGeometricClipWithGeometry(&slot.geom)?;
                let lens = Lens::new(&self.comp.compositor, &devices.graphics_device, dc, &clip, shape)?;
                children.InsertAbove(&lens.visual, &slot.visual)?;
                slot.liquid = Some((lens, self.glass_preload.take().unwrap_or_default()));
            }
            let Some((lens, scene)) = &mut slot.liquid else { continue; };
            lens.place(bounds)?;
            let screen = RECT {
                left: bounds.left + origin.x, top: bounds.top + origin.y,
                right: bounds.right + origin.x, bottom: bounds.bottom + origin.y,
            };
            scene.refresh(hwnd, screen, &devices._d3d);
            let (ready, changed) = scene.poll(&devices._d3d, dc)?;
            if ready {
                if changed && !scene.draw(|layers| lens.compose(dc, layers, TRANSPARENT))? {
                    scene.retry_draw();
                    continue;
                }
                if lens.reveal(self.animations.animations_enabled())? && glass_diagnostics_enabled() {
                    let mut title = [0; 96];
                    let len = unsafe { GetWindowTextW(hwnd, &mut title) }.max(0) as usize;
                    let title = String::from_utf16_lossy(&title[..len]);
                    logger::info(format!("glass-lens visible hwnd={:p} title={title}", hwnd.0));
                }
                self.glass_retry = false;
            } else {
                lens.hide()?;
            }
        }
        Ok(())
    }

    fn tick_liquid(&mut self, hwnd: HWND, timer_tick: bool) {
        if let Err(error) = self.update_liquid(hwnd, timer_tick) {
            self.handle_liquid_error(hwnd, &error);
        }
    }

    fn handle_liquid_error(&mut self, hwnd: HWND, error: &windows::core::Error) {
        if is_device_lost(error) {
            crate::wallpaper::live::invalidate();
        }
        self.discard_liquid();
        if is_device_lost(error) && !self.glass_retry {
            self.glass_retry = true;
            self.glass_failed = self.comp.start_liquid_reset().is_err();
            self.glass_reset_pending = !self.glass_failed;
        } else {
            self.glass_failed = true;
            self.glass_reset_pending = false;
        }
        if self.glass_failed {
            logger::warn(format!("Liquid Glass using Frosted: {error}"));
            #[cfg(test)]
            if std::env::var_os("MARGIN_TEST_LIVE_LIQUID_GLASS").is_some() {
                eprintln!("liquid fixture rendering failed: {error}");
            }
            self.stop_liquid(hwnd);
        }
    }
    fn sync_regions(&mut self, hwnd: HWND, specs: &[RegionSpec]) {
        let click_through = self.hits.is_empty();
        unsafe {
            sync_click_through_style(hwnd, click_through);
        }
        let next = if specs.is_empty() {
            None
        } else {
            let list = compute_regions_px(specs, self.dpi);
            if list.is_empty() { None } else { Some(list) }
        };
        if next == self.last_regions {
            return;
        }
        unsafe {
            match next.as_deref() {
                Some(r) => apply_window_regions(hwnd, r),
                None => clear_window_region(hwnd),
            }
        }
        self.last_regions = next;
    }

    fn redraw(&mut self, hwnd: HWND, new_pos: Option<POINT>) -> Result<()> {
        self.redraw_pending = false;
        let (target_w, target_h) = if let Some((w_px, h_px)) = self.physical_size {
            self.logical_size = Size::new(self.dpi.px_to_dip(w_px), self.dpi.px_to_dip(h_px));
            (w_px.max(1), h_px.max(1))
        } else {
            (
                self.dpi.dip_to_px(self.logical_size.width),
                self.dpi.dip_to_px(self.logical_size.height),
            )
        };
        let resized = self.resize_surface_if_needed(target_w, target_h)?;

        let mut backdrop_shapes = Vec::new();
        let mut region_specs = Vec::new();
        let mut dirty_during_paint = false;

        for attempt in 0..2 {
            let res = self.render_surface_once(
                hwnd,
                &mut backdrop_shapes,
                &mut region_specs,
                &mut dirty_during_paint,
            );
            match res {
                Ok(()) => break,
                Err(e) if attempt == 0 && is_device_lost(&e) => {
                    self.recreate_surface()?;
                }
                Err(e) => return Err(e),
            }
        }

        self.update_backdrop_visuals(hwnd, &backdrop_shapes)?;
        self.sync_regions(hwnd, &region_specs);

        if new_pos.is_some() || resized {
            let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
            let (x, y) = match new_pos {
                Some(p) => (p.x, p.y),
                None => {
                    flags |= SWP_NOMOVE;
                    (0, 0)
                }
            };
            if !resized {
                flags |= SWP_NOSIZE;
            }
            unsafe {
                let _ = SetWindowPos(hwnd, HWND::default(), x, y, target_w, target_h, flags);
            }
        }

        self.animations.sync_timer(hwnd);
        trace_glass_frame(hwnd, &backdrop_shapes, self.logical_size);
        self.request_liquid(hwnd);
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
            composition_backdrop: true,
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

/// Handle to a live `Windows.UI.Composition` frosted-glass window.
/// Dropping `CompositionWindow` destroys the OS window if still alive.
pub struct CompositionWindow {
    hwnd: HWND,
}

impl CompositionWindow {
    pub(crate) fn create<H: WindowHandler + 'static>(
        gfx: Rc<Graphics>,
        cfg: WindowConfig,
        handler: H,
    ) -> Result<Self> {
        if !is_os_supported() {
            log_fallback_once("OS build < 18362 (pre-1903)");
            return Err(windows::core::Error::from(E_FAIL));
        }

        let comp = match shared_comp_graphics(&gfx.d2d) {
            Ok(c) => c,
            Err(e) => {
                log_fallback_once(format!("CompGraphics init failed: {e}"));
                return Err(e);
            }
        };

        unsafe {
            let hinst = GetModuleHandleW(None)?;
            REGISTER_COMP_CLASS_ONCE.call_once(|| {
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(comp_wnd_proc),
                    hInstance: hinst.into(),
                    lpszClassName: COMP_WINDOW_CLASS,
                    ..Default::default()
                };
                RegisterClassExW(&wc);
            });

            let dpi = DpiScale::from_dpi(cfg.dpi);
            let w_px = dpi.dip_to_px(cfg.logical_size.width);
            let h_px = dpi.dip_to_px(cfg.logical_size.height);

            let title_w: Vec<u16> = std::ffi::OsStr::new(&cfg.title)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let ex_style = compute_comp_ex_style(cfg.mode);

            let hwnd = CreateWindowExW(
                ex_style,
                COMP_WINDOW_CLASS,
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
            )?;

            if cfg.mode == WindowMode::DesktopPinned {
                if let Some(host) = widgets::find_desktop_shell_host() {
                    widgets::bind_owner_on_main_thread(hwnd, host.hwnd);
                }
            }

            let enable_backdrop: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                &enable_backdrop as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            );

            let setup = (|| -> Result<Box<CompWindowInner>> {
                let content_device = comp.devices.borrow()._d3d.as_raw() as usize;
                let interop: ICompositorDesktopInterop = comp.compositor.cast()?;
                let target: DesktopWindowTarget = interop.CreateDesktopWindowTarget(hwnd, true)?;
                let root = comp.compositor.CreateContainerVisual()?;
                target.SetRoot(&root)?;

                let backdrop_layer = comp.compositor.CreateContainerVisual()?;
                backdrop_layer.SetIsVisible(false)?;
                let backdrop_brush = comp.compositor.CreateHostBackdropBrush()?;

                let surface = comp.create_drawing_surface(w_px, h_px)?;
                let content = comp.compositor.CreateSpriteVisual()?;
                let content_brush = comp.compositor.CreateSurfaceBrushWithSurface(&surface)?;
                content_brush.SetStretch(CompositionStretch::None)?;
                content_brush.SetHorizontalAlignmentRatio(0.0)?;
                content_brush.SetVerticalAlignmentRatio(0.0)?;
                content.SetBrush(&content_brush)?;
                content.SetSize(Vector2 {
                    X: w_px as f32,
                    Y: h_px as f32,
                })?;

                let kids = root.Children()?;
                kids.InsertAtTop(&backdrop_layer)?;
                kids.InsertAtTop(&content)?;

                Ok(Box::new(CompWindowInner {
                    mode: cfg.mode,
                    gfx,
                    comp,
                    _target: target,
                    _root: root,
                    backdrop_layer,
                    backdrop_brush,
                    backdrop_slots: Vec::new(),
                    glass_context: None,
                    content_device,
                    glass_preload: None,
                    glass_epoch: 0,
                    glass_retry_epoch: 0,
                    glass_timer: false,
                    glass_retry: false,
                    glass_reset_pending: false,
                    glass_failed: false,
                    content,
                    surface,
                    width_px: w_px,
                    height_px: h_px,
                    logical_size: cfg.logical_size,
                    physical_size: None,
                    dpi,
                    hits: HitMap::default(),
                    pointer: PointerTracker::default(),
                    tracking_mouse: false,
                    animations: AnimationClock::new(system_animations_enabled()),
                    redraw_pending: false,
                    last_regions: None,
                    handler: Box::new(handler),
                }))
            })();

            let inner = match setup {
                Ok(b) => b,
                Err(e) => {
                    let _ = DestroyWindow(hwnd);
                    log_fallback_once(format!("Composition visual setup failed: {e}"));
                    return Err(e);
                }
            };

            let inner_ptr = Box::into_raw(inner);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, inner_ptr as isize);

            if let Err(e) = (*inner_ptr).redraw(hwnd, Some(cfg.position_px)) {
                let _ = DestroyWindow(hwnd);
                log_fallback_once(format!("initial Composition redraw failed: {e}"));
                return Err(e);
            }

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

    #[cfg(test)]
    pub(crate) fn liquid_glass_visible(&self) -> bool {
        unsafe { comp_inner_mut(self.hwnd) }.is_some_and(|state| {
            state.backdrop_slots.iter().any(|slot| {
                slot.liquid.as_ref().is_some_and(|(lens, _)| lens.visual.IsVisible() == Ok(true))
            })
        })
    }

    pub fn request_redraw(&self) {
        unsafe {
            if let Some(inner) = comp_inner_mut(self.hwnd) {
                inner.schedule_redraw(self.hwnd);
            }
        }
    }

    pub fn set_bounds_px(&self, rect: RECT, dpi: u32) {
        let w_px = (rect.right - rect.left).max(1);
        let h_px = (rect.bottom - rect.top).max(1);
        let scale = DpiScale::from_dpi(dpi);
        unsafe {
            if let Some(inner) = comp_inner_mut(self.hwnd) {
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

    #[allow(dead_code)]
    pub fn set_bounds_dip(&self, pos_px: POINT, size_dip: Size, dpi: u32) {
        let scale = DpiScale::from_dpi(dpi);
        unsafe {
            if let Some(inner) = comp_inner_mut(self.hwnd) {
                inner.dpi = scale;
                inner.physical_size = None;
                inner.logical_size = size_dip;
                let _ = inner.redraw(self.hwnd, Some(pos_px));
            }
        }
    }

    #[allow(dead_code)]
    pub fn sync_bounds_dip(&self, pos_px: POINT, size_dip: Size, dpi: u32, force_redraw: bool) {
        let scale = DpiScale::from_dpi(dpi);
        unsafe {
            if let Some(inner) = comp_inner_mut(self.hwnd) {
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

    pub fn start_transition(&self, id: u32, duration: Duration, now: Instant) {
        unsafe {
            if let Some(inner) = comp_inner_mut(self.hwnd) {
                inner.animations.start_transition(id, duration, now);
                inner.animations.sync_timer(self.hwnd);
                inner.schedule_redraw(self.hwnd);
            }
        }
    }

    pub fn stop_transition(&self, id: u32) {
        unsafe {
            if let Some(inner) = comp_inner_mut(self.hwnd) {
                inner.animations.stop_transition(id);
                inner.animations.sync_timer(self.hwnd);
            }
        }
    }

    pub fn set_loop(&self, id: u32, active: bool, now: Instant) {
        unsafe {
            if let Some(inner) = comp_inner_mut(self.hwnd) {
                inner.animations.set_loop(id, active, now);
                inner.animations.sync_timer(self.hwnd);
            }
        }
    }

    pub fn is_animations_enabled(&self) -> bool {
        unsafe {
            comp_inner_mut(self.hwnd)
                .map(|inner| inner.animations.animations_enabled())
                .unwrap_or(false)
        }
    }

    pub fn eased_progress(&self, id: u32, now: Instant) -> f32 {
        unsafe {
            comp_inner_mut(self.hwnd)
                .map(|inner| inner.animations.eased_progress(id, now))
                .unwrap_or(1.0)
        }
    }

    pub fn progress(&self, id: u32, now: Instant) -> f32 {
        unsafe {
            comp_inner_mut(self.hwnd)
                .map(|inner| inner.animations.progress(id, now))
                .unwrap_or(1.0)
        }
    }

    pub fn cancel_hover(&self) {
        unsafe {
            if let Some(inner) = comp_inner_mut(self.hwnd) {
                inner.tracking_mouse = false;
                let mut events = Vec::with_capacity(1);
                inner.pointer.on_leave(&mut events);
                inner.pointer.on_cancel();
                inner.dispatch_pointer_events(self.hwnd, &events);
            }
        }
    }

    #[allow(dead_code)]
    pub fn set_visible(&self, visible: bool) {
        unsafe {
            if visible {
                if let Some(inner) = comp_inner_mut(self.hwnd) {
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

impl Drop for CompositionWindow {
    fn drop(&mut self) {
        unsafe {
            if !self.hwnd.0.is_null() && IsWindow(self.hwnd).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// Begin preparing the source when an edge is touched. The capture session itself
/// starts only when the visible pane polls its first frame.
pub(crate) fn prepare_liquid_at_edge(hwnd: HWND, bounds: Option<RECT>) {
    unsafe {
        if IsWindowVisible(hwnd).as_bool() {
            return;
        }
        let Some(inner) = comp_inner_checked(hwnd) else { return; };
        if let Some(bounds) = bounds.filter(|_| {
            inner.handler.supports_liquid_glass() && crate::config::liquid_glass_selected()
                && transparency_enabled() && liquid_capture::session_state().0
        }) {
            if inner.glass_preload.is_none() {
                let mut scene = Scene::default();
                scene.refresh(hwnd, bounds, &inner.comp.devices.borrow()._d3d);
                inner.glass_preload = Some(scene);
            }
        } else {
            inner.glass_preload = None;
        }
    }
}

/// Call on the window's UI thread. Preload also receives layered HWNDs from Island and Dock.
unsafe fn comp_inner_checked<'a>(hwnd: HWND) -> Option<&'a mut CompWindowInner> {
    if hwnd.0.is_null() || !IsWindow(hwnd).as_bool() {
        return None;
    }
    let mut class = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut class) as usize;
    if class[..len] != *COMP_WINDOW_CLASS.as_wide() {
        return None;
    }
    comp_inner_mut(hwnd)
}

/// The caller must know the backend and own access on the UI thread. The window
/// procedure and `CompositionWindow` methods already know the class.
unsafe fn comp_inner_mut<'a>(hwnd: HWND) -> Option<&'a mut CompWindowInner> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CompWindowInner;
    if ptr.is_null() {
        None
    } else {
        Some(&mut *ptr)
    }
}

unsafe extern "system" fn comp_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => {
            if let Some(code) = widgets::notes_mouse_activate_override(false) {
                return LRESULT(code as isize);
            }
        }
        WM_WINDOWPOSCHANGING => {
            if lparam.0 != 0 {
                if let Some(inner) = comp_inner_mut(hwnd) {
                    let wp = &mut *(lparam.0 as *mut WINDOWPOS);
                    let (flags, after) = clamp_windowpos_for_mode(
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
            if let Some(inner) = comp_inner_mut(hwnd) {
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
                if let Some(inner) = comp_inner_mut(hwnd) {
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
            if let Some(inner) = comp_inner_mut(hwnd) {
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
            if let Some(inner) = comp_inner_mut(hwnd) {
                inner.tracking_mouse = false;
                let mut events = Vec::with_capacity(1);
                inner.pointer.on_leave(&mut events);
                inner.dispatch_pointer_events(hwnd, &events);
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            if let Some(inner) = comp_inner_mut(hwnd) {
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
            if let Some(inner) = comp_inner_mut(hwnd) {
                let pt_px = lparam_point(lparam);
                let hit = inner.hits.hit_test_px(pt_px, inner.dpi).map(|r| r.id);
                let pos = Point::new(inner.dpi.px_to_dip(pt_px.x), inner.dpi.px_to_dip(pt_px.y));
                let mut events = Vec::with_capacity(2);
                inner.pointer.on_up(hit, pos, &mut events);
                inner.dispatch_pointer_events(hwnd, &events);
            }
            let _ = ReleaseCapture();
            return LRESULT(0);
        }
        WM_RBUTTONUP => {
            if let Some(inner) = comp_inner_mut(hwnd) {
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
                        composition_backdrop: true,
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
            if let Some(inner) = comp_inner_mut(hwnd) {
                if let Some(hit) = inner
                    .hits
                    .hit_test_px(lparam_point(lparam), inner.dpi)
                    .map(|r| r.id)
                {
                    let mut dirty = false;
                    let mut ctx = WindowCtx {
                        hwnd,
                        dpi: inner.dpi,
                        logical_size: inner.logical_size,
                        animations: &mut inner.animations,
                        dirty: &mut dirty,
                        composition_backdrop: true,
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
            if let Some(inner) = comp_inner_mut(hwnd) {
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
                        composition_backdrop: true,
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
            if let Some(inner) = comp_inner_mut(hwnd) {
                inner.pointer.on_cancel();
                let mut dirty = false;
                let mut ctx = WindowCtx {
                    hwnd,
                    dpi: inner.dpi,
                    logical_size: inner.logical_size,
                    animations: &mut inner.animations,
                    dirty: &mut dirty,
                    composition_backdrop: true,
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
            if let Some(inner) = comp_inner_mut(hwnd) {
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
                        composition_backdrop: true,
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
            if let Some(inner) = comp_inner_mut(hwnd) {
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
                        composition_backdrop: true,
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
            if let Some(inner) = comp_inner_mut(hwnd) {
                let mut dirty = false;
                let mut ctx = WindowCtx {
                    hwnd,
                    dpi: inner.dpi,
                    logical_size: inner.logical_size,
                    animations: &mut inner.animations,
                    dirty: &mut dirty,
                    composition_backdrop: true,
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
                if let Some(inner) = comp_inner_mut(hwnd) {
                    let mut dirty = false;
                    let mut ctx = WindowCtx {
                        hwnd,
                        dpi: inner.dpi,
                        logical_size: inner.logical_size,
                        animations: &mut inner.animations,
                        dirty: &mut dirty,
                        composition_backdrop: true,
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
        WM_WINDOWPOSCHANGED => {
            if let Some(inner) = comp_inner_mut(hwnd) {
                if inner.glass_timer || (inner.handler.supports_liquid_glass()
                    && crate::config::liquid_glass_selected())
                {
                    let _ = PostMessageW(hwnd, WM_APP_LIQUID, WPARAM(0), LPARAM(0));
                }
            }
        }
        WM_APP_LIQUID => {
            if let Some(inner) = comp_inner_mut(hwnd) {
                inner.tick_liquid(hwnd, false);
            }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == LIQUID_TIMER => {
            if let Some(inner) = comp_inner_mut(hwnd) {
                inner.tick_liquid(hwnd, true);
            }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == ANIM_TIMER_ID => {
            if let Some(inner) = comp_inner_mut(hwnd) {
                let now = Instant::now();
                let still_running = inner.animations.tick(now);
                let mut dirty = true;
                let mut ctx = WindowCtx {
                    hwnd,
                    dpi: inner.dpi,
                    logical_size: inner.logical_size,
                    animations: &mut inner.animations,
                    dirty: &mut dirty,
                    composition_backdrop: true,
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
            if let Some(inner) = comp_inner_mut(hwnd) {
                let mut dirty = false;
                let mut ctx = WindowCtx {
                    hwnd,
                    dpi: inner.dpi,
                    logical_size: inner.logical_size,
                    animations: &mut inner.animations,
                    dirty: &mut dirty,
                    composition_backdrop: true,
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
            if let Some(inner) = comp_inner_mut(hwnd) {
                let _ = inner.redraw(hwnd, None);
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            trace_glass_reveal(hwnd, "", false);
            let _ = KillTimer(hwnd, LIQUID_TIMER);
            let _ = KillTimer(hwnd, ANIM_TIMER_ID);
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut CompWindowInner;
            if !ptr.is_null() {
                let mut boxed = Box::from_raw(ptr);
                boxed.glass_preload = None;
                boxed.discard_liquid();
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
    use crate::ui::Rect;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    #[test]
    fn liquid_preload_ignores_hidden_layered_and_null_windows() {
        use crate::ui::window::LayeredWindow;

        struct Fixture;
        impl WindowHandler for Fixture {
            fn paint(&mut self, _: &mut Painter<'_>, _: &mut HitMap, _: &mut WindowCtx<'_>) -> Result<()> {
                Ok(())
            }
        }

        let layered = LayeredWindow::create(
            Graphics::new().expect("graphics"),
            WindowConfig {
                title: "Layered preload fixture".into(),
                position_px: POINT { x: 0, y: 0 },
                logical_size: Size::new(64.0, 48.0),
                dpi: 96,
                mode: WindowMode::Topmost,
                visible: false,
            },
            Fixture,
        ).expect("layered window");
        let hwnd = layered.hwnd();
        let mut original = RECT::default();
        let userdata = unsafe {
            assert!(!IsWindowVisible(hwnd).as_bool());
            GetWindowRect(hwnd, &mut original).expect("initial window bounds");
            GetWindowLongPtrW(hwnd, GWLP_USERDATA)
        };
        assert_ne!(userdata, 0);

        for bounds in [None, Some(original)] {
            prepare_liquid_at_edge(HWND::default(), bounds);
            prepare_liquid_at_edge(hwnd, bounds);
            unsafe {
                assert!(IsWindow(hwnd).as_bool());
                assert!(!IsWindowVisible(hwnd).as_bool());
                assert_eq!(GetWindowLongPtrW(hwnd, GWLP_USERDATA), userdata);
                let mut actual = RECT::default();
                GetWindowRect(hwnd, &mut actual).expect("window bounds after preload");
                assert_eq!(actual, original);
            }
        }
    }

    #[test]
    fn hidden_composition_window_preloads_liquid_and_clears_on_none() {
        struct Fixture;
        impl WindowHandler for Fixture {
            fn supports_liquid_glass(&self) -> bool { true }

            fn paint(&mut self, _: &mut Painter<'_>, _: &mut HitMap, _: &mut WindowCtx<'_>) -> Result<()> {
                Ok(())
            }
        }

        crate::config::TEST_LIQUID_GLASS.set(true);
        crate::ui::tokens::with_test_transparency(true, || {
            assert!(liquid_capture::session_state().0);
            let window = CompositionWindow::create(
                Graphics::new().expect("graphics"),
                WindowConfig {
                    title: "Hidden Composition preload fixture".into(),
                    position_px: POINT { x: 0, y: 0 },
                    logical_size: Size::new(64.0, 48.0),
                    dpi: 96,
                    mode: WindowMode::Topmost,
                    visible: false,
                },
                Fixture,
            ).expect("composition window");
            let hwnd = window.hwnd();
            let mut bounds = RECT::default();
            unsafe {
                assert!(!IsWindowVisible(hwnd).as_bool());
                GetWindowRect(hwnd, &mut bounds).expect("composition window bounds");
                assert!(comp_inner_mut(hwnd).unwrap().glass_preload.is_none());
            }
            prepare_liquid_at_edge(hwnd, Some(bounds));
            assert!(unsafe { comp_inner_mut(hwnd).unwrap().glass_preload.is_some() });
            prepare_liquid_at_edge(hwnd, None);
            assert!(unsafe { comp_inner_mut(hwnd).unwrap().glass_preload.is_none() });
            assert!(!unsafe { IsWindowVisible(hwnd).as_bool() });
        });
        crate::config::TEST_LIQUID_GLASS.set(false);
    }

    #[test]
    fn live_liquid_glass_samples_real_windows_on_both_displays() {
        if std::env::var_os("MARGIN_TEST_LIVE_LIQUID_GLASS").is_none() {
            return;
        }
        use windows::Win32::Foundation::{COLORREF, HINSTANCE};
        use windows::Win32::Graphics::Gdi::{BeginPaint, CreateSolidBrush, EndPaint, FillRect, InvalidateRect, PAINTSTRUCT};
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetClientRect, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
            SW_SHOWNOACTIVATE, WM_PAINT,
        };

        static PHASE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

        unsafe extern "system" fn pattern(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if msg != WM_PAINT {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            let mut bounds = RECT::default();
            let _ = GetClientRect(hwnd, &mut bounds);
            let dark = CreateSolidBrush(COLORREF(0x201818));
            let light = CreateSolidBrush(COLORREF(0xc0b0ce));
            let phase = PHASE.load(std::sync::atomic::Ordering::Relaxed);
            for x in (0..bounds.right).step_by(12) {
                let stripe = RECT { left: x, top: 0, right: x + 12, bottom: bounds.bottom };
                FillRect(dc, &stripe, if (x + phase) % 48 < 24 { dark } else { light });
            }
            let _ = DeleteObject(dark);
            let _ = DeleteObject(light);
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }

        struct Underlay(HWND);
        impl Drop for Underlay {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        struct Fixture;
        impl WindowHandler for Fixture {
            fn supports_liquid_glass(&self) -> bool { true }

            fn paint(&mut self, _: &mut Painter<'_>, _: &mut HitMap, ctx: &mut WindowCtx<'_>) -> Result<()> {
                let size = ctx.logical_size;
                ctx.set_backdrop_shape(Rect::new(0.0, 0.0, size.width, size.height), 14.0);
                Ok(())
            }
        }

        let frosted = std::env::var_os("MARGIN_TEST_LIVE_LIQUID_FROSTED").is_some();
        let motion = std::env::var_os("MARGIN_TEST_LIVE_LIQUID_MOTION").is_some();
        crate::config::TEST_LIQUID_GLASS.with(|value| value.set(!frosted));
        let gfx = Graphics::new().unwrap();
        let module = unsafe { GetModuleHandleW(None).unwrap() };
        let class = w!("MarginGlassTestPattern");
        let definition = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            hInstance: HINSTANCE(module.0),
            lpfnWndProc: Some(pattern),
            lpszClassName: class,
            ..Default::default()
        };
        assert_ne!(unsafe { RegisterClassExW(&definition) }, 0);
        let monitors = crate::monitor::enumerate_monitors();
        assert!(monitors.len() >= 2);
        let mut fixtures = Vec::new();
        for monitor in monitors.iter().take(2) {
            let origin = POINT {
                x: monitor.bounds.left + 80,
                y: monitor.bounds.top + (monitor.bounds.bottom - monitor.bounds.top) / 2,
            };
            let source = Underlay(unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST, class, w!("Margin glass test"), WS_POPUP,
                    origin.x, origin.y, 600, 210, None, None, module, None,
                ).unwrap()
            });
            unsafe { let _ = ShowWindow(source.0, SW_SHOWNOACTIVATE); }
            let lens = CompositionWindow::create(gfx.clone(), WindowConfig {
                title: "Margin liquid test".into(),
                position_px: POINT { x: origin.x + 30, y: origin.y + 40 },
                dpi: monitor.dpi,
                logical_size: Size::new(300.0, 54.0),
                mode: WindowMode::Topmost,
                visible: false,
            }, Fixture).unwrap();
            let hwnd = lens.hwnd();
            let mut bounds = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut bounds).unwrap(); }
            crate::ui::tokens::with_test_transparency(true, || {
                prepare_liquid_at_edge(hwnd, Some(bounds));
                assert_eq!(unsafe { comp_inner_mut(hwnd).unwrap().glass_preload.is_some() }, !frosted);
                prepare_liquid_at_edge(hwnd, None);
                assert!(unsafe { comp_inner_mut(hwnd).unwrap().glass_preload.is_none() });
            });
            lens.set_visible(true);
            fixtures.push((source, lens));
        }

        let pump = |for_at_least: Duration| {
            let until = Instant::now() + for_at_least;
            let mut next_frame = Instant::now();
            while Instant::now() < until {
                if motion && Instant::now() >= next_frame {
                    next_frame = Instant::now() + Duration::from_millis(34);
                    PHASE.fetch_add(12, std::sync::atomic::Ordering::Relaxed);
                    for (source, _) in &fixtures {
                        unsafe { let _ = InvalidateRect(source.0, None, false); }
                    }
                }
                let mut msg = MSG::default();
                unsafe {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        let wait = std::env::var("MARGIN_TEST_LIVE_LIQUID_SECONDS").ok()
            .and_then(|value| value.parse().ok()).unwrap_or(2);
        crate::ui::tokens::with_test_transparency(true, || {
            pump(Duration::from_secs(wait));
            if frosted {
                for (_, lens) in &fixtures {
                    let state = unsafe { comp_inner_mut(lens.hwnd()).unwrap() };
                    assert!(state.backdrop_slots.iter().all(|slot| slot.liquid.is_none()));
                }
                return;
            }
            for (_, lens) in &fixtures {
                let state = unsafe { comp_inner_mut(lens.hwnd()).unwrap() };
                assert!(state.backdrop_slots.iter().any(|slot| {
                    slot.liquid.as_ref().is_some_and(|(lens, _)| lens.visual.IsVisible().unwrap())
                }), "no live refracted texture for {:?}: timer={}, failed={}, slots={:?}",
                    lens.hwnd(), state.glass_timer, state.glass_failed,
                    state.backdrop_slots.iter().map(|slot| {
                        (slot.layout, slot.liquid.as_ref().map(|(_, scene)| scene.diagnostic()))
                    }).collect::<Vec<_>>()
                );
            }

            crate::ui::tokens::with_test_transparency(false, || {
                for (_, window) in &fixtures {
                    window.request_redraw();
                }
                pump(Duration::from_millis(150));
                for (_, window) in &fixtures {
                    let state = unsafe { comp_inner_mut(window.hwnd()).unwrap() };
                    assert!(!state.glass_timer);
                    assert!(state.glass_context.is_none());
                    assert!(!state.backdrop_layer.IsVisible().unwrap());
                    assert!(state.backdrop_slots.iter().all(|slot| slot.liquid.is_none()));
                }
            });
            for (_, window) in &fixtures {
                window.request_redraw();
            }
            pump(Duration::from_secs(2));

            if std::env::var_os("MARGIN_TEST_LIVE_LIQUID_SECONDS").is_none() {
                let hwnd = fixtures[0].1.hwnd();
                let recoverable = windows::core::Error::from(DXGI_ERROR_DEVICE_REMOVED);
                let state = unsafe { comp_inner_mut(hwnd).unwrap() };
                state.handle_liquid_error(hwnd, &recoverable);
                assert!(state.glass_reset_pending);
                assert!(state.backdrop_slots.iter().all(|slot| slot.liquid.is_none()));

                pump(Duration::from_secs(3));
                for (_, lens) in &fixtures {
                    let state = unsafe { comp_inner_mut(lens.hwnd()).unwrap() };
                    assert!(!state.glass_reset_pending && !state.glass_failed);
                    assert!(state.backdrop_slots.iter().any(|slot| {
                        slot.liquid.as_ref().is_some_and(|(lens, _)| lens.visual.IsVisible().unwrap())
                    }));
                }

                let state = unsafe { comp_inner_mut(hwnd).unwrap() };
                let (tx, rx) = mpsc::sync_channel(1);
                tx.send(Err(E_FAIL.into())).unwrap();
                *state.comp.reset.borrow_mut() = Some(rx);
                state.handle_liquid_error(hwnd, &windows::core::Error::from(DXGI_ERROR_DEVICE_RESET));
                state.tick_liquid(hwnd, true);
                assert!(state.glass_failed);
                assert!(state.backdrop_layer.IsVisible().unwrap());
                assert!(state.backdrop_slots.iter().all(|slot| slot.liquid.is_none()));
            }
            liquid_capture::session_changed(7);
            pump(Duration::from_millis(100));
            for (_, lens) in &fixtures {
                let state = unsafe { comp_inner_mut(lens.hwnd()).unwrap() };
                assert!(!state.glass_timer);
                assert!(state.glass_context.is_none());
                assert!(state.backdrop_slots.iter().all(|slot| slot.liquid.is_none()));
            }
            liquid_capture::session_changed(8);
            pump(Duration::from_secs(2));
            for (_, lens) in &fixtures {
                lens.set_visible(false);
            }
            pump(Duration::from_millis(100));
            for (_, lens) in &fixtures {
                let state = unsafe { comp_inner_mut(lens.hwnd()).unwrap() };
                assert!(!state.glass_timer);
                assert!(state.backdrop_slots.iter().all(|slot| slot.liquid.is_none()));
            }
        });
        crate::config::TEST_LIQUID_GLASS.with(|value| value.set(false));
    }

    #[test]
    fn liquid_lens_draws_from_a_gpu_bitmap_at_two_dpis() {
        use windows::Win32::Graphics::Direct2D::D2D1_BITMAP_OPTIONS_NONE;

        let gfx = Graphics::new().expect("Graphics");
        let comp = CompGraphics::new(&gfx.d2d).expect("Composition graphics");
        let devices = comp.devices.borrow();
        let dc = unsafe {
            devices._d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap()
        };
        for dpi in [96, 120] {
            let shape = LensShape {
                width: dpi * 2, height: dpi, radius: dpi / 7, dpi, flat_top: false,
            };
            let pattern: Vec<_> = (0..shape.height).flat_map(|y| {
                (0..shape.width).flat_map(move |x| {
                    let shade = if (x + y) / 10 % 2 == 0 { 200 } else { 20 };
                    [shade, shade, shade, 255]
                })
            }).collect();
            let image = crate::ui::liquid_glass::bitmap(
                &dc, shape.width, shape.height, D2D1_BITMAP_OPTIONS_NONE, Some(&pattern),
            ).unwrap();
            let geometry = comp.compositor.CreateRoundedRectangleGeometry().unwrap();
            let clip = comp.compositor.CreateGeometricClipWithGeometry(&geometry).unwrap();
            let mut lens = Lens::new(&comp.compositor, &devices.graphics_device, &dc, &clip, shape).unwrap();
            lens.compose(&dc, &[crate::ui::liquid_glass::Layer {
                bitmap: &image,
                destination: D2D_RECT_F {
                    left: 0.0, top: 0.0, right: shape.width as f32, bottom: shape.height as f32,
                },
            }], TRANSPARENT).expect("GPU refraction pass");
            lens.reveal(false).unwrap();
            assert_eq!(lens.visual.Opacity().unwrap(), 1.0);
            lens.hide().unwrap();
            assert!(!lens.visual.IsVisible().unwrap());
        }
    }
    #[test]
    fn region_geometry_collapsed_hover_and_panel_across_dpis() {
        // Collapsed 190x28 pill centered in 480x200 at y=5, radius 10, with 5px top bridge.
        let collapsed = RegionSpec {
            pill: Rect::new(145.0, 5.0, 190.0, 28.0),
            radius: 10.0,
            bridge: Some(Rect::new(145.0, 0.0, 190.0, 6.0)),
        };
        // Hover 360x160 card centered in 480x200 at y=5, radius 22, with flat-span top bridge.
        let hover = RegionSpec {
            pill: Rect::new(60.0, 5.0, 360.0, 160.0),
            radius: 22.0,
            bridge: Some(Rect::new(82.0, 0.0, 316.0, 6.0)),
        };
        // Island Panel 540x260 at (0, 0), radius 14, no top bridge.
        let panel = RegionSpec {
            pill: Rect::new(0.0, 0.0, 540.0, 260.0),
            radius: 14.0,
            bridge: None,
        };

        for (dpi, scale_f) in [(96u32, 1.0f32), (120, 1.25), (144, 1.5)] {
            let s = DpiScale::from_dpi(dpi);

            let c = compute_region_px(collapsed, s);
            assert_eq!(c.pill.left, ((145.0 * scale_f).floor() as i32 - 1).max(0));
            assert_eq!(c.pill.top, ((5.0 * scale_f).floor() as i32 - 1).max(0));
            assert_eq!(c.pill.right, (335.0 * scale_f).ceil() as i32 + 1);
            assert_eq!(c.pill.bottom, (33.0 * scale_f).ceil() as i32 + 1);
            assert_eq!(c.ellipse_diam, (10.0 * scale_f).round() as i32 * 2);
            let cb = c.bridge.expect("collapsed bridge");
            assert_eq!(cb.top, 0);
            assert!(cb.bottom >= (5.0 * scale_f).ceil() as i32);

            let h = compute_region_px(hover, s);
            assert_eq!(h.pill.left, ((60.0 * scale_f).floor() as i32 - 1).max(0));
            assert_eq!(h.pill.right, (420.0 * scale_f).ceil() as i32 + 1);
            assert_eq!(h.pill.bottom, (165.0 * scale_f).ceil() as i32 + 1);
            assert_eq!(h.ellipse_diam, (22.0 * scale_f).round() as i32 * 2);
            let hb = h.bridge.expect("hover bridge");
            assert_eq!(hb.top, 0);
            assert!(hb.left > h.pill.left && hb.right < h.pill.right);

            let p = compute_region_px(panel, s);
            assert_eq!(p.pill.left, 0, "left clamped at 0 despite -1 AA margin");
            assert_eq!(p.pill.top, 0, "top clamped at 0 despite -1 AA margin");
            assert_eq!(p.pill.right, (540.0 * scale_f).ceil() as i32 + 1);
            assert_eq!(p.pill.bottom, (260.0 * scale_f).ceil() as i32 + 1);
            assert_eq!(p.ellipse_diam, (14.0 * scale_f).round() as i32 * 2);
            assert!(p.bridge.is_none());
        }
    }

    #[test]
    fn multi_rect_topbar_region_geometry_across_dpis() {
        let pills = [
            RegionSpec { pill: Rect::new(5.0, 5.0, 28.0, 28.0), radius: 10.0, bridge: None },
            RegionSpec { pill: Rect::new(39.0, 5.0, 46.0, 28.0), radius: 10.0, bridge: None },
            RegionSpec { pill: Rect::new(1820.0, 5.0, 95.0, 28.0), radius: 10.0, bridge: None },
        ];
        for (dpi, scale_f) in [(96u32, 1.0f32), (120, 1.25), (144, 1.5)] {
            let s = DpiScale::from_dpi(dpi);
            let regs = compute_regions_px(&pills, s);
            assert_eq!(regs.len(), 3);
            assert!(regs[0].pill.right < regs[1].pill.left, "gap between pill 0 and pill 1 stays click-through at dpi={dpi}");
            assert!(regs[1].pill.right < regs[2].pill.left, "center gap stays click-through at dpi={dpi}");
            for r in &regs {
                assert_eq!(r.ellipse_diam, (10.0 * scale_f).round() as i32 * 2);
                assert!(r.bridge.is_none());
            }
        }
    }

    #[test]
    fn comp_ex_style_uses_noredirectionbitmap_without_layered() {
        let ex = compute_comp_ex_style(WindowMode::Topmost);
        assert_ne!(ex.0 & WS_EX_NOREDIRECTIONBITMAP.0, 0);
        assert_ne!(ex.0 & WS_EX_TOPMOST.0, 0);
        assert_ne!(ex.0 & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(ex.0 & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(ex.0 & WS_EX_APPWINDOW.0, 0);
    }

    #[test]
    fn painter_renders_icons_glows_images_and_text_on_composition_drawing_surface_across_dpis() {
        if !is_os_supported() {
            return;
        }
        let gfx = Graphics::new().expect("Graphics");
        let comp = CompGraphics::new(&gfx.d2d).expect("CompGraphics");
        let icon_img = crate::ui::surface::ImageData::from_rgba(
            16,
            16,
            &[0xEF, 0x44, 0x44, 0xFF].repeat(16 * 16),
        )
        .expect("img");
        let theme = crate::ui::tokens::Theme::from_config(&crate::config::MarginConfig::default());
        let cfg = crate::config::MarginConfig::default();

        for dpi in [96u32, 120, 144] {
            let scale = DpiScale::from_dpi(dpi);
            let dpi_f = scale.dpi() as f32;

            // 1) Bar-sized surface (1920x38): verify DPI, atlas offset transform, clip rect,
            //    and every factory-backed Painter primitive (icons, radial glow, rounded image,
            //    dashed stroke, ring, rounded clip, text, and full bar scene).
            let bar_w = scale.dip_to_px(1920.0);
            let bar_h = scale.dip_to_px(38.0);
            let bar_surf = comp.create_drawing_surface(bar_w, bar_h).expect("bar surface");
            let brush = comp
                .compositor
                .CreateSurfaceBrushWithSurface(&bar_surf)
                .expect("surface brush");
            brush.SetStretch(CompositionStretch::None).unwrap();
            brush.SetHorizontalAlignmentRatio(0.0).unwrap();
            brush.SetVerticalAlignmentRatio(0.0).unwrap();
            assert_eq!(brush.Stretch().unwrap(), CompositionStretch::None);
            assert_eq!(brush.HorizontalAlignmentRatio().unwrap(), 0.0);
            assert_eq!(brush.VerticalAlignmentRatio().unwrap(), 0.0);

            let interop: ICompositionDrawingSurfaceInterop = bar_surf.cast().unwrap();
            let mut off = POINT::default();
            let dc: ID2D1DeviceContext =
                unsafe { interop.BeginDraw(None, &mut off).expect("BeginDraw bar") };
            let draw_res = unsafe {
                dc.SetDpi(dpi_f, dpi_f);
                dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                let tx = scale.px_to_dip(off.x);
                let ty = scale.px_to_dip(off.y);
                let expected_xform = Matrix3x2::translation(tx, ty);
                dc.SetTransform(&expected_xform);
                let clip_rc = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: 1920.0,
                    bottom: 38.0,
                };
                dc.PushAxisAlignedClip(&clip_rc, D2D1_ANTIALIAS_MODE_ALIASED);
                dc.Clear(Some(&TRANSPARENT));

                let mut got_dx = 0.0f32;
                let mut got_dy = 0.0f32;
                dc.GetDpi(&mut got_dx, &mut got_dy);
                assert!((got_dx - dpi_f).abs() < 0.01 && (got_dy - dpi_f).abs() < 0.01);

                let base_rt: ID2D1RenderTarget = dc.cast().unwrap();
                let p = Painter::new(&base_rt, &gfx, scale);
                let ink = crate::ui::tokens::rgb(244, 244, 246);
                let accent = crate::ui::tokens::rgb(239, 68, 68);

                let r1 = p.draw_icon(crate::ui::draw::Icon::Search, Rect::new(11.0, 11.0, 16.0, 16.0), ink);
                let mut after_icon = Matrix3x2::identity();
                dc.GetTransform(&mut after_icon);
                assert_eq!(after_icon, expected_xform, "draw_icon must restore atlas transform");

                let r2 = p.draw_radial_glow(
                    Rect::new(39.0, 5.0, 46.0, 28.0),
                    10.0,
                    Point::new(56.0, 19.0),
                    18.0,
                    accent,
                    0.28,
                );
                let r3 = p.draw_image(&icon_img, Rect::new(48.0, 11.0, 16.0, 16.0), 4.0);
                let r4 = p.draw_ring(Point::new(120.0, 19.0), 10.0, 2.0, Some(0.65), ink, accent);
                let r5 = p.stroke_dashed_rounded_rect(Rect::new(150.0, 5.0, 40.0, 28.0), 8.0, 1.0, ink);
                let r6 = p.with_rounded_clip(Rect::new(200.0, 5.0, 80.0, 28.0), 10.0, |p| {
                    p.draw_text(
                        "12:34",
                        Rect::new(200.0, 5.0, 80.0, 28.0),
                        theme.text.bar_clock,
                        ink,
                        crate::ui::fonts::TextOptions::single_line(),
                    )
                });
                let mut hits = HitMap::default();
                let r7 = crate::bar::paint_bar_scene(
                    &p,
                    &theme,
                    &cfg,
                    crate::config::BarEdge::Top,
                    Size::new(1920.0, 38.0),
                    "12:34",
                    None,
                    false,
                    Some(&mut hits),
                )
                .map(|_| ());

                let mut after_all = Matrix3x2::identity();
                dc.GetTransform(&mut after_all);
                assert_eq!(after_all, expected_xform, "bar paint must preserve atlas transform");

                dc.PopAxisAlignedClip();
                dc.SetTransform(&Matrix3x2::identity());
                let flush = dc.Flush(None, None);
                r1.and(r2).and(r3).and(r4).and(r5).and(r6).and(r7).and(flush)
            };
            let end_res = unsafe { interop.EndDraw() };
            assert!(draw_res.is_ok(), "bar draw failed at dpi={dpi}: {draw_res:?}");
            assert!(end_res.is_ok(), "bar EndDraw failed at dpi={dpi} (off={off:?}): {end_res:?}");

            // 2) Dock-sized surface resized from 68x60 -> 400x60: verify Resize updates surface
            //    dimensions, transform is preserved across with_offset_scale + paint_dock, and
            //    Flush/EndDraw succeed cleanly.
            let dock_surf = comp
                .create_drawing_surface(scale.dip_to_px(68.0), scale.dip_to_px(60.0))
                .expect("dock surface");
            let dock_io: ICompositionDrawingSurfaceInterop = dock_surf.cast().unwrap();
            let new_w = scale.dip_to_px(400.0);
            let new_h = scale.dip_to_px(60.0);
            unsafe {
                dock_io
                    .Resize(SIZE { cx: new_w, cy: new_h })
                    .expect("dock Resize");
            }
            let sz = dock_surf.Size().expect("dock surface size");
            assert_eq!(sz.Width as i32, new_w);
            assert_eq!(sz.Height as i32, new_h);

            let mut off2 = POINT::default();
            let dc2: ID2D1DeviceContext =
                unsafe { dock_io.BeginDraw(None, &mut off2).expect("BeginDraw dock") };
            let draw_res2 = unsafe {
                dc2.SetDpi(dpi_f, dpi_f);
                dc2.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                let expected2 =
                    Matrix3x2::translation(scale.px_to_dip(off2.x), scale.px_to_dip(off2.y));
                dc2.SetTransform(&expected2);
                let clip_rc = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: 400.0,
                    bottom: 60.0,
                };
                dc2.PushAxisAlignedClip(&clip_rc, D2D1_ANTIALIAS_MODE_ALIASED);
                dc2.Clear(Some(&TRANSPARENT));
                let base_rt: ID2D1RenderTarget = dc2.cast().unwrap();
                let p = Painter::new(&base_rt, &gfx, scale);
                let items = [
                    crate::dock::ItemView {
                        icon: Some(&icon_img),
                        windows: 1,
                        active: true,
                        glow: Some(crate::ui::tokens::rgb(56, 189, 248)),
                        flash: false,
                    },
                    crate::dock::ItemView {
                        icon: Some(&icon_img),
                        windows: 2,
                        active: false,
                        glow: None,
                        flash: false,
                    },
                ];
                let r = p.with_offset_scale(Point::new(8.0, 4.0), 1.0, |p| {
                    crate::dock::paint_dock(p, &theme, true, &items, 1, Some(0), true)
                });
                let mut after_dock = Matrix3x2::identity();
                dc2.GetTransform(&mut after_dock);
                assert_eq!(after_dock, expected2, "with_offset_scale + paint_dock must restore atlas transform");
                dc2.PopAxisAlignedClip();
                dc2.SetTransform(&Matrix3x2::identity());
                let flush2 = dc2.Flush(None, None);
                r.and(flush2)
            };
            let end_res2 = unsafe { dock_io.EndDraw() };
            assert!(draw_res2.is_ok(), "dock draw failed at dpi={dpi}: {draw_res2:?}");
            assert!(end_res2.is_ok(), "dock EndDraw failed at dpi={dpi} (off={off2:?}): {end_res2:?}");
        }
    }
}
