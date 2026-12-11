//! Topmost Island Pill:
//! - Topmost, horizontally centred on the primary monitor, 5px from the top edge, 28px tall
//! - Never takes focus (`WS_EX_NOACTIVATE`, `MA_NOACTIVATE`, `SWP_NOACTIVATE`)
//! - Default (idle): 128px pill with accent dot and short date ("Fri 11 Dec"); midnight-only timer
//!   (0 idle CPU, 0 wakeups per minute)
//! - `--playing`: 190px pill with 18px placeholder cover, truncated title, and 4 animating accent
//!   equaliser bars matching `.claude/DESIGN_FROZEN.md` and `src/styles.css`

use std::f32::consts::PI;
use std::rc::Rc;
use std::time::Instant;

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DCRenderTarget, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetWindowLongPtrW, KillTimer, RegisterClassExW, SetTimer,
    SetWindowLongPtrW, SetWindowPos, GWLP_USERDATA, HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, WINDOWPOS, WM_DPICHANGED, WM_MOUSEACTIVATE, WM_NCDESTROY, WM_TIMER,
    WM_WINDOWPOSCHANGING, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

use crate::graphics::{primary_monitor, scale_dip, DibSurface, Graphics};
use crate::theme::{
    format_island_date, local_time, ms_until_next_midnight, ACCENT, COVER_BG, GLASS_FILL, INK,
    ISLAND_HEIGHT, ISLAND_IDLE_WIDTH, ISLAND_PLAYING_WIDTH, ISLAND_RADIUS, ISLAND_TOP_OFFSET, LINE,
    MUTED,
};
use crate::{register_window, unregister_window};

const CLASS_NAME: PCWSTR = w!("MarginNativeSpikeIsland");
const DATE_TIMER_ID: usize = 2001;
const EQ_TIMER_ID: usize = 2002;
const EQ_FRAME_MS: u32 = 33; // ~30 fps when --playing is active
const DEMO_TRACK_TITLE: &str = "Midnight Echoes — Demo Track";
const EQ_DELAYS: [f32; 4] = [0.0, -0.5, -0.2, -0.7]; // matches styles.css animation-delay

struct IslandState {
    gfx: Rc<Graphics>,
    surface: DibSurface,
    text_fmt: IDWriteTextFormat,
    playing: bool,
    dpi: u32,
    started_at: Instant,
}

impl IslandState {
    fn logical_width(&self) -> f32 {
        if self.playing {
            ISLAND_PLAYING_WIDTH
        } else {
            ISLAND_IDLE_WIDTH
        }
    }

