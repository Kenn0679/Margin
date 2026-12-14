use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

use crate::app::AppHandle;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    BOOL, CloseHandle, HWND, LPARAM, RPC_E_CHANGED_MODE, SIZE, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapIgnoreAlpha, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeCustom, WICBitmapUseAlpha,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow, PROPERTYKEY};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY,
    SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, EnumChildWindows, GetAncestor, GetClassLongPtrW, GetClassNameW, GetWindow,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    PrivateExtractIconsW, SendMessageTimeoutW, GA_ROOT, GA_ROOTOWNER, GCLP_HICON, GCLP_HICONSM,
    GW_OWNER, HICON, ICON_BIG, ICON_SMALL, ICON_SMALL2, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_GETICON,
};

use crate::logger;
use crate::ui::surface::ImageData;
use crate::ui::tokens::rgb;

const MAX_TITLE_CHARS: usize = 512;
const MAX_APP_NAME_CHARS: usize = 128;
const ICON_CACHE_CAPACITY: usize = 64;
const NAME_CACHE_CAPACITY: usize = 128;
const WM_GETICON_TIMEOUT_MS: u32 = 150;

/// Warm neutral grey fallback for the active-app pill glow when an icon is monochrome or absent.
pub const FALLBACK_GLOW_COLOR: D2D1_COLOR_F = rgb(0x9A, 0x9A, 0x94);

/// Snapshot of the currently active external application window.
/// Window `title` is untrusted text and MUST NEVER be written to any log.
#[derive(Debug, Clone)]
pub struct ActiveAppSnapshot {
    /// Stable identity for crossfade transitions (AUMID or lowercased exe path, or HWND fallback).
    pub app_key: String,
    /// Human-readable app name from executable FileDescription / Store display name / process stem.
    pub app_name: String,
    /// Sanitized single-line window title (UNTRUSTED — NEVER LOG).
    pub title: String,
    /// Process image stem (safe to log on process change).
    pub process: String,
    /// Full executable path of the resolved app, including the child of a Store frame.
    pub exe_path: String,
    /// App icon rasterized at the target monitor pixel size (premultiplied BGRA32).
    pub icon: Option<Arc<ImageData>>,
    /// Dominant colour computed once per cached icon (falls back to [`FALLBACK_GLOW_COLOR`]).
    pub dominant_color: D2D1_COLOR_F,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum IconCacheKey {
    Aumid(String, u32),
    WindowIcon(String, isize, u32),
    Exe(String, u32),
}

#[derive(Debug, Clone)]
struct CachedIcon {
    image: Arc<ImageData>,
    dominant_color: D2D1_COLOR_F,
}

/// Simple bounded LRU cache (small capacities <= 128, O(n) promote is negligible).
struct LruCache<K, V> {
    capacity: usize,
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Eq + std::hash::Hash + Clone, V> LruCache<K, V> {
    fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            map: HashMap::with_capacity(cap),
            order: VecDeque::with_capacity(cap),
        }
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        if self.map.contains_key(key) {
            self.touch(key);
            self.map.get(key)
        } else {
            None
        }
    }

    fn insert(&mut self, key: K, value: V) {
        if self.map.contains_key(&key) {
            self.map.insert(key.clone(), value);
            self.touch(&key);
            return;
        }
        while self.map.len() >= self.capacity {
            if let Some(evicted) = self.order.pop_front() {
                self.map.remove(&evicted);
            } else {
                break;
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
    }

    fn touch(&mut self, key: &K) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.clone());
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

struct WorkRequest {
    generation: u64,
    hwnd: isize,
    title: String,
    target_icon_px: u32,
}

struct Mailbox {
    pending: Mutex<Option<WorkRequest>>,
    cv: Condvar,
}

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static CURRENT_SNAPSHOT: OnceLock<Mutex<Option<ActiveAppSnapshot>>> = OnceLock::new();
static MAILBOX: OnceLock<Mailbox> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(0);
static ACTIVE_HWND: AtomicIsize = AtomicIsize::new(0);
static TARGET_ICON_PX: AtomicU32 = AtomicU32::new(16);
static LAST_LOGGED_PROCESS: OnceLock<Mutex<String>> = OnceLock::new();
static WORKER_STARTED: AtomicBool = AtomicBool::new(false);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn snapshot_lock() -> &'static Mutex<Option<ActiveAppSnapshot>> {
    CURRENT_SNAPSHOT.get_or_init(|| Mutex::new(None))
}

fn mailbox() -> &'static Mailbox {
    MAILBOX.get_or_init(|| Mailbox {
        pending: Mutex::new(None),
        cv: Condvar::new(),
    })
}

fn last_logged_process_lock() -> &'static Mutex<String> {
    LAST_LOGGED_PROCESS.get_or_init(|| Mutex::new(String::new()))
}

/// Computes the physical icon pixel size for a monitor's DPI (`16 DIP` scaled and clamped).
pub fn icon_px_for_dpi(dpi: u32) -> u32 {
    let d = dpi.max(96) as f64;
    ((16.0 * d) / 96.0).round().clamp(16.0, 64.0) as u32
}

pub fn init(app: AppHandle) {
    let _ = APP_HANDLE.set(app);
    SHUTTING_DOWN.store(false, Ordering::SeqCst);
    start_worker_once();
}

pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    let mb = mailbox();
    if let Ok(mut pending) = mb.pending.lock() {
        *pending = None;
    }
    mb.cv.notify_all();
}

/// Updates the target physical icon size when the primary bar's monitor DPI changes.
/// Re-extracts the active app icon on the worker thread if an app is currently active.
pub fn set_target_icon_px(icon_px: u32) {
    let clamped = icon_px.clamp(16, 64);
    let prev = TARGET_ICON_PX.swap(clamped, Ordering::SeqCst);
    if prev != clamped {
        let hwnd_raw = ACTIVE_HWND.load(Ordering::SeqCst);
        if hwnd_raw != 0 {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let title = sanitize_untrusted_text(&window_title(hwnd), MAX_TITLE_CHARS);
            enqueue_work(hwnd_raw, title, clamped);
        }
    }
}

