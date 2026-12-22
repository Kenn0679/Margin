use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::core::{s, w, PCWSTR, Result};
use windows::UI::Shell::FocusSessionManager;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Accessibility::{
    IAccPropServices, NotifyWinEvent, CLSID_AccPropServices, PROPID_ACC_DESCRIPTION, PROPID_ACC_NAME,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState,
    ShellExecuteW, QUNS_BUSY, QUNS_NOT_PRESENT, QUNS_PRESENTATION_MODE,
    QUNS_QUIET_TIME, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, IsWindow, KillTimer, SetForegroundWindow, SetTimer, EVENT_OBJECT_FOCUS,
    MSG, OBJID_CLIENT, SW_SHOWNORMAL, WM_KEYDOWN,
};

use crate::app::AppHandle;
use crate::banners;
use crate::launcher::{self, Opened};
use crate::config::MarginConfig;
use crate::notification_feed::{Entry, Key, Options};
use crate::notification_listener::{self as listener, Command, Status, View, Worker};
use crate::ui::draw::Painter;
use crate::ui::fonts::{TextAlign, TextOptions};
use crate::ui::panel::PanelId;
use crate::ui::surface::ImageData;
use crate::ui::tokens::{with_alpha, FontWeight, Theme, TypeStyle};
use crate::ui::window::{CursorKind, HitMap, PointerEvent};
use crate::ui::{Point, Rect};

pub(crate) const TOAST_HIT: u32 = 580;
pub(crate) const TOAST_TIMER: usize = 0x4e1c;
const CLEAR: u32 = 581;
const CONFIRM: u32 = 582;
const CANCEL: u32 = 583;
const ACCESS: u32 = 584;
const SETTINGS: u32 = 585;
const ABOUT: u32 = 586;
const RETRY: u32 = 587;
const BACK: u32 = 588;
const OPEN_APP: u32 = 589;
const ROW: u32 = 600;
const DISMISS: u32 = 610;
const ROWS: usize = 6;
const WIDTH: f32 = 540.0;
const TITLE_Y: f32 = 38.0;
const ROW_Y: f32 = 74.0;
const ROW_H: f32 = 56.0;
const BODY_Y: f32 = 115.0;
const BODY_H: f32 = 301.0;

#[derive(Default)]
struct Panel {
    offset: usize,
    hover: Option<u32>,
    focus: Option<u32>,
    selected: Option<Key>,
    painted: [Option<Key>; ROWS],
    controls: Vec<u32>,
    confirming: bool,
    launch_failed: bool,
    details_scroll: f32,
    details_max: f32,
}

#[derive(Clone, Copy)]
struct Toast {
    key: Key,
    expanded: bool,
    hovering: bool,
    arrived: Instant,
}

#[derive(Default)]
struct Service {
    worker: Option<Worker>,
    options: Option<Options>,
    suspended: bool,
    enabled: bool,
    island_toast: bool,
    island_toast_in_dnd: bool,
    hide_banners: bool,
}

thread_local! {
    static SERVICE: RefCell<Service> = RefCell::new(Service::default());
    static PANEL: RefCell<Panel> = RefCell::new(Panel::default());
    static TOAST: Cell<Option<Toast>> = const { Cell::new(None) };
    static PREVIOUS_FOCUS: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

pub(crate) fn configure(config: &MarginConfig) {
    let enabled = config.island.tabs.contains(&PanelId::Notifications);
    let options = Options {
        blocked_apps: config.notifications.blocked_apps.clone(),
        max_entries: config.notifications.max_entries,
    };
    SERVICE.with(|slot| {
        let mut service = slot.borrow_mut();
        service.enabled = enabled;
        service.island_toast = config.notifications.island_toast;
        service.island_toast_in_dnd = config.notifications.island_toast_in_dnd;
        service.hide_banners = config.notifications.hide_windows_banners;
        if !enabled || service.suspended {
            service.worker = None;
            service.options = None;
        } else if let Some(worker) = &service.worker {
            if service.options.as_ref() != Some(&options) {
                worker.options(options.clone());
            }
            service.options = Some(options);
        } else {
            service.worker = Worker::start(options.clone(), || {
                let _ = AppHandle.run_on_main_thread(received);
            });
            service.options = Some(options);
        }
    });
    sync_banners();
    if TOAST.get().is_some() {
        let reason = if !enabled { Some(Skip::TabOff) }
            else if !config.notifications.island_toast { Some(Skip::SettingOff) }
            else if interrupt_state(config.notifications.island_toast_in_dnd).1 { Some(Skip::DndDisabled) }
            else { None };
        if let Some(reason) = reason {
            log_skip(reason);
            clear_toast();
        }
    }
    if enabled && crate::island::tab_active() == Some(PanelId::Notifications) {
        crate::island::redraw_tab();
    }
}

pub(crate) fn session_changed(event: usize) {
    let suspended = match event {
        2 | 4 | 6 | 7 => true,
        1 | 3 | 5 | 8 => false,
        _ => return,
    };
    SERVICE.with(|slot| slot.borrow_mut().suspended = suspended);
    configure(&crate::config::current_payload().config);
    if suspended {
        PREVIOUS_FOCUS.set(HWND::default());
        clear_toast();
        if crate::island::tab_active() == Some(PanelId::Notifications) {
            crate::island::close_tab();
        }
    }
}

/// No toast can come from the listener, so Windows banners must not stay hidden.
/// `Loading` is not broken: counting it would restore and re-hide on every start.
fn listener_broken(status: &Status) -> bool {
    matches!(status, Status::PermissionNeeded { .. } | Status::Unavailable | Status::Error)
}

/// Windows banners are hidden only while Margin can show the toast in their place.
fn sync_banners() {
    let (wanted, showing, options) = SERVICE.with(|slot| {
        let service = slot.borrow();
        (service.hide_banners, service.enabled && service.island_toast, service.options.clone())
    });
    let broken = read(|view| listener_broken(&view.status));
    if !wanted || !showing || broken {
        banners::STORE.restore(!wanted);
        return;
    }
    // No options while the session is locked: keep the apps already hidden.
    let options = options.unwrap_or_default();
    let seen = read(|view| view.feed.entries().iter().map(|e| e.app_id.clone()).collect::<Vec<_>>());
    banners::STORE.hide(&seen, |app| options.allows(app));
}

pub(crate) fn shutdown() {
    banners::STORE.restore(false);
    SERVICE.with(|slot| *slot.borrow_mut() = Service::default());
    clear_toast();
}

fn read<T>(f: impl FnOnce(&View) -> T) -> T {
    SERVICE.with(|slot| {
        if let Some(worker) = &slot.borrow().worker {
            worker.inspect(f)
        } else {
            let mut view = View::default();
            view.status = Status::Unavailable;
            f(&view)
        }
    })
}

fn command(command: Command) {
    SERVICE.with(|slot| {
        if let Some(worker) = &slot.borrow().worker { worker.command(command); }
    });
}

pub(crate) fn settings_status() -> &'static str {
    SERVICE.with(|slot| {
        if !slot.borrow().enabled {
            return "Windows notification access: Tab off";
        }
        read(|view| match view.status {
            Status::Ready => "Windows notification access: Allowed",
            Status::Loading => "Windows notification access: Checking",
            Status::PermissionNeeded { denied: true } => "Windows notification access: Denied",
            Status::PermissionNeeded { denied: false } => "Windows notification access: Permission needed",
            Status::Unavailable | Status::Error => "Windows notification access: Not available",
        })
    })
}

