use std::cell::RefCell;
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

const TEXT: u32 = 13;
const DIB: u32 = 8;
const MAX_ITEMS: usize = 200;
const MAX_IMAGES: usize = 200 * 1024 * 1024;
const MAX_TEXT: usize = 512 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Item {
    id: u64,
    pub caption: String,
    format: u32,
    bytes: usize,
    pub pinned: bool,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct History { sequence: u64, entries: Vec<Item> }

#[derive(Default)]
struct State {
    listening: bool,
    self_write: Option<u32>,
    history: History,
    epoch: u64,
    issued: u64,
    error: Option<&'static str>,
}
thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

fn dir() -> PathBuf { crate::config::config_dir().join("clipboard") }
fn manifest() -> PathBuf { dir().join("history.bin") }
fn data_path(id: u64) -> PathBuf { dir().join(format!("{id:016x}.bin")) }

fn load_history(path: &Path) -> Result<History, String> {
    let mut history: History = crate::dpapi::load_or_quarantine(path, 16 * 1024 * 1024)?;
    let Some(parent) = path.parent() else { return Ok(history) };
    let files = match std::fs::read_dir(parent) {
        Ok(files) => files,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(history),
        Err(err) => return Err(format!("clipboard payload scan failed: {err}")),
    };
    // Payloads may outlive a quarantined manifest or an interrupted write.
    for file in files {
        let name = file.map_err(|err| format!("clipboard payload scan failed: {err}"))?.file_name();
        let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(".bin")) else { continue };
        if stem.len() == 16 {
            if let Ok(id) = u64::from_str_radix(stem, 16) {
                history.sequence = history.sequence.max(id);
            }
        }
    }
    Ok(history)
}

pub fn error() -> Option<&'static str> {
    STATE.with(|slot| slot.borrow().error)
}

pub fn configure() {
    let wanted = crate::config::current_payload().config.island.tabs.contains(&crate::ui::panel::PanelId::Clipboard);
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        if wanted == state.listening { return; }
        let hwnd = crate::app::dispatcher_window();
        if wanted {
            match load_history(&manifest()) {
                Ok(history) => {
                    state.history = history;
                    state.history.sequence = state.history.sequence.max(state.issued);
                    state.listening = unsafe { AddClipboardFormatListener(hwnd) }.is_ok();
                    state.error = (!state.listening).then_some("Clipboard unavailable");
                }
                Err(err) => {
                    crate::logger::warn(format!("clipboard: {err}"));
                    state.error = Some("Could not read history");
                }
            }
        } else {
            let _ = unsafe { RemoveClipboardFormatListener(hwnd) };
            *state = State { epoch: state.epoch + 1, issued: state.issued, ..State::default() };
        }
    });
}

impl Item {
    pub fn is_image(&self) -> bool { self.format == DIB }
}

pub fn items() -> Vec<Item> { STATE.with(|slot| slot.borrow().history.entries.clone()) }

struct Clipboard;
impl Clipboard {
    fn open(hwnd: HWND) -> Option<Self> {
        unsafe { OpenClipboard(hwnd) }.ok().map(|()| Self)
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) { let _ = unsafe { CloseClipboard() }; }
}

fn read(format: u32, limit: usize) -> Option<Vec<u8>> {
    let handle = unsafe { GetClipboardData(format) }.ok()?;
    let memory = HGLOBAL(handle.0);
    let size = unsafe { GlobalSize(memory) };
    if size == 0 || size > limit { return None; }
    let ptr = unsafe { GlobalLock(memory) };
    if ptr.is_null() { return None; }
    let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size) }.to_vec();
    let _ = unsafe { GlobalUnlock(memory) };
    Some(bytes)
}

fn excludes(exclude: bool, history: Option<u32>, cloud: Option<u32>) -> bool {
    exclude || history == Some(0) || cloud == Some(0)
}

fn privacy_marker(name: PCWSTR) -> (u32, bool) {
    let format = unsafe { RegisterClipboardFormatW(name) };
    (format, format != 0 && unsafe { IsClipboardFormatAvailable(format) }.is_ok())
}

