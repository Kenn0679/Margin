use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE,
};

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::{mpsc, OnceLock};

use windows::core::{Interface, BSTR, HRESULT, VARIANT};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, VARIANT_FALSE};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ILogonTrigger, ITaskService, TaskScheduler, TASK_ACTION_EXEC,
    TASK_CREATE_OR_UPDATE, TASK_INSTANCES_IGNORE_NEW, TASK_LOGON_INTERACTIVE_TOKEN,
    TASK_RUNLEVEL_LUA, TASK_TRIGGER_LOGON,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::logger;

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE_NAME: PCWSTR = w!("Margin");

static DEBUG_SKIP_LOGGED: AtomicBool = AtomicBool::new(false);
static WORKER: OnceLock<Option<mpsc::Sender<bool>>> = OnceLock::new();
const TASK_DESCRIPTION: &str = "Starts Margin in the desktop session at sign-in.";

pub fn apply(enabled: bool) {
    // Validation runs use a disposable profile and must leave the installed logon task alone.
    if std::env::var_os("MARGIN_GLASS_VALIDATION_PROFILE").is_some() {
        return;
    }
    if cfg!(debug_assertions) {
        if !DEBUG_SKIP_LOGGED.swap(true, Ordering::SeqCst) {
            logger::info("autostart skipped in debug build");
        }
        return;
    }

    // Scheduler calls can wait on the service during sign-in. Keep them off the UI thread
    // and apply changes in order when the user toggles autostart.
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        match std::thread::Builder::new()
            .name("margin-autostart".into())
            .spawn(move || {
                while let Ok(enabled) = rx.recv() {
                    apply_registration(enabled);
                }
            }) {
            Ok(_) => Some(tx),
            Err(err) => {
                logger::warn(format!(
                    "autostart: could not start registration worker: {err}"
                ));
                None
            }
        }
    });
    if let Some(worker) = worker {
        if worker.send(enabled).is_err() {
            logger::warn("autostart: registration worker stopped");
        }
    }
}

fn apply_registration(enabled: bool) {
    if !enabled {
        if let Err(err) = update_task(None) {
            logger::warn(format!("autostart: could not remove sign-in task: {err}"));
        }
        remove_run_entry();
        return;
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(err) => {
            logger::warn(format!("autostart: current_exe failed: {err}"));
            return;
        }
    };
    match update_task(Some(&exe)) {
        Ok(()) => remove_run_entry(),
        Err(err) => {
            logger::warn(format!(
                "autostart: sign-in task unavailable, using Run entry: {err}"
            ));
            enable_run_entry(&exe);
        }
    }
}

fn current_user_sid() -> windows::core::Result<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut bytes = 0;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut bytes);
        // The returned TOKEN_USER contains a pointer into this aligned buffer.
        let mut info = vec![0usize; (bytes as usize).div_ceil(std::mem::size_of::<usize>())];
        let result = GetTokenInformation(
            token,
            TokenUser,
            Some(info.as_mut_ptr().cast()),
            bytes,
            &mut bytes,
        );
        let _ = CloseHandle(token);
        result?;
        let user = &*info.as_ptr().cast::<TOKEN_USER>();
        let mut sid = windows::core::PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid)?;
        let text = sid.to_string();
        let _ = LocalFree(HLOCAL(sid.0.cast()));
        Ok(text?)
    }
}

struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn update_task(exe: Option<&Path>) -> windows::core::Result<()> {
    let sid = current_user_sid()?;
    let name = BSTR::from(format!("Margin Logon {sid}"));
    let sid = BSTR::from(sid);
    let missing = HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0);
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apartment = ComApartment;
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let none = VARIANT::default();
        service.Connect(&none, &none, &none, &none)?;
        let root = service.GetFolder(&BSTR::from(r"\"))?;
        let Some(exe) = exe else {
            return match root.DeleteTask(&name, 0) {
                Err(err) if err.code() == missing => Ok(()),
                result => result,
            };
        };

        let executable = BSTR::from_wide(&exe.as_os_str().encode_wide().collect::<Vec<_>>())?;
        if let Ok(existing) = root.GetTask(&name) {
            let definition = existing.Definition()?;
            let mut description = BSTR::new();
            definition
                .RegistrationInfo()?
                .Description(&mut description)?;
            let actions = definition.Actions()?;
            if description == TASK_DESCRIPTION {
                if let Ok(action) = actions
                    .get_Item(1)
                    .and_then(|item| item.cast::<IExecAction>())
                {
                    let mut path = BSTR::new();
                    action.Path(&mut path)?;
                    if path == executable {
                        return Ok(());
                    }
                }
            }
        }

        let definition = service.NewTask(0)?;
        definition
            .RegistrationInfo()?
            .SetDescription(&BSTR::from(TASK_DESCRIPTION))?;
        let principal = definition.Principal()?;
        principal.SetUserId(&sid)?;
        principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)?;
        principal.SetRunLevel(TASK_RUNLEVEL_LUA)?;

        let trigger: ILogonTrigger = definition.Triggers()?.Create(TASK_TRIGGER_LOGON)?.cast()?;
        trigger.SetUserId(&sid)?;
        trigger.SetDelay(&BSTR::from("PT0S"))?;

        let settings = definition.Settings()?;
        settings.SetPriority(4)?; // Normal priority for an interactive desktop application.
        settings.SetExecutionTimeLimit(&BSTR::from("PT0S"))?;
        settings.SetDisallowStartIfOnBatteries(VARIANT_FALSE)?;
        settings.SetStopIfGoingOnBatteries(VARIANT_FALSE)?;
        settings.SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW)?;

        let action: IExecAction = definition.Actions()?.Create(TASK_ACTION_EXEC)?.cast()?;
        action.SetPath(&executable)?;
        let user = VARIANT::from(sid);
        root.RegisterTaskDefinition(
            &name,
            &definition,
            TASK_CREATE_OR_UPDATE.0,
            &user,
            &none,
            TASK_LOGON_INTERACTIVE_TOKEN,
            &none,
        )?;
    }
    logger::info("autostart: sign-in task registered");
    Ok(())
}

fn read_existing_value(hkey: HKEY) -> Option<String> {
    let mut val_type = REG_VALUE_TYPE(0);
    let mut byte_len: u32 = 0;
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            VALUE_NAME,
            None,
            Some(&mut val_type),
            None,
            Some(&mut byte_len),
        )
    };
    if err != ERROR_SUCCESS && err != ERROR_MORE_DATA {
        return None;
    }
    if val_type != REG_SZ || byte_len == 0 {
        return None;
    }

    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    let mut read_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
    let err = unsafe {
        RegQueryValueExW(
            hkey,
            VALUE_NAME,
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut read_len),
        )
    };
    if err != ERROR_SUCCESS {
        return None;
    }

    let words = (read_len as usize) / std::mem::size_of::<u16>();
    let slice = &buf[..words.min(buf.len())];
    let trimmed = match slice.iter().position(|&c| c == 0) {
        Some(pos) => &slice[..pos],
        None => slice,
    };
    Some(String::from_utf16_lossy(trimmed))
}

fn enable_run_entry(exe: &Path) {
    let desired = format!("\"{}\"", exe.display());

    let mut hkey = HKEY::default();
    let mut err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            0,
            KEY_QUERY_VALUE | KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if err == ERROR_FILE_NOT_FOUND {
        err = unsafe { RegCreateKeyW(HKEY_CURRENT_USER, RUN_SUBKEY, &mut hkey) };
    }
    if err != ERROR_SUCCESS {
        logger::warn(format!(
            "autostart: failed to open/create Run key (code={})",
            err.0
        ));
        return;
    }

    if read_existing_value(hkey).as_deref() == Some(desired.as_str()) {
        let _ = unsafe { RegCloseKey(hkey) };
        logger::info("autostart: enabled (unchanged)");
        return;
    }

    let wide: Vec<u16> = desired.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe {
        std::slice::from_raw_parts(
            wide.as_ptr() as *const u8,
            wide.len() * std::mem::size_of::<u16>(),
        )
    };
    let write_err = unsafe { RegSetValueExW(hkey, VALUE_NAME, 0, REG_SZ, Some(bytes)) };
    let _ = unsafe { RegCloseKey(hkey) };

    if write_err == ERROR_SUCCESS {
        logger::info("autostart: enabled (changed)");
    } else {
        logger::warn(format!(
            "autostart: RegSetValueExW failed (code={})",
            write_err.0
        ));
    }
}

fn remove_run_entry() {
    let mut hkey = HKEY::default();
    let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_SET_VALUE, &mut hkey) };
    if err == ERROR_FILE_NOT_FOUND {
        return;
    }
    if err != ERROR_SUCCESS {
        logger::warn(format!("autostart: RegOpenKeyExW failed (code={})", err.0));
        return;
    }

    let del_err = unsafe { RegDeleteValueW(hkey, VALUE_NAME) };
    let _ = unsafe { RegCloseKey(hkey) };

    if del_err == ERROR_SUCCESS {
        logger::info("autostart: removed legacy Run entry");
    } else if del_err != ERROR_FILE_NOT_FOUND {
        logger::warn(format!(
            "autostart: RegDeleteValueW failed (code={})",
            del_err.0
        ));
    }
}