pub fn current_snapshot() -> Option<ActiveAppSnapshot> {
    snapshot_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or(None)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForegroundAction {
    Clear,
    Ignore,
    Track,
}

/// Pure foreground classification:
/// - Own windows (bar, tooltip, island, widgets, and the popups they own) are ignored so
///   Margin never becomes the active app.
/// - Transient shell/menu overlays are ignored so they do not flicker or overwrite the active app.
/// - Null foreground and bare desktop/taskbar surfaces clear the active app so the pill hides with
///   no hit area.
pub(crate) fn classify_foreground_window(
    is_null: bool,
    is_own: bool,
    class: &str,
) -> ForegroundAction {
    if is_null {
        return ForegroundAction::Clear;
    }
    if is_own {
        return ForegroundAction::Ignore;
    }
    if is_transient_shell_surface(class) {
        return ForegroundAction::Ignore;
    }
    if is_desktop_or_shell_surface(class) {
        return ForegroundAction::Clear;
    }
    ForegroundAction::Track
}

fn is_own_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let own_pid = unsafe { GetCurrentProcessId() };
    let check_single = |h: HWND| -> bool {
        if h.0.is_null() {
            return false;
        }
        if crate::appbar::is_own_hwnd(h.0 as isize) {
            return true;
        }
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(h, Some(&mut pid));
        }
        pid != 0 && pid == own_pid
    };

    if check_single(hwnd) {
        return true;
    }

    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if root != hwnd && check_single(root) {
        return true;
    }
    let root_owner = unsafe { GetAncestor(hwnd, GA_ROOTOWNER) };
    if root_owner != hwnd && root_owner != root && check_single(root_owner) {
        return true;
    }

    // Walk GW_OWNER to catch popups owned by our widget HWNDs (e.g. the Notes field host).
    let mut cur = hwnd;
    for _ in 0..8 {
        match unsafe { GetWindow(cur, GW_OWNER) } {
            Ok(owner) if !owner.0.is_null() && owner != cur => {
                if check_single(owner) {
                    return true;
                }
                cur = owner;
            }
            _ => break,
        }
    }

    false
}

/// Clears the currently tracked active app so the bar hides the active-app pill with no hit area.
pub fn clear_active_app() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    ACTIVE_HWND.store(0, Ordering::SeqCst);
    let cleared = {
        let mut guard = snapshot_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.take().is_some()
    };
    log_process_if_changed("");
    if cleared {
        notify_bars();
    }
}

/// Re-checks whether the tracked active window was minimized, hidden, or closed without another
/// foreground event (e.g. Win+D / closing the last app onto the bare desktop).
pub fn verify_tracked_alive_or_sync(fg: HWND) {
    let tracked = ACTIVE_HWND.load(Ordering::SeqCst);
    if tracked == 0 {
        return;
    }
    let hwnd = HWND(tracked as *mut c_void);
    let alive = unsafe {
        IsWindow(hwnd).as_bool() && IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool()
    };
    if !alive {
        on_foreground(fg);
    }
}

/// Called on the main UI thread from `EVENT_SYSTEM_FOREGROUND`.
/// Never blocks on cross-process messages or disk/shell icon I/O.
pub fn on_foreground(hwnd: HWND) {
    let own = is_own_window(hwnd);
    let raw = hwnd.0 as isize;
    let _ = AppHandle.run_on_main_thread(move || {
        let hwnd = HWND(raw as *mut c_void);
        if !own {
            crate::screen_time::foreground(hwnd);
        }
        crate::explorer_preview::foreground(hwnd);
    });

    if hwnd.0.is_null() {
        clear_active_app();
        return;
    }

    if is_own_window(hwnd) {
        return;
    }

    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return;
    }

    let class = window_class_name(hwnd);
    match classify_foreground_window(false, false, &class) {
        ForegroundAction::Ignore => return,
        ForegroundAction::Clear => {
            clear_active_app();
            return;
        }
        ForegroundAction::Track => {}
    }

    if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
        clear_active_app();
        return;
    }

    let raw_hwnd = hwnd.0 as isize;
    ACTIVE_HWND.store(raw_hwnd, Ordering::SeqCst);
    let title = sanitize_untrusted_text(&window_title(hwnd), MAX_TITLE_CHARS);
    let target_px = TARGET_ICON_PX.load(Ordering::SeqCst).clamp(16, 64);
    enqueue_work(raw_hwnd, title, target_px);
}

/// Called on the main UI thread from `EVENT_OBJECT_NAMECHANGE` for the foreground window.
/// Updates only the window title in place (without triggering an icon reload or crossfade).
pub fn on_name_change(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    let raw_hwnd = hwnd.0 as isize;
    if ACTIVE_HWND.load(Ordering::SeqCst) != raw_hwnd {
        on_foreground(hwnd);
        return;
    }

    let next_title = sanitize_untrusted_text(&window_title(hwnd), MAX_TITLE_CHARS);
    let title_changed = {
        let mut guard = snapshot_lock().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(snap) = guard.as_mut() {
            if snap.title != next_title {
                snap.title = next_title;
                true
            } else {
                false
            }
        } else {
            false
        }
    };

    if title_changed {
        notify_bars();
    }
}

pub(crate) fn is_desktop_or_shell_surface(class: &str) -> bool {
    matches!(
        class,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "SHELLDLL_DefView"
            | "SysListView32"
    )
}

fn is_transient_shell_surface(class: &str) -> bool {
    matches!(
        class,
        "ApplicationManager_DesktopShellWindow"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Shell_InputSwitchTopLevelWindow"
            | "ForegroundStaging"
            | "Shell_Dim"
            | "tooltips_class32"
            | "#32768"
    )
}