fn capture() -> Option<(u32, Vec<u8>, String)> {
    let _guard = Clipboard::open(crate::app::dispatcher_window())?;
    let (_, excluded) = privacy_marker(w!("ExcludeClipboardContentFromMonitorProcessing"));
    let opt = |name| {
        let (format, present) = privacy_marker(name);
        present.then(|| read(format, 64).and_then(|data| data[..data.len().min(4)].try_into().ok())
            .map(u32::from_le_bytes).unwrap_or(0))
    };
    if excludes(excluded, opt(w!("CanIncludeInClipboardHistory")), opt(w!("CanUploadToCloudClipboard"))) {
        return None;
    }
    if let Some(bytes) = read(TEXT, MAX_TEXT) {
        let text: Vec<_> = bytes.as_chunks::<2>().0.iter().map(|word| u16::from_le_bytes(*word))
            .take_while(|&word| word != 0).collect();
        let caption: String = String::from_utf16_lossy(&text).chars().take(200).collect();
        if !caption.trim().is_empty() {
            let clean = text.into_iter().chain([0]).flat_map(u16::to_le_bytes).collect();
            return Some((TEXT, clean, caption));
        }
    }
    Some((DIB, read(DIB, MAX_IMAGES)?, "Image".into()))
}

fn fit(entries: &mut Vec<Item>) -> Option<Vec<u64>> {
    let mut removed = Vec::new();
    loop {
        let images = entries.iter().filter(|item| item.format == DIB).map(|item| item.bytes)
            .fold(0usize, usize::saturating_add);
        if entries.len() <= MAX_ITEMS && images <= MAX_IMAGES { return Some(removed); }
        let index = entries.iter().enumerate().rev().find(|(index, item)| *index > 0 && !item.pinned
            && (entries.len() > MAX_ITEMS || item.format == DIB)).map(|(i, _)| i)?;
        removed.push(entries.remove(index).id);
    }
}

pub fn on_update() {
    let sequence = unsafe { GetClipboardSequenceNumber() };
    if !STATE.with(|s| { let s = s.borrow(); s.listening && s.self_write != Some(sequence) }) { return; }
    let Some((format, data, caption)) = capture() else { return };
    let Some((item, epoch)) = STATE.with(|s| {
        let mut state = s.borrow_mut();
        state.history.sequence = state.history.sequence.checked_add(1)?;
        state.issued = state.history.sequence;
        Some((Item { id: state.history.sequence, caption, format, bytes: data.len(), pinned: false }, state.epoch))
    }) else { return };
    // A large picture takes seconds to encrypt and flush.
    let path = data_path(item.id);
    let _ = std::thread::Builder::new().name("margin-clipboard".into()).spawn(move || {
        let write = crate::dpapi::protect(&data).and_then(|encrypted| crate::kept::write_bytes_atomic(&path, &encrypted));
        if write.is_ok() {
            let _ = crate::app::AppHandle.run_on_main_thread(move || keep(item, epoch));
        }
    });
}

/// Newest first by id, however long each write took.
fn insert(entries: &mut Vec<Item>, item: Item) {
    let at = entries.partition_point(|old| old.id > item.id);
    entries.insert(at, item);
}

fn save_history(state: &mut State, next: History) -> bool {
    match crate::dpapi::save(&manifest(), &next) {
        Ok(()) => {
            state.history = next;
            state.error = None;
            true
        }
        Err(err) => {
            crate::logger::warn(format!("clipboard: {err}"));
            state.error = Some("Could not save");
            false
        }
    }
}

/// Lists a written payload, unless the history was cleared or turned off meanwhile.
fn keep(item: Item, epoch: u64) {
    let path = data_path(item.id);
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        let mut next = state.history.clone();
        let id = item.id;
        insert(&mut next.entries, item);
        let removed = (state.listening && state.epoch == epoch).then(|| fit(&mut next.entries)).flatten();
        match removed {
            Some(removed) if !removed.contains(&id) && save_history(&mut state, next) => {
                for id in removed { let _ = std::fs::remove_file(data_path(id)); }
            }
            _ => { let _ = std::fs::remove_file(path); }
        }
    });
    crate::island::redraw_tab();
}

pub fn pin(index: usize) {
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        let mut next = state.history.clone();
        if let Some(item) = next.entries.get_mut(index) {
            item.pinned = !item.pinned;
            save_history(&mut state, next);
        }
    });
}

/// Removes what `keep` refuses, once the shorter list is saved.
fn retain(keep: impl Fn(usize, &Item) -> bool) {
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        let mut removed = Vec::new();
        let mut entries = Vec::new();
        for (index, item) in state.history.entries.iter().enumerate() {
            if keep(index, item) { entries.push(item.clone()); } else { removed.push(item.id); }
        }
        let next = History { sequence: state.history.sequence, entries };
        if save_history(&mut state, next) {
            for id in removed { let _ = std::fs::remove_file(data_path(id)); }
        }
    });
}

pub fn delete(index: usize) {
    retain(|at, _| at != index);
}

