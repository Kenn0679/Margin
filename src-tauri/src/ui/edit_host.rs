use std::cell::Cell;
use std::ffi::c_void;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::Once;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, InvalidateRect, SetBkColor, SetTextColor, HBRUSH,
    HDC, HFONT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_UP,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetForegroundWindow,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, IsWindow,
    MoveWindow, RegisterClassExW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, EN_CHANGE, ES_AUTOHSCROLL,
    GWLP_USERDATA, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, WA_INACTIVE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_ACTIVATE, WM_CHAR, WM_COMMAND, WM_CTLCOLOREDIT, WM_ERASEBKGND, WM_KEYDOWN,
    WM_NCDESTROY, WM_SETFOCUS, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use crate::{app::AppHandle, logger};
use crate::ui::{notes_card::{colorref, dip_rect_to_screen, make_edit_font, next_composing}, tokens::{FontWeight, Theme, TypeStyle}, Rect};

fn post(f: impl FnOnce() + Send + 'static) {
    let _ = AppHandle.run_on_main_thread(f);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    Pass,
    Move(i32),
    Launch,
    Close,
    /// `WM_CHAR` echoes of handled keys (Enter, Esc, Ctrl+J/K/N/P) that would beep or insert.
    Swallow,
}

/// What the search field does with a keyboard message. Nothing acts while an IME composes
/// (Windows Vietnamese or CJK IME), so Enter never launches a half-composed query.
pub(crate) fn decide_key(msg: u32, wparam: usize, composing: bool, ctrl: bool, alt: bool) -> KeyAction {
    match msg {
        WM_KEYDOWN if composing || alt => KeyAction::Pass,
        WM_KEYDOWN => match wparam {
            k if k == VK_UP.0 as usize => KeyAction::Move(-1),
            k if k == VK_DOWN.0 as usize => KeyAction::Move(1),
            k if k == VK_PRIOR.0 as usize => KeyAction::Move(-(8)),
            k if k == VK_NEXT.0 as usize => KeyAction::Move(8),
            k if k == VK_RETURN.0 as usize && !ctrl => KeyAction::Launch,
            k if k == VK_ESCAPE.0 as usize => KeyAction::Close,
            0x4A | 0x4E if ctrl => KeyAction::Move(1),  // Ctrl+J, Ctrl+N
            0x4B | 0x50 if ctrl => KeyAction::Move(-1), // Ctrl+K, Ctrl+P
            _ => KeyAction::Pass,
        },
        // CR, LF (Ctrl+J), VT (Ctrl+K), SO (Ctrl+N), DLE (Ctrl+P), ESC.
        WM_CHAR if matches!(wparam, 0x0D | 0x0A | 0x0B | 0x0E | 0x10 | 0x1B) => KeyAction::Swallow,
        _ => KeyAction::Pass,
    }
}

// ---------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------

const FIELD_CLASS: PCWSTR = w!("MarginLauncherFieldHost");
const FIELD_SUBCLASS_ID: usize = 6401;
const EM_LIMITTEXT: u32 = 0x00C5;
const EM_SETCUEBANNER: u32 = 0x1501;
static REGISTER_FIELD_CLASS: Once = Once::new();

pub(crate) struct FieldShared {
    pub(crate) host: Cell<HWND>,
    edit: Cell<HWND>,
    composing: Cell<bool>,
    font: Cell<HFONT>,
    brush: Cell<HBRUSH>,
    ink: Cell<COLORREF>,
    fill: Cell<COLORREF>,
    dpi: Cell<u32>,
    line_px: Cell<i32>,
    key: fn(KeyAction),
    changed: fn(),
    inactive: fn(),
}

impl FieldShared {
    pub(crate) fn clear(&self) {
        self.composing.set(false);
        let _ = unsafe { SetWindowTextW(self.edit.get(), w!("")) };
    }

    pub(crate) fn text(&self) -> String {
        let edit = self.edit.get();
        unsafe {
            let len = GetWindowTextLengthW(edit).max(0) as usize;
            let mut buf = vec![0u16; len + 1];
            let n = GetWindowTextW(edit, &mut buf).max(0) as usize;
            String::from_utf16_lossy(&buf[..n.min(len)])
        }
    }

