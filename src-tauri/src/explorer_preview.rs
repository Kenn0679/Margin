use std::cell::{Cell, RefCell};
use std::io::Read;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{Interface, Result, VARIANT};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ui::{draw::Painter, surface::ImageData, tokens::Theme, window::*, Rect, Size};

pub const TIMER: usize = 0x4e1b;
/// One Explorer query at a time; a busy Explorer must never stall Margin's main thread.
static BUSY: AtomicBool = AtomicBool::new(false);
thread_local! {
    static HOOK: Cell<HHOOK> = const { Cell::new(HHOOK(std::ptr::null_mut())) };
    static SELECTED: RefCell<Option<(isize, isize, PathBuf)>> = const { RefCell::new(None) };
    static PREVIEW: RefCell<Option<(SurfaceWindow, PathBuf, crate::config::Material)>> = const { RefCell::new(None) };
    static SWALLOWED: Cell<Option<u32>> = const { Cell::new(None) };
}

fn preview_class(focus: &str, shell_view: bool, edit: bool) -> bool {
    shell_view && !edit && matches!(focus, "DirectUIHWND" | "SysListView32")
}

fn focus() -> Option<(HWND, HWND)> {
    let explorer = unsafe { GetForegroundWindow() };
    let top_class = crate::active_window::window_class_name(explorer);
    if !is_explorer(&top_class) { return None; }
    let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..GUITHREADINFO::default() };
    unsafe { GetGUIThreadInfo(0, &mut info) }.ok()?;
    let field = info.hwndFocus;
    let class = crate::active_window::window_class_name(field);
    if !matches!(class.as_str(), "DirectUIHWND" | "SysListView32") || !info.hwndCaret.is_invalid() {
        return None;
    }
    let mut parent = field;
    let mut in_view = false;
    for _ in 0..20 {
        if parent == explorer { return preview_class(&class, in_view, false).then_some((explorer, field)); }
        let class = crate::active_window::window_class_name(parent);
        if class.eq_ignore_ascii_case("Edit") { return None; }
        in_view |= class == "SHELLDLL_DefView";
        parent = unsafe { GetParent(parent) }.ok()?;
    }
    None
}

fn selection(explorer: HWND) -> Option<PathBuf> {
    unsafe {
        let shell: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).ok()?;
        for index in 0..shell.Count().ok()?.min(64) {
            let Ok(item) = shell.Item(&VARIANT::from(index)) else { continue };
            let Ok(browser) = item.cast::<IWebBrowserApp>() else { continue };
            if browser.HWND().ok()?.0 != explorer.0 as isize { continue; }
            let provider: IServiceProvider = item.cast().ok()?;
            let top: IShellBrowser = provider.QueryService(&SID_STopLevelBrowser).ok()?;
            let view: IFolderView2 = top.QueryActiveShellView().ok()?.cast().ok()?;
            let list = view.GetSelection(false).ok()?;
            let item = list.GetItemAt(0).ok()?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = PathBuf::from(std::ffi::OsString::from_wide(name.as_wide()));
            CoTaskMemFree(Some(name.0.cast()));
            return path.is_file().then_some(path);
        }
    }
    None
}

pub fn configure() {
    let enabled = crate::config::current_payload().config.tools.explorer_preview;
    if enabled == !HOOK.get().is_invalid() { return; }
    if !enabled { stop(); return; }
    let hook = unsafe { GetModuleHandleW(None).and_then(|module| SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module, 0)) };
    if let Ok(hook) = hook {
        HOOK.set(hook);
        foreground(unsafe { GetForegroundWindow() });
    }
}

fn is_explorer(class: &str) -> bool {
    matches!(class, "CabinetWClass" | "ExploreWClass")
}

/// Explorer's selection is only worth polling while Explorer is in front.
pub fn foreground(hwnd: HWND) {
    if HOOK.get().is_invalid() { return; }
    let dispatcher = crate::app::dispatcher_window();
    if is_explorer(&crate::active_window::window_class_name(hwnd)) {
        unsafe { SetTimer(dispatcher, TIMER, 250, None); }
    } else {
        let _ = unsafe { KillTimer(dispatcher, TIMER) };
    }
    refresh();
}

