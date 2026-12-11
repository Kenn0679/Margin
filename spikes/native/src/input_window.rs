//! Separate `--input` probe window:
//! One self-drawn Direct2D + DirectWrite single-line text field supporting:
//! - ASCII & Unicode typing (`WM_CHAR` with UTF-16 surrogate pair decoding)
//! - UniKey Vietnamese (`WH_KEYBOARD_LL` -> synthetic `VK_BACK` + `KEYEVENTF_UNICODE` / `VK_PACKET`
//!   -> `WM_CHAR`; control chars ignored in `WM_CHAR` to prevent double-backspace)
//! - Windows IMM32 IME inline composition (`WM_IME_SETCONTEXT`, `WM_IME_STARTCOMPOSITION`,
//!   `WM_IME_COMPOSITION` with `GCS_COMPSTR` / `GCS_RESULTSTR` / `GCS_CURSORPOS` / `GCS_COMPATTR`,
//!   `WM_IME_ENDCOMPOSITION`, plus `ImmSetCompositionWindow` & `ImmSetCandidateWindow` tracking)
//! - Caret rendering, focus-only blink timer (0 idle CPU when unfocused), Left/Right/Home/End,
//!   Backspace/Delete, mouse hit-test caret positioning, and horizontal scroll tracking.

use std::ffi::c_void;
use std::mem::size_of;
use std::rc::Rc;

use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DCRenderTarget, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_HIT_TEST_METRICS, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, ImmSetCandidateWindow,
    ImmSetCompositionWindow, ATTR_TARGET_CONVERTED, ATTR_TARGET_NOTCONVERTED, CANDIDATEFORM,
    CFS_CANDIDATEPOS, CFS_POINT, COMPOSITIONFORM, GCS_COMPATTR, GCS_COMPSTR, GCS_CURSORPOS,
    GCS_RESULTSTR, IME_COMPOSITION_STRING, ISC_SHOWUICOMPOSITIONWINDOW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, VK_BACK, VK_DELETE, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RIGHT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, GetWindowLongPtrW, KillTimer, LoadCursorW,
    PostMessageW, RegisterClassExW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, GWLP_USERDATA, HTCLIENT, IDC_ARROW, IDC_IBEAM, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_SHOW, WM_CHAR, WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND, WM_IME_COMPOSITION,
    WM_IME_ENDCOMPOSITION, WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SETFOCUS, WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_CAPTION, WS_EX_APPWINDOW, WS_OVERLAPPED, WS_SYSMENU,
};

use crate::graphics::{primary_monitor, scale_dip, DibSurface, Graphics};
use crate::theme::{
    ACCENT, INK, INPUT_FIELD_FILL, INPUT_WIN_HEIGHT, INPUT_WIN_WIDTH, LINE, MUTED, SOLID_FILL,
};
use crate::{register_window, unregister_window};

const CLASS_NAME: PCWSTR = w!("MarginNativeSpikeInput");
const CARET_TIMER_ID: usize = 3001;
const CARET_BLINK_MS: u32 = 530;

// Field geometry in logical DIPs.
const FIELD_X: f32 = 20.0;
const FIELD_Y: f32 = 46.0;
const FIELD_W: f32 = INPUT_WIN_WIDTH - 40.0;
const FIELD_H: f32 = 42.0;
const FIELD_PAD_X: f32 = 12.0;
const FIELD_RADIUS: f32 = 10.0;

struct InputState {
    gfx: Rc<Graphics>,
    surface: DibSurface,
    label_fmt: IDWriteTextFormat,
    input_fmt: IDWriteTextFormat,
    mono_fmt: IDWriteTextFormat,
    dpi: u32,
    client_w_px: i32,
    client_h_px: i32,
    text: String,
    caret_byte: usize,
    comp_text: String,
    comp_cursor_u16: usize,
    comp_attrs: Vec<u8>,
    pending_high_surrogate: Option<u16>,
    scroll_x: f32,
    focused: bool,
    caret_visible: bool,
    last_event: String,
}

