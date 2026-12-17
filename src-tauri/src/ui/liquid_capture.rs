use std::cell::{RefCell, RefMut};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{factory, Interface, Result, PCWSTR};
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureDirtyRegionMode, GraphicsCaptureItem,
    GraphicsCaptureSession,
};
use windows::Graphics::DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat};
use windows::Win32::Foundation::{BOOL, E_FAIL, E_POINTER, HWND, LPARAM, LUID, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_LINEAR,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIKeyedMutex, IDXGISurface, DXGI_ERROR_WAS_STILL_DRAWING};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONULL,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::WinRT::{
    Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
    Graphics::Capture::IGraphicsCaptureItemInterop,
    RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED,
};
use windows::Win32::UI::Shell::{DesktopWallpaper, IDesktopWallpaper, DWPOS_FILL};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GetClassNameW, GetWindow, GetWindowDisplayAffinity, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, GWL_EXSTYLE, GW_HWNDNEXT,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use windows::Win32::System::Threading::GetCurrentThreadId;

use crate::ui::liquid_glass::{bitmap, Layer};
use crate::ui::surface::ImageData;
use crate::wallpaper::live::{self, Frame, Subscriber, TextureLock};

const SCENE_INTERVAL: Duration = Duration::from_millis(150);
const TEXTURE_BUDGET: u64 = 42 * 1024 * 1024;
const CAPTURE_FRAME_COUNT: i32 = 1;
const MAX_NATIVE_SNAPSHOT_PIXELS: u32 = 1280 * 720;

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default();
}

#[derive(Default)]
struct Cache {
    captures: HashMap<(usize, usize), Weak<RefCell<Capture>>>,
    wallpapers: HashMap<(usize, [i32; 4]), Weak<RefCell<Wallpaper>>>,
    refresh: u64,
    retry: u64,
    active_session: bool,
    initialized: bool,
}

pub(crate) fn session_changed(event: usize) {
    match event {
        1 | 3 | 8 => invalidate(Some(true)),
        2 | 4 | 6 | 7 => invalidate(Some(false)),
        _ => {}
    }
}

pub(crate) fn invalidate(session: Option<bool>) {
    live::invalidate();
    CACHE.with_borrow_mut(|cache| {
        if let Some(active) = session {
            cache.active_session = active;
            cache.initialized = true;
        }
        cache.refresh = cache.refresh.wrapping_add(1);
        if session.is_none() {
            cache.retry = cache.retry.wrapping_add(1);
        }
        cache.captures.clear();
        cache.wallpapers.clear();
    });

    unsafe extern "system" fn refresh_window(hwnd: HWND, _: LPARAM) -> BOOL {
        let mut class = [0u16; 40];
        let len = GetClassNameW(hwnd, &mut class).max(0) as usize;
        if String::from_utf16_lossy(&class[..len]) == "MarginNativeUiCompWindow" {
            let _ = PostMessageW(
                hwnd,
                super::comp_window::WM_APP_LIQUID,
                WPARAM(0),
                LPARAM(0),
            );
        }
        BOOL(1)
    }
    let _ = unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(refresh_window), LPARAM(0)) };
}

pub(super) fn session_state() -> (bool, u64, u64) {
    CACHE.with_borrow(|cache| {
        (
            !cache.initialized || cache.active_session,
            cache.refresh,
            cache.retry,
        )
    })
}

