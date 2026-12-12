//! Rust-owned Notes checklist storage (`%USERPROFILE%\.margin\notes.json`).
//!
//! Safety invariants:
//! - Writes are atomic: serialized into a unique temp file in the same directory, synced,
//!   closed, and renamed over `notes.json`.
//! - A corrupt or unreadable `notes.json` is NEVER overwritten: it is kept on disk, logged
//!   without any note content, and surfaced as `available: false`.
//! - Note text is NEVER written to logs (including in parse or I/O error messages).
//! - Items are capped at `MAX_NOTES_ITEMS` (200) and each item's text at `MAX_NOTE_TEXT_CHARS`
//!   (500 Unicode scalar values).

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use crate::app::AppHandle;

use crate::{config, logger};

pub const NOTES_SCHEMA_VERSION: u32 = 1;
pub const MAX_NOTES_ITEMS: usize = 200;
pub const MAX_NOTE_TEXT_CHARS: usize = 500;
pub const MAX_NOTES_FILE_BYTES: u64 = 512 * 1024;
const MAX_NOTE_ID_BYTES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteItem {
    pub id: String,
    pub text: String,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NotesFile {
    version: u32,
    items: Vec<NoteItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotesPayload {
    pub available: bool,
    pub items: Vec<NoteItem>,
    pub open_count: usize,
    pub max_items: usize,
    pub max_text_chars: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotesError {
    Unavailable,
    EmptyText,
    ItemLimitReached,
    NotFound,
    WriteFailed,
}

impl NotesError {
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::EmptyText => "empty_text",
            Self::ItemLimitReached => "limit_reached",
            Self::NotFound => "not_found",
            Self::WriteFailed => "write_failed",
        }
    }
}

/// Strips control characters and Unicode line/paragraph separators, trims leading and trailing
/// whitespace, and caps length at `MAX_NOTE_TEXT_CHARS` Unicode scalar values.
pub fn sanitize_note_text(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(MAX_NOTE_TEXT_CHARS * 4));
    let mut char_count = 0usize;

    for ch in raw.chars() {
        let mapped = match ch {
            '\r' | '\n' | '\t' | '\u{2028}' | '\u{2029}' => ' ',
            c if c.is_control() => continue,
            c => c,
        };

        if cleaned.is_empty() && mapped.is_whitespace() {
            continue;
        }

        if char_count >= MAX_NOTE_TEXT_CHARS {
            break;
        }

        cleaned.push(mapped);
        char_count += 1;
    }

    while cleaned.ends_with(char::is_whitespace) {
        cleaned.pop();
    }

    cleaned
}

fn parse_and_validate_notes_json(raw: &str) -> Result<Vec<NoteItem>, String> {
    let parsed: NotesFile = serde_json::from_str(raw).map_err(|e| {
        // Never log serde_json::Error Display text, which may echo untrusted string values.
        format!(
            "invalid JSON ({:?} at line {}, column {})",
            e.classify(),
            e.line(),
            e.column()
        )
    })?;

    if parsed.version != NOTES_SCHEMA_VERSION {
        return Err(format!("unsupported schema version {}", parsed.version));
    }
    if parsed.items.len() > MAX_NOTES_ITEMS {
        return Err(format!(
            "item count {} exceeds maximum {}",
            parsed.items.len(),
            MAX_NOTES_ITEMS
        ));
    }

    let mut seen_ids = HashSet::with_capacity(parsed.items.len());
    let mut validated = Vec::with_capacity(parsed.items.len());

    for (idx, item) in parsed.items.into_iter().enumerate() {
        if item.id.is_empty()
            || item.id.len() > MAX_NOTE_ID_BYTES
            || item.id.chars().any(|c| c.is_control())
        {
            return Err(format!("invalid item id at index {idx}"));
        }
        if !seen_ids.insert(item.id.clone()) {
            return Err(format!("duplicate item id at index {idx}"));
        }
        if item.text.chars().count() > MAX_NOTE_TEXT_CHARS {
            return Err(format!(
                "item text at index {idx} exceeds maximum {MAX_NOTE_TEXT_CHARS} chars"
            ));
        }
        let cleaned = sanitize_note_text(&item.text);
        if cleaned.is_empty() {
            return Err(format!("item text at index {idx} is empty"));
        }
        validated.push(NoteItem {
            id: item.id,
            text: cleaned,
            done: item.done,
        });
    }

    Ok(validated)
}