    fn new(gfx: Rc<Graphics>, playing: bool, dpi: u32) -> Result<Self> {
        let logical_w = if playing {
            ISLAND_PLAYING_WIDTH
        } else {
            ISLAND_IDLE_WIDTH
        };
        let surface = DibSurface::new(
            &gfx,
            scale_dip(logical_w, dpi),
            scale_dip(ISLAND_HEIGHT, dpi),
            dpi,
        )?;
        let text_fmt = gfx.make_text_format(
            false,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            12.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        Ok(Self {
            gfx,
            surface,
            text_fmt,
            playing,
            dpi,
            started_at: Instant::now(),
        })
    }

    fn redraw(&mut self, hwnd: HWND, pos: Option<POINT>) -> Result<()> {
        let logical_w = self.logical_width();
        let w_px = scale_dip(logical_w, self.dpi);
        let h_px = scale_dip(ISLAND_HEIGHT, self.dpi);
        self.surface.resize(w_px, h_px, self.dpi)?;

        let clear = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };

        if self.playing {
            let elapsed = self.started_at.elapsed().as_secs_f32();
            let title_x = 10.0 + 18.0 + 8.0; // pad(10) + cover(18) + gap(8)
            let eq_w = 4.0 * 3.0 + 3.0 * 3.0; // 4 bars x 3px + 3 gaps x 3px = 21px
            let title_w = (logical_w - title_x - 8.0 - eq_w - 10.0).max(16.0);
            let (title_layout, _) =
                self.gfx
                    .create_layout(DEMO_TRACK_TITLE, &self.text_fmt, title_w, ISLAND_HEIGHT, false)?;

            self.surface.render(clear, |rt: &ID2D1DCRenderTarget| unsafe {
                let fill_brush = rt.CreateSolidColorBrush(&GLASS_FILL, None)?;
                let border_brush = rt.CreateSolidColorBrush(&LINE, None)?;
                let ink_brush = rt.CreateSolidColorBrush(&INK, None)?;
                let accent_brush = rt.CreateSolidColorBrush(&ACCENT, None)?;
                let cover_brush = rt.CreateSolidColorBrush(&COVER_BG, None)?;
                let muted_brush = rt.CreateSolidColorBrush(&MUTED, None)?;

                draw_pill_shell(rt, logical_w, &fill_brush, &border_brush);

                // 18x18 placeholder cover tile (radius 4) with subtle vinyl disc mark.
                let cover = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 10.0,
                        top: 5.0,
                        right: 28.0,
                        bottom: 23.0,
                    },
                    radiusX: 4.0,
                    radiusY: 4.0,
                };
                rt.FillRoundedRectangle(&cover, &cover_brush);
                let disc_outer = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: 19.0, y: 14.0 },
                    radiusX: 4.5,
                    radiusY: 4.5,
                };
                rt.DrawEllipse(&disc_outer, &muted_brush, 1.1, None);
                let disc_hole = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: 19.0, y: 14.0 },
                    radiusX: 1.4,
                    radiusY: 1.4,
                };
                rt.FillEllipse(&disc_hole, &accent_brush);

                // Truncated track title.
                rt.DrawTextLayout(
                    D2D_POINT_2F { x: title_x, y: 0.0 },
                    &title_layout,
                    &ink_brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );

                // 4 animating accent equaliser bars (3px wide, 3px apart, up to 10px tall).
                let eq_x = logical_w - 10.0 - eq_w;
                let eq_bottom = (ISLAND_HEIGHT + 10.0) * 0.5;
                for (i, delay) in EQ_DELAYS.iter().enumerate() {
                    let t = (elapsed - *delay).rem_euclid(1.8);
                    let p = if t <= 0.9 { t / 0.9 } else { (1.8 - t) / 0.9 };
                    let eased = 0.5 - 0.5 * (p * PI).cos();
                    let bar_h = 10.0 * (0.25 + 0.75 * eased);
                    let x = eq_x + (i as f32) * 6.0;
                    let bar_rect = D2D_RECT_F {
                        left: x,
                        top: eq_bottom - bar_h,
                        right: x + 3.0,
                        bottom: eq_bottom,
                    };
                    rt.FillRectangle(&bar_rect, &accent_brush);
                }

                Ok(())
            })?;
        } else {
            let st = local_time();
            let date_str = format_island_date(&st);
            let max_text_w = logical_w - 22.0 - 15.0; // pad(11*2) + dot(7) + gap(8)
            let (date_layout, _) =
                self.gfx
                    .create_layout(&date_str, &self.text_fmt, max_text_w, ISLAND_HEIGHT, false)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            unsafe {
                date_layout.GetMetrics(&mut metrics)?;
            }
            let content_w = 7.0 + 8.0 + metrics.widthIncludingTrailingWhitespace.min(max_text_w);
            let start_x = ((logical_w - content_w) * 0.5).max(11.0);

            self.surface.render(clear, |rt: &ID2D1DCRenderTarget| unsafe {
                let fill_brush = rt.CreateSolidColorBrush(&GLASS_FILL, None)?;
                let border_brush = rt.CreateSolidColorBrush(&LINE, None)?;
                let ink_brush = rt.CreateSolidColorBrush(&INK, None)?;
                let accent_brush = rt.CreateSolidColorBrush(&ACCENT, None)?;

                draw_pill_shell(rt, logical_w, &fill_brush, &border_brush);

                // 7px accent dot + "Fri 11 Dec".
                let dot = D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: start_x + 3.5,
                        y: ISLAND_HEIGHT * 0.5,
                    },
                    radiusX: 3.5,
                    radiusY: 3.5,
                };
                rt.FillEllipse(&dot, &accent_brush);

                rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x: start_x + 7.0 + 8.0,
                        y: 0.0,
                    },
                    &date_layout,
                    &ink_brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );

                Ok(())
            })?;
        }

        self.surface.present_layered(hwnd, pos)
    }
}

