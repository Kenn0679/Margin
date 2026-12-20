//! Process shell: single instance, the main-thread dispatcher and the Win32 message loop.
//!
//! Every window Margin owns lives on the main thread. Other threads hand work to it with
//! [`AppHandle::run_on_main_thread`], which posts the closure to a hidden window and returns at
//! once. The closure is always queued, even when called on the main thread, so it never runs
//! inside the caller's own window callback or `RefCell` borrow. The hidden window also receives
//! the tray icon's messages and Explorer's `TaskbarCreated` broadcast (a message-only window
//! would miss that broadcast).

use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::OnceLock;

use windows::core::{w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostMessageW, PostQuitMessage,
    RegisterClassExW, TranslateMessage, MSG, WM_APP, WM_ENDSESSION, WM_HOTKEY, WM_TIMER, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::logger;

/// Same name the Tauri single-instance plugin used (`<identifier>-sim`), so an older build that
/// is still running also blocks this one and the other way round.
const INSTANCE_MUTEX: PCWSTR = w!("com.margin.m0-sim");
const CLASS: PCWSTR = w!("MarginMainDispatcher");
const WM_APP_TASK: u32 = WM_APP + 0x31;

type Task = Box<dyn FnOnce() + Send + 'static>;

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
static MAIN_THREAD: AtomicU32 = AtomicU32::new(0);
static ON_EXIT: OnceLock<fn()> = OnceLock::new();

/// Cheap handle to the main thread, kept by modules that post work to it.
#[derive(Clone, Copy, Debug, Default)]
pub struct AppHandle;

impl AppHandle {
    /// Queues `f` to run on the main thread. Fails only before [`init`] or after the loop ended.
    pub fn run_on_main_thread<F: FnOnce() + Send + 'static>(&self, f: F) -> Result<(), String> {
        let hwnd = MAIN_HWND.load(Ordering::SeqCst);
        if hwnd == 0 {
            return Err("main thread dispatcher is not running".to_string());
        }
        let raw = Box::into_raw(Box::new(Box::new(f) as Task));
        let posted = unsafe {
            PostMessageW(HWND(hwnd as *mut _), WM_APP_TASK, WPARAM(raw as usize), LPARAM(0))
        };
        if let Err(e) = posted {
            // The message never reached the queue: take the task back so it is dropped here.
            drop(unsafe { Box::from_raw(raw) });
            return Err(format!("PostMessageW failed: {e}"));
        }
        Ok(())
    }

    /// Ends the message loop; `main` then runs the exit cleanup.
    pub fn exit(&self, code: i32) {
        let _ = self.run_on_main_thread(move || unsafe { PostQuitMessage(code) });
    }
}

/// The window that receives main-thread tasks and Dock hotkeys.
pub fn dispatcher_window() -> HWND {
    HWND(MAIN_HWND.load(Ordering::SeqCst) as *mut _)
}

/// True on the thread that called [`init`] (the main UI thread).
pub fn is_main_thread() -> bool {
    MAIN_THREAD.load(Ordering::SeqCst) == unsafe { GetCurrentThreadId() }
}

/// Takes the single-instance lock. Returns `false` when another Margin already holds it.
/// The handle is kept open for the life of the process.
pub fn acquire_single_instance() -> bool {
    match unsafe { CreateMutexW(None, true, INSTANCE_MUTEX) } {
        Ok(handle) => {
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                let _ = unsafe { CloseHandle(handle) };
                return false;
            }
            true
        }
        Err(e) => {
            // Without the mutex the worst case is a second copy, which beats not starting.
            logger::warn(format!("single instance: CreateMutexW failed: {e}"));
            true
        }
    }
}

/// Creates the hidden dispatcher window on the calling (main) thread. `on_exit` runs once when
/// Windows ends the session, mirroring the cleanup `main` runs after the loop.
pub fn init(on_exit: fn()) -> Option<HWND> {
    let _ = ON_EXIT.set(on_exit);
    MAIN_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    allow_dark_menus();
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // A hidden top-level window (never shown) so Explorer's TaskbarCreated broadcast arrives.
        let hwnd = match CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("Margin"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                logger::error(format!("app: dispatcher window failed: {e}"));
                return None;
            }
        };
        if let Err(error) = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) {
            crate::ui::liquid_capture::invalidate(Some(false));
            logger::warn(format!("session notifications unavailable: {error}"));
        }
        MAIN_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
        Some(hwnd)
    }
}