impl InputState {
    fn new(gfx: Rc<Graphics>, dpi: u32) -> Result<Self> {
        let w_px = scale_dip(INPUT_WIN_WIDTH, dpi);
        let h_px = scale_dip(INPUT_WIN_HEIGHT, dpi);
        let surface = DibSurface::new(&gfx, w_px, h_px, dpi)?;

        let label_fmt = gfx.make_text_format(
            false,
            DWRITE_FONT_WEIGHT_MEDIUM,
            12.5,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;
        let input_fmt = gfx.make_text_format(
            false,
            DWRITE_FONT_WEIGHT_MEDIUM,
            15.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let mono_fmt = gfx.make_text_format(
            true,
            DWRITE_FONT_WEIGHT_NORMAL,
            11.0,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            true,
        )?;

        Ok(Self {
            gfx,
            surface,
            label_fmt,
            input_fmt,
            mono_fmt,
            dpi,
            client_w_px: w_px,
            client_h_px: h_px,
            text: String::new(),
            caret_byte: 0,
            comp_text: String::new(),
            comp_cursor_u16: 0,
            comp_attrs: Vec::new(),
            pending_high_surrogate: None,
            scroll_x: 0.0,
            focused: false,
            caret_visible: false,
            last_event: "ready".to_string(),
        })
    }

    fn display_text(&self) -> (String, usize, usize, usize) {
        let mut combined = String::with_capacity(self.text.len() + self.comp_text.len());
        combined.push_str(&self.text[..self.caret_byte]);
        let comp_start_u16 = utf16_len(&combined);
        combined.push_str(&self.comp_text);
        let comp_end_u16 = utf16_len(&combined);
        combined.push_str(&self.text[self.caret_byte..]);

        let caret_u16 = if self.comp_text.is_empty() {
            comp_start_u16
        } else {
            comp_start_u16 + self.comp_cursor_u16.min(comp_end_u16 - comp_start_u16)
        };
        (combined, comp_start_u16, comp_end_u16, caret_u16)
    }

    fn inner_text_width(&self) -> f32 {
        FIELD_W - FIELD_PAD_X * 2.0
    }

    fn insert_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.text.insert_str(self.caret_byte, s);
        self.caret_byte += s.len();
    }

    fn backspace(&mut self) -> bool {
        if self.caret_byte == 0 {
            return false;
        }
        if let Some((prev_idx, _)) = self.text[..self.caret_byte].char_indices().next_back() {
            self.text.drain(prev_idx..self.caret_byte);
            self.caret_byte = prev_idx;
            true
        } else {
            false
        }
    }

    fn delete_forward(&mut self) -> bool {
        if self.caret_byte >= self.text.len() {
            return false;
        }
        if let Some(ch) = self.text[self.caret_byte..].chars().next() {
            let end = self.caret_byte + ch.len_utf8();
            self.text.drain(self.caret_byte..end);
            true
        } else {
            false
        }
    }

    fn move_left(&mut self) {
        if let Some((prev_idx, _)) = self.text[..self.caret_byte].char_indices().next_back() {
            self.caret_byte = prev_idx;
        }
    }

    fn move_right(&mut self) {
        if let Some(ch) = self.text[self.caret_byte..].chars().next() {
            self.caret_byte += ch.len_utf8();
        }
    }

    fn caret_x_in_text(&self, combined: &str, caret_u16: usize) -> f32 {
        if combined.is_empty() {
            return 0.0;
        }
        let Ok((layout, _)) =
            self.gfx
                .create_layout(combined, &self.input_fmt, 100_000.0, FIELD_H, false)
        else {
            return 0.0;
        };
        let mut px = 0.0f32;
        let mut py = 0.0f32;
        let mut hit = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ = layout.HitTestTextPosition(caret_u16 as u32, false, &mut px, &mut py, &mut hit);
        }
        px
    }