pub(crate) fn unread() -> bool {
    read(|view| view.feed.entries().iter().any(|entry| entry.unread))
}

fn hwnd() -> HWND {
    HWND(crate::island::hwnd() as *mut c_void)
}

pub(crate) fn open_panel() {
    clear_toast();
    PANEL.with(|slot| *slot.borrow_mut() = Panel::default());
    command(Command::Refresh);
    let owner = hwnd();
    if owner.0.is_null() { return; }
    unsafe {
        let previous = GetForegroundWindow();
        if previous != owner {
            PREVIOUS_FOCUS.with(|slot| slot.set(previous));
            let _ = SetForegroundWindow(owner);
        }
        if GetForegroundWindow() == owner {
            let _ = SetFocus(owner);
        }
    }
    publish_focus();
}

pub(crate) fn close_panel() {
    PANEL.with(|slot| *slot.borrow_mut() = Panel::default());
    let owner = hwnd();
    if !owner.0.is_null() {
        if let Ok(service) = unsafe { CoCreateInstance::<_, IAccPropServices>(&CLSID_AccPropServices, None, CLSCTX_INPROC_SERVER) } {
            let _ = unsafe { service.ClearHwndProps(owner, OBJID_CLIENT.0 as u32, 0,
                &[PROPID_ACC_NAME, PROPID_ACC_DESCRIPTION]) };
        }
    }
    let previous = PREVIOUS_FOCUS.with(|slot| slot.replace(HWND::default()));
    unsafe {
        if GetForegroundWindow() == owner && !previous.0.is_null() && IsWindow(previous).as_bool() {
            let _ = SetForegroundWindow(previous);
        }
    }
}

