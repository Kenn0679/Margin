//! Edit Widgets mode: the only state in which desktop widget cards move and resize.
//!
//! Toggled by a global hotkey (`[widgets] edit_hotkey`, default Alt+E), the bar's right-click menu
//! and the tray. While editing, a small "Done" button sits at the top of the primary work area and
//! Esc is registered as a hotkey too; either leaves the mode. The state is runtime-only: Margin
//! always starts with cards locked.
//!
//! Everything here runs on the main thread. Win32 callbacks (hotkey, Done click, bar menu)
//! never act inline: they post the change through `run_on_main_thread`, so no `RefCell` borrow of a
//! card, the bar or this module is held when the mode flips.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, OnceLock};

use crate::app::AppHandle;
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, PostMessageW,
    RegisterClassExW, SetForegroundWindow, TrackPopupMenu, HWND_MESSAGE, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_HOTKEY, WM_NULL, WNDCLASSEXW,
};

use crate::config::{self, WidgetsConfig};
use crate::logger;
use crate::monitor;
use crate::ui::draw::Painter;
use crate::ui::fonts::{TextAlign, TextOptions};
use crate::ui::surface::shared_graphics;
use crate::ui::tokens::{FontWeight, Theme, TypeStyle};
use crate::ui::window::{
    CursorKind, HitMap, LayeredWindow, PointerEvent, WindowConfig, WindowCtx, WindowHandler,
    WindowMode,
};
use crate::ui::{Rect, Size};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static APP: OnceLock<AppHandle> = OnceLock::new();
static REGISTER_CLASS: Once = Once::new();

const HOTKEY_CLASS: PCWSTR = w!("MarginEditModeHotkeys");
const HOTKEY_TOGGLE: i32 = 1;
const HOTKEY_ESC: i32 = 2;
const MENU_EDIT_WIDGETS: usize = 1;
const MENU_SETTINGS: usize = 2;
const MENU_QUIT: usize = 3;

const DONE_SIZE: Size = Size::new(64.0, 28.0);
const DONE_RADIUS: f32 = 10.0;
const DONE_TOP_GAP: f64 = 12.0;
const HIT_DONE: u32 = 1;

struct MainState {
    hotkey_hwnd: HWND,
    /// The registered toggle hotkey (`(modifiers, vk)`), if registration succeeded.
    toggle: Option<(u32, u32)>,
    done: Option<LayeredWindow>,
}

thread_local! {
    static STATE: RefCell<Option<MainState>> = const { RefCell::new(None) };
}

/// True while Edit Widgets mode is on. Readable from any thread.
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

/// Creates the hotkey window and registers the toggle hotkey (main thread, once at startup).
pub fn init(app: AppHandle, cfg: &WidgetsConfig) {
    let _ = APP.set(app);
    let hwnd = match create_hotkey_window() {
        Ok(h) => h,
        Err(e) => {
            logger::error(format!("edit_mode: hotkey window failed: {e}"));
            HWND::default()
        }
    };
    let toggle = register_toggle(hwnd, &cfg.edit_hotkey);
    STATE.with(|s| {
        *s.borrow_mut() = Some(MainState {
            hotkey_hwnd: hwnd,
            toggle,
            done: None,
        })
    });
}

/// Re-registers the toggle hotkey after `[widgets] edit_hotkey` changed (main thread).
pub fn apply_config(cfg: &WidgetsConfig) {
    if !cfg.cards_shown() && is_active() {
        set(false);
    }
    let wanted = config::parse_hotkey(&cfg.edit_hotkey).ok();
    STATE.with(|s| {
        let mut guard = s.borrow_mut();
        let Some(st) = guard.as_mut() else {
            return;
        };
        if st.toggle == wanted || st.hotkey_hwnd.is_invalid() {
            return;
        }
        if st.toggle.take().is_some() {
            let _ = unsafe { UnregisterHotKey(st.hotkey_hwnd, HOTKEY_TOGGLE) };
        }
        st.toggle = register_toggle(st.hotkey_hwnd, &cfg.edit_hotkey);
    });
}