pub(crate) fn read_bytes_with_retry(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut last_err = None;
    for attempt in 0..4 {
        match fs::read(path) {
            Ok(bytes) => return Ok(bytes),
            Err(e) => {
                if e.kind() == ErrorKind::NotFound {
                    return Err(e);
                }
                last_err = Some(e);
                if attempt < 3 {
                    thread::sleep(Duration::from_millis(12));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("failed to read notes.json")))
}

pub(crate) fn format_io_error_safe(err: &std::io::Error) -> String {
    match err.raw_os_error() {
        Some(code) => format!("kind={:?} os={code}", err.kind()),
        None => format!("kind={:?}", err.kind()),
    }
}

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_temp_path(target: &Path) -> PathBuf {
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let pid = std::process::id();
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("notes.json");
    let tmp_name = format!("{file_name}.tmp.{pid}.{seq}");
    match target.parent() {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    }
}

fn write_notes_atomic(path: &Path, items: &[NoteItem]) -> Result<(), String> {
    let payload = NotesFile {
        version: NOTES_SCHEMA_VERSION,
        items: items.to_vec(),
    };
    let bytes = serde_json::to_vec_pretty(&payload)
        .map_err(|e| format!("serialize failed ({:?})", e.classify()))?;
    write_bytes_atomic(path, &bytes)
}

/// Writes `bytes` to a fresh temp file beside `path`, syncs it and renames it over `path`.
/// Errors never contain file contents. Also used by the launcher history.
pub(crate) fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create_dir_all failed ({})", format_io_error_safe(&e)))?;
        }
    }

    let tmp_path = next_temp_path(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("temp write failed ({})", format_io_error_safe(&e)));
    }

    let mut last_rename_err = None;
    for attempt in 0..4 {
        match fs::rename(&tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let retryable = e.kind() == ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(5 | 32 | 33));
                last_rename_err = Some(e);
                if retryable && attempt < 3 {
                    thread::sleep(Duration::from_millis(12));
                } else {
                    break;
                }
            }
        }
    }

    let _ = fs::remove_file(&tmp_path);
    let err = last_rename_err.unwrap_or_else(|| std::io::Error::other("rename failed"));
    Err(format!("atomic replace failed ({})", format_io_error_safe(&err)))
}