    fn update_scroll(&mut self, caret_x: f32) {
        let view_w = self.inner_text_width();
        let margin = 4.0;
        if caret_x - self.scroll_x > view_w - margin {
            self.scroll_x = (caret_x - (view_w - margin)).max(0.0);
        } else if caret_x - self.scroll_x < 0.0 {
            self.scroll_x = caret_x.max(0.0);
        }
        if self.text.is_empty() && self.comp_text.is_empty() {
            self.scroll_x = 0.0;
        }
    }

    fn caret_client_px(&self) -> (i32, i32) {
        let (combined, _, _, caret_u16) = self.display_text();
        let caret_x = self.caret_x_in_text(&combined, caret_u16);
        let dip_x = (FIELD_X + FIELD_PAD_X + caret_x - self.scroll_x)
            .clamp(FIELD_X + FIELD_PAD_X, FIELD_X + FIELD_W - FIELD_PAD_X);
        let dip_y = FIELD_Y + 8.0;
        (scale_dip(dip_x, self.dpi), scale_dip(dip_y, self.dpi))
    }

    unsafe fn sync_ime_window_pos(&self, hwnd: HWND) {
        let himc = ImmGetContext(hwnd);
        if himc.0.is_null() {
            return;
        }
        let (cx, cy) = self.caret_client_px();
        let comp_form = COMPOSITIONFORM {
            dwStyle: CFS_POINT,
            ptCurrentPos: POINT { x: cx, y: cy },
            rcArea: RECT::default(),
        };
        let _ = ImmSetCompositionWindow(himc, &comp_form);

        let cand_form = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_CANDIDATEPOS,
            ptCurrentPos: POINT {
                x: cx,
                y: scale_dip(FIELD_Y + FIELD_H + 4.0, self.dpi),
            },
            rcArea: RECT::default(),
        };
        let _ = ImmSetCandidateWindow(himc, &cand_form);
        let _ = ImmReleaseContext(hwnd, himc);
    }

    fn hit_test_click(&mut self, client_x_px: i32, client_y_px: i32) -> bool {
        let scale = self.dpi as f32 / 96.0;
        let x_dip = client_x_px as f32 / scale;
        let y_dip = client_y_px as f32 / scale;
        if x_dip < FIELD_X
            || x_dip > FIELD_X + FIELD_W
            || y_dip < FIELD_Y
            || y_dip > FIELD_Y + FIELD_H
        {
            return false;
        }
        if !self.comp_text.is_empty() {
            return true;
        }
        let rel_x = (x_dip - (FIELD_X + FIELD_PAD_X) + self.scroll_x).max(0.0);
        let rel_y = (y_dip - FIELD_Y).clamp(0.0, FIELD_H);
        if let Ok((layout, _)) =
            self.gfx
                .create_layout(&self.text, &self.input_fmt, 100_000.0, FIELD_H, false)
        {
            let mut trailing = BOOL(0);
            let mut inside = BOOL(0);
            let mut metrics = DWRITE_HIT_TEST_METRICS::default();
            unsafe {
                if layout
                    .HitTestPoint(rel_x, rel_y, &mut trailing, &mut inside, &mut metrics)
                    .is_ok()
                {
                    let target_u16 = metrics.textPosition as usize
                        + if trailing.as_bool() {
                            metrics.length as usize
                        } else {
                            0
                        };
                    self.caret_byte = utf16_offset_to_utf8(&self.text, target_u16);
                }
            }
        }
        true
    }

    fn paint(&mut self, hwnd: HWND) -> Result<()> {
        self.surface
            .resize(self.client_w_px, self.client_h_px, self.dpi)?;

        let (combined, comp_start_u16, comp_end_u16, caret_u16) = self.display_text();
        let caret_x = self.caret_x_in_text(&combined, caret_u16);
        self.update_scroll(caret_x);

        let (label_layout, _) = self.gfx.create_layout(
            "Input probe — typing, IME composition & UniKey Vietnamese",
            &self.label_fmt,
            FIELD_W,
            20.0,
            false,
        )?;

        let is_empty = combined.is_empty();
        let (field_layout, _) = if is_empty {
            self.gfx.create_layout(
                "Type here (ASCII, IME, or UniKey Vietnamese)…",
                &self.input_fmt,
                self.inner_text_width(),
                FIELD_H,
                false,
            )?
        } else {
            self.gfx
                .create_layout(&combined, &self.input_fmt, 100_000.0, FIELD_H, false)?
        };

        // Precompute underline segment(s) for inline IME composition string.
        let mut comp_segments: Vec<(f32, f32, bool)> = Vec::new();
        if !self.comp_text.is_empty() && comp_end_u16 > comp_start_u16 {
            let mut x0 = 0.0f32;
            let mut y0 = 0.0f32;
            let mut m0 = DWRITE_HIT_TEST_METRICS::default();
            let mut x1 = 0.0f32;
            let mut y1 = 0.0f32;
            let mut m1 = DWRITE_HIT_TEST_METRICS::default();
            let comp_len = comp_end_u16 - comp_start_u16;
            if self.comp_attrs.len() >= comp_len {
                let mut i = 0usize;
                while i < comp_len {
                    let is_target = matches!(
                        self.comp_attrs[i] as u32,
                        ATTR_TARGET_CONVERTED | ATTR_TARGET_NOTCONVERTED
                    );
                    let start = i;
                    while i < comp_len
                        && matches!(
                            self.comp_attrs[i] as u32,
                            ATTR_TARGET_CONVERTED | ATTR_TARGET_NOTCONVERTED
                        ) == is_target
                    {
                        i += 1;
                    }
                    unsafe {
                        let _ = field_layout.HitTestTextPosition(
                            (comp_start_u16 + start) as u32,
                            false,
                            &mut x0,
                            &mut y0,
                            &mut m0,
                        );
                        let _ = field_layout.HitTestTextPosition(
                            (comp_start_u16 + i - 1) as u32,
                            true,
                            &mut x1,
                            &mut y1,
                            &mut m1,
                        );
                    }
                    comp_segments.push((x0, x1, is_target));
                }
            } else {
                unsafe {
                    let _ = field_layout.HitTestTextPosition(
                        comp_start_u16 as u32,
                        false,
                        &mut x0,
                        &mut y0,
                        &mut m0,
                    );
                    let _ = field_layout.HitTestTextPosition(
                        (comp_end_u16 - 1) as u32,
                        true,
                        &mut x1,
                        &mut y1,
                        &mut m1,
                    );
                }
                comp_segments.push((x0, x1, true));
            }
        }

        let char_count = self.text.chars().count();
        let caret_chars = self.text[..self.caret_byte].chars().count();
        let status_line_1 = format!(
            "chars: {char_count}   utf8: {} B   caret: {caret_chars}   last: {}",
            self.text.len(),
            self.last_event
        );
        let status_line_2 = if self.comp_text.is_empty() {
            "Esc closes · supports IMM32 composition & UniKey VK_BACK + WM_CHAR".to_string()
        } else {
            format!(
                "IME composing ({} utf16): \"{}\"",
                utf16_len(&self.comp_text),
                self.comp_text
            )
        };
        let (status1_layout, _) =
            self.gfx
                .create_layout(&status_line_1, &self.mono_fmt, FIELD_W, 18.0, false)?;
        let (status2_layout, _) =
            self.gfx
                .create_layout(&status_line_2, &self.mono_fmt, FIELD_W, 18.0, false)?;

        let focused = self.focused;
        let caret_visible = self.caret_visible;
        let scroll_x = self.scroll_x;
        let inner_w = self.inner_text_width();

        self.surface
            .render(SOLID_FILL, |rt: &ID2D1DCRenderTarget| unsafe {
                let field_fill = rt.CreateSolidColorBrush(&INPUT_FIELD_FILL, None)?;
                let line_brush = rt.CreateSolidColorBrush(&LINE, None)?;
                let ink_brush = rt.CreateSolidColorBrush(&INK, None)?;
                let muted_brush = rt.CreateSolidColorBrush(&MUTED, None)?;
                let accent_brush = rt.CreateSolidColorBrush(&ACCENT, None)?;

                // Header label.
                rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x: FIELD_X,
                        y: 18.0,
                    },
                    &label_layout,
                    &muted_brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );

                // Focus ring: 2px accent at 2px offset (DESIGN_FROZEN.md).
                if focused {
                    let ring = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: FIELD_X - 3.0,
                            top: FIELD_Y - 3.0,
                            right: FIELD_X + FIELD_W + 3.0,
                            bottom: FIELD_Y + FIELD_H + 3.0,
                        },
                        radiusX: FIELD_RADIUS + 3.0,
                        radiusY: FIELD_RADIUS + 3.0,
                    };
                    rt.DrawRoundedRectangle(&ring, &accent_brush, 2.0, None);
                }

                // Field surface + 1px line border.
                let field_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: FIELD_X + 0.5,
                        top: FIELD_Y + 0.5,
                        right: FIELD_X + FIELD_W - 0.5,
                        bottom: FIELD_Y + FIELD_H - 0.5,
                    },
                    radiusX: FIELD_RADIUS,
                    radiusY: FIELD_RADIUS,
                };
                rt.FillRoundedRectangle(&field_rr, &field_fill);
                rt.DrawRoundedRectangle(&field_rr, &line_brush, 1.0, None);

                // Clip inner text + IME underline + caret.
                let clip = D2D_RECT_F {
                    left: FIELD_X + FIELD_PAD_X - 1.0,
                    top: FIELD_Y + 2.0,
                    right: FIELD_X + FIELD_PAD_X + inner_w + 1.0,
                    bottom: FIELD_Y + FIELD_H - 2.0,
                };
                rt.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

                let text_origin_x = FIELD_X + FIELD_PAD_X - if is_empty { 0.0 } else { scroll_x };
                rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x: text_origin_x,
                        y: FIELD_Y,
                    },
                    &field_layout,
                    if is_empty { &muted_brush } else { &ink_brush },
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );

                // Inline IME composition underlines.
                let underline_y = FIELD_Y + FIELD_H - 9.0;
                for (x0, x1, is_target) in &comp_segments {
                    let brush = if *is_target { &accent_brush } else { &ink_brush };
                    let thickness = if *is_target { 2.0 } else { 1.0 };
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: text_origin_x + *x0,
                            y: underline_y,
                        },
                        D2D_POINT_2F {
                            x: text_origin_x + *x1,
                            y: underline_y,
                        },
                        brush,
                        thickness,
                        None,
                    );
                }

                // Blinking caret.
                if focused && caret_visible {
                    let cx = FIELD_X + FIELD_PAD_X + caret_x - scroll_x;
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: cx,
                            y: FIELD_Y + 10.0,
                        },
                        D2D_POINT_2F {
                            x: cx,
                            y: FIELD_Y + FIELD_H - 10.0,
                        },
                        &accent_brush,
                        1.75,
                        None,
                    );
                }

                rt.PopAxisAlignedClip();

                // JetBrains Mono diagnostics below field.
                rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x: FIELD_X,
                        y: FIELD_Y + FIELD_H + 18.0,
                    },
                    &status1_layout,
                    &ink_brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x: FIELD_X,
                        y: FIELD_Y + FIELD_H + 38.0,
                    },
                    &status2_layout,
                    if self.comp_text.is_empty() {
                        &muted_brush
                    } else {
                        &accent_brush
                    },
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );

                Ok(())
            })?;

        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            self.surface.blit_to(hdc);
            let _ = EndPaint(hwnd, &ps);
        }
        Ok(())
    }
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn utf16_offset_to_utf8(s: &str, u16_pos: usize) -> usize {
    let mut u16_acc = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_acc >= u16_pos {
            return byte_idx;
        }
        u16_acc += ch.len_utf16();
    }
    s.len()
}