fn enqueue_work(hwnd: isize, title: String, target_icon_px: u32) {
    start_worker_once();
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let mb = mailbox();
    {
        let mut pending = mb.pending.lock().unwrap_or_else(|p| p.into_inner());
        *pending = Some(WorkRequest {
            generation,
            hwnd,
            title,
            target_icon_px,
        });
    }
    mb.cv.notify_one();
}

fn log_process_if_changed(process: &str) {
    let mut guard = last_logged_process_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if *guard != process {
        *guard = process.to_string();
        // Deliberately logs ONLY process stem — never window title.
        logger::info(format!("active_window: process={process}"));
    }
}

fn notify_bars() {
    if let Some(app) = APP_HANDLE.get() {
        if let Err(e) = app.run_on_main_thread(crate::bar::notify_active_app_changed) {
            logger::warn(format!(
                "active_window: run_on_main_thread(notify_active_app_changed) failed: {e}"
            ));
        }
    }
}

fn start_worker_once() {
    if WORKER_STARTED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    let _ = thread::Builder::new()
        .name("margin-active-app".to_string())
        .spawn(worker_main);
}

struct WorkerComGuard(bool);

impl Drop for WorkerComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn worker_main() {
    let _com = unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        WorkerComGuard(hr.is_ok() && hr != RPC_E_CHANGED_MODE)
    };
    let wic: Option<IWICImagingFactory> =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };

    let mut icon_cache: LruCache<IconCacheKey, CachedIcon> = LruCache::new(ICON_CACHE_CAPACITY);
    let mut name_cache: LruCache<String, String> = LruCache::new(NAME_CACHE_CAPACITY);

    let mb = mailbox();
    loop {
        let req = {
            let mut guard = mb.pending.lock().unwrap_or_else(|p| p.into_inner());
            while guard.is_none() && !SHUTTING_DOWN.load(Ordering::SeqCst) {
                guard = mb.cv.wait(guard).unwrap_or_else(|p| p.into_inner());
            }
            if SHUTTING_DOWN.load(Ordering::SeqCst) {
                break;
            }
            guard.take()
        };

        let Some(req) = req else {
            continue;
        };

        // Drop stale request immediately if a newer foreground switch already arrived.
        if req.generation != GENERATION.load(Ordering::SeqCst) {
            continue;
        }

        let snapshot = resolve_active_app(
            HWND(req.hwnd as *mut c_void),
            req.title,
            req.target_icon_px,
            wic.as_ref(),
            &mut icon_cache,
            &mut name_cache,
        );

        // Re-check generation after potentially slow Shell/icon calls so stale results never overwrite newer ones.
        if req.generation != GENERATION.load(Ordering::SeqCst)
            || SHUTTING_DOWN.load(Ordering::SeqCst)
        {
            continue;
        }

        if let Some(ref snap) = snapshot {
            log_process_if_changed(&snap.process);
        } else {
            log_process_if_changed("");
        }

        {
            let mut guard = snapshot_lock().lock().unwrap_or_else(|p| p.into_inner());
            *guard = snapshot;
        }
        notify_bars();
    }
}

/// Resolves top-level windows to apps (key, name, icon) for the Dock, with its own caches.
/// Use from one worker thread that has initialised COM (STA).
pub(crate) struct AppResolver {
    wic: Option<IWICImagingFactory>,
    icons: LruCache<IconCacheKey, CachedIcon>,
    names: LruCache<String, String>,
}

impl AppResolver {
    pub(crate) fn new() -> Self {
        Self {
            wic: unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() },
            icons: LruCache::new(ICON_CACHE_CAPACITY),
            names: LruCache::new(NAME_CACHE_CAPACITY),
        }
    }

    pub(crate) fn wic(&self) -> Option<&IWICImagingFactory> {
        self.wic.as_ref()
    }

    /// Same identity as the active-app pill: `app_key` is `aumid:<id>` or `exe:<path>`, lowercase.
    pub(crate) fn resolve(&mut self, hwnd: HWND, icon_px: u32) -> Option<ActiveAppSnapshot> {
        resolve_active_app(hwnd, String::new(), icon_px, self.wic.as_ref(), &mut self.icons, &mut self.names)
    }
}

fn resolve_active_app(
    top_hwnd: HWND,
    title: String,
    target_px: u32,
    wic: Option<&IWICImagingFactory>,
    icon_cache: &mut LruCache<IconCacheKey, CachedIcon>,
    name_cache: &mut LruCache<String, String>,
) -> Option<ActiveAppSnapshot> {
    if top_hwnd.0.is_null() || is_own_window(top_hwnd) {
        return None;
    }

    let mut top_pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(top_hwnd, Some(&mut top_pid));
    }
    if top_pid == 0 || top_pid == unsafe { GetCurrentProcessId() } {
        return None;
    }

    let top_class = window_class_name(top_hwnd);
    if classify_foreground_window(false, false, &top_class) != ForegroundAction::Track {
        return None;
    }

    let top_exe = process_image_path(top_pid);
    let top_stem = exe_stem(&top_exe);

    // Unwrap UWP / Store apps hosted inside ApplicationFrameHost.
    let (real_hwnd, real_pid, real_exe, real_stem, is_uwp_host) =
        if top_stem.eq_ignore_ascii_case("ApplicationFrameHost")
            || top_class == "ApplicationFrameWindow"
        {
            if let Some((child_hwnd, child_pid)) = find_uwp_core_window(top_hwnd, top_pid) {
                let child_exe = process_image_path(child_pid);
                let child_stem = exe_stem(&child_exe);
                (child_hwnd, child_pid, child_exe, child_stem, true)
            } else {
                (top_hwnd, top_pid, top_exe, top_stem, true)
            }
        } else {
            (top_hwnd, top_pid, top_exe, top_stem, false)
        };

    let process_aumid = query_process_aumid(real_pid);
    // Taskbar identity: the window's own AppUserModelID (browser web apps, Store frames whose
    // app window is detached while minimised), then the package's, then the exe.
    let window_aumid = window_app_id(top_hwnd);
    // Names and icons only follow the window id for Store frames, so Win32 windows with an id
    // that Start does not list do not pay for failed AppsFolder lookups on every refresh.
    let aumid = process_aumid.clone().or_else(|| window_aumid.clone().filter(|_| is_uwp_host));

    // Resolve human-readable app name (Store display name for UWP, FileDescription for Win32).
    let app_name = resolve_app_name(aumid.as_deref(), &real_exe, &real_stem, name_cache);

    // Resolve icon + precomputed dominant colour at exact monitor pixel size.
    let cached_icon = resolve_app_icon(
        top_hwnd,
        real_hwnd,
        aumid.as_deref(),
        &real_exe,
        is_uwp_host,
        target_px,
        wic,
        icon_cache,
    );

    let app_key = if let Some(id) = window_aumid.as_ref().or(process_aumid.as_ref()) {
        format!("aumid:{}", id.to_ascii_lowercase())
    } else if !real_exe.is_empty() {
        format!("exe:{}", real_exe.to_ascii_lowercase())
    } else {
        format!("hwnd:{:#x}", top_hwnd.0 as usize)
    };

    let (icon, dominant_color) = match cached_icon {
        Some(c) => (Some(c.image), c.dominant_color),
        None => (None, FALLBACK_GLOW_COLOR),
    };

    Some(ActiveAppSnapshot {
        app_key,
        app_name,
        title,
        process: real_stem,
        exe_path: real_exe,
        icon,
        dominant_color,
    })
}