fn compute_next_id(items: &[NoteItem]) -> u64 {
    items
        .iter()
        .filter_map(|item| item.id.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
        .saturating_add(1)
        .max(1)
}

#[derive(Debug)]
pub struct NotesStore {
    path: PathBuf,
    available: bool,
    items: Vec<NoteItem>,
    next_id: u64,
}

impl NotesStore {
    /// Loads notes from `path`. Missing files start as a valid empty list. Unreadable,
    /// oversized, or corrupt files mark the store unavailable without modifying the file.
    pub fn load_from_path(path: PathBuf) -> (Self, Option<String>) {
        match fs::metadata(&path) {
            Ok(meta) => {
                if !meta.is_file() {
                    return (
                        Self::unavailable(path),
                        Some("notes.json is not a regular file".to_string()),
                    );
                }
                if meta.len() > MAX_NOTES_FILE_BYTES {
                    return (
                        Self::unavailable(path),
                        Some(format!(
                            "notes.json exceeds size limit ({} bytes > {MAX_NOTES_FILE_BYTES})",
                            meta.len()
                        )),
                    );
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return (Self::empty_available(path), None);
            }
            Err(e) => {
                return (
                    Self::unavailable(path),
                    Some(format!("failed to stat notes.json ({})", format_io_error_safe(&e))),
                );
            }
        }

        let bytes = match read_bytes_with_retry(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return (Self::empty_available(path), None);
            }
            Err(e) => {
                return (
                    Self::unavailable(path),
                    Some(format!("failed to read notes.json ({})", format_io_error_safe(&e))),
                );
            }
        };

        let raw = match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(_) => {
                return (
                    Self::unavailable(path),
                    Some("notes.json is not valid UTF-8".to_string()),
                );
            }
        };

        match parse_and_validate_notes_json(&raw) {
            Ok(items) => {
                let next_id = compute_next_id(&items);
                (
                    Self {
                        path,
                        available: true,
                        items,
                        next_id,
                    },
                    None,
                )
            }
            Err(reason) => (Self::unavailable(path), Some(reason)),
        }
    }

    fn empty_available(path: PathBuf) -> Self {
        Self {
            path,
            available: true,
            items: Vec::new(),
            next_id: 1,
        }
    }

    fn unavailable(path: PathBuf) -> Self {
        Self {
            path,
            available: false,
            items: Vec::new(),
            next_id: 1,
        }
    }

    #[cfg(test)]
    pub fn is_available(&self) -> bool {
        self.available
    }

    pub fn payload(&self) -> NotesPayload {
        if !self.available {
            return NotesPayload {
                available: false,
                items: Vec::new(),
                open_count: 0,
                max_items: MAX_NOTES_ITEMS,
                max_text_chars: MAX_NOTE_TEXT_CHARS,
            };
        }
        let open_count = self.items.iter().filter(|item| !item.done).count();
        NotesPayload {
            available: true,
            items: self.items.clone(),
            open_count,
            max_items: MAX_NOTES_ITEMS,
            max_text_chars: MAX_NOTE_TEXT_CHARS,
        }
    }

    fn allocate_id(&mut self) -> String {
        loop {
            let candidate = self.next_id.to_string();
            self.next_id = self.next_id.saturating_add(1).max(1);
            if !self.items.iter().any(|item| item.id == candidate) {
                return candidate;
            }
        }
    }

    pub fn add(&mut self, raw_text: &str) -> Result<NotesPayload, (NotesError, Option<String>)> {
        if !self.available {
            return Err((NotesError::Unavailable, None));
        }
        if self.items.len() >= MAX_NOTES_ITEMS {
            return Err((NotesError::ItemLimitReached, None));
        }

        let text = sanitize_note_text(raw_text);
        if text.is_empty() {
            return Err((NotesError::EmptyText, None));
        }

        let id = self.allocate_id();
        let mut next_items = self.items.clone();
        next_items.push(NoteItem {
            id,
            text,
            done: false,
        });

        if let Err(reason) = write_notes_atomic(&self.path, &next_items) {
            return Err((NotesError::WriteFailed, Some(reason)));
        }

        self.items = next_items;
        Ok(self.payload())
    }

    pub fn toggle(&mut self, id: &str) -> Result<NotesPayload, (NotesError, Option<String>)> {
        if !self.available {
            return Err((NotesError::Unavailable, None));
        }

        let Some(idx) = self.items.iter().position(|item| item.id == id) else {
            return Err((NotesError::NotFound, None));
        };

        let mut next_items = self.items.clone();
        next_items[idx].done = !next_items[idx].done;

        if let Err(reason) = write_notes_atomic(&self.path, &next_items) {
            return Err((NotesError::WriteFailed, Some(reason)));
        }

        self.items = next_items;
        Ok(self.payload())
    }

    pub fn remove(&mut self, id: &str) -> Result<NotesPayload, (NotesError, Option<String>)> {
        if !self.available {
            return Err((NotesError::Unavailable, None));
        }

        let Some(idx) = self.items.iter().position(|item| item.id == id) else {
            return Err((NotesError::NotFound, None));
        };

        let mut next_items = self.items.clone();
        next_items.remove(idx);

        if let Err(reason) = write_notes_atomic(&self.path, &next_items) {
            return Err((NotesError::WriteFailed, Some(reason)));
        }

        self.items = next_items;
        Ok(self.payload())
    }
}

static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();
static STORE: OnceLock<Mutex<NotesStore>> = OnceLock::new();

pub fn notes_file_path() -> PathBuf {
    config::config_dir().join("notes.json")
}

fn store_lock() -> &'static Mutex<NotesStore> {
    STORE.get_or_init(|| {
        let path = notes_file_path();
        let (store, err) = NotesStore::load_from_path(path);
        if let Some(reason) = err {
            logger::error(format!(
                "notes: {reason}; keeping file untouched and showing list as unavailable"
            ));
        } else {
            logger::info(format!("notes: loaded {} item(s)", store.items.len()));
        }
        Mutex::new(store)
    })
}

