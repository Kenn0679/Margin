//! Desktop Clock & Date card:
//! - Owned by the desktop shell host (`Progman` / `WorkerW` hosting `SHELLDLL_DefView`)
//! - Pinned to `HWND_BOTTOM`, survives Win+D, never activates
//! - Native per-pixel click-through outside the 20px-radius rounded card via `UpdateLayeredWindow`
//! - Smoothly draggable without stealing focus; minute-boundary one-shot timer (0 idle CPU)

use std::rc::Rc;

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DCRenderTarget, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, FindWindowExW, FindWindowW, GetCursorPos, GetWindowLongPtrW,
    GetWindowRect, KillTimer, LoadCursorW, RegisterClassExW, SetCursor, SetTimer,
    SetWindowLongPtrW, SetWindowPos, GWLP_HWNDPARENT, GWLP_USERDATA, HTCLIENT, HWND_BOTTOM,
    IDC_SIZEALL,
    MA_NOACTIVATE, SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    WINDOWPOS, WM_CAPTURECHANGED, WM_DPICHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_NCDESTROY, WM_SETCURSOR, WM_TIMER, WM_WINDOWPOSCHANGING, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::graphics::{monitor_from_point, primary_monitor, scale_dip, DibSurface, Graphics};
use crate::theme::{
    format_hh_mm, format_widget_date, local_time, ms_until_next_minute, ACCENT, CLOCK_HEIGHT,
    CLOCK_PAD_X, CLOCK_PAD_Y, CLOCK_RADIUS, CLOCK_TOP_OFFSET, CLOCK_WIDTH, DRAG_THRESHOLD_DIP,
    GLASS_FILL, INK, LINE,
};
use crate::{register_window, unregister_window};

const CLASS_NAME: PCWSTR = w!("MarginNativeSpikeClock");
const CLOCK_TIMER_ID: usize = 1001;

struct ClockState {
    gfx: Rc<Graphics>,
    surface: DibSurface,
    time_fmt: IDWriteTextFormat,
    date_fmt: IDWriteTextFormat,
    dpi: u32,
    dragging: bool,
    drag_moved: bool,
    drag_cursor_start: POINT,
    drag_win_start: POINT,
}

impl ClockState {
    fn new(gfx: Rc<Graphics>, dpi: u32) -> Result<Self> {
        let w_px = scale_dip(CLOCK_WIDTH, dpi);
        let h_px = scale_dip(CLOCK_HEIGHT, dpi);
        let surface = DibSurface::new(&gfx, w_px, h_px, dpi)?;

        let time_fmt = gfx.make_text_format(
            false,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            72.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            false,
        )?;
        unsafe {
            // Exact CSS `line-height: 1` for 72px Inter digits.
            time_fmt.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 72.0, 60.0)?;
        }

        let date_fmt = gfx.make_text_format(
            false,
            DWRITE_FONT_WEIGHT_MEDIUM,
            15.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;

        Ok(Self {
            gfx,
            surface,
            time_fmt,
            date_fmt,
            dpi,
            dragging: false,
            drag_moved: false,
            drag_cursor_start: POINT::default(),
            drag_win_start: POINT::default(),
        })
    }

