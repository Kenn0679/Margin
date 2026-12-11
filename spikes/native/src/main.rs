//! Throwaway native Win32 + Direct2D + DirectWrite prototype for Margin.
//!
//! Usage:
//!   margin-native-spike [--playing] [--input] [--seconds N]

mod clock_window;
mod graphics;
mod input_window;
mod island_window;
mod theme;

use std::cell::RefCell;
use std::env;
use std::process::ExitCode;

use windows::core::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, GetMessageW, IsWindow, KillTimer, PostQuitMessage, SetTimer,
    TranslateMessage, MSG, WM_TIMER,
};

thread_local! {
    static OPEN_WINDOWS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

pub fn register_window(hwnd: HWND) {
    OPEN_WINDOWS.with(|list| list.borrow_mut().push(hwnd));
}

pub fn unregister_window(hwnd: HWND) {
    let empty = OPEN_WINDOWS.with(|list| {
        let mut v = list.borrow_mut();
        v.retain(|&h| h != hwnd);
        v.is_empty()
    });
    if empty {
        unsafe {
            PostQuitMessage(0);
        }
    }
}

fn destroy_all_windows() {
    let hwnds: Vec<HWND> = OPEN_WINDOWS.with(|list| list.borrow().clone());
    for hwnd in hwnds {
        unsafe {
            if IsWindow(hwnd).as_bool() {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

struct CliArgs {
    playing: bool,
    input: bool,
    seconds: Option<f64>,
    help: bool,
}

fn parse_args() -> std::result::Result<CliArgs, String> {
    let mut args = CliArgs {
        playing: false,
        input: false,
        seconds: None,
        help: false,
    };
    let mut it = env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--playing" => args.playing = true,
            "--input" => args.input = true,
            "--help" | "-h" => args.help = true,
            "--seconds" => {
                let val = it
                    .next()
                    .ok_or_else(|| "--seconds requires a numeric value".to_string())?;
                let secs: f64 = val
                    .parse()
                    .map_err(|_| format!("invalid --seconds value: {val}"))?;
                if !secs.is_finite() || secs < 0.0 {
                    return Err(format!("--seconds must be >= 0, got {val}"));
                }
                args.seconds = Some(secs);
            }
            other if other.starts_with("--seconds=") => {
                let val = &other["--seconds=".len()..];
                let secs: f64 = val
                    .parse()
                    .map_err(|_| format!("invalid --seconds value: {val}"))?;
                if !secs.is_finite() || secs < 0.0 {
                    return Err(format!("--seconds must be >= 0, got {val}"));
                }
                args.seconds = Some(secs);
            }
            unknown => return Err(format!("unknown argument: {unknown}")),
        }
    }
    Ok(args)
}

fn run(args: CliArgs) -> Result<()> {
    unsafe {
        // Per-monitor DPI awareness v2 before creating any window or querying monitor metrics.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }

    let run_res = (|| -> Result<()> {
        let gfx = graphics::Graphics::new()?;

        let _clock = clock_window::create(gfx.clone())?;
        let _island = island_window::create(gfx.clone(), args.playing)?;
        if args.input {
            let _input = input_window::create(gfx.clone())?;
        }

        let exit_timer_id = args.seconds.map(|secs| {
            let ms = (secs * 1000.0).round().clamp(10.0, u32::MAX as f64) as u32;
            unsafe { SetTimer(HWND::default(), 0, ms, None) }
        });

        let mut msg = MSG::default();
        loop {
            let ret = unsafe { GetMessageW(&mut msg, HWND::default(), 0, 0).0 };
            if ret <= 0 {
                break;
            }
            if let Some(tid) = exit_timer_id {
                if msg.hwnd.0.is_null() && msg.message == WM_TIMER && msg.wParam.0 == tid {
                    unsafe {
                        let _ = KillTimer(HWND::default(), tid);
                    }
                    destroy_all_windows();
                    continue;
                }
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if let Some(tid) = exit_timer_id {
            unsafe {
                let _ = KillTimer(HWND::default(), tid);
            }
        }
        Ok(())
    })();

    unsafe {
        CoUninitialize();
    }
    run_res
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            eprintln!("usage: margin-native-spike [--playing] [--input] [--seconds N]");
            return ExitCode::FAILURE;
        }
    };

    if args.help {
        println!("margin-native-spike [--playing] [--input] [--seconds N]");
        return ExitCode::SUCCESS;
    }

    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fatal: {e}");
            ExitCode::FAILURE
        }
    }
}