fn overlap(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

fn covers(a: RECT, b: RECT) -> bool {
    a.left <= b.left && a.top <= b.top && a.right >= b.right && a.bottom >= b.bottom
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Source {
    hwnd: usize,
    rect: RECT,
}

#[derive(Default)]
struct Sources {
    windows: Vec<Source>,
    desktop: Option<RECT>,
}

fn sources_below(hwnd: HWND, rect: RECT) -> Option<Sources> {
    let mut sources = Sources::default();
    unsafe {
        let mut cursor = hwnd;
        while let Ok(next) = GetWindow(cursor, GW_HWNDNEXT) {
            if next.0.is_null() || next == cursor {
                break;
            }
            cursor = next;
            if !IsWindowVisible(next).as_bool() || IsIconic(next).as_bool() {
                continue;
            }
            let mut cloaked = 0u32;
            let _ =
                DwmGetWindowAttribute(next, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4);
            if cloaked != 0 {
                continue;
            }
            let mut bounds = RECT::default();
            if DwmGetWindowAttribute(
                next,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut bounds as *mut RECT).cast(),
                size_of::<RECT>() as u32,
            )
            .is_err()
                || !overlap(bounds, rect)
            {
                continue;
            }
            let mut name = [0; 48];
            let len = GetClassNameW(next, &mut name).max(0) as usize;
            let shell = String::from_utf16_lossy(&name[..len]);
            if matches!(shell.as_str(), "Progman" | "WorkerW") {
                break;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(next, Some(&mut pid));
            let style = GetWindowLongPtrW(next, GWL_EXSTYLE) as u32;
            if pid == std::process::id() && style & WS_EX_NOACTIVATE.0 != 0 {
                continue;
            }
            // Separate menus and tool surfaces can have DWM-owned pixels that a window frame omits.
            if shell == "#32768" || style & WS_EX_TOOLWINDOW.0 != 0 || sources.windows.len() == 4 {
                return None;
            }
            let mut affinity = 0u32;
            if GetWindowDisplayAffinity(next, &mut affinity).is_ok() && affinity != 0 {
                return None;
            }
            sources.windows.push(Source {
                hwnd: next.0 as usize,
                rect: bounds,
            });
            if covers(bounds, rect) {
                return Some(sources);
            }
        }

        let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONULL);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        sources.desktop = Some(info.rcMonitor);
    }
    Some(sources)
}

struct Apartment;

impl Apartment {
    fn enter() -> Result<Self> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            RoUninitialize();
        }
    }
}

fn start_background<T: Send + 'static>(
    name: &str,
    start: impl FnOnce() -> Result<T> + Send + 'static,
) -> Receiver<Result<T>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let _ = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let result = Apartment::enter().and_then(|_apartment| start());
            let _ = sender.send(result);
        });
    receiver
}

struct RunningCapture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    hwnd: usize,
    started: bool,
}

impl RunningCapture {
    fn start(hwnd: usize, device: &ID3D11Device, bounds: RECT) -> Result<Self> {
        let dxgi: IDXGIDevice = device.cast()?;
        let device: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(HWND(hwnd as *mut _))? };
        let size = item.Size()?;
        if size.Width < 1
            || size.Height < 1
            || (size.Width - (bounds.right - bounds.left)).abs() > 16
            || (size.Height - (bounds.bottom - bounds.top)).abs() > 16
        {
            return Err(E_FAIL.into());
        }
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            CAPTURE_FRAME_COUNT,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        // A system-required capture border changes the underlying app's appearance.
        session.SetIsBorderRequired(false)?;
        if session.IsBorderRequired()? {
            return Err(E_FAIL.into());
        }
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetDirtyRegionMode(GraphicsCaptureDirtyRegionMode::ReportOnly);
        let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 333_333 });
        Ok(Self { session, pool, hwnd, started: false })
    }

    fn begin(&mut self) -> Result<()> {
        self.session.StartCapture()?;
        self.started = true;
        if super::comp_window::glass_diagnostics_enabled() {
            crate::logger::info(format!("glass-capture started hwnd=0x{:x}", self.hwnd));
        }
        Ok(())
    }
}

impl Drop for RunningCapture {
    fn drop(&mut self) {
        let session = self.session.Close();
        let pool = self.pool.Close();
        if self.started && super::comp_window::glass_diagnostics_enabled() {
            crate::logger::info(format!(
                "glass-capture closed hwnd=0x{:x} session_ok={} pool_ok={}",
                self.hwnd, session.is_ok(), pool.is_ok()
            ));
        }
    }
}