fn find_uwp_core_window(frame_hwnd: HWND, frame_pid: u32) -> Option<(HWND, u32)> {
    struct Search {
        frame_pid: u32,
        core_match: Option<(HWND, u32)>,
        any_other_pid: Option<(HWND, u32)>,
    }

    unsafe extern "system" fn enum_child(child: HWND, lparam: LPARAM) -> BOOL {
        let state = &mut *(lparam.0 as *mut Search);
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(child, Some(&mut pid));
        if pid != 0 && pid != state.frame_pid {
            let class = window_class_name(child);
            if class == "Windows.UI.Core.CoreWindow" {
                state.core_match = Some((child, pid));
                return BOOL(0);
            }
            if state.any_other_pid.is_none() {
                state.any_other_pid = Some((child, pid));
            }
        }
        BOOL(1)
    }

    let mut search = Search {
        frame_pid,
        core_match: None,
        any_other_pid: None,
    };
    let _ = unsafe {
        EnumChildWindows(
            frame_hwnd,
            Some(enum_child),
            LPARAM(&mut search as *mut Search as isize),
        )
    };
    search.core_match.or(search.any_other_pid)
}

/// `System.AppUserModel.ID` (PKEY_AppUserModel_ID).
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

/// The AppUserModelID in a property store (a window's or a shortcut's), trimmed, if set.
pub(crate) fn store_app_id(store: &IPropertyStore) -> Option<String> {
    unsafe {
        let value = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        let text = PropVariantToStringAlloc(&value).ok()?;
        let s = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast()));
        s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    }
}

/// The AppUserModelID set on a top-level window (reads window properties; sends no message).
fn window_app_id(hwnd: HWND) -> Option<String> {
    let store: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(hwnd) }.ok()?;
    store_app_id(&store)
}

fn query_process_aumid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut len: u32 = 0;
    let first = unsafe { GetApplicationUserModelId(handle, &mut len, PWSTR::null()) };
    // ERROR_INSUFFICIENT_BUFFER = 122
    if first.0 != 122 || len == 0 || len > 512 {
        let _ = unsafe { CloseHandle(handle) };
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    let second = unsafe { GetApplicationUserModelId(handle, &mut len, PWSTR(buf.as_mut_ptr())) };
    let _ = unsafe { CloseHandle(handle) };
    if second.0 != 0 || len == 0 {
        return None;
    }
    let actual_len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let aumid = String::from_utf16_lossy(&buf[..actual_len]);
    let trimmed = aumid.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn resolve_app_name(
    aumid: Option<&str>,
    exe_path: &str,
    stem: &str,
    cache: &mut LruCache<String, String>,
) -> String {
    if let Some(id) = aumid {
        let cache_key = format!("aumid:{}", id.to_ascii_lowercase());
        if let Some(hit) = cache.get(&cache_key) {
            if !hit.is_empty() {
                return hit.clone();
            }
        }
        if let Some(shell_name) = query_shell_app_display_name(id) {
            let clean = sanitize_untrusted_text(&shell_name, MAX_APP_NAME_CHARS);
            if !clean.is_empty() {
                cache.insert(cache_key, clean.clone());
                return clean;
            }
        }
    }

    if !exe_path.is_empty() {
        let cache_key = format!("exe:{}", exe_path.to_ascii_lowercase());
        if let Some(hit) = cache.get(&cache_key) {
            if !hit.is_empty() {
                return hit.clone();
            }
        }
        if let Some(desc) = query_file_description(exe_path) {
            let clean = sanitize_untrusted_text(&desc, MAX_APP_NAME_CHARS);
            if !clean.is_empty() {
                cache.insert(cache_key, clean.clone());
                return clean;
            }
        }
    }

    fallback_app_name_from_stem(stem)
}

fn query_shell_app_display_name(aumid: &str) -> Option<String> {
    let parsing_name = format!("shell:AppsFolder\\{aumid}");
    let wide: Vec<u16> = parsing_name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let name_ptr = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = name_ptr.to_string().ok();
        CoTaskMemFree(Some(name_ptr.0.cast()));
        s.filter(|v| !v.trim().is_empty())
    }
}

