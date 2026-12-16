//! Windows.UI.Composition frosted-glass window host (`HostBackdropBrush` + `CompositionDrawingSurface`)
//! behind the shared [`WindowHandler`] trait.
//!
//! Used by the Island when `Material::Glass` is active on Windows 10 1903+ (build >= 18362).
//! Falls back to [`super::window::LayeredWindow`] on older Windows or if Composition init fails.

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::rc::Rc;
use std::sync::Once;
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
    ID2D1Device, ID2D1DeviceContext, ID2D1Factory, ID2D1Factory1, ID2D1RenderTarget,
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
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
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, IsWindow, KillTimer,
    LoadCursorW, PostMessageW, RegisterClassExW, SetCursor, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, GWL_EXSTYLE, GWLP_USERDATA, HTCLIENT, HTTRANSPARENT, HWND_BOTTOM, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, IDC_IBEAM, IDC_SIZEALL, IDC_SIZENWSE, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, WINDOWPOS, WINDOW_EX_STYLE, WM_CAPTURECHANGED, WM_DPICHANGED, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY,
    WM_NCHITTEST, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WM_TIMECHANGE,
    WM_TIMER, WM_WINDOWPOSCHANGING, WNDCLASSEXW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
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

const COMP_WINDOW_CLASS: PCWSTR = w!("MarginNativeUiCompWindow");
const DWMWA_USE_HOSTBACKDROPBRUSH: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(17);
const MIN_HOSTBACKDROP_BUILD: u32 = 18362; // Windows 10 1903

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
fn os_build_number() -> Option<u32> {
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
        unsafe {
            let mut d3d: Option<ID3D11Device> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
            let d3d = d3d.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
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
        }))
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

    fn recreate_devices(&self) -> Result<()> {
        let fresh = CompDevices::new(&self.compositor, &self.d2d_factory)?;
        *self.devices.borrow_mut() = fresh;
        Ok(())
    }
}

thread_local! {
    static SHARED_COMP: RefCell<Option<Rc<CompGraphics>>> = const { RefCell::new(None) };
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

fn is_device_lost(err: &windows::core::Error) -> bool {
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
        let fresh = self.comp.create_drawing_surface(self.width_px, self.height_px)?;
        let brush = self.comp.compositor.CreateSurfaceBrushWithSurface(&fresh)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        self.content.SetBrush(&brush)?;
        self.surface = fresh;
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

    fn update_backdrop_visuals(&mut self, shapes: &[BackdropShape]) -> Result<()> {
        if shapes.is_empty() || !transparency_enabled() {
            self.backdrop_layer.SetIsVisible(false)?;
            return Ok(());
        }

        while self.backdrop_slots.len() < shapes.len() {
            let slot = BackdropSlot::new(&self.comp.compositor, &self.backdrop_brush)?;
            self.backdrop_layer.Children()?.InsertAtTop(&slot.visual)?;
            self.backdrop_slots.push(slot);
        }

        let f = self.dpi.factor();
        for (i, slot) in self.backdrop_slots.iter().enumerate() {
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
                slot.visual.SetIsVisible(true)?;
            } else {
                slot.visual.SetIsVisible(false)?;
            }
        }
        self.backdrop_layer.SetIsVisible(true)?;
        Ok(())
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

        self.update_backdrop_visuals(&backdrop_shapes)?;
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
            let _ = KillTimer(hwnd, ANIM_TIMER_ID);
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut CompWindowInner;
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
    use crate::ui::Rect;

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