pub fn stop() {
    let hook = HOOK.replace(HHOOK::default());
    if !hook.is_invalid() { let _ = unsafe { UnhookWindowsHookEx(hook) }; }
    let _ = unsafe { KillTimer(crate::app::dispatcher_window(), TIMER) };
    SELECTED.with(|s| s.borrow_mut().take());
    close();
}

pub fn refresh() {
    let Some((root, control)) = focus() else {
        SELECTED.with(|s| *s.borrow_mut() = None);
        close();
        return;
    };
    if BUSY.swap(true, Ordering::SeqCst) { return; }
    let (root, control) = (root.0 as isize, control.0 as isize);
    // COM calls into Explorer run on a worker; the result is posted back to the main thread.
    let spawned = std::thread::Builder::new().name("margin-explorer-selection".into()).spawn(move || {
        let path = unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let path = selection(HWND(root as *mut std::ffi::c_void));
            if com { CoUninitialize(); }
            path
        };
        let _ = crate::app::AppHandle.run_on_main_thread(move || {
            BUSY.store(false, Ordering::SeqCst);
            // The answer is only valid while the same Explorer control still has focus.
            let current = focus().map(|(root, control)| (root.0 as isize, control.0 as isize));
            let path = path.filter(|_| !HOOK.get().is_invalid() && current == Some((root, control))).map(|path| (root, control, path));
            if path.is_none() { close(); }
            SELECTED.with(|s| *s.borrow_mut() = path);
        });
    });
    if spawned.is_err() { BUSY.store(false, Ordering::SeqCst); }
}