    fn redraw(&mut self, hwnd: HWND, pos: Option<POINT>) -> Result<u32> {
        let st = local_time();
        let time_str = format_hh_mm(&st);
        let date_str = format_widget_date(&st);
        let next_ms = ms_until_next_minute(&st);

        let w_px = scale_dip(CLOCK_WIDTH, self.dpi);
        let h_px = scale_dip(CLOCK_HEIGHT, self.dpi);
        self.surface.resize(w_px, h_px, self.dpi)?;

        let (time_layout, _) =
            self.gfx
                .create_layout(&time_str, &self.time_fmt, CLOCK_WIDTH - CLOCK_PAD_X * 2.0, 74.0, true)?;
        let date_x = CLOCK_PAD_X + 8.0 + 8.0;
        let date_max_w = (CLOCK_WIDTH - date_x - CLOCK_PAD_X).max(16.0);
        let (date_layout, _) =
            self.gfx
                .create_layout(&date_str, &self.date_fmt, date_max_w, 20.0, false)?;

        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        self.surface.render(clear, |rt: &ID2D1DCRenderTarget| unsafe {
            let fill_brush = rt.CreateSolidColorBrush(&GLASS_FILL, None)?;
            let border_brush = rt.CreateSolidColorBrush(&LINE, None)?;
            let ink_brush = rt.CreateSolidColorBrush(&INK, None)?;
            let accent_brush = rt.CreateSolidColorBrush(&ACCENT, None)?;

            let card = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 0.5,
                    top: 0.5,
                    right: CLOCK_WIDTH - 0.5,
                    bottom: CLOCK_HEIGHT - 0.5,
                },
                radiusX: CLOCK_RADIUS,
                radiusY: CLOCK_RADIUS,
            };
            rt.FillRoundedRectangle(&card, &fill_brush);
            rt.DrawRoundedRectangle(&card, &border_brush, 1.0, None);

            // HH:mm in Inter 72px/600 tabular.
            rt.DrawTextLayout(
                D2D_POINT_2F {
                    x: CLOCK_PAD_X,
                    y: CLOCK_PAD_Y,
                },
                &time_layout,
                &ink_brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );

            // 8px below time: 8px accent dot + "Friday, 11 December" 15px/500.
            let date_y = CLOCK_PAD_Y + 72.0 + 8.0;
            let dot = D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: CLOCK_PAD_X + 4.0,
                    y: date_y + 10.0,
                },
                radiusX: 4.0,
                radiusY: 4.0,
            };
            rt.FillEllipse(&dot, &accent_brush);

            rt.DrawTextLayout(
                D2D_POINT_2F {
                    x: date_x,
                    y: date_y,
                },
                &date_layout,
                &ink_brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );

            Ok(())
        })?;

        self.surface.present_layered(hwnd, pos)?;
        Ok(next_ms)
    }
}

/// Resolves the top-level desktop shell host (`Progman` or `WorkerW` hosting `SHELLDLL_DefView`).
/// Read-only: mirrors `src-tauri/src/widgets.rs` (never sends `0x052C`, never calls `SetParent`).
unsafe fn find_desktop_shell_host() -> HWND {
    let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok();
    if let Some(pm) = progman {
        if !pm.0.is_null()
            && FindWindowExW(pm, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok()
        {
            return pm;
        }
    }

    let mut worker = HWND::default();
    while let Ok(w_hwnd) = FindWindowExW(HWND::default(), worker, w!("WorkerW"), PCWSTR::null()) {
        if w_hwnd.0.is_null() {
            break;
        }
        if FindWindowExW(w_hwnd, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok() {
            return w_hwnd;
        }
        worker = w_hwnd;
    }

    progman.unwrap_or_default()
}

pub fn create(gfx: Rc<Graphics>) -> Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let mon = primary_monitor();
        let w_px = mon.scale(CLOCK_WIDTH);
        let h_px = mon.scale(CLOCK_HEIGHT);
        let work = mon.work;
        let left = work.left + ((work.right - work.left) - w_px) / 2;
        let top = (work.top + mon.scale(CLOCK_TOP_OFFSET)).min((work.bottom - h_px).max(work.top));

        let owner = find_desktop_shell_host();
        let state = Box::new(ClockState::new(gfx, mon.dpi)?);
        let state_ptr = Box::into_raw(state);

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS_NAME,
            w!("Margin Native Clock"),
            WS_POPUP,
            left,
            top,
            w_px,
            h_px,
            None,
            None,
            hinst,
            None,
        )?;

        if !owner.0.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner.0 as isize);
        }

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        register_window(hwnd);

        let state_ref = &mut *state_ptr;
        let next_ms = state_ref.redraw(hwnd, Some(POINT { x: left, y: top }))?;
        let _ = SetTimer(hwnd, CLOCK_TIMER_ID, next_ms, None);

        let _ = SetWindowPos(
            hwnd,
            HWND_BOTTOM,
            left,
            top,
            w_px,
            h_px,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );

        Ok(hwnd)
    }
}

unsafe fn state_mut<'a>(hwnd: HWND) -> Option<&'a mut ClockState> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ClockState;
    if ptr.is_null() {
        None
    } else {
        Some(&mut *ptr)
    }
}