pub(crate) fn query_file_description(exe_path: &str) -> Option<String> {
    let wide: Vec<u16> = exe_path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), Some(&mut handle));
        if size == 0 || size > 4 * 1024 * 1024 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(
            PCWSTR(wide.as_ptr()),
            handle,
            size,
            data.as_mut_ptr().cast(),
        )
        .ok()?;

        // Read preferred translation table `(lang, codepage)` if present.
        let mut lang_cp_pairs: Vec<(u16, u16)> = Vec::new();
        let mut trans_ptr: *mut c_void = ptr::null_mut();
        let mut trans_len: u32 = 0;
        let trans_sub: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
        if VerQueryValueW(
            data.as_ptr().cast(),
            PCWSTR(trans_sub.as_ptr()),
            &mut trans_ptr,
            &mut trans_len,
        )
        .as_bool()
            && !trans_ptr.is_null()
            && trans_len >= 4
        {
            let count = (trans_len as usize) / 4;
            let pairs = std::slice::from_raw_parts(trans_ptr.cast::<[u16; 2]>(), count);
            for &[lang, cp] in pairs {
                lang_cp_pairs.push((lang, cp));
            }
        }
        // Standard English/Unicode fallbacks when Translation block is missing or empty.
        for fallback in [(0x0409u16, 0x04B0u16), (0x0409, 0x04E4), (0x0000, 0x04B0)] {
            if !lang_cp_pairs.contains(&fallback) {
                lang_cp_pairs.push(fallback);
            }
        }

        // Prefer FileDescription, then fall back to ProductName.
        for field in ["FileDescription", "ProductName"] {
            for &(lang, cp) in &lang_cp_pairs {
                let query = format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{field}\0");
                let query_w: Vec<u16> = query.encode_utf16().collect();
                let mut val_ptr: *mut c_void = ptr::null_mut();
                let mut val_len: u32 = 0;
                if VerQueryValueW(
                    data.as_ptr().cast(),
                    PCWSTR(query_w.as_ptr()),
                    &mut val_ptr,
                    &mut val_len,
                )
                .as_bool()
                    && !val_ptr.is_null()
                    && val_len > 0
                {
                    let slice = std::slice::from_raw_parts(val_ptr.cast::<u16>(), val_len as usize);
                    let nul = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                    let text = String::from_utf16_lossy(&slice[..nul]);
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn resolve_app_icon(
    top_hwnd: HWND,
    real_hwnd: HWND,
    aumid: Option<&str>,
    exe_path: &str,
    is_uwp_host: bool,
    target_px: u32,
    wic: Option<&IWICImagingFactory>,
    cache: &mut LruCache<IconCacheKey, CachedIcon>,
) -> Option<CachedIcon> {
    let wic = wic?;

    // 1. UWP / Store / Packaged apps: extract crisp icon from shell:AppsFolder\<AUMID> at target_px.
    if let Some(id) = aumid {
        let key = IconCacheKey::Aumid(id.to_ascii_lowercase(), target_px);
        if let Some(hit) = cache.get(&key) {
            return Some(hit.clone());
        }
        let parsing = format!("shell:AppsFolder\\{id}");
        if let Some(img) = extract_shell_item_icon(&parsing, target_px, wic) {
            let dominant_color = extract_dominant_color(&img);
            let entry = CachedIcon {
                image: Arc::new(img),
                dominant_color,
            };
            cache.insert(key, entry.clone());
            return Some(entry);
        }
    }

    let exe_lower = exe_path.to_ascii_lowercase();

    // 2. Active window's own HICON (handles PWAs, custom-icon windows, Java/Electron) via
    //    SendMessageTimeoutW with SMTO_ABORTIFHUNG so a hung window never blocks.
    if !is_uwp_host {
        if let Some(hicon) = query_window_hicon_nonblocking(top_hwnd, target_px)
            .or_else(|| {
                if real_hwnd != top_hwnd {
                    query_window_hicon_nonblocking(real_hwnd, target_px)
                } else {
                    None
                }
            })
        {
            let key = IconCacheKey::WindowIcon(exe_lower.clone(), hicon.0 as isize, target_px);
            if let Some(hit) = cache.get(&key) {
                return Some(hit.clone());
            }
            if let Some(img) = hicon_to_image_data(hicon, target_px, wic) {
                let dominant_color = extract_dominant_color(&img);
                let entry = CachedIcon {
                    image: Arc::new(img),
                    dominant_color,
                };
                cache.insert(key, entry.clone());
                return Some(entry);
            }
        }
    }

    // 3. Executable icon at exact target_px via PrivateExtractIconsW or IShellItemImageFactory.
    if !exe_path.is_empty() {
        let key = IconCacheKey::Exe(exe_lower, target_px);
        if let Some(hit) = cache.get(&key) {
            return Some(hit.clone());
        }
        let img = extract_exe_icon(exe_path, target_px, wic)
            .or_else(|| extract_shell_item_icon(exe_path, target_px, wic));
        if let Some(img) = img {
            let dominant_color = extract_dominant_color(&img);
            let entry = CachedIcon {
                image: Arc::new(img),
                dominant_color,
            };
            cache.insert(key, entry.clone());
            return Some(entry);
        }
    }

    // 4. Last-resort window icon for UWP host if AUMID & exe both yielded nothing.
    if is_uwp_host {
        if let Some(hicon) = query_window_hicon_nonblocking(top_hwnd, target_px) {
            if let Some(img) = hicon_to_image_data(hicon, target_px, wic) {
                let dominant_color = extract_dominant_color(&img);
                return Some(CachedIcon {
                    image: Arc::new(img),
                    dominant_color,
                });
            }
        }
    }

    None
}

fn query_window_hicon_nonblocking(hwnd: HWND, target_px: u32) -> Option<HICON> {
    if hwnd.0.is_null() {
        return None;
    }
    // Prefer ICON_BIG (32px+) when monitor scale > 100% so downscaling stays sharp instead of
    // upscaling a 16px small icon.
    let msg_order: [usize; 3] = if target_px > 16 {
        [ICON_BIG as usize, ICON_SMALL2 as usize, ICON_SMALL as usize]
    } else {
        [ICON_SMALL2 as usize, ICON_SMALL as usize, ICON_BIG as usize]
    };

    for kind in msg_order {
        let mut result: usize = 0;
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(kind),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                WM_GETICON_TIMEOUT_MS,
                Some(&mut result),
            )
        };
        if ok.0 != 0 && result != 0 {
            return Some(HICON(result as *mut c_void));
        }
    }

    // Window class icon (read directly from kernel class struct; never blocks).
    let class_order = if target_px > 16 {
        [GCLP_HICON, GCLP_HICONSM]
    } else {
        [GCLP_HICONSM, GCLP_HICON]
    };
    for idx in class_order {
        let raw = unsafe { GetClassLongPtrW(hwnd, idx) };
        if raw != 0 {
            return Some(HICON(raw as *mut c_void));
        }
    }
    None
}

fn extract_exe_icon(
    exe_path: &str,
    target_px: u32,
    wic: &IWICImagingFactory,
) -> Option<ImageData> {
    let encoded: Vec<u16> = exe_path.encode_utf16().collect();
    if encoded.is_empty() || encoded.len() >= 260 {
        return None;
    }
    let mut wide = [0u16; 260];
    wide[..encoded.len()].copy_from_slice(&encoded);
    let mut icons = [HICON::default()];
    let mut icon_id = 0u32;
    let count = unsafe {
        PrivateExtractIconsW(
            &wide,
            0,
            target_px as i32,
            target_px as i32,
            Some(&mut icons),
            Some(&mut icon_id),
            0,
        )
    };
    if count == 0 || count == u32::MAX || icons[0].0.is_null() {
        return None;
    }
    let hicon = icons[0];
    let img = hicon_to_image_data(hicon, target_px, wic);
    let _ = unsafe { DestroyIcon(hicon) };
    img
}

pub(crate) fn extract_shell_item_icon(
    parsing_name: &str,
    target_px: u32,
    wic: &IWICImagingFactory,
) -> Option<ImageData> {
    let wide: Vec<u16> = parsing_name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let sz = SIZE {
            cx: target_px as i32,
            cy: target_px as i32,
        };
        let hbitmap = factory
            .GetImage(sz, SIIGBF_ICONONLY)
            .or_else(|_| factory.GetImage(sz, SIIGBF_RESIZETOFIT))
            .ok()?;
        let img = hbitmap_to_image_data(hbitmap, target_px, wic);
        let _ = DeleteObject(hbitmap);
        img
    }
}