    pub(crate) fn set_theme(&self, theme: &Theme) {
        let pal = &theme.palette;
        self.ink.set(colorref(pal.ink));
        // Matches the opaque search band the panel paints.
        self.fill.set(colorref(pal.solid));
        let old = self.brush.replace(unsafe { CreateSolidBrush(self.fill.get()) });
        unsafe {
            if !old.0.is_null() {
                let _ = DeleteObject(old);
            }
            let _ = InvalidateRect(self.host.get(), None, BOOL(1));
            let _ = InvalidateRect(self.edit.get(), None, BOOL(1));
        }
    }

    fn set_dpi(&self, dpi: u32) {
        if self.dpi.replace(dpi) == dpi {
            return;
        }
        let size = TypeStyle::inter(FontWeight::Medium, 15.0, 1.25).size;
        let (font, line) = make_edit_font(self.edit.get(), size, dpi);
        self.line_px.set(line);
        let old = self.font.replace(font);
        if !old.0.is_null() {
            let _ = unsafe { DeleteObject(old) };
        }
    }

    /// Shows the popup on top and gives it foreground focus; false if Windows refused.
    pub(crate) fn focus(&self) -> bool {
        let host = self.host.get();
        unsafe {
            let _ = SetWindowPos(host, HWND_TOPMOST, 0, 0, 0, 0, SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE);
            if !SetForegroundWindow(host).as_bool() && GetForegroundWindow() != host {
                return false;
            }
            let _ = SetFocus(self.edit.get());
        }
        true
    }

    fn release_gdi(&self) {
        unsafe {
            let font = self.font.replace(HFONT::default());
            if !font.0.is_null() {
                let _ = DeleteObject(font);
            }
            let brush = self.brush.replace(HBRUSH::default());
            if !brush.0.is_null() {
                let _ = DeleteObject(brush);
            }
        }
    }
}

pub(crate) struct FieldHost {
    pub(crate) shared: Rc<FieldShared>,
}

impl FieldHost {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create(
        panel: HWND, theme: &Theme, dpi: u32, placeholder: &str, limit: usize,
        key: fn(KeyAction), changed: fn(), inactive: fn(),
    ) -> Option<Self> {
        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;
            REGISTER_FIELD_CLASS.call_once(|| {
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(field_host_proc),
                    hInstance: hinst.into(),
                    lpszClassName: FIELD_CLASS,
                    ..Default::default()
                };
                RegisterClassExW(&wc);
            });
            let shared = Rc::new(FieldShared {
                host: Cell::new(HWND::default()),
                edit: Cell::new(HWND::default()),
                composing: Cell::new(false),
                font: Cell::new(HFONT::default()),
                brush: Cell::new(HBRUSH::default()),
                ink: Cell::new(COLORREF(0)),
                fill: Cell::new(COLORREF(0)),
                dpi: Cell::new(0),
                line_px: Cell::new(20),
                key, changed, inactive,
            });
            // Owned by the panel (always above it, destroyed with it); a tool window stays out of
            // Alt+Tab and the taskbar.
            let host = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                FIELD_CLASS,
                w!("Margin Island input"),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                1,
                1,
                panel,
                None,
                hinst,
                None,
            )
            .map_err(|e| logger::error(format!("launcher: field popup failed: {e}")))
            .ok()?;
            shared.host.set(host);
            SetWindowLongPtrW(host, GWLP_USERDATA, Rc::into_raw(shared.clone()) as isize);
            let edit = match create_edit_control(host, hinst) {
                Ok(h) => h,
                Err(e) => {
                    logger::error(format!("launcher: search EDIT failed: {e}"));
                    let _ = DestroyWindow(host);
                    return None;
                }
            };
            shared.edit.set(edit);
            SendMessageW(edit, EM_LIMITTEXT, WPARAM(limit), LPARAM(0));
            let cue: Vec<u16> = placeholder.encode_utf16().chain(std::iter::once(0)).collect();
            // wParam TRUE: the placeholder stays visible while the field has focus.
            SendMessageW(edit, EM_SETCUEBANNER, WPARAM(1), LPARAM(cue.as_ptr() as isize));
            let _ = SetWindowSubclass(edit, Some(field_edit_proc), FIELD_SUBCLASS_ID, Rc::as_ptr(&shared) as usize);
            shared.set_dpi(dpi);
            shared.set_theme(theme);
            Some(Self { shared })
        }
    }

    /// Moves the popup over the field of a panel at `origin` (screen px) and `dpi`.
    pub(crate) fn place(&self, origin: POINT, dpi: u32, field: Rect) {
        let sh = &self.shared;
        sh.set_dpi(dpi);
        let rect = dip_rect_to_screen(origin.x, origin.y, field, dpi);
        let w = (rect.right - rect.left).max(1);
        let h = (rect.bottom - rect.top).max(1);
        let line = sh.line_px.get().min(h);
        unsafe {
            let _ = MoveWindow(sh.edit.get(), 0, (h - line) / 2, w, line, BOOL(1));
            let _ = MoveWindow(sh.host.get(), rect.left, rect.top, w, h, BOOL(1));
        }
    }
}