/// Sample a small grid without blocking the UI for a GPU readback. Treat a uniformly
/// black source as unavailable, including when capture protection blacks out the video.
struct BlackProbe {
    staging: ID3D11Texture2D,
    size: (u32, u32),
    pending: bool,
    last: Option<Instant>,
}

impl BlackProbe {
    const GRID: u32 = 3;

    unsafe fn new(device: &ID3D11Device, source: &D3D11_TEXTURE2D_DESC) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: Self::GRID,
            Height: Self::GRID,
            BindFlags: 0,
            MiscFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            Usage: D3D11_USAGE_STAGING,
            ..*source
        };
        let mut staging = None;
        device.CreateTexture2D(&desc, None, Some(&mut staging))?;
        Ok(Self {
            staging: staging.ok_or(E_FAIL)?,
            size: (source.Width, source.Height),
            pending: false,
            last: None,
        })
    }

    unsafe fn enqueue(&mut self, context: &ID3D11DeviceContext, source: &ID3D11Texture2D) {
        if self.pending
            || self
                .last
                .is_some_and(|time| time.elapsed() < Duration::from_millis(200))
        {
            return;
        }
        for y in 0..Self::GRID {
            for x in 0..Self::GRID {
                let sx = (2 * x + 1) * self.size.0 / (2 * Self::GRID);
                let sy = (2 * y + 1) * self.size.1 / (2 * Self::GRID);
                let region = D3D11_BOX {
                    left: sx,
                    top: sy,
                    front: 0,
                    right: sx + 1,
                    bottom: sy + 1,
                    back: 1,
                };
                context.CopySubresourceRegion(&self.staging, 0, x, y, 0, source, 0, Some(&region));
            }
        }
        context.Flush();
        self.pending = true;
        self.last = Some(Instant::now());
    }

    fn sample(&mut self, context: &ID3D11DeviceContext) -> Result<Option<bool>> {
        if !self.pending {
            return Ok(None);
        }
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            match context.Map(
                &self.staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            ) {
                Ok(()) => {}
                Err(error) if error.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(None),
                Err(error) => return Err(error),
            }
            let black = (0..Self::GRID).all(|y| {
                let row = (mapped.pData as *const u8).add(y as usize * mapped.RowPitch as usize);
                let bytes = std::slice::from_raw_parts(row, Self::GRID as usize * 4);
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pixel| pixel[..3].iter().all(|channel| *channel <= 2))
            });
            context.Unmap(&self.staging, 0);
            self.pending = false;
            Ok(Some(black))
        }
    }
}
struct Capture {
    bounds: RECT,
    reserved: u64,
    pending: Option<Receiver<Result<RunningCapture>>>,
    running: Option<RunningCapture>,
    starting: bool,
    texture: Option<ID3D11Texture2D>,
    image: Option<ID2D1Bitmap1>,
    serial: u64,
    probe: Option<BlackProbe>,
    black: bool,
}