/// Turns Edit Widgets mode on or off (main thread only).
pub fn set(on: bool) {
    // Zen Rail (or widgets off) has no desktop cards to edit.
    if on && !config::current_payload().config.widgets.cards_shown() {
        return;
    }
    if ACTIVE.swap(on, Ordering::SeqCst) == on {
        return;
    }
    logger::info(format!("edit_mode: {}", if on { "on" } else { "off" }));
    if on {
        crate::dock::yield_escape();
    }
    if !on {
        let _ = crate::widgets::cancel_active_drag("edit mode off");
    }
    crate::ui::widgets::set_edit_mode_on_main_thread(on);

    let done = if on { create_done_button() } else { None };
    let old_done = STATE.with(|s| {
        let mut guard = s.borrow_mut();
        let st = guard.as_mut()?;
        if !st.hotkey_hwnd.is_invalid() {
            unsafe {
                if on {
                    // Esc is global only while editing; MOD_NOREPEAT keeps a held key to one press.
                    if let Err(e) =
                        RegisterHotKey(st.hotkey_hwnd, HOTKEY_ESC, MOD_NOREPEAT, VK_ESCAPE.0 as u32)
                    {
                        logger::warn(format!("edit_mode: Esc hotkey unavailable: {e}"));
                    }
                } else {
                    let _ = UnregisterHotKey(st.hotkey_hwnd, HOTKEY_ESC);
                }
            }
        }
        std::mem::replace(&mut st.done, done)
    });
    // Destroy the old Done window outside the borrow.
    drop(old_done);
    crate::settings::edit_mode_changed();
}

/// Posts `set(on)` to the main thread (any thread, and safe inside Win32 callbacks).
pub fn request_set(on: bool) {
    if let Some(app) = APP.get() {
        let _ = app.run_on_main_thread(move || set(on));
    }
}

/// Posts a toggle to the main thread (any thread, and safe inside Win32 callbacks).
pub fn request_toggle() {
    if let Some(app) = APP.get() {
        let _ = app.run_on_main_thread(|| set(!is_active()));
    }
}

/// Opens the bar's right-click menu ("Edit widgets") at `screen_pt`, deferred so the modal menu
/// loop never runs inside the bar window's event callback.
pub fn show_bar_menu(bar_hwnd: HWND, screen_pt: POINT) {
    let Some(app) = APP.get() else {
        return;
    };
    let raw = bar_hwnd.0 as isize;
    let _ = app.run_on_main_thread(move || {
        let hwnd = HWND(raw as *mut _);
        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let check = if is_active() { MF_CHECKED } else { MF_UNCHECKED };
            // Edit widgets moves Canvas cards; Zen Rail has none to move.
            let flags = if crate::config::current_payload().config.widgets.cards_shown() {
                MF_STRING | check
            } else {
                MF_STRING | MF_GRAYED
            };
            let _ = AppendMenuW(menu, flags, MENU_EDIT_WIDGETS, w!("Edit widgets"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, w!("Settings…"));
            // The tray icon is out of reach while the taskbar is hidden.
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit Margin"));
            // Without the foreground the menu would not close on an outside click.
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                screen_pt.x,
                screen_pt.y,
                0,
                hwnd,
                None,
            );
            let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            cmd.0 as usize
        };
        match cmd {
            MENU_EDIT_WIDGETS => set(!is_active()),
            MENU_SETTINGS => crate::settings::request_open(),
            MENU_QUIT => crate::tray::quit("bar menu"),
            _ => {}
        }
    });
}