unsafe fn read_ime_string(
    himc: windows::Win32::UI::Input::Ime::HIMC,
    flag: IME_COMPOSITION_STRING,
) -> Option<String> {
    let bytes = ImmGetCompositionStringW(himc, flag, None, 0);
    if bytes <= 0 {
        return Some(String::new());
    }
    let u16_len = (bytes as usize) / 2;
    let mut buf = vec![0u16; u16_len];
    let read = ImmGetCompositionStringW(himc, flag, Some(buf.as_mut_ptr().cast()), bytes as u32);
    if read < 0 {
        return None;
    }
    let actual_u16 = (read as usize) / 2;
    Some(String::from_utf16_lossy(&buf[..actual_u16]))
}

unsafe fn read_ime_attrs(himc: windows::Win32::UI::Input::Ime::HIMC) -> Vec<u8> {
    let bytes = ImmGetCompositionStringW(himc, GCS_COMPATTR, None, 0);
    if bytes <= 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; bytes as usize];
    let read = ImmGetCompositionStringW(
        himc,
        GCS_COMPATTR,
        Some(buf.as_mut_ptr().cast()),
        bytes as u32,
    );
    if read > 0 {
        buf.truncate(read as usize);
        buf
    } else {
        Vec::new()
    }
}

pub fn create(gfx: Rc<Graphics>) -> Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let mon = primary_monitor();
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let ex_style = WS_EX_APPWINDOW;

        let mut rect = RECT {
            left: 0,
            top: 0,
            right: mon.scale(INPUT_WIN_WIDTH),
            bottom: mon.scale(INPUT_WIN_HEIGHT),
        };
        let _ = AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, mon.dpi);
        let win_w = rect.right - rect.left;
        let win_h = rect.bottom - rect.top;

        let work = mon.work;
        let x = work.left + ((work.right - work.left) - win_w) / 2;
        let y = work.top + ((work.bottom - work.top) - win_h) / 2 + mon.scale(80.0);

        let state = Box::new(InputState::new(gfx, mon.dpi)?);
        let state_ptr = Box::into_raw(state);

        let hwnd = CreateWindowExW(
            ex_style,
            CLASS_NAME,
            w!("Margin Native — Input Probe"),
            style,
            x,
            y,
            win_w,
            win_h,
            None,
            None,
            hinst,
            None,
        )?;

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        register_window(hwnd);

        // Dark title bar to match Margin Ink.
        let dark: BOOL = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const BOOL).cast::<c_void>(),
            size_of::<BOOL>() as u32,
        );

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(hwnd);
        let _ = InvalidateRect(hwnd, None, false);

        Ok(hwnd)
    }
}