/// Runs the message loop until [`AppHandle::exit`]; returns the exit code.
pub fn run_message_loop() -> i32 {
    let mut msg = MSG::default();
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 == 0 {
            break;
        }
        if r.0 == -1 {
            logger::error("app: GetMessageW failed; leaving the message loop");
            break;
        }
        if crate::ui::panels::notifications::keyboard(&msg) {
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // Later posts fail instead of queueing tasks that would never run.
    let _ = unsafe { WTSUnRegisterSessionNotification(dispatcher_window()) };
    MAIN_HWND.store(0, Ordering::SeqCst);
    msg.wParam.0 as i32
}

/// Lets context menus (tray, bar) follow the system dark theme, as Tauri's event loop did.
fn allow_dark_menus() {
    unsafe {
        let Ok(uxtheme) = LoadLibraryW(w!("uxtheme.dll")) else {
            return;
        };
        // Undocumented ordinals: 135 = SetPreferredAppMode (AllowDarkModeForApp before 1903),
        // 136 = FlushMenuThemes. Value 1 means "allow dark" in both signatures.
        if let Some(f) = GetProcAddress(uxtheme, ordinal(135)) {
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set_mode(1);
        }
        if let Some(f) = GetProcAddress(uxtheme, ordinal(136)) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

fn ordinal(n: u16) -> PCSTR {
    PCSTR(n as usize as *const u8)
}

fn resync_wall_clock() {
    let _ = AppHandle.run_on_main_thread(|| {
        crate::reminders::poll();
        crate::wallpaper::feeds::due();
        crate::weather::on_system_resume();
    });
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        windows::Win32::UI::WindowsAndMessaging::WM_INPUT => {
            use windows::Win32::UI::Input::{
                GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEKEYBOARD,
            };
            let mut event = RAWINPUT::default();
            let mut length = std::mem::size_of::<RAWINPUT>() as u32;
            let read = GetRawInputData(
                HRAWINPUT(lparam.0 as *mut _),
                RID_INPUT,
                Some((&mut event as *mut RAWINPUT).cast()),
                &mut length,
                std::mem::size_of::<RAWINPUTHEADER>() as u32,
            );
            if read != u32::MAX && event.header.dwType == RIM_TYPEKEYBOARD.0 {
                let kb = event.data.keyboard;
                crate::island_osd::handle_raw_keyboard(kb.VKey, kb.Flags);
            }
        }

        windows::Win32::UI::WindowsAndMessaging::WM_WTSSESSION_CHANGE => {
            crate::ui::panels::notifications::session_changed(wparam.0);
            crate::wallpaper::session_changed(wparam.0);
            crate::ui::liquid_capture::session_changed(wparam.0);
            match wparam.0 {
                7 => crate::screen_time::session(true),
                8 => crate::screen_time::session(false),
                _ => {}
            }
        }
        // Timers do not count sleep or follow clock changes: re-arm the wall-clock ones.
        windows::Win32::UI::WindowsAndMessaging::WM_TIMECHANGE => resync_wall_clock(),
        // 0x8013 = PBT_POWERSETTINGCHANGE
        windows::Win32::UI::WindowsAndMessaging::WM_POWERBROADCAST if wparam.0 == 0x8013 => crate::wallpaper::power_setting(lparam),
        // 0x12 = PBT_APMRESUMEAUTOMATIC
        windows::Win32::UI::WindowsAndMessaging::WM_POWERBROADCAST if wparam.0 == 0x12 => resync_wall_clock(),
        windows::Win32::UI::WindowsAndMessaging::WM_DISPLAYCHANGE => {
            let _ = AppHandle.run_on_main_thread(|| {
                crate::ui::liquid_capture::invalidate(None);
                crate::overlay::dismiss();
                crate::wallpaper::display_changed();
                crate::bar::regional_time_changed();
                crate::ui::dashboard::refresh_canvas();
            });
        }
        windows::Win32::UI::WindowsAndMessaging::WM_CLOSE => {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        windows::Win32::UI::WindowsAndMessaging::WM_SETTINGCHANGE => {
            crate::bar::regional_time_changed();
            crate::ui::dashboard::refresh_canvas();
        }
        WM_HOTKEY if crate::island::number_hotkey(wparam.0 as i32).is_some() => {
            if let Some(digit) = crate::island::number_hotkey(wparam.0 as i32) {
                crate::island::open_number_tab(digit);
            }
            return LRESULT(0);
        }
        WM_HOTKEY if crate::dock_actions::number_hotkey(wparam.0 as i32).is_some() => {
            if let Some((digit, shift)) = crate::dock_actions::number_hotkey(wparam.0 as i32) {
                if !crate::dock_actions::is_altgr_pressed() {
                    crate::dock::open_number(digit, shift);
                }
            }
            return LRESULT(0);
        }
        WM_HOTKEY if crate::screen_capture::key(wparam.0 as i32, lparam.0) => return LRESULT(0),
        WM_TIMER if wparam.0 == crate::ui::panels::notifications::TOAST_TIMER => {
            crate::ui::panels::notifications::expire_toast(); return LRESULT(0);
        }
        WM_TIMER if wparam.0 == crate::task_manager::TIMER => { crate::task_manager::sample(); return LRESULT(0); }
        WM_TIMER if wparam.0 == crate::screen_time::TIMER => { crate::screen_time::tick(); return LRESULT(0); }
        WM_TIMER if wparam.0 == crate::explorer_preview::TIMER => { crate::explorer_preview::refresh(); return LRESULT(0); }
        WM_HOTKEY if crate::overlay::on_hotkey(wparam.0 as i32, lparam.0) => return LRESULT(0),
        WM_HOTKEY if crate::settings::on_hotkey(wparam.0 as i32, lparam.0) => return LRESULT(0),
        windows::Win32::UI::WindowsAndMessaging::WM_CLIPBOARDUPDATE => {
            crate::clipboard::on_update();
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == crate::reminders::TIMER => {
            crate::reminders::poll();
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == crate::calendar::TIMER => {
            crate::calendar::poll();
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == crate::island::TOAST_TIMER => {
            crate::island::clear_toast();
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == crate::wallpaper::feeds::TIMER => { crate::wallpaper::feeds::due(); return LRESULT(0); }
        WM_TIMER if wparam.0 == crate::overlay::TIMER => {
            crate::overlay::poll();
            return LRESULT(0);
        }
        WM_APP_TASK => {
            let task = Box::from_raw(wparam.0 as *mut Task);
            task();
            return LRESULT(0);
        }
        WM_ENDSESSION if wparam.0 != 0 => {
            // Windows is logging off or shutting down: clean up now, it will not wait for the loop.
            logger::info("session ending; running exit cleanup");
            if let Some(f) = ON_EXIT.get() {
                f();
            }
            std::process::exit(0);
        }
        _ => {}
    }
    if let Some(r) = crate::tray::on_message(hwnd, msg, wparam, lparam) {
        return r;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