pub(crate) fn hicon_to_image_data(hicon: HICON, target_px: u32, wic: &IWICImagingFactory) -> Option<ImageData> {
    unsafe {
        let bmp = wic.CreateBitmapFromHICON(hicon).ok()?;
        let src: IWICBitmapSource = windows::core::Interface::cast(&bmp).ok()?;
        wic_source_to_pbgra(&src, target_px, wic)
    }
}

fn hbitmap_to_image_data(
    hbitmap: HBITMAP,
    target_px: u32,
    wic: &IWICImagingFactory,
) -> Option<ImageData> {
    unsafe {
        let bmp = wic
            .CreateBitmapFromHBITMAP(hbitmap, None, WICBitmapUseAlpha)
            .ok()?;
        let src: IWICBitmapSource = windows::core::Interface::cast(&bmp).ok()?;
        let img = wic_source_to_pbgra(&src, target_px, wic)?;
        // Legacy 24bpp icons stored in 32bpp DIBs can carry alpha=0 on every pixel.
        let any_alpha = img.pbgra.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
        if any_alpha {
            return Some(img);
        }
        let bmp_opaque = wic
            .CreateBitmapFromHBITMAP(hbitmap, None, WICBitmapIgnoreAlpha)
            .ok()?;
        let src_opaque: IWICBitmapSource = windows::core::Interface::cast(&bmp_opaque).ok()?;
        wic_source_to_pbgra(&src_opaque, target_px, wic)
    }
}