pub(crate) unsafe fn create_edit_control(
    host: HWND,
    hinst: windows::Win32::Foundation::HMODULE,
) -> windows::core::Result<HWND> {
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("EDIT"), w!(""),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0, 0, 1, 1, host, None, hinst, None,
        )
    }
}

impl Drop for FieldHost {
    fn drop(&mut self) {
        let host = self.shared.host.get();
        unsafe {
            if IsWindow(host).as_bool() {
                let _ = DestroyWindow(host);
            }
        }
    }
}

unsafe extern "system" fn field_host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const FieldShared;
    let Some(sh) = ptr.as_ref() else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match msg {
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                sh.composing.set(false);
                post(sh.inactive);
            } else {
                let _ = SetFocus(sh.edit.get());
            }
            return LRESULT(0);
        }
        WM_SETFOCUS => {
            let _ = SetFocus(sh.edit.get());
            return LRESULT(0);
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut c_void);
            SetTextColor(hdc, sh.ink.get());
            SetBkColor(hdc, sh.fill.get());
            return LRESULT(sh.brush.get().0 as isize);
        }
        WM_ERASEBKGND => {
            let mut rc = RECT::default();
            if GetClientRect(hwnd, &mut rc).is_ok() {
                FillRect(HDC(wparam.0 as *mut c_void), &rc, sh.brush.get());
            }
            return LRESULT(1);
        }
        WM_COMMAND => {
            if ((wparam.0 >> 16) & 0xFFFF) as u32 == EN_CHANGE && lparam.0 == sh.edit.get().0 as isize {
                post(sh.changed);
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const FieldShared;
            if !ptr.is_null() {
                let owned = Rc::from_raw(ptr);
                owned.release_gdi();
                drop(owned);
            }
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn key_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

unsafe extern "system" fn field_edit_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uidsubclass: usize,
    dwrefdata: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(field_edit_proc), uidsubclass);
        return DefSubclassProc(hwnd, msg, wparam, lparam);
    }
    let Some(sh) = (dwrefdata as *const FieldShared).as_ref() else {
        return DefSubclassProc(hwnd, msg, wparam, lparam);
    };
    sh.composing.set(next_composing(msg, sh.composing.get()));
    let (ctrl, alt) = if msg == WM_KEYDOWN { (key_down(VK_CONTROL), key_down(VK_MENU)) } else { (false, false) };
    match decide_key(msg, wparam.0, sh.composing.get(), ctrl, alt) {
        KeyAction::Pass => DefSubclassProc(hwnd, msg, wparam, lparam),
        KeyAction::Swallow => LRESULT(0),
        action => {
            let callback = sh.key;
            post(move || callback(action));
            LRESULT(0)
        }
    }
}