unsafe fn clamp_to_monitor_work_area(hwnd: HWND) {
    let mut wr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_err() {
        return;
    }
    let w = wr.right - wr.left;
    let h = wr.bottom - wr.top;
    let center = POINT {
        x: wr.left + w / 2,
        y: wr.top + h / 2,
    };
    let mon = monitor_from_point(center);
    let work = mon.work;
    let max_left = (work.right - w).max(work.left);
    let max_top = (work.bottom - h).max(work.top);
    let clamped_x = wr.left.clamp(work.left, max_left);
    let clamped_y = wr.top.clamp(work.top, max_top);
    if clamped_x != wr.left || clamped_y != wr.top {
        let _ = SetWindowPos(
            hwnd,
            HWND_BOTTOM,
            clamped_x,
            clamped_y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_WINDOWPOSCHANGING => {
            if lparam.0 != 0 {
                let wp = &mut *(lparam.0 as *mut WINDOWPOS);
                wp.flags |= SWP_NOACTIVATE;
                if (wp.flags & SWP_NOZORDER) == SET_WINDOW_POS_FLAGS(0) {
                    wp.hwndInsertAfter = HWND_BOTTOM;
                }
            }
            return LRESULT(0);
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                if let Ok(cur) = LoadCursorW(None, IDC_SIZEALL) {
                    SetCursor(cur);
                    return LRESULT(1);
                }
            }
        }
        WM_LBUTTONDOWN => {
            if let Some(st) = state_mut(hwnd) {
                let mut cur = POINT::default();
                let mut wr = RECT::default();
                if GetCursorPos(&mut cur).is_ok() && GetWindowRect(hwnd, &mut wr).is_ok() {
                    st.dragging = true;
                    st.drag_moved = false;
                    st.drag_cursor_start = cur;
                    st.drag_win_start = POINT {
                        x: wr.left,
                        y: wr.top,
                    };
                    SetCapture(hwnd);
                }
            }
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            if let Some(st) = state_mut(hwnd) {
                if st.dragging {
                    let mut cur = POINT::default();
                    if GetCursorPos(&mut cur).is_ok() {
                        let dx = cur.x - st.drag_cursor_start.x;
                        let dy = cur.y - st.drag_cursor_start.y;
                        if !st.drag_moved {
                            let thresh = DRAG_THRESHOLD_DIP * (st.dpi as f64 / 96.0);
                            if ((dx * dx + dy * dy) as f64) >= thresh * thresh {
                                st.drag_moved = true;
                            }
                        }
                        if st.drag_moved {
                            let new_x = st.drag_win_start.x + dx;
                            let new_y = st.drag_win_start.y + dy;
                            let _ = SetWindowPos(
                                hwnd,
                                HWND_BOTTOM,
                                new_x,
                                new_y,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                        }
                    }
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            let should_clamp = if let Some(st) = state_mut(hwnd) {
                if st.dragging {
                    let moved = st.drag_moved;
                    st.dragging = false;
                    st.drag_moved = false;
                    if msg == WM_LBUTTONUP {
                        let _ = ReleaseCapture();
                    }
                    moved
                } else {
                    false
                }
            } else {
                false
            };
            if should_clamp {
                clamp_to_monitor_work_area(hwnd);
            }
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            if let Some(st) = state_mut(hwnd) {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                if new_dpi > 0 && new_dpi != st.dpi {
                    st.dpi = new_dpi;
                    let suggested = if lparam.0 != 0 {
                        let rc = *(lparam.0 as *const RECT);
                        Some(POINT {
                            x: rc.left,
                            y: rc.top,
                        })
                    } else {
                        None
                    };
                    let _ = st.redraw(hwnd, suggested);
                }
            }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == CLOCK_TIMER_ID => {
            let _ = KillTimer(hwnd, CLOCK_TIMER_ID);
            if let Some(st) = state_mut(hwnd) {
                if let Ok(next_ms) = st.redraw(hwnd, None) {
                    let _ = SetTimer(hwnd, CLOCK_TIMER_ID, next_ms, None);
                }
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, CLOCK_TIMER_ID);
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut ClockState;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
            unregister_window(hwnd);
        }
        _ => {}
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}