unsafe fn wic_source_to_pbgra(
    source: &IWICBitmapSource,
    target_px: u32,
    wic: &IWICImagingFactory,
) -> Option<ImageData> {
    let mut w = 0u32;
    let mut h = 0u32;
    source.GetSize(&mut w, &mut h).ok()?;
    if w == 0 || h == 0 {
        return None;
    }

    let scaled: IWICBitmapSource = if w != target_px || h != target_px {
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(source, target_px, target_px, WICBitmapInterpolationModeFant)
            .ok()?;
        windows::core::Interface::cast(&scaler).ok()?
    } else {
        source.clone()
    };

    let converter = wic.CreateFormatConverter().ok()?;
    converter
        .Initialize(
            &scaled,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;

    let stride = target_px.checked_mul(4)?;
    let byte_len = (stride as usize).checked_mul(target_px as usize)?;
    let mut pbgra = vec![0u8; byte_len];
    converter.CopyPixels(ptr::null(), stride, &mut pbgra).ok()?;

    Some(ImageData {
        width: target_px,
        height: target_px,
        pbgra,
    })
}

/// Computes the dominant chromatic tint of an icon's premultiplied BGRA32 pixels.
/// Returns [`FALLBACK_GLOW_COLOR`] for monochrome, near-neutral, or transparent icons.
pub fn extract_dominant_color(image: &ImageData) -> D2D1_COLOR_F {
    if image.width == 0 || image.height == 0 || image.pbgra.len() < 4 {
        return FALLBACK_GLOW_COLOR;
    }

    const BINS: usize = 24;
    let mut bin_weight = [0.0f64; BINS];
    let mut bin_r = [0.0f64; BINS];
    let mut bin_g = [0.0f64; BINS];
    let mut bin_b = [0.0f64; BINS];

    let mut opaque_count = 0usize;
    let mut chromatic_count = 0usize;

    for px in image.pbgra.as_chunks::<4>().0 {
        let a = px[3];
        if a < 64 {
            continue;
        }
        opaque_count += 1;

        // Unpremultiply BGRA -> straight sRGB 0..=1.
        let a_f = a as f32 / 255.0;
        let b = (px[0] as f32 / 255.0 / a_f).clamp(0.0, 1.0);
        let g = (px[1] as f32 / 255.0 / a_f).clamp(0.0, 1.0);
        let r = (px[2] as f32 / 255.0 / a_f).clamp(0.0, 1.0);

        let max_c = r.max(g).max(b);
        let min_c = r.min(g).min(b);
        let delta = max_c - min_c;
        let sat = if max_c > 1e-5 { delta / max_c } else { 0.0 };
        let val = max_c;

        // Skip neutral blacks, greys, and near-white highlights so brand hues win cleanly.
        if sat < 0.18 || val < 0.15 || (val > 0.94 && sat < 0.24) {
            continue;
        }
        chromatic_count += 1;

        let hue = if delta <= 1e-5 {
            0.0
        } else if (max_c - r).abs() < 1e-5 {
            60.0 * (((g - b) / delta).rem_euclid(6.0))
        } else if (max_c - g).abs() < 1e-5 {
            60.0 * (((b - r) / delta) + 2.0)
        } else {
            60.0 * (((r - g) / delta) + 4.0)
        };

        let bin = ((hue / 360.0) * BINS as f32).floor() as usize % BINS;
        // Weight vivid mid-bright pixels strongly over dark anti-aliased fringes.
        let brightness_w = 1.0 - (val - 0.65).abs().min(0.65);
        let w = (a_f as f64) * (0.25 + 0.75 * sat as f64) * (0.4 + 0.6 * brightness_w as f64);

        bin_weight[bin] += w;
        bin_r[bin] += r as f64 * w;
        bin_g[bin] += g as f64 * w;
        bin_b[bin] += b as f64 * w;
    }

    if opaque_count == 0 || chromatic_count == 0 || chromatic_count * 20 < opaque_count {
        return FALLBACK_GLOW_COLOR;
    }

    // Pick the strongest hue bin and blend with its immediate neighbours for smooth hue transitions.
    let mut best_bin = 0usize;
    let mut best_score = -1.0f64;
    for i in 0..BINS {
        let prev = (i + BINS - 1) % BINS;
        let next = (i + 1) % BINS;
        let score = bin_weight[i] + 0.35 * (bin_weight[prev] + bin_weight[next]);
        if score > best_score {
            best_score = score;
            best_bin = i;
        }
    }

    let prev = (best_bin + BINS - 1) % BINS;
    let next = (best_bin + 1) % BINS;
    let total_w = bin_weight[best_bin] + 0.5 * bin_weight[prev] + 0.5 * bin_weight[next];
    if total_w <= 1e-6 {
        return FALLBACK_GLOW_COLOR;
    }

    let r = ((bin_r[best_bin] + 0.5 * bin_r[prev] + 0.5 * bin_r[next]) / total_w).clamp(0.0, 1.0)
        as f32;
    let g = ((bin_g[best_bin] + 0.5 * bin_g[prev] + 0.5 * bin_g[next]) / total_w).clamp(0.0, 1.0)
        as f32;
    let b = ((bin_b[best_bin] + 0.5 * bin_b[prev] + 0.5 * bin_b[next]) / total_w).clamp(0.0, 1.0)
        as f32;

    D2D1_COLOR_F { r, g, b, a: 1.0 }
}

/// Sanitizes untrusted text (e.g. window titles or file descriptions) into a single clean line.
pub fn sanitize_untrusted_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    let mut prev_space = true;
    let mut count = 0usize;
    for ch in raw.chars() {
        let is_ws = ch.is_control() || ch.is_whitespace();
        if is_ws {
            if !prev_space && count < max_chars {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
        } else {
            if count >= max_chars {
                break;
            }
            out.push(ch);
            count += 1;
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Formats a process stem into a clean fallback app name when `FileDescription` is absent.
pub fn fallback_app_name_from_stem(stem: &str) -> String {
    sanitize_untrusted_text(stem, MAX_APP_NAME_CHARS)
}

/// Formats the floating active-app tooltip text: `"App Name · Window Title"` (single line).
/// Avoids redundant `"App · App"` when both sides match case-insensitively.
pub fn format_app_tooltip(app_name: &str, window_title: &str) -> String {
    let name = sanitize_untrusted_text(app_name, MAX_APP_NAME_CHARS);
    let title = sanitize_untrusted_text(window_title, MAX_TITLE_CHARS);
    match (name.is_empty(), title.is_empty()) {
        (true, true) => String::new(),
        (false, true) => name,
        (true, false) => title,
        (false, false) => {
            if name.eq_ignore_ascii_case(&title) {
                name
            } else {
                format!("{name} · {title}")
            }
        }
    }
}

pub(crate) fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len > 0 {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        String::new()
    }
}

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; MAX_TITLE_CHARS + 1];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if len > 0 {
        let count = (len as usize).min(MAX_TITLE_CHARS);
        String::from_utf16_lossy(&buf[..count])
    } else {
        String::new()
    }
}

fn process_image_path(pid: u32) -> String {
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return String::new();
    };

    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    }
    .is_ok();
    let _ = unsafe { CloseHandle(handle) };

    if !ok || len == 0 {
        return String::new();
    }

    String::from_utf16_lossy(&buf[..len as usize])
}

