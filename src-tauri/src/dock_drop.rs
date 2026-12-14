//! Files dropped on the Dock: onto an app they open with it, resting on a running app raises it,
//! and a dropped program or shortcut anywhere else on the Dock is pinned.
//!
//! The OLE drop target is registered while the Dock is enabled; it holds nothing between drags.
//! Behaviour modelled on PixelPerch's dock drop handling (MIT, (c) Rover1218), written natively.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::core::{implement, Result};
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT,
    DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

/// A drag must rest on a running app this long before its window is raised.
pub const REST_TO_RAISE: Duration = Duration::from_millis(700);

/// What a drop does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Open `files` with the program at `exe`.
    OpenWith { exe: PathBuf, files: Vec<PathBuf> },
    /// Pin these programs (executables and what shortcuts point at).
    Pin(Vec<PathBuf>),
    Nothing,
}

fn is_program(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("lnk"))
}

/// `target`: the executable of the app under the pointer, when the drop is on an app that has one.
/// `on_dock`: the drop is anywhere else on the Dock pill.
pub fn plan(target: Option<&Path>, on_dock: bool, files: &[PathBuf]) -> Plan {
    if files.is_empty() {
        return Plan::Nothing;
    }
    if let Some(exe) = target {
        return Plan::OpenWith { exe: exe.to_path_buf(), files: files.to_vec() };
    }
    if on_dock && files.iter().all(|f| is_program(f)) {
        return Plan::Pin(files.to_vec());
    }
    Plan::Nothing
}

/// `ShellExecute` parameters: every path quoted, space separated.
pub fn parameters(files: &[PathBuf]) -> String {
    files.iter().map(|f| format!("\"{}\"", f.display())).collect::<Vec<_>>().join(" ")
}

/// True when a drag resting on the same app since `since` has waited long enough to raise it.
pub fn should_raise(since: Instant, now: Instant, already: bool) -> bool {
    !already && now.saturating_duration_since(since) >= REST_TO_RAISE
}

#[implement(IDropTarget)]
struct Target {
    /// Index of the app under a screen point (`None` off the apps), and whether the point is on the pill.
    probe: fn(POINT) -> (Option<usize>, bool),
    over: fn(Option<usize>),
    dropped: fn(Option<usize>, bool, Vec<PathBuf>),
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, _data: Option<&IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.set_effect(pt, effect);
        Ok(())
    }

    fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.set_effect(pt, effect);
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        (self.over)(None);
        Ok(())
    }

    fn Drop(&self, data: Option<&IDataObject>, _keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        (self.over)(None);
        let files = data.map(files_of).unwrap_or_default();
        let (idx, on_dock) = (self.probe)(POINT { x: pt.x, y: pt.y });
        unsafe { *effect = if files.is_empty() { DROPEFFECT_NONE } else { DROPEFFECT_COPY } };
        if !files.is_empty() {
            (self.dropped)(idx, on_dock, files);
        }
        Ok(())
    }
}

impl Target_Impl {
    fn set_effect(&self, pt: &POINTL, effect: *mut DROPEFFECT) {
        let (idx, on_dock) = (self.probe)(POINT { x: pt.x, y: pt.y });
        (self.over)(idx);
        unsafe { *effect = if idx.is_some() || on_dock { DROPEFFECT_COPY } else { DROPEFFECT_NONE } };
    }
}

fn files_of(data: &IDataObject) -> Vec<PathBuf> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let Ok(mut medium) = (unsafe { data.GetData(&format) }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    unsafe {
        let drop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(drop, u32::MAX, None);
        for i in 0..count.min(16) {
            let mut buf = [0u16; 520];
            let n = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
            if n > 0 {
                out.push(PathBuf::from(String::from_utf16_lossy(&buf[..n.min(buf.len())])));
            }
        }
        ReleaseStgMedium(&mut medium);
    }
    out
}

/// Registers the Dock window as a drop target. False when OLE is unavailable on this thread.
pub fn register(
    hwnd: HWND,
    probe: fn(POINT) -> (Option<usize>, bool),
    over: fn(Option<usize>),
    dropped: fn(Option<usize>, bool, Vec<PathBuf>),
) -> bool {
    unsafe {
        let _ = OleInitialize(None);
        let target: IDropTarget = Target { probe, over, dropped }.into();
        RegisterDragDrop(hwnd, &target).is_ok()
    }
}

pub fn revoke(hwnd: HWND) {
    unsafe {
        let _ = RevokeDragDrop(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn a_drop_on_an_app_opens_with_it_and_elsewhere_pins_programs_only() {
        let doc = [p(r"C:\a\notes.txt"), p(r"C:\a\two words.txt")];
        let code = p(r"C:\Apps\Code.exe");
        assert_eq!(plan(Some(&code), true, &doc), Plan::OpenWith { exe: code.clone(), files: doc.to_vec() });
        assert_eq!(plan(None, true, &doc), Plan::Nothing, "documents on empty dock: nothing");
        let progs = [p(r"C:\Apps\Notes.EXE"), p(r"C:\Users\me\Desk\Tool.lnk")];
        assert_eq!(plan(None, true, &progs), Plan::Pin(progs.to_vec()));
        assert_eq!(plan(None, false, &progs), Plan::Nothing, "off the dock");
        assert_eq!(plan(None, true, &[p(r"C:\Apps\Notes.exe"), p(r"C:\a\x.txt")]), Plan::Nothing, "mixed drops are not pinned");
        assert_eq!(plan(Some(&code), true, &[]), Plan::Nothing);
    }

    #[test]
    fn open_with_quotes_every_path() {
        assert_eq!(parameters(&[p(r"C:\a b\x.txt"), p(r"C:\y.txt")]), r#""C:\a b\x.txt" "C:\y.txt""#);
    }

    #[test]
    fn resting_raises_once_after_the_delay() {
        let t = Instant::now();
        assert!(!should_raise(t, t + Duration::from_millis(300), false));
        assert!(should_raise(t, t + REST_TO_RAISE, false));
        assert!(!should_raise(t, t + Duration::from_secs(5), true), "only once");
    }
}