fn register_toggle(hwnd: HWND, spec: &str) -> Option<(u32, u32)> {
    if hwnd.is_invalid() {
        return None;
    }
    let (mods, vk) = match config::parse_hotkey(spec) {
        Ok(v) => v,
        Err(e) => {
            logger::warn(format!("edit_mode: {e}"));
            return None;
        }
    };
    let flags = HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT;
    match unsafe { RegisterHotKey(hwnd, HOTKEY_TOGGLE, flags, vk) } {
        Ok(()) => {
            logger::info(format!("edit_mode: hotkey {spec} registered"));
            Some((mods, vk))
        }
        Err(e) => {
            logger::warn(format!(
                "edit_mode: hotkey {spec} is taken by another app ({e}); use the bar or tray menu"
            ));
            None
        }
    }
}

fn create_hotkey_window() -> Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        REGISTER_CLASS.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(hotkey_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: HOTKEY_CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            HOTKEY_CLASS,
            w!("Margin edit mode"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            hinst,
            None,
        )
    }
}

unsafe extern "system" fn hotkey_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_HOTKEY {
        match wparam.0 as i32 {
            HOTKEY_TOGGLE => request_toggle(),
            HOTKEY_ESC => request_set(false),
            _ => {}
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

// ---------------------------------------------------------------------------
// "Done" button
// ---------------------------------------------------------------------------

struct DoneHandler {
    theme: Theme,
    hovered: bool,
}

/// Paints the Done button: an accent pill with "Done" (also used by the gallery).
pub fn paint_done_button(painter: &Painter<'_>, theme: &Theme, hovered: bool) -> Result<()> {
    let pal = &theme.palette;
    let r = Rect::from_size(DONE_SIZE.width, DONE_SIZE.height);
    let fill = if hovered {
        crate::ui::tokens::with_alpha(pal.accent, 0.88)
    } else {
        pal.accent
    };
    painter.fill_rounded_rect(r, DONE_RADIUS, fill)?;
    painter.draw_text(
        "Done",
        r,
        TypeStyle::inter(FontWeight::Medium, 13.0, 1.2),
        pal.on_accent,
        TextOptions {
            align: TextAlign::Center,
            ..TextOptions::single_line()
        },
    )
}

impl WindowHandler for DoneHandler {
    fn paint(
        &mut self,
        painter: &mut Painter<'_>,
        hits: &mut HitMap,
        _ctx: &mut WindowCtx<'_>,
    ) -> Result<()> {
        paint_done_button(painter, &self.theme, self.hovered)?;
        hits.push_rounded(
            HIT_DONE,
            Rect::from_size(DONE_SIZE.width, DONE_SIZE.height),
            DONE_RADIUS,
            CursorKind::Hand,
        );
        Ok(())
    }

    fn on_pointer(&mut self, event: PointerEvent, ctx: &mut WindowCtx<'_>) {
        match event {
            PointerEvent::HoverEnter { .. } | PointerEvent::HoverLeave { .. } => {
                self.hovered = matches!(event, PointerEvent::HoverEnter { .. });
                ctx.request_redraw();
            }
            // Deferred: `set(false)` destroys this very window.
            PointerEvent::Click { id: HIT_DONE, .. } => request_set(false),
            _ => {}
        }
    }
}

fn create_done_button() -> Option<LayeredWindow> {
    let monitors = monitor::enumerate_monitors();
    let mon = monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())?;
    let work = crate::widgets::effective_work_area(mon);
    let scale = mon.dpi.max(1) as f64 / 96.0;
    let w_px = (DONE_SIZE.width as f64 * scale).round() as i32;
    let cfg = WindowConfig {
        title: "Margin Edit Widgets".to_string(),
        mode: WindowMode::Topmost,
        position_px: POINT {
            x: work.left + (work.right - work.left - w_px) / 2,
            y: work.top + (DONE_TOP_GAP * scale).round() as i32,
        },
        logical_size: DONE_SIZE,
        dpi: mon.dpi,
        visible: true,
    };
    let handler = DoneHandler {
        theme: Theme::from_config(&config::current_payload().config),
        hovered: false,
    };
    match LayeredWindow::create(shared_graphics()?, cfg, handler) {
        Ok(w) => Some(w),
        Err(e) => {
            logger::error(format!("edit_mode: Done button failed: {e}"));
            None
        }
    }
}