fn emit_payload(payload: &NotesPayload) {
    let Some(app) = APP_HANDLE.get() else {
        return;
    };
    crate::ui::widgets::notify_notes_updated(app, payload.clone());
}

pub fn init(app: AppHandle) {
    let _ = APP_HANDLE.set(app);
    let _ = store_lock();
}

pub fn current_payload() -> NotesPayload {
    let guard = store_lock().lock().unwrap_or_else(|p| p.into_inner());
    guard.payload()
}

pub fn add_item(text: String) -> Result<NotesPayload, String> {
    let result = {
        let mut guard = store_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.add(&text)
    };
    match result {
        Ok(payload) => {
            emit_payload(&payload);
            Ok(payload)
        }
        Err((code, log_reason)) => {
            if let Some(reason) = log_reason {
                logger::error(format!("notes: failed to save after add ({reason})"));
            }
            Err(code.as_code().to_string())
        }
    }
}

pub fn toggle_item(id: String) -> Result<NotesPayload, String> {
    let result = {
        let mut guard = store_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.toggle(&id)
    };
    match result {
        Ok(payload) => {
            emit_payload(&payload);
            Ok(payload)
        }
        Err((code, log_reason)) => {
            if let Some(reason) = log_reason {
                logger::error(format!("notes: failed to save after toggle ({reason})"));
            }
            Err(code.as_code().to_string())
        }
    }
}