fn exe_stem(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn process_stem(pid: u32) -> String {
    exe_stem(&process_image_path(pid))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_rgba_image(w: u32, h: u32, r: u8, g: u8, b: u8, a: u8) -> ImageData {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            rgba.extend_from_slice(&[r, g, b, a]);
        }
        ImageData::from_rgba(w, h, &rgba).expect("valid rgba image")
    }

    #[test]
    fn icon_px_for_dpi_scales_cleanly_at_100_125_150_200() {
        assert_eq!(icon_px_for_dpi(96), 16);
        assert_eq!(icon_px_for_dpi(120), 20);
        assert_eq!(icon_px_for_dpi(144), 24);
        assert_eq!(icon_px_for_dpi(192), 32);
        assert_eq!(icon_px_for_dpi(0), 16);
    }

    #[test]
    fn format_app_tooltip_handles_pairs_duplicates_empty_and_untrusted_control_chars() {
        assert_eq!(
            format_app_tooltip("Visual Studio Code", "bar.rs — Margin"),
            "Visual Studio Code · bar.rs — Margin"
        );
        // Avoid redundant "Calculator · Calculator"
        assert_eq!(format_app_tooltip("Calculator", "Calculator"), "Calculator");
        assert_eq!(format_app_tooltip("Settings", "settings"), "Settings");
        // Missing side
        assert_eq!(format_app_tooltip("Spotify", ""), "Spotify");
        assert_eq!(format_app_tooltip("", "Untitled"), "Untitled");
        assert_eq!(format_app_tooltip("   ", "\r\n\t"), "");
        // Untrusted control characters & newlines are flattened cleanly into one line
        assert_eq!(
            format_app_tooltip("  Firefox\t ", "Page\r\nTitle\0With\x07Controls  "),
            "Firefox · Page Title With Controls"
        );
        // Vietnamese and Unicode preserved intact
        assert_eq!(
            format_app_tooltip("Ghi chú", "Tiếng Việt — Phở Hà Nội"),
            "Ghi chú · Tiếng Việt — Phở Hà Nội"
        );
    }

    #[test]
    fn sanitize_untrusted_text_caps_length_without_splitting_utf8() {
        let input = "ệ".repeat(600);
        let out = sanitize_untrusted_text(&input, MAX_TITLE_CHARS);
        assert_eq!(out.chars().count(), MAX_TITLE_CHARS);
    }

    #[test]
    fn dominant_color_extracts_brand_hue_and_falls_back_to_grey_for_monochrome() {
        // Chromatic blue icon (like VS Code)
        let blue = solid_rgba_image(16, 16, 0x00, 0x7A, 0xCC, 255);
        let c_blue = extract_dominant_color(&blue);
        assert!(c_blue.b > 0.7 && c_blue.r < 0.15, "expected blue tint, got {c_blue:?}");

        // Chromatic green icon (like Spotify) with semi-transparent pixels (tests unpremultiply)
        let green = solid_rgba_image(16, 16, 0x1D, 0xB9, 0x54, 180);
        let c_green = extract_dominant_color(&green);
        assert!(c_green.g > 0.65 && c_green.r < 0.2, "expected green tint, got {c_green:?}");

        // Mostly white icon with a vivid orange emblem (brand colour must beat white background)
        let mut rgba = vec![255u8; 16 * 16 * 4];
        for y in 4..12 {
            for x in 4..12 {
                let idx = (y * 16 + x) * 4;
                rgba[idx] = 0xF2;
                rgba[idx + 1] = 0x65;
                rgba[idx + 2] = 0x22;
                rgba[idx + 3] = 255;
            }
        }
        let emblem = ImageData::from_rgba(16, 16, &rgba).unwrap();
        let c_orange = extract_dominant_color(&emblem);
        assert!(
            c_orange.r > 0.85 && c_orange.g > 0.3 && c_orange.b < 0.25,
            "expected orange emblem tint, got {c_orange:?}"
        );

        // Pure monochrome icons (white, grey, black) -> grey fallback
        for shade in [0u8, 64, 140, 220, 255] {
            let mono = solid_rgba_image(16, 16, shade, shade, shade, 255);
            assert_eq!(extract_dominant_color(&mono), FALLBACK_GLOW_COLOR);
        }

        // Fully transparent icon -> grey fallback
        let transparent = solid_rgba_image(16, 16, 255, 0, 0, 0);
        assert_eq!(extract_dominant_color(&transparent), FALLBACK_GLOW_COLOR);
    }

    #[test]
    fn bounded_lru_cache_evicts_oldest_and_promotes_hits() {
        let mut cache = LruCache::new(3);
        cache.insert("a", 1);
        cache.insert("b", 2);
        cache.insert("c", 3);
        assert_eq!(cache.len(), 3);

        // Touch "a" so "b" becomes least recently used.
        assert_eq!(cache.get(&"a"), Some(&1));
        cache.insert("d", 4);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(&"b"), None);
        assert_eq!(cache.get(&"a"), Some(&1));
        assert_eq!(cache.get(&"c"), Some(&3));
        assert_eq!(cache.get(&"d"), Some(&4));
    }

    #[test]
    fn foreground_classification_ignores_own_and_transient_windows_and_clears_bare_desktop() {
        // Own Margin windows (bar, tooltip, island, widgets) must NEVER become the active app.
        assert_eq!(
            classify_foreground_window(false, true, "MarginNativeUiLayeredWindow"),
            ForegroundAction::Ignore
        );
        assert_eq!(
            classify_foreground_window(false, true, "Chrome_WidgetWin_1"),
            ForegroundAction::Ignore
        );

        // Bare desktop / taskbar / null foreground clear the active app so pill hides cleanly.
        assert_eq!(classify_foreground_window(true, false, ""), ForegroundAction::Clear);
        for desktop_class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "SHELLDLL_DefView",
            "SysListView32",
        ] {
            assert_eq!(
                classify_foreground_window(false, false, desktop_class),
                ForegroundAction::Clear,
                "class {desktop_class} must clear active app"
            );
        }

        // Transient shell popups and menus must not hijack or clear the active app.
        for transient_class in [
            "ApplicationManager_DesktopShellWindow",
            "NotifyIconOverflowWindow",
            "TopLevelWindowForOverflowXamlIsland",
            "Shell_InputSwitchTopLevelWindow",
            "ForegroundStaging",
            "#32768",
        ] {
            assert_eq!(
                classify_foreground_window(false, false, transient_class),
                ForegroundAction::Ignore,
                "class {transient_class} must be ignored"
            );
        }

        // Real application windows are tracked normally.
        assert_eq!(
            classify_foreground_window(false, false, "Chrome_WidgetWin_1"),
            ForegroundAction::Track
        );
        assert_eq!(
            classify_foreground_window(false, false, "Notepad"),
            ForegroundAction::Track
        );
    }
}