impl Capture {
    fn update_snapshot(
        &mut self,
        device: &ID3D11Device,
        dc: &ID2D1DeviceContext,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        mut desc: D3D11_TEXTURE2D_DESC,
    ) -> Result<()> {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: desc.Format,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        unsafe {
            if desc.Width.saturating_mul(desc.Height) > MAX_NATIVE_SNAPSHOT_PIXELS {
                let width = desc.Width.div_ceil(2);
                let height = desc.Height.div_ceil(2);
                let surface: IDXGISurface = source.cast()?;
                let input = dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
                if self.image.is_none() {
                    self.image = Some(bitmap(dc, width, height, D2D1_BITMAP_OPTIONS_TARGET, None)?);
                }
                let image = self.image.as_ref().ok_or(E_FAIL)?;
                let dest = D2D_RECT_F { left: 0.0, top: 0.0, right: width as f32, bottom: height as f32 };
                dc.SetDpi(96.0, 96.0);
                dc.SetTarget(image);
                dc.BeginDraw();
                dc.DrawBitmap(&input, Some(&dest), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
                let result = dc.EndDraw(None, None);
                dc.SetTarget(None);
                result?;
            } else {
                if self.texture.is_none() {
                    desc.BindFlags = (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32;
                    desc.CPUAccessFlags = 0;
                    desc.MiscFlags = 0;
                    let mut texture = None;
                    device.CreateTexture2D(&desc, None, Some(&mut texture))?;
                    let texture = texture.ok_or(E_FAIL)?;
                    let surface: IDXGISurface = texture.cast()?;
                    self.image = Some(dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?);
                    self.texture = Some(texture);
                }
                context.CopyResource(self.texture.as_ref().ok_or(E_FAIL)?, source);
            }
        }
        Ok(())
    }

    fn poll(&mut self, device: &ID3D11Device, dc: &ID2D1DeviceContext) -> Result<()> {
        if let Some(pending) = &self.pending {
            match pending.try_recv() {
                Ok(Ok(mut running)) if !self.starting => {
                    self.starting = true;
                    self.pending = Some(start_background("margin glass start", move || {
                        running.begin()?;
                        Ok(running)
                    }));
                    return Ok(());
                }
                Ok(Ok(running)) => self.running = Some(running),
                Err(TryRecvError::Empty) => return Ok(()),
                Ok(Err(_error)) =>
                {
                    #[cfg(test)]
                    if std::env::var_os("MARGIN_TEST_LIVE_LIQUID_GLASS").is_some() {
                        eprintln!("WGC fixture source failed: {_error}");
                    }
                }
                Err(TryRecvError::Disconnected) => {}
            }
            self.pending = None;
        }
        let Some(capture) = &self.running else {
            return Ok(());
        };
        let context = unsafe { device.GetImmediateContext()? };
        if let Some(probe) = &mut self.probe {
            if let Some(black) = probe.sample(&context)? {
                self.black = black;
            }
        }
        let frame = match capture.pool.TryGetNextFrame() {
            Ok(frame) => frame,
            // windows-rs 0.58 returns an empty (S_OK) Error when the ABI succeeds
            // with a null frame between updates.
            Err(error) if error.code().is_ok() || error.code() == E_POINTER => return Ok(()),
            Err(error) => return Err(error),
        };
        if self.image.is_some() && frame.DirtyRegions().and_then(|rects| rects.Size()) == Ok(0) {
            return Ok(());
        }
        let Ok(surface) = frame.Surface() else {
            return Ok(());
        };
        let size = frame.ContentSize()?;
        if (size.Width - (self.bounds.right - self.bounds.left)).abs() > 16
            || (size.Height - (self.bounds.bottom - self.bounds.top)).abs() > 16
        {
            self.running = None;
            self.image = None;
            self.texture = None;
            return Ok(());
        }
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let source: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            source.GetDesc(&mut desc);
            self.update_snapshot(device, dc, &context, &source, desc)?;
            if self.probe.is_none() {
                self.probe = Some(BlackProbe::new(device, &desc)?);
            }
            if let Some(probe) = &mut self.probe {
                probe.enqueue(&context, &source);
            }
            device.GetDeviceRemovedReason()?;
        }
        self.serial = self.serial.wrapping_add(1);
        Ok(())
    }
}

enum Wallpaper {
    Loading(Receiver<Result<Option<ImageData>>>),
    Static(Option<ID2D1Bitmap1>),
    Live(LiveWallpaper),
}

struct LiveWallpaper {
    adapter: Option<LUID>,
    subscriber: Subscriber,
    imported: Option<ImportedFrame>,
}

struct ImportedFrame {
    frame: Arc<Frame>,
    image: Option<(ID2D1Bitmap1, IDXGIKeyedMutex)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WallpaperVersion {
    Static,
    Live(u64),
}

impl ImportedFrame {
    fn import(frame: Arc<Frame>, device: &ID3D11Device, dc: &ID2D1DeviceContext) -> Result<Self> {
        let open = || unsafe {
            let texture = frame.open(device)?;
            let surface: IDXGISurface = texture.cast()?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            Ok((dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?, texture.cast()?))
        };
        let image = match open() {
            Ok(image) => Some(image),
            Err(error) if super::comp_window::is_device_lost(&error) => return Err(error),
            Err(_) => None,
        };
        Ok(Self { frame, image })
    }
}

impl Wallpaper {
    fn poll(&mut self, bounds: RECT, device: &ID3D11Device, dc: &ID2D1DeviceContext) -> Result<Option<WallpaperVersion>> {
        if let Self::Loading(pending) = self {
            *self = match pending.try_recv() {
                Ok(Ok(Some(data))) => Self::Static(Some(bitmap(
                    dc, data.width, data.height, D2D1_BITMAP_OPTIONS_NONE, Some(&data.pbgra),
                )?)),
                Ok(Ok(None)) => Self::Live(LiveWallpaper {
                    adapter: live::adapter_luid(device).ok(),
                    subscriber: Subscriber::default(),
                    imported: None,
                }),
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => Self::Static(None),
                Err(TryRecvError::Empty) => return Ok(None),
            };
        }
        if let Self::Live(wallpaper) = self {
            let frame = wallpaper.adapter.and_then(|adapter| wallpaper.subscriber.sample(bounds, adapter));
            match frame {
                Some(frame) if wallpaper.imported.as_ref().is_none_or(|old| !Arc::ptr_eq(&old.frame, &frame)) => {
                    wallpaper.imported = Some(ImportedFrame::import(frame, device, dc)?);
                }
                None => wallpaper.imported = None,
                Some(_) => {}
            }
        }
        Ok(self.version())
    }

