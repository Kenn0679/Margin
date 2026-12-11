//! Throwaway Win32 spike to compare desktop-widget pinning techniques on Windows 11.
//!
//! Usage:
//!   cargo build --example desktop_pin --release
//!   target/release/examples/desktop_pin.exe <bottom|owned|hook> <x> <y>
//!
//! Modes:
//!   - `bottom`: Plain unowned top-level tool window pinned at `HWND_BOTTOM` via
//!     `SetWindowPos` + `WM_WINDOWPOSCHANGING`.
//!   - `owned`:  Same as `bottom`, plus owned (`CreateWindowExW` owner / `GWLP_HWNDPARENT`)
//!     by the top-level desktop shell window hosting `SHELLDLL_DefView` (`Progman` on
//!     Windows 11 24H2; top-level `WorkerW` hosting `SHELLDLL_DefView` on pre-24H2 layouts).
//!   - `hook`:   Unowned top-level tool window kept immediately above the current
//!     `SHELLDLL_DefView` host via `SetWinEventHook` (`EVENT_SYSTEM_FOREGROUND`,
//!     `EVENT_SYSTEM_MINIMIZESTART..=EVENT_SYSTEM_MINIMIZEEND`), `TaskbarCreated`, and a
//!     lightweight Z-order drift check — no cross-process owner link to `explorer.exe`.
//!
//! Safety invariants:
//!   - Never sends `0x052C` to `Progman`.
//!   - Never reparents any window (`SetParent` is not used).
//!   - Never modifies any Explorer window style, position, or hierarchy.
//!   - Auto-exits after 90 seconds.