unsafe extern "system" fn on_key(code: i32, msg: WPARAM, data: LPARAM) -> LRESULT {
    if code < 0 || data.0 == 0 { return CallNextHookEx(None, code, msg, data); }
    let key = (*(data.0 as *const KBDLLHOOKSTRUCT)).vkCode;
    if msg.0 as u32 == WM_KEYUP && SWALLOWED.get() == Some(key) {
        SWALLOWED.set(None);
        return LRESULT(1);
    }
    if msg.0 as u32 == WM_KEYDOWN && matches!(key, 0x1b | 0x20 | 0x25 | 0x26 | 0x27 | 0x28) {
        let preview = PREVIEW.with(|s| s.borrow().is_some());
        let parents_match = focus().and_then(|(root, control)| {
            SELECTED.with(|s| s.borrow().as_ref().filter(|(a, b, _)| *a == root.0 as isize && *b == control.0 as isize).map(|_| ()))
        });
        if (preview || key == 0x20 && parents_match.is_some()) && focus().is_some() {
            let _ = crate::app::AppHandle.run_on_main_thread(move || action(key));
            SWALLOWED.set(Some(key));
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, msg, data)
}

fn action(key: u32) {
    let current = PREVIEW.with(|s| s.borrow().as_ref().map(|(_, path, _)| path.clone()));
    match (key, current) {
        (0x1b | 0x20, Some(_)) => close(),
        (0x20, None) => {
            // The cached selection (at most one poll old) avoids a COM call on the main thread.
            let cached = SELECTED.with(|s| s.borrow().as_ref().map(|(_, _, path)| path.clone()));
            if let Some(path) = cached { show(path); }
        }
        (0x25..=0x28, Some(path)) => {
            let Some(parent) = path.parent() else { return };
            let Ok(entries) = std::fs::read_dir(parent) else { return };
            let mut files: Vec<_> = entries.flatten().take(1024).filter_map(|entry| entry.file_type().ok()?.is_file().then(|| entry.path())).collect();
            files.sort();
            let Some(current) = files.iter().position(|file| *file == path) else { return };
            let step = if matches!(key, 0x25 | 0x26) { -1 } else { 1 };
            if let Some(file) = files.get(current.saturating_add_signed(step)) { show(file.clone()); }
        }
        _ => {}
    }
}

fn close() { PREVIEW.with(|s| s.borrow_mut().take()); }

struct View { theme: Theme, title: String, text: Vec<String>, image: Option<ImageData> }
impl WindowHandler for View {
    fn supports_liquid_glass(&self) -> bool {
        true
    }

    fn paint(&mut self, p: &mut Painter<'_>, hits: &mut HitMap, ctx: &mut WindowCtx<'_>) -> Result<()> {
        let full = Rect::from_size(ctx.logical_size.width, ctx.logical_size.height);
        if ctx.has_composition_backdrop() {
            if self.theme.palette.material == crate::config::Material::Glass {
                ctx.set_backdrop_shape(full, 14.0);
            }
            ctx.set_region_spec(full, 14.0, None);
        }
        p.fill_and_stroke_rounded_rect(full, 14.0, crate::ui::panels::search::launcher_fill(&self.theme.palette), self.theme.palette.line)?;
        crate::ui::panels::line(p, &self.theme, Rect::new(16.0, 12.0, full.width-32.0, 30.0), &self.title, false)?;
        if let Some(image) = &self.image {
            let scale = ((full.width - 32.0) / image.width as f32).min((full.height - 60.0) / image.height as f32);
            let w = image.width as f32 * scale;
            let h = image.height as f32 * scale;
            p.draw_image(image, Rect::new((full.width-w)/2.0, 46.0, w, h), 0.0)?;
        } else {
            for (i, text) in self.text.iter().take(16).enumerate() {
                crate::ui::panels::line(p, &self.theme, Rect::new(16.0, 48.0 + i as f32 * 25.0, full.width-32.0, 24.0), text, false)?;
            }
        }
        hits.push_rounded(0, full, 14.0, CursorKind::Arrow);
        Ok(())
    }
}

fn show(path: PathBuf) {
    let Some(graphics) = crate::ui::surface::shared_graphics() else { return };
    let Some(mon) = crate::edit_mode::target_monitor() else { return };
    let title = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
    let kind = path.extension().and_then(|ext| ext.to_str()).unwrap_or("").to_ascii_lowercase();
    let image = if matches!(kind.as_str(), "jpg" | "jpeg" | "png" | "bmp" | "gif" | "webp") {
        read_bounded(&path, 16 * 1024 * 1024).and_then(|bytes| graphics.decode_image(&bytes).ok())
    } else { None };
    let text = if matches!(kind.as_str(), "txt" | "md" | "csv" | "log" | "ini") {
        read_bounded(&path, 64 * 1024).map(|bytes| String::from_utf8_lossy(&bytes).lines().take(16).map(str::to_owned).collect()).unwrap_or_default()
    } else {
        vec![format!("{} file", kind.to_uppercase()),
            format!("{} bytes", std::fs::metadata(&path).map(|item| item.len()).unwrap_or(0))]
    };
    let scale = crate::ui::DpiScale::from_dpi(mon.dpi);
    let size = Size::new(560.0, 460.0);
    use crate::ui::tokens::Theme;
    let config = WindowConfig { title: "Margin File Preview".into(), mode: WindowMode::Topmost,
        position_px: POINT { x: (mon.bounds.left + mon.bounds.right - scale.dip_to_px(size.width))/2,
            y: (mon.bounds.top + mon.bounds.bottom - scale.dip_to_px(size.height))/2 },
        logical_size: size, dpi: mon.dpi, visible: true };
    let theme = Theme::from_config(&crate::config::current_payload().config);
    close();
    if let Ok(window) = SurfaceWindow::create_for_material(theme.palette.material, graphics, config, || View {
        theme,
        title: title.clone(),
        text: text.clone(),
        image: image.clone(),
    }) {
        PREVIEW.with(|s| *s.borrow_mut() = Some((window, path, theme.palette.material)));
    }
}

/// Requests a coalesced repaint for an open Explorer preview when using Glass (main thread).
pub(crate) fn redraw_glass() -> bool {
    PREVIEW.with(|slot| {
        let Ok(guard) = slot.try_borrow() else {
            return false;
        };
        let Some((window, _, material)) = guard.as_ref() else {
            return false;
        };
        if *material == crate::config::Material::Glass {
            window.request_redraw();
            true
        } else {
            false
        }
    })
}

fn read_bounded(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn space_is_reserved_for_verified_list_controls() {
        assert!(preview_class("DirectUIHWND", true, false));
        assert!(preview_class("SysListView32", true, false));
        assert!(!preview_class("Edit", true, false));
        assert!(!preview_class("DirectUIHWND", false, false));
        assert!(!preview_class("DirectUIHWND", true, true));
    }
}