unsafe fn draw_pill_shell(
    rt: &ID2D1DCRenderTarget,
    logical_w: f32,
    fill_brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    border_brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) {
    let pill = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: 0.5,
            top: 0.5,
            right: logical_w - 0.5,
            bottom: ISLAND_HEIGHT - 0.5,
        },
        radiusX: ISLAND_RADIUS,
        radiusY: ISLAND_RADIUS,
    };
    rt.FillRoundedRectangle(&pill, fill_brush);
    rt.DrawRoundedRectangle(&pill, border_brush, 1.0, None);
}

fn centered_top_pos(logical_w: f32, dpi: u32) -> (POINT, i32, i32) {
    let mon = primary_monitor();
    let w_px = scale_dip(logical_w, dpi);
    let h_px = scale_dip(ISLAND_HEIGHT, dpi);
    let x = mon.bounds.left + ((mon.bounds.right - mon.bounds.left) - w_px) / 2;
    let y = mon.bounds.top + scale_dip(ISLAND_TOP_OFFSET, dpi);
    (POINT { x, y }, w_px, h_px)
}

pub fn create(gfx: Rc<Graphics>, playing: bool) -> Result<HWND> {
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
        let state = Box::new(IslandState::new(gfx, playing, mon.dpi)?);
        let logical_w = state.logical_width();
        let (pos, w_px, h_px) = centered_top_pos(logical_w, mon.dpi);
        let state_ptr = Box::into_raw(state);

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            CLASS_NAME,
            w!("Margin Native Island"),
            WS_POPUP,
            pos.x,
            pos.y,
            w_px,
            h_px,
            None,
            None,
            hinst,
            None,
        )?;

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        register_window(hwnd);

        let state_ref = &mut *state_ptr;
        state_ref.redraw(hwnd, Some(pos))?;

        if playing {
            let _ = SetTimer(hwnd, EQ_TIMER_ID, EQ_FRAME_MS, None);
        } else {
            // Idle mode: wake up only once at local midnight to roll the date.
            let next_day_ms = ms_until_next_midnight(&local_time());
            let _ = SetTimer(hwnd, DATE_TIMER_ID, next_day_ms, None);
        }

        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            pos.x,
            pos.y,
            w_px,
            h_px,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );

        Ok(hwnd)
    }
}

unsafe fn state_mut<'a>(hwnd: HWND) -> Option<&'a mut IslandState> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut IslandState;
    if ptr.is_null() {
        None
    } else {
        Some(&mut *ptr)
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
            }
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            if let Some(st) = state_mut(hwnd) {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                if new_dpi > 0 && new_dpi != st.dpi {
                    st.dpi = new_dpi;
                    let (pos, _, _) = centered_top_pos(st.logical_width(), st.dpi);
                    let _ = st.redraw(hwnd, Some(pos));
                }
            }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == EQ_TIMER_ID => {
            if let Some(st) = state_mut(hwnd) {
                if st.playing {
                    let _ = st.redraw(hwnd, None);
                }
            }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == DATE_TIMER_ID => {
            let _ = KillTimer(hwnd, DATE_TIMER_ID);
            if let Some(st) = state_mut(hwnd) {
                if !st.playing {
                    let _ = st.redraw(hwnd, None);
                    let next_day_ms = ms_until_next_midnight(&local_time());
                    let _ = SetTimer(hwnd, DATE_TIMER_ID, next_day_ms, None);
                }
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, EQ_TIMER_ID);
            let _ = KillTimer(hwnd, DATE_TIMER_ID);
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut IslandState;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
            unregister_window(hwnd);
        }
        _ => {}
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}