    fn version(&self) -> Option<WallpaperVersion> {
        match self {
            Self::Static(Some(_)) => Some(WallpaperVersion::Static),
            Self::Live(wallpaper) => wallpaper.imported.as_ref().and_then(|imported| {
                imported.image.as_ref().map(|_| WallpaperVersion::Live(imported.frame.serial()))
            }),
            _ => None,
        }
    }
}

fn wallpaper_path(bounds: RECT) -> Result<PathBuf> {
    unsafe {
        let wallpaper: IDesktopWallpaper =
            CoCreateInstance(&DesktopWallpaper, None, CLSCTX_INPROC_SERVER)?;
        if wallpaper.GetPosition()? != DWPOS_FILL {
            return Err(E_FAIL.into());
        }
        for index in 0..wallpaper.GetMonitorDevicePathCount()? {
            let id = wallpaper.GetMonitorDevicePathAt(index)?;
            let device = PCWSTR(id.0);
            let path = if wallpaper
                .GetMonitorRECT(device)
                .is_ok_and(|rect| rect == bounds)
            {
                wallpaper.GetWallpaper(device).ok()
            } else {
                None
            };
            CoTaskMemFree(Some(id.0.cast()));
            if let Some(path) = path {
                let result = path.to_string();
                CoTaskMemFree(Some(path.0.cast()));
                return Ok(PathBuf::from(result.map_err(|_| E_FAIL)?));
            }
        }
        Err(E_FAIL.into())
    }
}

fn capture_source(device: &ID3D11Device, source: Source) -> Option<Rc<RefCell<Capture>>> {
    let key = (device.as_raw() as usize, source.hwnd);
    CACHE.with_borrow_mut(|cache| {
        cache
            .captures
            .retain(|_, capture| capture.strong_count() != 0);
        if let Some(existing) = cache.captures.get(&key).and_then(Weak::upgrade) {
            let old = existing.borrow().bounds;
            if old.right - old.left == source.rect.right - source.rect.left
                && old.bottom - old.top == source.rect.bottom - source.rect.top
            {
                return Some(existing);
            }
        }
        let reserved = (source.rect.right - source.rect.left + 16) as u64
            * (source.rect.bottom - source.rect.top + 16) as u64
            * 4
            * (CAPTURE_FRAME_COUNT as u64 + 1);
        let already_used: u64 = cache
            .captures
            .values()
            .filter_map(Weak::upgrade)
            .map(|capture| capture.borrow().reserved)
            .sum();
        if reserved.saturating_add(already_used) > TEXTURE_BUDGET {
            return None;
        }
        let device = device.clone();
        let pending = start_background("margin glass capture", move || {
            RunningCapture::start(source.hwnd, &device, source.rect)
        });
        let capture = Rc::new(RefCell::new(Capture {
            bounds: source.rect,
            reserved,
            pending: Some(pending),
            running: None,
            starting: false,
            texture: None,
            image: None,
            serial: 0,
            probe: None,
            black: true,
        }));
        cache.captures.insert(key, Rc::downgrade(&capture));
        Some(capture)
    })
}

fn wallpaper_source(device: &ID3D11Device, desktop: RECT) -> Rc<RefCell<Wallpaper>> {
    let key = (
        device.as_raw() as usize,
        [desktop.left, desktop.top, desktop.right, desktop.bottom],
    );
    CACHE.with_borrow_mut(|cache| {
        cache
            .wallpapers
            .retain(|_, wallpaper| wallpaper.strong_count() != 0);
        if let Some(wallpaper) = cache.wallpapers.get(&key).and_then(Weak::upgrade) {
            return wallpaper;
        }
        let wallpaper = Rc::new(RefCell::new(Wallpaper::Loading(
            start_background("margin glass wallpaper", move || {
                let cfg = crate::config::current_payload().config;
                let monitors = crate::monitor::enumerate_monitors();
                let monitor = monitors
                    .iter()
                    .find(|monitor| monitor.bounds == desktop)
                    .ok_or(E_FAIL)?;
                let config = cfg.wallpaper_for(&monitor.name);
                if config.mode != crate::config::WallpaperMode::Static {
                    return Ok(None);
                }
                let path =
                    if let Some(image) = crate::wallpaper::feeds::current(&monitor.name, config) {
                        image
                    } else {
                        wallpaper_path(desktop)?
                    };
                crate::wallpaper::raster_glass_wallpaper(&path, desktop).map(Some)
            }),
        )));
        cache.wallpapers.insert(key, Rc::downgrade(&wallpaper));
        wallpaper
    })
}

#[derive(Default)]
pub(super) struct Scene {
    bounds: RECT,
    checked: Option<Instant>,
    windows: Vec<(Source, Rc<RefCell<Capture>>)>,
    desktop: Option<(RECT, Rc<RefCell<Wallpaper>>)>,
    fingerprint: Option<Fingerprint>,
    available: bool,
}

#[derive(PartialEq, Eq)]
struct Fingerprint {
    bounds: RECT,
    wallpaper: Option<WallpaperVersion>,
    windows: Vec<(Source, u64)>,
}

impl Scene {
    pub fn refresh(&mut self, hwnd: HWND, rect: RECT, device: &ID3D11Device) {
        if self.bounds == rect
            && self
                .checked
                .is_some_and(|now| now.elapsed() < SCENE_INTERVAL)
        {
            return;
        }
        self.bounds = rect;
        self.checked = Some(Instant::now());
        let next = sources_below(hwnd, rect).and_then(|sources| {
            let windows: Option<Vec<_>> = sources
                .windows
                .into_iter()
                .map(|source| capture_source(device, source).map(|capture| (source, capture)))
                .collect();
            let wallpaper = sources
                .desktop
                .map(|bounds| (bounds, wallpaper_source(device, bounds)));
            Some((windows?, wallpaper))
        });
        if let Some((windows, wallpaper)) = next {
            self.available = true;
            self.windows = windows;
            self.desktop = wallpaper;
        } else {
            self.available = false;
            self.windows.clear();
            self.desktop = None;
            self.fingerprint = None;
        }
    }