unsafe fn state_mut<'a>(hwnd: HWND) -> Option<&'a mut InputState> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut InputState;
    if ptr.is_null() {
        None
    } else {
        Some(&mut *ptr)
    }
}

unsafe fn request_redraw(hwnd: HWND, st: &mut InputState, reset_caret: bool) {
    if reset_caret && st.focused {
        st.caret_visible = true;
        let _ = SetTimer(hwnd, CARET_TIMER_ID, CARET_BLINK_MS, None);
    }
    let _ = InvalidateRect(hwnd, None, false);
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                if let Some(st) = state_mut(hwnd) {
                    let mut pt = POINT::default();
                    if windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok()
                        && windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt).as_bool()
                    {
                        let scale = st.dpi as f32 / 96.0;
                        let x = pt.x as f32 / scale;
                        let y = pt.y as f32 / scale;
                        let over_field = x >= FIELD_X
                            && x <= FIELD_X + FIELD_W
                            && y >= FIELD_Y
                            && y <= FIELD_Y + FIELD_H;
                        let cur_id = if over_field { IDC_IBEAM } else { IDC_ARROW };
                        if let Ok(cur) = LoadCursorW(None, cur_id) {
                            SetCursor(cur);
                            return LRESULT(1);
                        }
                    }
                }
            }
        }
        WM_SETFOCUS => {
            if let Some(st) = state_mut(hwnd) {
                st.focused = true;
                st.caret_visible = true;
                st.sync_ime_window_pos(hwnd);
                let _ = SetTimer(hwnd, CARET_TIMER_ID, CARET_BLINK_MS, None);
                let _ = InvalidateRect(hwnd, None, false);
            }
            return LRESULT(0);
        }
        WM_KILLFOCUS => {
            let _ = KillTimer(hwnd, CARET_TIMER_ID);
            if let Some(st) = state_mut(hwnd) {
                st.focused = false;
                st.caret_visible = false;
                let _ = InvalidateRect(hwnd, None, false);
            }
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == CARET_TIMER_ID => {
            if let Some(st) = state_mut(hwnd) {
                if st.focused {
                    st.caret_visible = !st.caret_visible;
                    let _ = InvalidateRect(hwnd, None, false);
                } else {
                    let _ = KillTimer(hwnd, CARET_TIMER_ID);
                }
            }
            return LRESULT(0);
        }
        WM_SIZE => {
            if let Some(st) = state_mut(hwnd) {
                let mut rc = RECT::default();
                if GetClientRect(hwnd, &mut rc).is_ok() {
                    st.client_w_px = (rc.right - rc.left).max(1);
                    st.client_h_px = (rc.bottom - rc.top).max(1);
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            if let Some(st) = state_mut(hwnd) {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                if new_dpi > 0 && new_dpi != st.dpi {
                    st.dpi = new_dpi;
                    if lparam.0 != 0 {
                        let rc = *(lparam.0 as *const RECT);
                        let _ = SetWindowPos(
                            hwnd,
                            HWND::default(),
                            rc.left,
                            rc.top,
                            rc.right - rc.left,
                            rc.bottom - rc.top,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let _ = SetFocus(hwnd);
            if let Some(st) = state_mut(hwnd) {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if st.hit_test_click(x, y) {
                    st.last_event = "click caret".to_string();
                    st.sync_ime_window_pos(hwnd);
                    request_redraw(hwnd, st, true);
                }
            }
            return LRESULT(0);
        }
        WM_IME_SETCONTEXT => {
            // Suppress the floating OS composition window because we render preedit inline,
            // while keeping the OS candidate list popup intact.
            let filtered = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
            return DefWindowProcW(hwnd, msg, wparam, filtered);
        }
        WM_IME_STARTCOMPOSITION => {
            if let Some(st) = state_mut(hwnd) {
                st.comp_text.clear();
                st.comp_attrs.clear();
                st.comp_cursor_u16 = 0;
                st.last_event = "IME start".to_string();
                st.sync_ime_window_pos(hwnd);
                request_redraw(hwnd, st, true);
            }
            return LRESULT(0);
        }
        WM_IME_COMPOSITION => {
            if let Some(st) = state_mut(hwnd) {
                let flags = lparam.0 as u32;
                if flags == 0 {
                    st.comp_text.clear();
                    st.comp_attrs.clear();
                    st.comp_cursor_u16 = 0;
                    st.last_event = "IME cancel".to_string();
                    request_redraw(hwnd, st, true);
                    return LRESULT(0);
                }

                let himc = ImmGetContext(hwnd);
                if !himc.0.is_null() {
                    if (flags & GCS_RESULTSTR.0) != 0 {
                        if let Some(result_str) = read_ime_string(himc, GCS_RESULTSTR) {
                            let count = result_str.chars().count();
                            st.insert_str(&result_str);
                            st.comp_text.clear();
                            st.comp_attrs.clear();
                            st.comp_cursor_u16 = 0;
                            st.last_event = format!("IME commit ({count}ch)");
                        }
                    }
                    if (flags & GCS_COMPSTR.0) != 0 {
                        if let Some(comp) = read_ime_string(himc, GCS_COMPSTR) {
                            st.comp_text = comp;
                            st.comp_attrs = if (flags & GCS_COMPATTR.0) != 0 {
                                read_ime_attrs(himc)
                            } else {
                                Vec::new()
                            };
                            let cur = if (flags & GCS_CURSORPOS.0) != 0 {
                                let raw = ImmGetCompositionStringW(himc, GCS_CURSORPOS, None, 0);
                                if raw >= 0 {
                                    raw as usize
                                } else {
                                    utf16_len(&st.comp_text)
                                }
                            } else {
                                utf16_len(&st.comp_text)
                            };
                            st.comp_cursor_u16 = cur;
                            st.last_event = "IME compose".to_string();
                        }
                    }
                    let _ = ImmReleaseContext(hwnd, himc);
                }
                st.sync_ime_window_pos(hwnd);
                request_redraw(hwnd, st, true);
            }
            // Return 0 so DefWindowProcW does NOT duplicate GCS_RESULTSTR as WM_CHAR.
            return LRESULT(0);
        }
        WM_IME_ENDCOMPOSITION => {
            if let Some(st) = state_mut(hwnd) {
                st.comp_text.clear();
                st.comp_attrs.clear();
                st.comp_cursor_u16 = 0;
                st.last_event = "IME end".to_string();
                request_redraw(hwnd, st, true);
            }
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            if let Some(st) = state_mut(hwnd) {
                let vk = wparam.0 as u16;
                let handled = match vk {
                    x if x == VK_BACK.0 => {
                        if st.comp_text.is_empty() {
                            st.pending_high_surrogate = None;
                            if st.backspace() {
                                st.last_event = "VK_BACK".to_string();
                            }
                            true
                        } else {
                            false
                        }
                    }
                    x if x == VK_DELETE.0 => {
                        if st.comp_text.is_empty() {
                            st.pending_high_surrogate = None;
                            if st.delete_forward() {
                                st.last_event = "VK_DELETE".to_string();
                            }
                            true
                        } else {
                            false
                        }
                    }
                    x if x == VK_LEFT.0 => {
                        st.move_left();
                        st.last_event = "VK_LEFT".to_string();
                        true
                    }
                    x if x == VK_RIGHT.0 => {
                        st.move_right();
                        st.last_event = "VK_RIGHT".to_string();
                        true
                    }
                    x if x == VK_HOME.0 => {
                        st.caret_byte = 0;
                        st.last_event = "VK_HOME".to_string();
                        true
                    }
                    x if x == VK_END.0 => {
                        st.caret_byte = st.text.len();
                        st.last_event = "VK_END".to_string();
                        true
                    }
                    x if x == VK_ESCAPE.0 => {
                        if st.comp_text.is_empty() {
                            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                            return LRESULT(0);
                        }
                        false
                    }
                    _ => false,
                };
                if handled {
                    st.sync_ime_window_pos(hwnd);
                    request_redraw(hwnd, st, true);
                    return LRESULT(0);
                }
            }
        }
        WM_CHAR => {
            if let Some(st) = state_mut(hwnd) {
                let code = (wparam.0 & 0xFFFF) as u16;
                // Ignore ASCII control characters (including 0x08 Backspace, 0x0D Enter, 0x1B Esc)
                // so UniKey's synthetic VK_BACK never double-deletes.
                if code < 0x20 || code == 0x7F {
                    st.pending_high_surrogate = None;
                    return LRESULT(0);
                }

                let decoded: Option<char> = if (0xD800..=0xDBFF).contains(&code) {
                    st.pending_high_surrogate = Some(code);
                    None
                } else if (0xDC00..=0xDFFF).contains(&code) {
                    st.pending_high_surrogate.take().and_then(|hi| {
                        let cp =
                            0x1_0000 + (((hi as u32 - 0xD800) << 10) | (code as u32 - 0xDC00));
                        char::from_u32(cp)
                    })
                } else {
                    st.pending_high_surrogate = None;
                    char::from_u32(code as u32)
                };

                if let Some(ch) = decoded {
                    let mut buf = [0u8; 4];
                    let s = ch.encode_utf8(&mut buf);
                    st.insert_str(s);
                    st.last_event = format!("WM_CHAR U+{:04X}", ch as u32);
                    st.sync_ime_window_pos(hwnd);
                    request_redraw(hwnd, st, true);
                }
            }
            return LRESULT(0);
        }
        WM_PAINT => {
            if let Some(st) = state_mut(hwnd) {
                let _ = st.paint(hwnd);
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, CARET_TIMER_ID);
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut InputState;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
            unregister_window(hwnd);
        }
        _ => {}
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}