fn received() {
    let ((arrival, blocked), enabled, in_dnd, tab_on) = SERVICE.with(|slot| {
        let service = slot.borrow();
        (service.worker.as_ref().map_or((None, 0), Worker::take_toast_events), service.island_toast,
            service.island_toast_in_dnd, service.enabled)
    });
    for _ in 0..blocked {
        log_skip(Skip::BlockedApp);
    }
    sync_banners();
    if TOAST.get().is_some_and(|toast| !read(|view| view.feed.entries().iter().any(|e| e.key() == toast.key))) {
        clear_toast();
    }
    if let Some(key) = arrival {
        if crate::island::tab_active().is_none() {
            let (fullscreen, dnd, available) = interrupt_state(in_dnd);
            let eligible = decide_toast(ToastPolicy { fullscreen, dnd, in_dnd, enabled, tab_on,
                island: available, blocked: false });
            match eligible {
                Ok(()) => {
                    TOAST.set(Some(Toast { key, expanded: false, hovering: false, arrived: Instant::now() }));
                    arm_toast_timer(4500);
                    crate::island::notification_toast_visibility_changed();
                }
                Err(reason) => log_skip(reason),
            }
        }
    }
    crate::settings::notification_access_changed();
    crate::island::redraw_tab();
    if crate::island::tab_active() == Some(PanelId::Notifications) {
        let ready = read(|view| view.status == Status::Ready);
        if !ready { PANEL.with(|slot| *slot.borrow_mut() = Panel::default()); }
        publish_focus();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IslandAvailability { Shown, SmartHidden, Unavailable }

#[derive(Clone, Copy)]
struct ToastPolicy {
    fullscreen: bool,
    dnd: bool,
    in_dnd: bool,
    enabled: bool,
    tab_on: bool,
    island: IslandAvailability,
    blocked: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Skip { Fullscreen, DndDisabled, TabOff, IslandUnavailable, BlockedApp, SettingOff }

fn decide_toast(input: ToastPolicy) -> std::result::Result<(), Skip> {
    if !input.tab_on { return Err(Skip::TabOff); }
    if input.blocked { return Err(Skip::BlockedApp); }
    if !input.enabled { return Err(Skip::SettingOff); }
    if input.fullscreen { return Err(Skip::Fullscreen); }
    if input.dnd && !input.in_dnd { return Err(Skip::DndDisabled); }
    if input.island == IslandAvailability::Unavailable { return Err(Skip::IslandUnavailable); }
    Ok(())
}

fn log_skip(reason: Skip) {
    let code = match reason {
        Skip::Fullscreen => "fullscreen",
        Skip::DndDisabled => "dnd_disabled",
        Skip::TabOff => "tab_off",
        Skip::IslandUnavailable => "island_hidden_unrecoverable",
        Skip::BlockedApp => "blocked_app",
        Skip::SettingOff => "setting_off",
    };
    crate::logger::info(format!("notification_toast_skipped reason={code}"));
}

fn interrupt_state(in_dnd: bool) -> (bool, bool, IslandAvailability) {
    let shell = unsafe { SHQueryUserNotificationState() }.ok();
    let host = crate::appbar::island_monitor_name();
    let fullscreen = matches!(shell, Some(QUNS_BUSY | QUNS_PRESENTATION_MODE | QUNS_RUNNING_D3D_FULL_SCREEN))
        || host.as_deref().is_some_and(crate::appbar::is_monitor_fullscreen);
    let available = if shell == Some(QUNS_NOT_PRESENT) {
        IslandAvailability::Unavailable
    } else {
        crate::island::notification_availability(host.is_some())
    };
    let dnd = !in_dnd && !fullscreen && (shell == Some(QUNS_QUIET_TIME)
        || quiet_hours_active().unwrap_or(false)
        || (FocusSessionManager::IsSupported().unwrap_or(false)
            && FocusSessionManager::GetDefault().and_then(|focus| focus.IsFocusActive()).unwrap_or(false)));
    (fullscreen, dnd, available)
}

fn quiet_hours_active() -> Option<bool> {
    // Windows Shell publishes the active Quiet Hours profile as a 32-bit restriction level.
    // Resolve this undocumented read-only query at runtime and ignore unsupported payloads.
    const ACTIVE_PROFILE: [u32; 2] = [0xa3bf1c75, 0x0d83063e];
    type Query = unsafe extern "system" fn(*const u32, *const c_void, *const c_void,
        *mut u32, *mut u32, *mut u32) -> i32;
    let module = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.ok()?;
    let entry = unsafe { GetProcAddress(module, s!("NtQueryWnfStateData")) }?;
    let query: Query = unsafe { std::mem::transmute(entry) };
    let (mut stamp, mut level, mut size) = (0, 0, 4);
    let status = unsafe { query(ACTIVE_PROFILE.as_ptr(), std::ptr::null(), std::ptr::null(),
        &mut stamp, &mut level, &mut size) };
    match (status, size, level) {
        (0, 4, 0) => Some(false),
        (0, 4, 1 | 2) => Some(true),
        _ => None,
    }
}

fn arm_toast_timer(delay: u32) {
    let dispatcher = crate::app::dispatcher_window();
    if !dispatcher.0.is_null() {
        unsafe { SetTimer(dispatcher, TOAST_TIMER, delay, None); }
    }
}

fn stop_toast_timer() {
    let dispatcher = crate::app::dispatcher_window();
    if !dispatcher.0.is_null() {
        let _ = unsafe { KillTimer(dispatcher, TOAST_TIMER) };
    }
}

pub(crate) fn clear_toast() {
    stop_toast_timer();
    if TOAST.replace(None).is_some() {
        crate::island::notification_toast_visibility_changed();
    }
}

pub(crate) fn discard_toast_fullscreen() {
    if TOAST.replace(None).is_some() {
        stop_toast_timer();
        log_skip(Skip::Fullscreen);
    }
}

pub(crate) fn expire_toast() {
    if let Some(mut toast) = TOAST.get() {
        if !toast.hovering && toast.expanded && toast.arrived.elapsed() < Duration::from_millis(4500) {
            toast.expanded = false;
            TOAST.set(Some(toast));
            let delay = Duration::from_millis(4500).saturating_sub(toast.arrived.elapsed());
            arm_toast_timer(delay.as_millis().max(1) as u32);
            crate::island::notification_toast_changed();
        } else if !toast.hovering {
            clear_toast();
        }
    }
}

pub(crate) fn toast_hover(inside: bool) {
    let Some(mut toast) = TOAST.get() else { return; };
    if toast.hovering == inside { return; }
    toast.hovering = inside;
    if inside {
        stop_toast_timer();
        toast.expanded = true;
    } else {
        arm_toast_timer(240);
    }
    TOAST.set(Some(toast));
    if inside {
        let _ = AppHandle.run_on_main_thread(crate::island::notification_toast_changed);
    }
}

pub(crate) fn toast_expanded() -> Option<bool> {
    TOAST.get().map(|toast| toast.expanded)
}

pub(crate) fn with_toast<T>(f: impl FnOnce(Option<(&Entry, Option<&ImageData>, bool)>) -> T) -> T {
    read(|view| f(TOAST.get().and_then(|toast| {
        view.feed.entries().iter().find(|entry| entry.key() == toast.key)
            .map(|entry| (entry, view.icon(entry), toast.expanded))
    })))
}

pub(crate) fn activate_toast() {
    let Some(toast) = TOAST.get() else { return; };
    let owner = hwnd();
    let monitor = crate::appbar::island_monitor_name()
        .and_then(|name| crate::monitor::resolve_monitor_by_name(&name, owner))
        .or_else(|| crate::monitor::resolve_primary_monitor(owner));
    if let Some(monitor) = monitor {
        crate::island::show_tab(PanelId::Notifications, &monitor);
        let index = read(|view| view.feed.entries().iter().position(|entry| entry.key() == toast.key));
        if let Some(index) = index {
            PANEL.with(|slot| {
                let mut panel = slot.borrow_mut();
                panel.offset = index.saturating_sub(ROWS - 1);
                panel.focus = Some(ROW + (index - panel.offset) as u32);
            });
            crate::island::redraw_tab();
        }
    }
}

pub(crate) fn open_windows_settings() {
    unsafe {
        ShellExecuteW(hwnd(), w!("open"), w!("ms-settings:privacy-notifications"), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

fn open_app(key: Key) {
    let app_id = read(|view| view.feed.entries().iter().find(|entry| entry.key() == key)
        .map(|entry| entry.app_id.clone()));
    let Some(id) = app_id else { return; };
    // The Shell path covers desktop apps too; ActivateApplication only starts packaged ones.
    let entry = launcher::resolve_app_id(&id);
    PANEL.with(|slot| slot.borrow_mut().launch_failed = entry.is_none());
    if let Some(entry) = entry {
        launcher::open(std::sync::Arc::new(entry), |opened| {
            let _ = AppHandle.run_on_main_thread(move || app_opened(opened));
        });
    }
}

fn app_opened(opened: Opened) {
    if opened == Opened::Launched(false) {
        PANEL.with(|slot| slot.borrow_mut().launch_failed = true);
        crate::island::redraw_tab();
        return;
    }
    // The opened app takes the foreground, so closing must not hand it back to the old window.
    PREVIOUS_FOCUS.set(HWND::default());
    if crate::island::tab_active() == Some(PanelId::Notifications) {
        crate::island::close_tab();
    }
    if let Opened::Running(hwnd) = opened {
        if !crate::dock::focus_window(hwnd) {
            crate::logger::warn("notifications: Windows refused to bring the running app forward");
        }
    }
}

fn activate(id: u32) {
    activate_target(id, painted_key(id));
}

fn painted_key(id: u32) -> Option<Key> {
    let index = match id {
        ROW..=605 => id - ROW,
        DISMISS..=615 => id - DISMISS,
        _ => return None,
    };
    PANEL.with(|slot| slot.borrow().painted[index as usize])
}

fn activate_target(id: u32, key: Option<Key>) {
    if crate::island::tab_active() != Some(PanelId::Notifications) { return; }
    let selected = PANEL.with(|slot| slot.borrow().selected);
    match id {
        ACCESS => command(Command::RequestAccess),
        SETTINGS => open_windows_settings(),
        ABOUT => crate::settings::request_about(),
        RETRY => command(Command::Refresh),
        CLEAR => PANEL.with(|slot| { let mut p = slot.borrow_mut(); p.confirming = true; p.focus = Some(CANCEL); }),
        CANCEL | CONFIRM => {
            PANEL.with(|slot| { let mut p = slot.borrow_mut(); p.confirming = false; p.focus = Some(CLEAR); });
            if id == CONFIRM { command(Command::Clear); }
        }
        BACK => {
            let index = read(|view| view.feed.entries().iter().position(|entry| Some(entry.key()) == selected));
            PANEL.with(|slot| {
                let mut panel = slot.borrow_mut();
                panel.selected = None;
                panel.focus = Some(index.map_or(CLEAR, |index| {
                    panel.offset = panel.offset.min(index).max(index.saturating_sub(ROWS - 1));
                    ROW + (index - panel.offset) as u32
                }));
            });
        }
        OPEN_APP => { if let Some(key) = selected { open_app(key); } }
        ROW..=605 | DISMISS..=615 => {
            if let Some(key) = key.filter(|key| read(|view| view.feed.entries().iter().any(|entry| entry.key() == *key))) {
                if id >= DISMISS {
                    command(Command::Dismiss(key));
                } else {
                    SERVICE.with(|slot| {
                        if let Some(worker) = &slot.borrow().worker { worker.mark_read(key.id); }
                    });
                    PANEL.with(|slot| {
                        let mut panel = slot.borrow_mut();
                        panel.selected = Some(key);
                        panel.focus = Some(BACK);
                        panel.details_scroll = 0.0;
                        panel.launch_failed = false;
                    });
                }
            }
        }
        _ => {}
    }
    crate::island::redraw_tab();
    publish_focus();
}

pub(crate) fn pointer(event: PointerEvent) {
    match event {
        PointerEvent::Click { id, .. } => {
            let key = painted_key(id);
            let _ = AppHandle.run_on_main_thread(move || activate_target(id, key));
        }
        PointerEvent::HoverEnter { id, .. } | PointerEvent::HoverMove { id, .. } => {
            PANEL.with(|slot| slot.borrow_mut().hover = Some(id));
        }
        PointerEvent::HoverLeave { .. } => PANEL.with(|slot| slot.borrow_mut().hover = None),
        _ => return,
    }
    crate::island::redraw_tab();
}

pub(crate) fn wheel(delta: i32) {
    let count = read(|view| view.feed.entries().len());
    PANEL.with(|slot| {
        let mut panel = slot.borrow_mut();
        if panel.selected.is_some() {
            panel.details_scroll = (panel.details_scroll - delta as f32 * 0.36).clamp(0.0, panel.details_max);
        } else {
            let distance = (delta.unsigned_abs() / 120).max(1) as usize;
            panel.offset = if delta < 0 {
                (panel.offset + distance).min(count.saturating_sub(ROWS))
            } else {
                panel.offset.saturating_sub(distance)
            };
        }
    });
    crate::island::redraw_tab();
}

pub(crate) fn keyboard(message: &MSG) -> bool {
    if message.message != WM_KEYDOWN || message.hwnd != hwnd()
        || crate::island::tab_active() != Some(PanelId::Notifications) {
        return false;
    }
    match message.wParam.0 {
        0x1b => {
            if PANEL.with(|slot| slot.borrow().selected.is_some()) { activate(BACK); }
            else if PANEL.with(|slot| slot.borrow().confirming) { activate(CANCEL); }
            else { crate::island::close_tab(); }
        }
        0x0d | 0x20 => {
            let target = PANEL.with(|slot| {
                let panel = slot.borrow();
                panel.focus.filter(|id| panel.controls.contains(id)).or_else(|| panel.controls.first().copied())
            });
            if let Some(id) = target { activate(id); }
        }
        0x09 => {
            let backwards = unsafe { GetKeyState(0x10) } < 0;
            let count = read(|view| view.feed.entries().len());
            PANEL.with(|slot| {
                let mut panel = slot.borrow_mut();
                if panel.controls.is_empty() { return; }
                if panel.selected.is_none() && !panel.confirming {
                    if !backwards && panel.focus == Some(DISMISS + ROWS as u32 - 1)
                        && panel.offset + ROWS < count {
                        panel.offset += 1;
                        panel.focus = Some(ROW + ROWS as u32 - 1);
                        return;
                    }
                    if backwards && panel.focus == Some(ROW) && panel.offset > 0 {
                        panel.offset -= 1;
                        panel.focus = Some(DISMISS);
                        return;
                    }
                }
                let n = panel.controls.len();
                let i = panel.controls.iter().position(|id| Some(*id) == panel.focus);
                let i = if backwards { i.map_or(n - 1, |i| (i + n - 1) % n) } else { i.map_or(0, |i| (i + 1) % n) };
                panel.focus = Some(panel.controls[i]);
            });
            crate::island::redraw_tab();
            publish_focus();
        }
        0x26 | 0x28 => {
            let down = message.wParam.0 == 0x28;
            let count = read(|view| view.feed.entries().len());
            PANEL.with(|slot| {
                let mut panel = slot.borrow_mut();
                if panel.selected.is_some() {
                    panel.details_scroll = (panel.details_scroll + if down { 42.0 } else { -42.0 })
                        .clamp(0.0, panel.details_max);
                    return;
                }
                if count == 0 { return; }
                let current = panel.focus.filter(|id| (ROW..ROW + ROWS as u32).contains(id))
                    .map(|id| panel.offset + (id - ROW) as usize);
                let next = current.map_or(panel.offset, |current| {
                    if down { (current + 1).min(count - 1) } else { current.saturating_sub(1) }
                });
                panel.offset = panel.offset.min(next).max(next.saturating_sub(ROWS - 1));
                panel.focus = Some(ROW + (next - panel.offset) as u32);
            });
            crate::island::redraw_tab();
            publish_focus();
        }
        _ => return false,
    }
    true
}

fn publish_focus() {
    let owner = hwnd();
    if owner.0.is_null() { return; }
    let label = PANEL.with(|slot| {
        let panel = slot.borrow();
        match panel.focus {
            Some(id @ ROW..=605) => read(|view| view.feed.entries().get(panel.offset + (id - ROW) as usize)
                .map(|entry| format!("{} · {}", entry.app_name, entry.title))),
            Some(id @ DISMISS..=615) => read(|view| view.feed.entries().get(panel.offset + (id - DISMISS) as usize)
                .map(|entry| format!("Dismiss {}", entry.title))),
            Some(BACK) => Some("Back to notifications".into()),
            Some(OPEN_APP) => Some("Open app".into()),
            Some(CLEAR | CONFIRM) => Some("Clear all notifications".into()),
            Some(CANCEL) => Some("Cancel".into()),
            Some(ACCESS) => Some("Allow access".into()),
            Some(SETTINGS) => Some("Open Windows settings".into()),
            Some(ABOUT) => Some("About Margin".into()),
            Some(RETRY) => Some("Retry".into()),
            _ => None,
        }.unwrap_or_else(|| "Notifications".into())
    });
    let wide: Vec<_> = label.encode_utf16().chain([0]).collect();
    let selected = PANEL.with(|slot| slot.borrow().selected);
    let description = read(|view| view.feed.entries().iter().find(|entry| Some(entry.key()) == selected)
        .map(|entry| format!("{}\n{}", entry.title, entry.body)));
    if let Ok(service) = unsafe { CoCreateInstance::<_, IAccPropServices>(&CLSID_AccPropServices, None, CLSCTX_INPROC_SERVER) } {
        unsafe {
            if let Some(description) = description {
                let text: Vec<_> = description.encode_utf16().chain([0]).collect();
                let _ = service.SetHwndPropStr(owner, OBJID_CLIENT.0 as u32, 0, PROPID_ACC_DESCRIPTION, PCWSTR(text.as_ptr()));
            } else {
                let _ = service.ClearHwndProps(owner, OBJID_CLIENT.0 as u32, 0, &[PROPID_ACC_DESCRIPTION]);
            }
            if service.SetHwndPropStr(owner, OBJID_CLIENT.0 as u32, 0, PROPID_ACC_NAME, PCWSTR(wide.as_ptr())).is_ok() {
                NotifyWinEvent(EVENT_OBJECT_FOCUS, owner, OBJID_CLIENT.0, 0);
            }
        }
    }
}

fn body(size: f32) -> TypeStyle {
    TypeStyle::inter(FontWeight::Regular, size, 1.2)
}

fn heading(size: f32) -> TypeStyle {
    TypeStyle::inter(FontWeight::SemiBold, size, 1.2)
}

fn time(p: &Painter<'_>, theme: &Theme, entry: &Entry, rect: Rect, now: i64) -> Result<()> {
    p.draw_text(&listener::relative_time(entry, now), rect, theme.text.widget_mono_detail,
        theme.palette.text_muted, TextOptions { align: TextAlign::End, ..TextOptions::single_line() })
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

fn icon(p: &Painter<'_>, theme: &Theme, entry: &Entry, image: Option<&ImageData>, rect: Rect, radius: f32) -> Result<()> {
    if let Some(image) = image { return p.draw_image(image, rect, radius); }
    p.fill_rounded_rect(rect, radius, theme.palette.line)?;
    let initial: String = entry.app_name.chars().next().unwrap_or('•').to_uppercase().collect();
    p.draw_text(&initial, rect, heading(rect.width * 0.48), theme.palette.ink,
        TextOptions { align: TextAlign::Center, ..TextOptions::single_line() })
}

fn button(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme, panel: &Panel,
    id: u32, rect: Rect, text: &str) -> Result<()> {
    let open_app = id == OPEN_APP;
    let hovered = panel.hover == Some(id);
    let radius = if open_app { 8.0 } else { 6.0 };
    if hovered || open_app {
        let line = theme.palette.line;
        let fill = if open_app && hovered { with_alpha(line, (line.a + 0.08).min(1.0)) } else { line };
        p.fill_rounded_rect(rect, radius, fill)?;
    }
    if panel.focus == Some(id) {
        p.draw_focus_ring(rect.inset(1.0, 1.0), radius, theme.palette.accent)?;
    }
    hits.push_rounded(id, rect, radius, CursorKind::Hand);
    let style = if open_app { heading(12.0) } else { body(12.0) };
    p.draw_text(text, rect.inset(4.0, 0.0), style, theme.palette.ink,
        TextOptions { align: TextAlign::Center, ..TextOptions::single_line() })
}

struct Scene<'a> {
    painter: &'a Painter<'a>,
    theme: &'a Theme,
    now: i64,
}

impl Scene<'_> {
    fn line(&self, text: &str, rect: Rect, color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F, size: f32) -> Result<()> {
        self.painter.draw_text(text, rect, body(size), color, TextOptions::single_line())
    }

    fn action(&self, hits: &mut HitMap, state: &mut Panel, id: u32, rect: Rect, label: &str) -> Result<()> {
        state.controls.push(id);
        button(self.painter, hits, self.theme, state, id, rect, label)
    }

    fn render(&self, hits: &mut HitMap, panel: &mut Panel, view: &View) -> Result<()> {
        let p = self.painter;
        let theme = self.theme;
        let pal = &theme.palette;
        let entries = view.feed.entries();
        panel.controls.clear();
        if let Some(entry) = panel.selected.and_then(|key| entries.iter().find(|entry| entry.key() == key)) {
            self.action(hits, panel, BACK, Rect::new(12.0, TITLE_Y, 128.0, 28.0), "‹  Notifications")?;
            p.draw_line(Point::new(14.0, 70.0), Point::new(WIDTH - 14.0, 70.0), 1.0, pal.line)?;
            icon(p, theme, entry, view.icon(entry), Rect::new(18.0, 83.0, 27.0, 27.0), 6.0)?;
            self.line(&entry.app_name, Rect::new(54.0, 83.0, 356.0, 27.0), pal.text_muted, 12.0)?;
            time(p, theme, entry, Rect::new(422.0, 83.0, 98.0, 27.0), self.now)?;
            let text_width = WIDTH - 42.0;
            let opts = TextOptions { wrap: true, ..TextOptions::default() };
            let title_height = p.measure_text(&entry.title, heading(18.0), opts, text_width, 8192.0)
                .map_or(24.0, |(_, height)| height.max(24.0));
            let body_height = p.measure_text(&entry.body, body(13.0), opts, text_width, 8192.0)
                .map_or(20.0, |(_, height)| height.max(20.0));
            let height = title_height + 8.0 + body_height;
            panel.details_max = (height - BODY_H).max(0.0);
            panel.details_scroll = panel.details_scroll.min(panel.details_max);
            p.with_clip(Rect::new(18.0, BODY_Y, WIDTH - 36.0, BODY_H), |p| {
                let top = BODY_Y - panel.details_scroll;
                p.draw_text(&entry.title, Rect::new(18.0, top, text_width, title_height + 2.0), heading(18.0), pal.ink, opts)?;
                p.draw_text(&entry.body, Rect::new(18.0, top + title_height + 8.0, text_width, body_height + 2.0),
                    body(13.0), pal.ink, opts)
            })?;
            if panel.details_max > 0.0 {
                let thumb_h = (BODY_H * BODY_H / height).max(15.0);
                let y = BODY_Y + (BODY_H - thumb_h) * panel.details_scroll / panel.details_max;
                p.fill_rounded_rect(Rect::new(WIDTH - 19.0, y, 3.0, thumb_h), 1.5, pal.text_muted)?;
            }
            let action_y = BODY_Y + height.min(BODY_H) + 12.0;
            if !entry.app_id.is_empty() {
                self.action(hits, panel, OPEN_APP, Rect::new(18.0, action_y, 106.0, 28.0), "Open app")?;
            }
            if panel.launch_failed {
                self.line("Couldn't open this app.", Rect::new(136.0, action_y, 350.0, 28.0), pal.accent, 12.0)?;
            }
            return Ok(());
        }
        panel.selected = None;
        panel.painted = [None; ROWS];
        p.draw_text("NOTIFICATIONS", Rect::new(16.0, TITLE_Y, 265.0, 28.0), heading(11.0),
            pal.text_muted, TextOptions { tracking: 1.0, ..TextOptions::single_line() })?;
        p.draw_line(Point::new(14.0, 69.0), Point::new(WIDTH - 14.0, 69.0), 1.0, pal.line)?;
        let (label, action, accent) = match view.status {
            Status::Loading => ("Loading notifications…", None, false),
            Status::Ready if entries.is_empty() => ("No notifications", None, false),
            Status::Ready => ("", None, false),
            Status::PermissionNeeded { denied: false } => ("Permission needed", Some((ACCESS, "Allow access")), false),
            Status::PermissionNeeded { denied: true } => ("Permission needed", Some((SETTINGS, "Open Windows settings")), false),
            Status::Unavailable => ("Windows notification access is unavailable", Some((ABOUT, "About Margin")), false),
            Status::Error => ("Couldn't read notifications", Some((RETRY, "Retry")), true),
        };
        if !label.is_empty() {
            panel.confirming = false;
            self.line(label, Rect::new(18.0, 86.0, WIDTH - 36.0, 27.0),
                if accent { pal.accent } else { pal.ink }, 13.0)?;
            if let Some((id, label)) = action {
                self.action(hits, panel, id, Rect::new(14.0, 120.0, 156.0, 28.0), label)?;
            }
            return Ok(());
        }
        if panel.confirming {
            self.line("Clear all Windows notifications?", Rect::new(16.0, ROW_Y, 280.0, 30.0), pal.ink, 12.0)?;
            self.action(hits, panel, CANCEL, Rect::new(WIDTH - 176.0, ROW_Y, 76.0, 28.0), "Cancel")?;
            self.action(hits, panel, CONFIRM, Rect::new(WIDTH - 96.0, ROW_Y, 80.0, 28.0), "Clear all")?;
            return Ok(());
        }
        self.action(hits, panel, CLEAR, Rect::new(WIDTH - 90.0, TITLE_Y, 75.0, 28.0), "Clear all")?;
        panel.offset = panel.offset.min(entries.len().saturating_sub(ROWS));
        for (i, entry) in entries.iter().skip(panel.offset).take(ROWS).enumerate() {
            let y = ROW_Y + i as f32 * ROW_H;
            let row = Rect::new(14.0, y, WIDTH - 32.0, ROW_H);
            let id = ROW + i as u32;
            let dismiss = DISMISS + i as u32;
            let hover = panel.hover == Some(id) || panel.hover == Some(dismiss);
            let focused = panel.focus == Some(id) || panel.focus == Some(dismiss);
            if hover { p.fill_rounded_rect(row, 6.0, pal.line)?; }
            if panel.focus == Some(id) { p.draw_focus_ring(row.inset(1.0, 1.0), 6.0, pal.accent)?; }
            if entry.unread {
                p.fill_rounded_rect(Rect::new(row.x, y + 9.0, 2.0, ROW_H - 18.0), 1.0, pal.accent)?;
            }
            icon(p, theme, entry, view.icon(entry), Rect::new(24.0, y + 15.0, 24.0, 24.0), 6.0)?;
            p.draw_text(&entry.app_name, Rect::new(58.0, y + 3.0, 330.0, 16.0), heading(12.5),
                pal.ink, TextOptions::single_line())?;
            time(p, theme, entry, Rect::new(406.0, y + 3.0, 103.0, 16.0), self.now)?;
            self.line(first_line(&entry.title), Rect::new(58.0, y + 20.0, WIDTH - 102.0, 15.0), pal.ink, 12.0)?;
            self.line(first_line(&entry.body), Rect::new(58.0, y + 37.0, WIDTH - 102.0, 15.0), pal.text_muted, 11.5)?;
            p.draw_line(Point::new(row.x, row.bottom()), Point::new(row.right(), row.bottom()), 1.0, pal.line)?;
            hits.push_rounded(id, row, 6.0, CursorKind::Hand);
            panel.controls.push(id);
            panel.controls.push(dismiss);
            panel.painted[i] = Some(entry.key());
            if hover || focused {
                button(p, hits, theme, panel, dismiss, Rect::new(WIDTH - 41.0, y + 20.0, 20.0, 20.0), "×")?;
            }
        }
        if entries.len() > ROWS {
            let track_h = ROWS as f32 * ROW_H - 8.0;
            let thumb_h = track_h * ROWS as f32 / entries.len() as f32;
            let y = ROW_Y + 4.0 + (track_h - thumb_h) * panel.offset as f32 / (entries.len() - ROWS) as f32;
            p.fill_rounded_rect(Rect::new(WIDTH - 10.0, y, 3.0, thumb_h), 1.5, pal.text_muted)?;
        }
        if view.action_failed {
            self.line("Windows couldn't change the notifications.", Rect::new(16.0, 425.0, WIDTH - 32.0, 26.0), pal.accent, 12.0)?;
        }
        Ok(())
    }
}

pub(crate) fn paint_tab(p: &Painter<'_>, hits: &mut HitMap, theme: &Theme) -> Result<()> {
    let scene = Scene { painter: p, theme, now: listener::now_seconds() };
    read(|view| PANEL.with(|slot| scene.render(hits, &mut slot.borrow_mut(), view)))
}

pub(crate) fn paint_toast_content(p: &Painter<'_>, theme: &Theme, entry: &Entry, image: Option<&ImageData>, bounds: Rect, expanded: bool) -> Result<()> {
    let pal = &theme.palette;
    if expanded {
        icon(p, theme, entry, image, Rect::new(bounds.x + 14.0, bounds.y + 44.0, 46.0, 46.0), 10.0)?;
        let x = bounds.x + 70.0;
        let w = (bounds.width - 82.0).max(1.0);
        p.draw_text(&entry.app_name, Rect::new(x, bounds.y + 43.0, (w - 70.0).max(1.0), 16.0),
            body(11.0), pal.text_muted, TextOptions::single_line())?;
        time(p, theme, entry, Rect::new(x + w - 66.0, bounds.y + 43.0, 66.0, 16.0), listener::now_seconds())?;
        p.draw_text(&entry.title, Rect::new(x, bounds.y + 60.0, w, 18.0), heading(13.0), pal.ink, TextOptions::single_line())?;
        p.draw_text(&entry.body, Rect::new(x, bounds.y + 81.0, w, 45.0), body(12.0), pal.text_muted,
            TextOptions { wrap: true, ellipsis: true, exact_line_height: true, ..TextOptions::default() })?;
        p.draw_text("Notifications  ›", Rect::new(x, bounds.y + 133.0, w, 17.0),
            body(11.0), pal.text_muted, TextOptions::single_line())
    } else {
        let y = bounds.y + (bounds.height - 19.0) * 0.5;
        icon(p, theme, entry, image, Rect::new(bounds.x + 9.0, y, 19.0, 19.0), 5.0)?;
        let opts = TextOptions::single_line();
        let app_size = p.measure_text(&entry.app_name, heading(12.0), opts, 98.0, 20.0)
            .map_or(70.0, |(width, _)| width.min(96.0).ceil());
        let label = format!("{} ·", entry.app_name);
        p.draw_text(&label, Rect::new(bounds.x + 34.0, bounds.y, app_size + 8.0, bounds.height),
            heading(12.0), pal.ink, opts)?;
        let x = bounds.x + 46.0 + app_size;
        let text = if entry.body.is_empty() { &entry.title } else { &entry.body };
        p.draw_text(first_line(text), Rect::new(x, bounds.y, (bounds.right() - x - 9.0).max(1.0), bounds.height),
            body(12.0), pal.text_muted, opts)
    }
}

#[cfg(test)]
pub(crate) fn gallery_panel(p: &Painter<'_>, theme: &Theme, status: Status, entries: Vec<Entry>, detail: bool) -> Result<()> {
    let mut view = View::default();
    view.status = status;
    let read_ids: Vec<_> = entries.iter().filter(|entry| !entry.unread).map(|entry| entry.id).collect();
    view.feed.replace(entries, &Options::default());
    for id in read_ids { view.feed.mark_read(id); }
    let mut panel = Panel::default();
    if detail {
        panel.selected = view.feed.entries().first().map(Entry::key);
    }
    Scene { painter: p, theme, now: listener::now_seconds() }.render(&mut HitMap::default(), &mut panel, &view)
}

#[cfg(test)]
mod tests {
    #[test]
    fn banners_come_back_when_the_listener_cannot_deliver() {
        assert!(listener_broken(&Status::Unavailable));
        assert!(listener_broken(&Status::Error));
        assert!(listener_broken(&Status::PermissionNeeded { denied: true }));
        assert!(!listener_broken(&Status::Ready));
        assert!(!listener_broken(&Status::Loading));
    }

    use super::*;
    use crate::config::{ColorMode, Material};
    use crate::ui::surface::{DibSurface, Graphics};
    use crate::ui::DpiScale;

    #[test]
    fn toast_policy_reveals_smart_hidden_island_and_reports_each_skip() {
        let input = ToastPolicy {
            fullscreen: false, dnd: true, in_dnd: true, enabled: true, tab_on: true,
            island: IslandAvailability::SmartHidden, blocked: false,
        };
        assert_eq!(decide_toast(input), Ok(()));
        assert_eq!(decide_toast(ToastPolicy { island: IslandAvailability::Shown, ..input }), Ok(()));
        assert_eq!(decide_toast(ToastPolicy { fullscreen: true, ..input }), Err(Skip::Fullscreen));
        assert_eq!(decide_toast(ToastPolicy { in_dnd: false, ..input }), Err(Skip::DndDisabled));
        assert_eq!(decide_toast(ToastPolicy { dnd: false, in_dnd: false, ..input }), Ok(()));
        assert_eq!(decide_toast(ToastPolicy { tab_on: false, ..input }), Err(Skip::TabOff));
        assert_eq!(decide_toast(ToastPolicy { island: IslandAvailability::Unavailable, ..input }), Err(Skip::IslandUnavailable));
        assert_eq!(decide_toast(ToastPolicy { blocked: true, ..input }), Err(Skip::BlockedApp));
        assert_eq!(decide_toast(ToastPolicy { enabled: false, ..input }), Err(Skip::SettingOff));
    }

    #[test]
    fn paints_separate_row_dismiss_and_detail_actions() {
        let gfx = Graphics::new().unwrap();
        let theme = Theme::new(ColorMode::Dark, Material::Solid, 38);
        let mut surface = DibSurface::new_px(gfx, 540, 470, 96).unwrap();
        let mut view = View::default();
        view.status = Status::Ready;
        view.feed.replace(vec![Entry::new(1, "Sample".into(), "Example", "Title", "Full notification", 0)], &Options::default());
        let mut panel = Panel { hover: Some(ROW), ..Panel::default() };
        let scale = DpiScale::from_dpi(96);
        surface.render(theme.palette.solid, |p| {
            let scene = Scene { painter: p, theme: &theme, now: 0 };
            let mut hits = HitMap::default();
            scene.render(&mut hits, &mut panel, &view)?;
            assert_eq!(hits.hit_test_dip(Point::new(100.0, 99.0), scale).unwrap().id, ROW);
            assert_eq!(hits.hit_test_dip(Point::new(505.0, 100.0), scale).unwrap().id, DISMISS);
            panel.selected = panel.painted[0];
            let mut hits = HitMap::default();
            scene.render(&mut hits, &mut panel, &view)?;
            assert_eq!(hits.hit_test_dip(Point::new(45.0, 50.0), scale).unwrap().id, BACK);
            assert!((165..230).any(|y| hits.hit_test_dip(Point::new(50.0, y as f32), scale)
                .is_some_and(|hit| hit.id == OPEN_APP)));
            assert!(hits.hit_test_dip(Point::new(50.0, 443.0), scale).is_none());
            Ok(())
        }).unwrap();
    }
}