    pub fn poll(&mut self, device: &ID3D11Device, dc: &ID2D1DeviceContext) -> Result<(bool, bool)> {
        if !self.available {
            return Ok((false, false));
        }
        let wallpaper = if let Some((bounds, source)) = &self.desktop {
            let Some(version) = source.borrow_mut().poll(*bounds, device, dc)? else {
                self.fingerprint = None;
                return Ok((false, false));
            };
            Some(version)
        } else {
            None
        };
        let mut frames = Vec::with_capacity(self.windows.len());
        for (source, capture) in &self.windows {
            let mut capture: RefMut<'_, Capture> = capture.borrow_mut();
            capture.poll(device, dc)?;
            if capture.image.is_none() || capture.black {
                self.fingerprint = None;
                return Ok((false, false));
            }
            frames.push((*source, capture.serial));
        }
        let fingerprint = Fingerprint { bounds: self.bounds, wallpaper, windows: frames };
        let changed = self.fingerprint.as_ref() != Some(&fingerprint);
        self.fingerprint = Some(fingerprint);
        Ok((true, changed))
    }

    #[cfg(test)]
    pub fn diagnostic(&self) -> String {
        let background = self.desktop.as_ref().map(|(rect, state)| {
            let wallpaper = state.borrow();
            (rect, wallpaper.version())
        });
        let windows: Vec<_> = self
            .windows
            .iter()
            .map(|(source, capture)| {
                let capture = capture.borrow();
                (
                    source,
                    capture.pending.is_some(),
                    capture.running.is_some(),
                    capture.image.is_some(),
                    capture.black,
                    capture.serial,
                )
            })
            .collect();
        format!(
            "available={}, desktop={background:?}, windows={windows:?}",
            self.available
        )
    }