pub fn clear_unpinned() {
    // Copies still being written must not appear after "delete all".
    STATE.with(|s| s.borrow_mut().epoch += 1);
    retain(|_, item| item.pinned);
}

pub fn payload(index: usize) -> Option<(u32, Vec<u8>)> {
    let item = STATE.with(|s| s.borrow().history.entries.get(index).cloned())?;
    let path = data_path(item.id);
    if std::fs::metadata(&path).ok()?.len() > (MAX_IMAGES + 4096) as u64 { return None; }
    let data = crate::dpapi::unprotect(&std::fs::read(path).ok()?).ok()?;
    (data.len() == item.bytes).then_some((item.format, data))
}

pub fn global_bytes(bytes: &[u8]) -> Option<HGLOBAL> {
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.ok()?;
    let address = unsafe { GlobalLock(memory) };
    if address.is_null() {
        let _ = unsafe { GlobalFree(memory) };
        return None;
    }
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), address.cast::<u8>(), bytes.len()); }
    let _ = unsafe { GlobalUnlock(memory) };
    Some(memory)
}

pub fn copy(index: usize) -> bool {
    let Some((format, bytes)) = payload(index) else { return false; };
    let Some(guard) = Clipboard::open(crate::app::dispatcher_window()) else { return false; };
    let Some(data) = global_bytes(&bytes) else { return false; };
    let saved = unsafe { EmptyClipboard().and_then(|()| SetClipboardData(format, HANDLE(data.0))) }.is_ok();
    if !saved { let _ = unsafe { GlobalFree(data) }; }
    drop(guard);
    STATE.with(|s| s.borrow_mut().self_write = Some(unsafe { GetClipboardSequenceNumber() }));
    saved
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn honors_privacy_markers_and_keeps_pinned_payloads() {
        assert!(excludes(true, None, None));
        assert!(excludes(false, Some(0), None));
        assert!(excludes(false, None, Some(0)));
        assert!(!excludes(false, Some(1), Some(1)));
        let item = |id, pinned| Item { id, pinned, caption: String::new(), format: DIB, bytes: MAX_IMAGES };
        assert!(fit(&mut vec![item(2,false), item(1,true)]).is_none());
        assert_eq!(fit(&mut vec![item(2,false), item(1,false)]), Some(vec![1]));
    }

    #[test]
    fn a_slow_write_keeps_its_place_in_copy_order() {
        let item = |id| Item { id, pinned: false, caption: String::new(), format: TEXT, bytes: 1 };
        let mut entries = vec![item(3), item(1)];
        insert(&mut entries, item(2));
        assert_eq!(entries.iter().map(|item| item.id).collect::<Vec<_>>(), [3, 2, 1]);
    }

    #[test]
    fn corrupt_history_is_quarantined_and_new_history_works() {
        let dir = std::env::temp_dir().join(format!("margin-clip-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history.bin");
        std::fs::write(&path, b"corrupt clipboard history").unwrap();
        let old_payload = dir.join("000000000000002a.bin");
        std::fs::write(&old_payload, b"recoverable payload").unwrap();

        let loaded = load_history(&path).unwrap();
        assert!(loaded.entries.is_empty());
        assert_eq!(loaded.sequence, 42);
        assert!(!path.exists());
        assert_eq!(std::fs::read(dir.join("history.bin.bad")).unwrap(), b"corrupt clipboard history");

        let next = History {
            sequence: loaded.sequence + 1,
            entries: vec![Item { id: loaded.sequence + 1, caption: "hello".into(), format: TEXT, bytes: 12, pinned: false }],
        };
        crate::dpapi::save(&path, &next).unwrap();
        let reloaded = load_history(&path).unwrap();
        assert_eq!(reloaded.entries.len(), 1);
        assert_eq!(reloaded.entries[0].id, 43);
        assert_eq!(reloaded.entries[0].caption, "hello");
        assert_eq!(std::fs::read(old_payload).unwrap(), b"recoverable payload");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_history_is_not_quarantined_and_preserves_existing_data() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("margin-clip-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("history.bin");
        let initial = History {
            sequence: 1,
            entries: vec![Item { id: 1, caption: "keep".into(), format: TEXT, bytes: 10, pinned: false }],
        };
        crate::dpapi::save(&path, &initial).unwrap();

        let lock = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&path).unwrap();
        assert!(load_history(&path).is_err());
        assert!(!dir.join("history.bin.bad").exists());
        drop(lock);

        let reloaded = load_history(&path).unwrap();
        assert_eq!(reloaded.entries.len(), 1);
        assert_eq!(reloaded.entries[0].caption, "keep");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
