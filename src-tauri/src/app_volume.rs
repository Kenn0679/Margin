// Adapted from PixelPerch (MIT, (c) Rover1218)
//! The volume of the app behind the media session, through its Core Audio sessions.
//! Call only from the `margin-core-audio` thread (COM).

use windows::core::{Interface, Result, PWSTR};
use windows::Win32::Foundation::{CloseHandle, S_OK};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

#[derive(Clone, Debug, PartialEq)]
pub struct AppLevel {
    pub level: f32,
    pub muted: bool,
}

struct Session {
    exe: String,
    control: ISimpleAudioVolume,
}

fn exe_path(pid: u32) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut len = buffer.len() as u32;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let result = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        result.ok()?;
    }
    Some(String::from_utf16_lossy(&buffer[..len as usize]))
}

/// The default speakers' live app sessions, without Windows' own sounds.
fn sessions(enumerator: &IMMDeviceEnumerator) -> Vec<Session> {
    let read = || -> Result<Vec<Session>> {
        unsafe {
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            let list = manager.GetSessionEnumerator()?;
            Ok((0..list.GetCount()?)
                .filter_map(|i| {
                    let c: IAudioSessionControl2 = list.GetSession(i).ok()?.cast().ok()?;
                    if c.IsSystemSoundsSession() == S_OK || c.GetState().ok()? == AudioSessionStateExpired {
                        return None;
                    }
                    let exe = exe_path(c.GetProcessId().ok()?)?;
                    Some(Session { exe, control: c.cast().ok()? })
                })
                .collect())
        }
    };
    read().unwrap_or_default()
}

/// Whether a media session's AppUserModelID names this program. It may be
/// "Spotify.exe", "Chrome" or "SpotifyAB.SpotifyMusic_...!Spotify".
pub fn plays(exe: &str, app_id: &str) -> bool {
    let id = app_id.to_ascii_lowercase();
    // Firefox publishes a hash of its install path instead of its name.
    let id = if id == "308046b0af4a39cb" { "firefox".to_string() } else { id };
    let file = exe.rsplit(['\\', '/']).next().unwrap_or(exe).to_ascii_lowercase();
    let stem = file.strip_suffix(".exe").unwrap_or(&file);
    !stem.is_empty()
        && id.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|token| token == stem || (stem.len() >= 4 && token.starts_with(stem)))
}

/// The player's level (its loudest session), or `None` when it has no session.
pub fn level(enumerator: &IMMDeviceEnumerator, app_id: &str) -> Option<AppLevel> {
    if app_id.is_empty() {
        return None;
    }
    sessions(enumerator)
        .into_iter()
        .filter(|s| plays(&s.exe, app_id))
        .filter_map(|s| unsafe {
            Some(AppLevel { level: s.control.GetMasterVolume().ok()?, muted: s.control.GetMute().ok()?.as_bool() })
        })
        .max_by(|a, b| a.level.total_cmp(&b.level))
}

pub fn set_level(enumerator: &IMMDeviceEnumerator, app_id: &str, value: f32) -> Result<()> {
    for s in sessions(enumerator).into_iter().filter(|s| plays(&s.exe, app_id)) {
        unsafe {
            s.control.SetMasterVolume(value.clamp(0.0, 1.0), std::ptr::null())?;
            if value > 0.0 && s.control.GetMute()?.as_bool() {
                s.control.SetMute(false, std::ptr::null())?;
            }
        }
    }
    Ok(())
}

pub fn set_mute(enumerator: &IMMDeviceEnumerator, app_id: &str, on: bool) -> Result<()> {
    for s in sessions(enumerator).into_iter().filter(|s| plays(&s.exe, app_id)) {
        unsafe { s.control.SetMute(on, std::ptr::null())? };
    }
    Ok(())
}

/// Returns `true` when any active, unmuted non-system audio session belonging to a process other
/// than `own_pid` is currently rendering audio on the default console endpoint.
pub fn other_app_playing(enumerator: &IMMDeviceEnumerator, own_pid: u32) -> bool {
    let check = || -> Result<bool> {
        unsafe {
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            let list = manager.GetSessionEnumerator()?;
            for i in 0..list.GetCount()? {
                let Ok(ctrl) = list.GetSession(i).and_then(|s| s.cast::<IAudioSessionControl2>()) else {
                    continue;
                };
                if ctrl.IsSystemSoundsSession() == S_OK {
                    continue;
                }
                if ctrl.GetState().ok() != Some(AudioSessionStateActive) {
                    continue;
                }
                let Ok(pid) = ctrl.GetProcessId() else {
                    continue;
                };
                if pid == 0 || pid == own_pid {
                    continue;
                }
                if let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() {
                    if vol.GetMute().is_ok_and(|m| m.as_bool()) {
                        continue;
                    }
                    if vol.GetMasterVolume().is_ok_and(|v| v <= 0.001) {
                        continue;
                    }
                }
                if let Ok(meter) = ctrl.cast::<IAudioMeterInformation>() {
                    if meter.GetPeakValue().is_ok_and(|peak| peak <= 0.0005) {
                        continue;
                    }
                }
                return Ok(true);
            }
            Ok(false)
        }
    };
    check().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::plays;

    #[test]
    fn matches_the_player_by_program_name() {
        assert!(plays(r"C:\a\Spotify.exe", "SpotifyAB.SpotifyMusic_zpd!Spotify"));
        assert!(plays(r"C:\a\chrome.exe", "Chrome"));
        assert!(plays(r"C:\a\firefox.exe", "308046B0AF4A39CB"));
        assert!(!plays(r"C:\a\chrome.exe", "Spotify.exe"));
        assert!(!plays("", "Spotify.exe"));
    }
}