pub fn remove_item(id: String) -> Result<NotesPayload, String> {
    let result = {
        let mut guard = store_lock().lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(&id)
    };
    match result {
        Ok(payload) => {
            emit_payload(&payload);
            Ok(payload)
        }
        Err((code, log_reason)) => {
            if let Some(reason) = log_reason {
                logger::error(format!("notes: failed to save after remove ({reason})"));
            }
            Err(code.as_code().to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempNotesDir {
        dir: PathBuf,
    }

    impl TempNotesDir {
        fn new(tag: &str) -> Self {
            static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
            let dir = std::env::temp_dir().join(format!(
                "margin-notes-test-{tag}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self { dir }
        }

        fn notes_path(&self) -> PathBuf {
            self.dir.join("notes.json")
        }
    }

    impl Drop for TempNotesDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn missing_file_starts_empty_and_atomic_writes_persist_across_reloads() {
        let tmp = TempNotesDir::new("roundtrip");
        let path = tmp.notes_path();

        let (mut store, err) = NotesStore::load_from_path(path.clone());
        assert!(err.is_none());
        assert!(store.is_available());
        assert!(store.payload().items.is_empty());
        assert_eq!(store.payload().open_count, 0);
        // Missing file is not eagerly created until a write occurs.
        assert!(!path.exists());

        let p1 = store.add("  Mua cà phê sữa đá  ").expect("add vietnamese note");
        assert_eq!(p1.items.len(), 1);
        assert_eq!(p1.open_count, 1);
        assert_eq!(p1.items[0].text, "Mua cà phê sữa đá");
        assert!(!p1.items[0].done);
        let id1 = p1.items[0].id.clone();

        let p2 = store.add("Ship release\r\nnow\tplease").expect("add second");
        assert_eq!(p2.items.len(), 2);
        assert_eq!(p2.open_count, 2);
        assert_eq!(p2.items[1].text, "Ship release  now please");
        let id2 = p2.items[1].id.clone();
        assert_ne!(id1, id2);

        // Toggle first item done.
        let p3 = store.toggle(&id1).expect("toggle");
        assert!(p3.items[0].done);
        assert_eq!(p3.open_count, 1);

        // No leftover temp files in directory after atomic writes.
        let entries: Vec<_> = fs::read_dir(&tmp.dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["notes.json".to_string()]);

        // Reloading from disk recovers exact state and continues monotonic IDs.
        let (mut reloaded, err2) = NotesStore::load_from_path(path.clone());
        assert!(err2.is_none());
        assert!(reloaded.is_available());
        assert_eq!(reloaded.payload(), p3);

        let p4 = reloaded.remove(&id1).expect("remove");
        assert_eq!(p4.items.len(), 1);
        assert_eq!(p4.items[0].id, id2);
        assert_eq!(p4.open_count, 1);

        let p5 = reloaded.add("Third task").expect("add third");
        assert_eq!(p5.items.len(), 2);
        assert_ne!(p5.items[1].id, id1);
        assert_ne!(p5.items[1].id, id2);
    }

    #[test]
    fn corrupt_or_invalid_file_is_never_overwritten_and_errors_never_leak_note_text() {
        let tmp = TempNotesDir::new("corrupt");
        let path = tmp.notes_path();

        let secret = "SUPER_SECRET_NOTE_TEXT_991827";
        let cases = [
            format!("{{ broken json \"{secret}\""),
            format!(r#"{{"version": 1, "items": [{{"id": "1", "text": "{secret}", "done": "{secret}"}}]}}"#),
            format!(r#"{{"version": 99, "items": [{{"id": "1", "text": "{secret}", "done": false}}]}}"#),
            format!(r#"{{"version": 1, "items": [{{"id": "1", "text": "{secret}", "done": false}}, {{"id": "1", "text": "dup", "done": false}}]}}"#),
            r#"{"version": 1, "items": [{"id": "1", "text": "   ", "done": false}]}"#.to_string(),
            format!(r#"{{"version": 1, "items": [{{"id": "1", "text": "{secret}", "done": false, "extra": 1}}]}}"#),
        ];

        for raw in cases {
            fs::write(&path, &raw).expect("write corrupt fixture");
            let (mut store, err) = NotesStore::load_from_path(path.clone());
            assert!(!store.is_available(), "must be unavailable for: {raw}");
            let err_msg = err.expect("error message expected");
            assert!(
                !err_msg.contains(secret),
                "error message leaked note text: {err_msg}"
            );

            let payload = store.payload();
            assert!(!payload.available);
            assert!(payload.items.is_empty());
            assert_eq!(payload.open_count, 0);

            // Mutations must be refused and must NEVER overwrite the corrupt file.
            assert_eq!(store.add("New task").unwrap_err().0, NotesError::Unavailable);
            assert_eq!(store.toggle("1").unwrap_err().0, NotesError::Unavailable);
            assert_eq!(store.remove("1").unwrap_err().0, NotesError::Unavailable);
            assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        }

        // Invalid UTF-8 bytes must also never be overwritten or echoed.
        let invalid_utf8: &[u8] = &[0xFF, 0xFE, 0x00, b'x'];
        fs::write(&path, invalid_utf8).expect("write invalid utf8");
        let (mut store, err) = NotesStore::load_from_path(path.clone());
        assert!(!store.is_available());
        assert!(err.unwrap().contains("UTF-8"));
        assert_eq!(store.add("Safe").unwrap_err().0, NotesError::Unavailable);
        assert_eq!(fs::read(&path).unwrap(), invalid_utf8);
    }

    #[test]
    fn unreadable_directory_or_oversized_file_marks_unavailable_without_overwriting() {
        let tmp = TempNotesDir::new("unreadable");
        let path = tmp.notes_path();
        fs::create_dir(&path).expect("create directory where notes.json should be");

        let (mut store, err) = NotesStore::load_from_path(path.clone());
        assert!(!store.is_available());
        assert!(err.is_some());
        assert_eq!(store.add("test").unwrap_err().0, NotesError::Unavailable);
        assert!(path.is_dir());

        fs::remove_dir(&path).unwrap();

        // Oversized file.
        let oversized = vec![b' '; (MAX_NOTES_FILE_BYTES as usize) + 1];
        fs::write(&path, &oversized).expect("write oversized");
        let (mut store2, err2) = NotesStore::load_from_path(path.clone());
        assert!(!store2.is_available());
        assert!(err2.unwrap().contains("size limit"));
        assert_eq!(store2.add("test").unwrap_err().0, NotesError::Unavailable);
        assert_eq!(fs::metadata(&path).unwrap().len(), oversized.len() as u64);
    }

    #[test]
    fn enforces_200_item_cap_and_500_char_length_cap_with_unicode() {
        let tmp = TempNotesDir::new("caps");
        let path = tmp.notes_path();
        let (mut store, err) = NotesStore::load_from_path(path.clone());
        assert!(err.is_none());

        // Blank / control-only text is rejected.
        assert_eq!(store.add("").unwrap_err().0, NotesError::EmptyText);
        assert_eq!(store.add("   \r\n\t\0  ").unwrap_err().0, NotesError::EmptyText);

        // 500 Unicode char cap (Vietnamese multi-byte chars).
        let long_vietnamese: String = std::iter::repeat_n('ệ', MAX_NOTE_TEXT_CHARS + 50).collect();
        let p = store.add(&long_vietnamese).expect("add capped text");
        assert_eq!(p.items[0].text.chars().count(), MAX_NOTE_TEXT_CHARS);

        // Fill up to 200 items.
        for i in 1..MAX_NOTES_ITEMS {
            store.add(&format!("Task {i}")).expect("add within cap");
        }
        assert_eq!(store.payload().items.len(), MAX_NOTES_ITEMS);

        // 201st item must be rejected without mutating disk or memory.
        assert_eq!(
            store.add("Overflow task").unwrap_err().0,
            NotesError::ItemLimitReached
        );
        assert_eq!(store.payload().items.len(), MAX_NOTES_ITEMS);

        // Removing one frees a slot.
        let first_id = store.payload().items[0].id.clone();
        store.remove(&first_id).expect("remove one");
        assert_eq!(store.payload().items.len(), MAX_NOTES_ITEMS - 1);
        store.add("Fits now").expect("add after remove");
        assert_eq!(store.payload().items.len(), MAX_NOTES_ITEMS);

        // File with > 200 items on disk is treated as invalid/unavailable and never overwritten.
        let mut over_items = Vec::with_capacity(MAX_NOTES_ITEMS + 1);
        for i in 0..=MAX_NOTES_ITEMS {
            over_items.push(NoteItem {
                id: format!("id-{i}"),
                text: format!("Item {i}"),
                done: false,
            });
        }
        let over_json = serde_json::to_string(&NotesFile {
            version: NOTES_SCHEMA_VERSION,
            items: over_items,
        })
        .unwrap();
        fs::write(&path, &over_json).unwrap();
        let (mut over_store, over_err) = NotesStore::load_from_path(path.clone());
        assert!(!over_store.is_available());
        assert!(over_err.unwrap().contains("exceeds maximum"));
        assert_eq!(over_store.add("nope").unwrap_err().0, NotesError::Unavailable);
        assert_eq!(fs::read_to_string(&path).unwrap(), over_json);
    }

    #[test]
    fn sanitize_note_text_preserves_untrusted_markup_as_plain_text_and_strips_controls() {
        assert_eq!(
            sanitize_note_text("  <script>alert('x')</script>\0  "),
            "<script>alert('x')</script>"
        );
        assert_eq!(
            sanitize_note_text("Tiếng Việt: ĂÂĐÊÔƠƯ"),
            "Tiếng Việt: ĂÂĐÊÔƠƯ"
        );
        // Trailing space after truncation is trimmed.
        let mut padded = "a".repeat(MAX_NOTE_TEXT_CHARS - 1);
        padded.push(' ');
        padded.push_str("tail");
        assert_eq!(sanitize_note_text(&padded).chars().count(), MAX_NOTE_TEXT_CHARS - 1);
    }

    #[test]
    fn missing_id_returns_not_found_and_preserves_file_across_disable_reenable() {
        let tmp = TempNotesDir::new("notfound");
        let path = tmp.notes_path();
        let (mut store, err) = NotesStore::load_from_path(path.clone());
        assert!(err.is_none());

        let p = store.add("Keep me").expect("add");
        let before = fs::read_to_string(&path).expect("read saved file");

        assert_eq!(store.toggle("missing").unwrap_err().0, NotesError::NotFound);
        assert_eq!(store.remove("missing").unwrap_err().0, NotesError::NotFound);
        assert_eq!(store.payload(), p);
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        // Simulates disabling & re-enabling the widget: data remains intact on disk.
        drop(store);
        let (reloaded, err2) = NotesStore::load_from_path(path);
        assert!(err2.is_none());
        assert_eq!(reloaded.payload(), p);
    }
}