#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(not(windows))]
fn main() {
    eprintln!("desktop_pin is a Windows-only spike.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    win_impl::run();
}

#[cfg(windows)]
mod win_impl {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering};
    use std::time::Instant;

    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HBRUSH, HGDIOBJ,
        PAINTSTRUCT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowExW,
        FindWindowW, GetMessageW, GetWindow, GetWindowLongPtrW, IsWindow, KillTimer, LoadCursorW,
        PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SetTimer, SetWindowLongPtrW,
        SetWindowPos, SetWindowTextW, TranslateMessage, UnregisterClassW, CS_HREDRAW, CS_VREDRAW,
        EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
        GWLP_HWNDPARENT, GWL_EXSTYLE, GW_HWNDPREV, GW_OWNER, HTCAPTION, HWND_BOTTOM, HWND_TOP,
        IDC_ARROW, MA_NOACTIVATE, MSG, SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WINDOWPOS, WINEVENT_OUTOFCONTEXT,
        WINEVENT_SKIPOWNPROCESS, WM_DESTROY, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_NCLBUTTONDOWN,
        WM_PAINT, WM_TIMER, WM_WINDOWPOSCHANGING, WNDCLASSEXW, WS_CAPTION, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    const WINDOW_WIDTH: i32 = 200;
    const WINDOW_HEIGHT: i32 = 100;
    const AUTO_EXIT_MS: u32 = 90_000;
    const SYNC_POLL_MS: u32 = 250;

    const EXIT_TIMER_ID: usize = 1;
    const SYNC_TIMER_ID: usize = 2;

    /// Solid magenta RGB(255, 0, 255) in Win32 COLORREF (0x00BBGGRR).
    const MAGENTA_COLORREF: COLORREF = COLORREF(0x00FF_00FF);

    const CLASS_NAME: PCWSTR = w!("MarginDesktopPinSpike");
    const BASE_TITLE: &str = "Margin pin spike";

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u32)]
    enum Mode {
        Bottom = 0,
        Owned = 1,
        Hook = 2,
    }

    impl Mode {
        fn parse(s: &str) -> Option<Self> {
            match s.trim().to_ascii_lowercase().as_str() {
                "bottom" => Some(Self::Bottom),
                "owned" => Some(Self::Owned),
                "hook" => Some(Self::Hook),
                _ => None,
            }
        }

        fn from_u32(v: u32) -> Self {
            match v {
                1 => Self::Owned,
                2 => Self::Hook,
                _ => Self::Bottom,
            }
        }

        fn as_str(self) -> &'static str {
            match self {
                Self::Bottom => "bottom",
                Self::Owned => "owned",
                Self::Hook => "hook",
            }
        }
    }

    struct Args {
        mode: Mode,
        x: i32,
        y: i32,
    }

    static MODE: AtomicU32 = AtomicU32::new(0);
    static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
    static BG_BRUSH: AtomicIsize = AtomicIsize::new(0);
    static CLICK_COUNT: AtomicUsize = AtomicUsize::new(0);
    static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
    static ALLOW_INTERNAL_ZORDER: AtomicBool = AtomicBool::new(false);
    static FOREGROUND_HOOK: AtomicIsize = AtomicIsize::new(0);
    static MINIMIZE_HOOK: AtomicIsize = AtomicIsize::new(0);

    fn print_usage(prog: &str) {
        eprintln!("Usage: {prog} <bottom|owned|hook> <x> <y>");
        eprintln!("  mode: bottom | owned | hook");
        eprintln!("  x, y: initial top-left screen coordinates in pixels (integers)");
        eprintln!("Example: {prog} owned 120 120");
    }

    fn parse_args() -> Result<Args, ()> {
        let raw: Vec<String> = std::env::args().collect();
        let prog = raw
            .first()
            .map(String::as_str)
            .unwrap_or("desktop_pin");

        let mut mode: Option<Mode> = None;
        let mut positional: Vec<String> = Vec::new();

        let mut i = 1;
        while i < raw.len() {
            let arg = &raw[i];
            if let Some(val) = arg
                .strip_prefix("--mode=")
                .or_else(|| arg.strip_prefix("mode="))
            {
                mode = Mode::parse(val);
                if mode.is_none() {
                    eprintln!("Unknown mode: {val}");
                    print_usage(prog);
                    return Err(());
                }
            } else if arg == "--mode" || arg == "-m" {
                i += 1;
                let Some(val) = raw.get(i) else {
                    eprintln!("Missing value for {arg}");
                    print_usage(prog);
                    return Err(());
                };
                mode = Mode::parse(val);
                if mode.is_none() {
                    eprintln!("Unknown mode: {val}");
                    print_usage(prog);
                    return Err(());
                }
            } else if arg == "--help" || arg == "-h" {
                print_usage(prog);
                return Err(());
            } else {
                positional.push(arg.clone());
            }
            i += 1;
        }

        let mut pos_idx = 0;
        let mode = match mode {
            Some(m) => m,
            None => {
                let Some(first) = positional.get(pos_idx) else {
                    print_usage(prog);
                    return Err(());
                };
                pos_idx += 1;
                match Mode::parse(first) {
                    Some(m) => m,
                    None => {
                        eprintln!("Unknown mode: {first}");
                        print_usage(prog);
                        return Err(());
                    }
                }
            }
        };

        let (x, y) = match (positional.get(pos_idx), positional.get(pos_idx + 1)) {
            (Some(xs), Some(ys)) => {
                let x = xs.parse::<i32>().map_err(|_| {
                    eprintln!("Invalid x coordinate: {xs}");
                    print_usage(prog);
                })?;
                let y = ys.parse::<i32>().map_err(|_| {
                    eprintln!("Invalid y coordinate: {ys}");
                    print_usage(prog);
                })?;
                (x, y)
            }
            _ => {
                eprintln!("Expected <x> <y> coordinates.");
                print_usage(prog);
                return Err(());
            }
        };

        Ok(Args { mode, x, y })
    }

    /// Resolves the top-level desktop shell window that currently hosts `SHELLDLL_DefView`.
    ///
    /// On Windows 11 24H2 (raised-desktop Progman architecture), `SHELLDLL_DefView` remains
    /// a direct child of `Progman`, so this returns `Progman`.
    /// On Windows 10 / Windows 11 <=23H2 (or if a wallpaper tool moved `SHELLDLL_DefView`
    /// onto a top-level `WorkerW`), this returns that hosting top-level `WorkerW` instead of
    /// an empty `Progman`.
    /// Falls back to `Progman` if `SHELLDLL_DefView` cannot be located.
    ///
    /// Read-only: never sends `0x052C` and never modifies any Explorer window.
    unsafe fn find_desktop_shell_host() -> Option<(HWND, &'static str)> {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok();
        if let Some(pm) = progman {
            if !pm.0.is_null()
                && FindWindowExW(pm, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null())
                    .is_ok()
            {
                return Some((pm, "Progman (direct SHELLDLL_DefView host)"));
            }
        }

        let mut worker = HWND::default();
        while let Ok(w) = FindWindowExW(HWND::default(), worker, w!("WorkerW"), PCWSTR::null()) {
            if w.0.is_null() {
                break;
            }
            if FindWindowExW(w, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok() {
                return Some((w, "WorkerW (top-level SHELLDLL_DefView host)"));
            }
            worker = w;
        }

        progman
            .filter(|pm| !pm.0.is_null())
            .map(|pm| (pm, "Progman (fallback; SHELLDLL_DefView not found)"))
    }

    fn hwnd_hex(hwnd: HWND) -> usize {
        hwnd.0 as usize
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn set_title_with_count(hwnd: HWND, count: usize) {
        let title = if count == 0 {
            BASE_TITLE.to_string()
        } else {
            format!("{BASE_TITLE} ({count})")
        };
        let wide = to_wide_null(&title);
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }

    fn handle_left_click(hwnd: HWND, source: &str) {
        let count = CLICK_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
        unsafe {
            set_title_with_count(hwnd, count);
        }
        println!("[click] #{count} ({source})");
    }

    /// Places `our_hwnd` immediately above the current `SHELLDLL_DefView` host in Z-order.
    ///
    /// - When the desktop host is at the bottom (normal state), immediately above it is
    ///   above the wallpaper & icons and below every normal app window.
    /// - When Win+D raises the desktop host above normal app windows, immediately above it
    ///   is above the raised desktop (so the window stays visible) and below topmost overlays.
    /// - No-ops when `our_hwnd` is already directly above `shell_host`.
    unsafe fn sync_above_shell_host(our_hwnd: HWND) {
        if our_hwnd.0.is_null() || !IsWindow(our_hwnd).as_bool() {
            return;
        }

        let Some((shell_host, _)) = find_desktop_shell_host() else {
            return;
        };

        // Fast path: already immediately above shell_host in Z-order.
        if let Ok(prev) = GetWindow(shell_host, GW_HWNDPREV) {
            if prev == our_hwnd {
                return;
            }
        }

        // Walk upward from shell_host to find the nearest non-topmost window above it
        // (ignoring our own window). If all windows above shell_host are topmost (or none
        // exist, as happens when Win+D raises the desktop), use HWND_TOP so our non-topmost
        // window lands at the top of the non-topmost band — right above shell_host.
        let mut insert_after = HWND_TOP;
        let mut cur = shell_host;
        for _ in 0..1024 {
            let Ok(prev) = GetWindow(cur, GW_HWNDPREV) else {
                break;
            };
            if prev.0.is_null() {
                break;
            }
            cur = prev;
            if prev == our_hwnd {
                continue;
            }
            let ex_style = GetWindowLongPtrW(prev, GWL_EXSTYLE) as u32;
            if (ex_style & WS_EX_TOPMOST.0) != 0 {
                continue;
            }
            insert_after = prev;
            break;
        }

        ALLOW_INTERNAL_ZORDER.store(true, Ordering::SeqCst);
        let res = SetWindowPos(
            our_hwnd,
            insert_after,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        ALLOW_INTERNAL_ZORDER.store(false, Ordering::SeqCst);

        if let Err(e) = res {
            eprintln!("[hook] SetWindowPos sync failed: {e}");
        }
    }

    unsafe extern "system" fn win_event_proc(
        _hook: HWINEVENTHOOK,
        _event: u32,
        _hwnd: HWND,
        _id_object: i32,
        _id_child: i32,
        _event_thread: u32,
        _event_time: u32,
    ) {
        let raw = MAIN_HWND.load(Ordering::Relaxed);
        if raw != 0 {
            sync_above_shell_host(HWND(raw as *mut c_void));
        }
    }

    unsafe fn install_hooks() {
        let fg = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if fg.is_invalid() {
            eprintln!("[hook] SetWinEventHook(EVENT_SYSTEM_FOREGROUND) failed");
        } else {
            FOREGROUND_HOOK.store(fg.0 as isize, Ordering::SeqCst);
        }

        let min = SetWinEventHook(
            EVENT_SYSTEM_MINIMIZESTART,
            EVENT_SYSTEM_MINIMIZEEND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if min.is_invalid() {
            eprintln!("[hook] SetWinEventHook(EVENT_SYSTEM_MINIMIZE*) failed");
        } else {
            MINIMIZE_HOOK.store(min.0 as isize, Ordering::SeqCst);
        }
    }

    unsafe fn uninstall_hooks() {
        let fg = FOREGROUND_HOOK.swap(0, Ordering::SeqCst);
        if fg != 0 {
            let _ = UnhookWinEvent(HWINEVENTHOOK(fg as *mut c_void));
        }
        let min = MINIMIZE_HOOK.swap(0, Ordering::SeqCst);
        if min != 0 {
            let _ = UnhookWinEvent(HWINEVENTHOOK(min as *mut c_void));
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let taskbar_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
        if taskbar_msg != 0 && msg == taskbar_msg {
            let mode = Mode::from_u32(MODE.load(Ordering::Relaxed));
            let owner_now = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
            match find_desktop_shell_host() {
                Some((host, desc)) => println!(
                    "[explorer] TaskbarCreated received; new shell host={:#x} ({desc}), current GW_OWNER={:#x}",
                    hwnd_hex(host),
                    hwnd_hex(owner_now)
                ),
                None => println!(
                    "[explorer] TaskbarCreated received; shell host not found, current GW_OWNER={:#x}",
                    hwnd_hex(owner_now)
                ),
            }
            if mode == Mode::Hook {
                sync_above_shell_host(hwnd);
            }
            return LRESULT(0);
        }

        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),

            WM_WINDOWPOSCHANGING => {
                let wp = &mut *(lparam.0 as *mut WINDOWPOS);
                wp.flags |= SWP_NOACTIVATE;

                let mode = Mode::from_u32(MODE.load(Ordering::Relaxed));
                match mode {
                    Mode::Bottom | Mode::Owned => {
                        if (wp.flags & SWP_NOZORDER) == SET_WINDOW_POS_FLAGS(0) {
                            wp.hwndInsertAfter = HWND_BOTTOM;
                        }
                    }
                    Mode::Hook => {
                        if !ALLOW_INTERNAL_ZORDER.load(Ordering::Relaxed)
                            && (wp.flags & SWP_NOZORDER) == SET_WINDOW_POS_FLAGS(0)
                        {
                            wp.flags |= SWP_NOZORDER;
                        }
                    }
                }
                LRESULT(0)
            }

            WM_LBUTTONDOWN => {
                handle_left_click(hwnd, "client");
                LRESULT(0)
            }

            WM_NCLBUTTONDOWN => {
                if wparam.0 == HTCAPTION as usize {
                    // Treat title-bar left clicks as clicks too instead of entering a
                    // DefWindowProcW drag loop that could disturb focus or Z-order.
                    handle_left_click(hwnd, "titlebar");
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }

            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.0.is_null() {
                    let brush = HBRUSH(BG_BRUSH.load(Ordering::Relaxed) as *mut c_void);
                    if !brush.0.is_null() {
                        let _ = FillRect(hdc, &ps.rcPaint, brush);
                    }
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }

            WM_TIMER => {
                match wparam.0 {
                    EXIT_TIMER_ID => {
                        println!("[exit] 90s auto-exit timer fired; destroying window.");
                        let _ = KillTimer(hwnd, EXIT_TIMER_ID);
                        let _ = KillTimer(hwnd, SYNC_TIMER_ID);
                        let _ = DestroyWindow(hwnd);
                    }
                    SYNC_TIMER_ID => {
                        if Mode::from_u32(MODE.load(Ordering::Relaxed)) == Mode::Hook {
                            sync_above_shell_host(hwnd);
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }

            WM_DESTROY => {
                println!("[lifecycle] WM_DESTROY received.");
                let _ = KillTimer(hwnd, EXIT_TIMER_ID);
                let _ = KillTimer(hwnd, SYNC_TIMER_ID);
                uninstall_hooks();
                MAIN_HWND.store(0, Ordering::SeqCst);
                PostQuitMessage(0);
                LRESULT(0)
            }

            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn run() {
        let args = match parse_args() {
            Ok(a) => a,
            Err(()) => std::process::exit(2),
        };

        MODE.store(args.mode as u32, Ordering::SeqCst);
        let started = Instant::now();

        unsafe {
            let hinstance: HINSTANCE = GetModuleHandleW(None)
                .map(Into::into)
                .unwrap_or_default();

            let brush = CreateSolidBrush(MAGENTA_COLORREF);
            if brush.0.is_null() {
                eprintln!("CreateSolidBrush failed");
                std::process::exit(1);
            }
            BG_BRUSH.store(brush.0 as isize, Ordering::SeqCst);

            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance,
                hCursor: cursor,
                hbrBackground: brush,
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };

            if RegisterClassExW(&wc) == 0 {
                eprintln!("RegisterClassExW failed");
                let _ = DeleteObject(HGDIOBJ(brush.0));
                std::process::exit(1);
            }

            let taskbar_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
            TASKBAR_CREATED_MSG.store(taskbar_msg, Ordering::SeqCst);

            let shell_host = find_desktop_shell_host();
            match shell_host {
                Some((host, desc)) => {
                    println!("[init] Desktop shell host: {:#x} ({desc})", hwnd_hex(host));
                }
                None => {
                    println!("[init] Desktop shell host: not found");
                }
            }

            let owner_for_create = match (args.mode, shell_host) {
                (Mode::Owned, Some((host, _))) => host,
                _ => HWND::default(),
            };

            let title_wide = to_wide_null(BASE_TITLE);
            let hwnd = match CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLASS_NAME,
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP | WS_CAPTION,
                args.x,
                args.y,
                WINDOW_WIDTH,
                WINDOW_HEIGHT,
                owner_for_create,
                None,
                hinstance,
                None,
            ) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("CreateWindowExW failed: {e}");
                    let _ = UnregisterClassW(CLASS_NAME, hinstance);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                    std::process::exit(1);
                }
            };

            MAIN_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

            // In owned mode, verify ownership took effect; if CreateWindowExW did not bind
            // the cross-process owner, apply GWLP_HWNDPARENT explicitly as fallback.
            if args.mode == Mode::Owned {
                if let Some((host, _)) = shell_host {
                    let current_owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
                    if current_owner != host {
                        SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, host.0 as isize);
                    }
                    let final_owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
                    println!(
                        "[init] Owned mode: requested owner={:#x}, effective GW_OWNER={:#x}",
                        hwnd_hex(host),
                        hwnd_hex(final_owner)
                    );
                } else {
                    eprintln!("[init] Owned mode warning: desktop shell host not found; running unowned.");
                }
            }

            // Show without activating, positioned according to mode.
            match args.mode {
                Mode::Bottom | Mode::Owned => {
                    if let Err(e) = SetWindowPos(
                        hwnd,
                        HWND_BOTTOM,
                        args.x,
                        args.y,
                        WINDOW_WIDTH,
                        WINDOW_HEIGHT,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    ) {
                        eprintln!("Initial SetWindowPos(HWND_BOTTOM) failed: {e}");
                    }
                }
                Mode::Hook => {
                    ALLOW_INTERNAL_ZORDER.store(true, Ordering::SeqCst);
                    let show_res = SetWindowPos(
                        hwnd,
                        HWND_BOTTOM,
                        args.x,
                        args.y,
                        WINDOW_WIDTH,
                        WINDOW_HEIGHT,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    ALLOW_INTERNAL_ZORDER.store(false, Ordering::SeqCst);
                    if let Err(e) = show_res {
                        eprintln!("Initial SetWindowPos failed: {e}");
                    }
                    sync_above_shell_host(hwnd);
                    install_hooks();
                    let _ = SetTimer(hwnd, SYNC_TIMER_ID, SYNC_POLL_MS, None);
                }
            }

            let _ = SetTimer(hwnd, EXIT_TIMER_ID, AUTO_EXIT_MS, None);

            println!(
                "[ready] mode={} hwnd={:#x} pos=({}, {}) size={}x{} auto_exit=90s",
                args.mode.as_str(),
                hwnd_hex(hwnd),
                args.x,
                args.y,
                WINDOW_WIDTH,
                WINDOW_HEIGHT
            );

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            uninstall_hooks();
            let _ = UnregisterClassW(CLASS_NAME, hinstance);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            println!(
                "[done] Exited cleanly after {:.1}s (total clicks: {}).",
                started.elapsed().as_secs_f32(),
                CLICK_COUNT.load(Ordering::Relaxed)
            );
        }
    }
}