    pub fn retry_draw(&mut self) {
        self.fingerprint = None;
    }

    pub fn draw(&self, draw: impl FnOnce(&[Layer<'_>]) -> Result<()>) -> Result<bool> {
        let desktop = self
            .desktop
            .as_ref()
            .map(|(rect, wallpaper)| (rect, wallpaper.borrow()));
        let windows: Vec<_> = self
            .windows
            .iter()
            .rev()
            .map(|(source, capture)| (source.rect, capture.borrow()))
            .collect();
        let relative = |rect: RECT| D2D_RECT_F {
            left: (rect.left - self.bounds.left) as f32,
            top: (rect.top - self.bounds.top) as f32,
            right: (rect.right - self.bounds.left) as f32,
            bottom: (rect.bottom - self.bounds.top) as f32,
        };
        let mut layers = Vec::with_capacity(windows.len() + 1);
        let mut lock = None;
        if let Some((bounds, wallpaper)) = &desktop {
            let bitmap = match &**wallpaper {
                Wallpaper::Static(Some(bitmap)) => bitmap,
                Wallpaper::Live(wallpaper) => {
                    let Some(imported) = &wallpaper.imported else { return Ok(false); };
                    let Some((bitmap, mutex)) = &imported.image else { return Ok(false); };
                    match TextureLock::acquire(mutex) {
                        Ok(Some(acquired)) => lock = Some(acquired),
                        Ok(None) => return Ok(false),
                        Err(error) if super::comp_window::is_device_lost(&error) => return Err(error),
                        Err(_) => {
                            wallpaper.subscriber.discard(&imported.frame);
                            return Ok(false);
                        }
                    }
                    bitmap
                }
                _ => return Ok(false),
            };
            layers.push(Layer {
                bitmap,
                destination: relative(**bounds),
            });
        }
        for (rect, capture) in &windows {
            if let Some(bitmap) = &capture.image {
                layers.push(Layer {
                    bitmap,
                    destination: relative(*rect),
                });
            }
        }
        let result = draw(&layers);
        drop(lock);
        result.map(|()| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_wallpaper_serial_changes_scene_fingerprint() {
        let fingerprint = |serial| Fingerprint {
            bounds: RECT::default(),
            wallpaper: Some(WallpaperVersion::Live(serial)),
            windows: Vec::new(),
        };
        assert!(fingerprint(10) == fingerprint(10));
        assert!(fingerprint(10) != fingerprint(11));
    }
}
