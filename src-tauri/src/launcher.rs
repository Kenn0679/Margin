//! App Launcher (N9): app index, fuzzy search, launch history, launching and the global hotkey.
//!
//! - **Index:** `.lnk` shortcuts under both Start Menu `Programs` folders plus packaged (Store)
//!   apps from `shell:AppsFolder`, deduplicated by clean name (the shortcut wins). Built on a
//!   background thread (COM STA) at startup, again when the Start Menu folders change (`notify`
//!   watcher, debounced) and when the launcher opens with an index older than [`STALE_AFTER`].
//!   No polling. Names are untrusted text. Icons are extracted once per app at [`ICON_PX`] and
//!   reused across rebuilds; the cache only ever holds icons of indexed apps.
//! - **Search:** subsequence fuzzy match on accent-folded text (Vietnamese and other Latin
//!   diacritics match without accents) with bonuses for the name start, word starts and runs.
//! - **History:** `%USERPROFILE%\.margin\launcher.json`, atomic writes, bounded; a corrupt file is
//!   kept untouched (history is then off for the session) and its contents are never logged.
//! - **Launching:** only entries from the index, by shortcut path or AppUserModelID, through
//!   `ShellExecuteW` on a worker thread. Typed text is never executed.
//!
//! The panel itself lives in [`crate::ui::launcher_panel`]. Locks here are only held for short
//! copies and never across a call to the main thread.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT, VK_ESCAPE,
};
use windows::Win32::UI::Shell::{
    FOLDERID_AppsFolder, IEnumShellItems, IShellItem, SHGetKnownFolderItem, SHQueryUserNotificationState,
    ShellExecuteW, BHID_EnumItems, KF_FLAG_DEFAULT, QUNS_RUNNING_D3D_FULL_SCREEN, SIGDN_NORMALDISPLAY,
    SIGDN_PARENTRELATIVEPARSING, IShellLinkW, ShellLink, SHGetNameFromIDList, SIGDN_DESKTOPABSOLUTEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, RegisterClassExW, ASFW_ANY,
    HWND_MESSAGE, SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY, WNDCLASSEXW,
};

use crate::active_window::sanitize_untrusted_text;
use crate::app::AppHandle;
use crate::config::{self, LauncherConfig};
use crate::logger;
use crate::ui::surface::ImageData;

/// Icon edge in pixels: sharp at 100% (24px) to 133% (32px); lightly upscaled above.
pub const ICON_PX: u32 = 32;
const MAX_ENTRIES: usize = 2000;
const MAX_SHORTCUT_FILES: usize = 5000;
const MAX_WALK_DEPTH: usize = 8;
pub const MAX_RESULTS: usize = 200;
const MAX_NAME_CHARS: usize = 120;
const MAX_QUERY_CHARS: usize = 64;
pub const STALE_AFTER: Duration = Duration::from_secs(10 * 60);
const REINDEX_DEBOUNCE: Duration = Duration::from_millis(1500);
const HISTORY_MAX_ENTRIES: usize = 300;
const HISTORY_MAX_BYTES: usize = 256 * 1024;
const HISTORY_VERSION: u32 = 1;
/// At most this many points from launch frequency, below a word-start bonus, so frequency
/// reorders close matches but never lifts a scattered match over a clean one.
const MAX_FREQUENCY_BOOST: i32 = 10;

// ---------------------------------------------------------------------------
// Entries
// ---------------------------------------------------------------------------

/// What launching an entry opens. Built only by the indexer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    /// A `.lnk` file under a Start Menu `Programs` folder.
    Shortcut(PathBuf),
    /// A packaged app's AppUserModelID (`shell:AppsFolder\<aumid>`).
    Store(String),
}

impl Target {
    /// Source tag shown at the right of the row.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Shortcut(_) => "App",
            Self::Store(_) => "Store",
        }
    }

    /// Stable key for launch history.
    pub fn history_id(&self) -> String {
        match self {
            Self::Shortcut(p) => format!("lnk:{}", p.to_string_lossy().to_lowercase()),
            Self::Store(aumid) => format!("app:{aumid}"),
        }
    }

    /// Shell parsing name (icon extraction and launching).
    pub(crate) fn parsing_name(&self) -> String {
        match self {
            Self::Shortcut(p) => p.to_string_lossy().into_owned(),
            Self::Store(aumid) => format!("shell:AppsFolder\\{aumid}"),
        }
    }
}

const EXPLORER_SHELL_TARGET: &str = "::{52205fd8-5dfb-447d-801a-d0b52f2a83e7}";
const EXPLORER_APP_ID: &str = "Microsoft.Windows.Explorer";

#[derive(Default)]
pub(crate) struct ShortcutIdentity {
    pub executable: Option<String>,
    pub aumid: Option<String>,
}

impl ShortcutIdentity {
    pub(crate) fn from_target(target: Option<String>, aumid: Option<String>) -> Self {
        let is_explorer = aumid
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(EXPLORER_APP_ID))
            || target
                .as_deref()
                .is_some_and(|path| path.eq_ignore_ascii_case(EXPLORER_SHELL_TARGET));
        let executable = if is_explorer {
            let mut buffer = [0u16; 260];
            let len = unsafe { GetWindowsDirectoryW(Some(&mut buffer)) } as usize;
            (0 < len && len < buffer.len())
                .then(|| {
                    let path = String::from_utf16_lossy(&buffer[..len]);
                    Path::new(&path)
                        .join("explorer.exe")
                        .to_string_lossy()
                        .into_owned()
                })
                .or(target)
        } else {
            target
        };
        Self { executable, aumid }
    }
}

/// Reads identity metadata from the shortcut without changing the Shell item used to launch it.
pub(crate) fn shortcut_identity(path: &Path) -> Option<ShortcutIdentity> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file = link.cast::<IPersistFile>().ok()?;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        file.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let aumid = link
            .cast::<IPropertyStore>()
            .ok()
            .and_then(|store| crate::active_window::store_app_id(&store));
        let mut buf = [0u16; 520];
        let target = link
            .GetPath(&mut buf, std::ptr::null_mut(), 0)
            .ok()
            .and_then(|_| {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                (len > 0).then(|| String::from_utf16_lossy(&buf[..len]))
            })
            .or_else(|| {
                let pidl = link.GetIDList().ok()?;
                if pidl.is_null() {
                    return None;
                }
                let name = SHGetNameFromIDList(pidl, SIGDN_DESKTOPABSOLUTEPARSING);
                CoTaskMemFree(Some(pidl.cast()));
                let name = name.ok()?;
                let text = name.to_string().ok();
                CoTaskMemFree(Some(name.0.cast()));
                text
            });
        Some(ShortcutIdentity::from_target(target, aumid))
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub target: Target,
    pub id: String,
    pub icon: Option<Arc<ImageData>>,
    folded: Vec<char>,
    starts: Vec<bool>,
}

impl Entry {
    pub fn new(name: &str, target: Target) -> Self {
        let name = sanitize_untrusted_text(name, MAX_NAME_CHARS);
        let (folded, starts) = prepare(&name);
        let id = target.history_id();
        Self {
            name,
            target,
            id,
            icon: None,
            folded,
            starts,
        }
    }
}

pub type Index = Arc<Vec<Arc<Entry>>>;

// ---------------------------------------------------------------------------
// Accent folding and fuzzy matching
// ---------------------------------------------------------------------------

/// Base letters for U+0100..=U+017F (Latin Extended-A), one per code point.
const LATIN_EXT_A: &str = concat!(
    "AaAaAa", "CcCcCcCc", "DdDd", "EeEeEeEeEe", "GgGgGgGg", "HhHh", "IiIiIiIiIi", "Ii", "Jj",
    "Kkk", "LlLlLlLlLl", "NnNnNnnNn", "OoOoOo", "Oo", "RrRrRr", "SsSsSsSs", "TtTtTt",
    "UuUuUuUuUuUu", "Ww", "YyY", "ZzZzZz", "s"
);

/// Lowercase base letter of `c` without diacritics; `None` for combining marks (NFD input).
pub fn fold_char(c: char) -> Option<char> {
    let u = c as u32;
    let base = match u {
        0x0300..=0x036F => return None,
        0x00C0..=0x00C5 | 0x00E0..=0x00E5 => 'a',
        0x00C7 | 0x00E7 => 'c',
        0x00C8..=0x00CB | 0x00E8..=0x00EB => 'e',
        0x00CC..=0x00CF | 0x00EC..=0x00EF => 'i',
        0x00D0 | 0x00F0 => 'd',
        0x00D1 | 0x00F1 => 'n',
        0x00D2..=0x00D6 | 0x00D8 | 0x00F2..=0x00F6 | 0x00F8 => 'o',
        0x00D9..=0x00DC | 0x00F9..=0x00FC => 'u',
        0x00DD | 0x00FD | 0x00FF => 'y',
        0x0100..=0x017F => LATIN_EXT_A.as_bytes()[(u - 0x100) as usize] as char,
        0x01A0 | 0x01A1 => 'o',
        0x01AF | 0x01B0 => 'u',
        // Vietnamese letters with tone marks (Latin Extended Additional).
        0x1EA0..=0x1EB7 => 'a',
        0x1EB8..=0x1EC7 => 'e',
        0x1EC8..=0x1ECB => 'i',
        0x1ECC..=0x1EE3 => 'o',
        0x1EE4..=0x1EF1 => 'u',
        0x1EF2..=0x1EF9 => 'y',
        _ => c,
    };
    base.to_lowercase().next()
}

/// Folds `name` and marks word starts (first char, after a non-alphanumeric, camelCase hump,
/// letter-to-digit change), computed on the original characters.
fn prepare(name: &str) -> (Vec<char>, Vec<bool>) {
    let mut folded = Vec::with_capacity(name.len());
    let mut starts = Vec::with_capacity(name.len());
    let mut prev: Option<char> = None;
    for c in name.chars() {
        let Some(f) = fold_char(c) else {
            continue;
        };
        let start = match prev {
            None => true,
            Some(p) => {
                !p.is_alphanumeric()
                    || (p.is_lowercase() && c.is_uppercase())
                    || (p.is_alphabetic() && c.is_ascii_digit())
            }
        };
        folded.push(f);
        starts.push(start);
        prev = Some(c);
    }
    (folded, starts)
}

/// Folded query without whitespace ("tieng viet" matches "Tiếng Việt").
pub fn fold_query(query: &str) -> Vec<char> {
    query
        .chars()
        .take(MAX_QUERY_CHARS)
        .filter_map(fold_char)
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// Folded comparison key (dedupe).
fn fold_key(name: &str) -> String {
    name.chars()
        .filter_map(fold_char)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

const SCORE_MATCH: i32 = 16;
const BONUS_PREFIX: i32 = 30;
const BONUS_WORD: i32 = 20;
const BONUS_RUN: i32 = 12;
const GAP_PENALTY: i32 = 2;
const LEAD_PENALTY_CAP: i32 = 15;

/// Best subsequence alignment score of `query` in a prepared name, or `None` if it does not
/// match. O(query × name) dynamic programme.
fn fuzzy_score_prepared(query: &[char], folded: &[char], starts: &[bool]) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let n = folded.len();
    if query.len() > n {
        return None;
    }
    const NEG: i32 = i32::MIN / 4;
    let bonus = |j: usize| {
        if j == 0 {
            BONUS_PREFIX
        } else if starts[j] {
            BONUS_WORD
        } else {
            0
        }
    };
    let mut prev = vec![NEG; n];
    let mut cur = vec![NEG; n];
    for j in 0..n {
        if folded[j] == query[0] {
            prev[j] = SCORE_MATCH + bonus(j) - (j as i32).min(LEAD_PENALTY_CAP);
        }
    }
    for (i, &qc) in query.iter().enumerate().skip(1) {
        // Best `prev[k] + GAP*k` over k <= j-2: the gap path into j costs GAP per skipped char.
        let mut far = NEG;
        for j in 0..n {
            if j >= 2 && prev[j - 2] > NEG {
                far = far.max(prev[j - 2] + GAP_PENALTY * (j as i32 - 2));
            }
            cur[j] = NEG;
            if j >= i && folded[j] == qc {
                let run = if prev[j - 1] > NEG { prev[j - 1] + BONUS_RUN } else { NEG };
                let gap = if far > NEG { far - GAP_PENALTY * (j as i32 - 1) } else { NEG };
                let best = run.max(gap);
                if best > NEG {
                    cur[j] = best + SCORE_MATCH + bonus(j);
                }
            }
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev.into_iter().filter(|&s| s > NEG).max()
}

/// Fuzzy score of `query` (raw text) against `name`; `None` when it does not match.
#[cfg(test)]
pub fn fuzzy_score(query: &str, name: &str) -> Option<i32> {
    let (folded, starts) = prepare(name);
    fuzzy_score_prepared(&fold_query(query), &folded, &starts)
}

fn frequency_boost(rec: Option<&HistoryRecord>) -> i32 {
    rec.map_or(0, |r| (r.count as i32).min(MAX_FREQUENCY_BOOST))
}

/// Indices of `entries` matching `query`, best first. Empty query: most launched, then most
/// recent, then by name. Otherwise score plus a bounded frequency boost, then recency, then the
/// shorter name. At most [`MAX_RESULTS`].
pub fn rank(entries: &[Arc<Entry>], query: &str, history: &History) -> Vec<usize> {
    let q = fold_query(query);
    let mut scored: Vec<(usize, i32, u32, u64)> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let rec = history.get(&e.id);
            let (count, last) = rec.map_or((0, 0), |r| (r.count, r.last));
            if q.is_empty() {
                return Some((i, 0, count, last));
            }
            let s = fuzzy_score_prepared(&q, &e.folded, &e.starts)?;
            Some((i, s + frequency_boost(rec), count, last))
        })
        .collect();
    scored.sort_by(|a, b| {
        let (ea, eb) = (&entries[a.0], &entries[b.0]);
        let primary = if q.is_empty() {
            b.2.cmp(&a.2).then(b.3.cmp(&a.3))
        } else {
            b.1.cmp(&a.1).then(b.3.cmp(&a.3)).then(ea.folded.len().cmp(&eb.folded.len()))
        };
        primary.then_with(|| ea.folded.cmp(&eb.folded)).then_with(|| ea.name.cmp(&eb.name))
    });
    scored.truncate(MAX_RESULTS);
    scored.into_iter().map(|(i, ..)| i).collect()
}

// ---------------------------------------------------------------------------
// Filtering and dedupe
// ---------------------------------------------------------------------------

/// Shortcut names that are not apps: uninstallers, help, readme, website and licence links.
pub fn is_non_app(name: &str) -> bool {
    let lower: String = name.chars().filter_map(fold_char).collect();
    const PHRASES: [&str; 6] = ["read me", "release notes", "user guide", "what's new", "web site", "home page"];
    if PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    const WORDS: [&str; 15] = [
        "uninstall", "uninstaller", "uninst", "deinstall", "readme", "help", "website", "documentation",
        "docs", "manual", "license", "licence", "changelog", "eula", "faq",
    ];
    lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| WORDS.contains(&w) || (w.starts_with("unins") && w.len() <= 9))
}

/// Builds the index: shortcuts first (they win a name clash), then Store apps, sorted by name.
pub fn merge_entries(shortcuts: Vec<(String, PathBuf)>, store: Vec<(String, String)>) -> Vec<Entry> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let candidates = shortcuts
        .into_iter()
        .filter(|(name, _)| !is_non_app(name))
        .map(|(name, path)| Entry::new(&name, Target::Shortcut(path)))
        .chain(
            store
                .into_iter()
                .filter(|(_, aumid)| is_store_aumid(aumid))
                .map(|(name, aumid)| Entry::new(&name, Target::Store(aumid))),
        );
    for e in candidates {
        let key = fold_key(&e.name);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        out.push(e);
    }
    out.sort_by(|a, b| a.folded.cmp(&b.folded).then_with(|| a.name.cmp(&b.name)));
    out.truncate(MAX_ENTRIES);
    out
}

/// A packaged app's AUMID (`Family_publisher!App`). Desktop entries of `AppsFolder` (paths,
/// GUID paths, plain ids) are covered by Start Menu shortcuts instead.
pub fn is_store_aumid(s: &str) -> bool {
    s.len() < 512
        && s.contains('!')
        && !s.starts_with('!')
        && !s.chars().any(|c| matches!(c, '\\' | '/' | '"' | ':' | '<' | '>' | '|' | '?' | '*') || c.is_control())
}

// ---------------------------------------------------------------------------
// Launch history
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub count: u32,
    /// Unix seconds of the last launch.
    pub last: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct HistoryFile {
    version: u32,
    #[serde(default)]
    apps: BTreeMap<String, HistoryRecord>,
}

#[derive(Debug, Default)]
pub struct History {
    path: Option<PathBuf>,
    records: HashMap<String, HistoryRecord>,
    /// False when the file on disk could not be read: it is then never overwritten.
    writable: bool,
}

impl History {
    /// In-memory history that never touches disk.
    #[cfg(test)]
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn load(path: PathBuf) -> Self {
        let mut h = Self {
            path: Some(path.clone()),
            records: HashMap::new(),
            writable: false,
        };
        match crate::notes::read_bytes_with_retry(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => h.writable = true,
            Err(e) => logger::warn(format!(
                "launcher: history unreadable ({}); kept as is, history off",
                crate::notes::format_io_error_safe(&e)
            )),
            Ok(bytes) if bytes.len() > HISTORY_MAX_BYTES => {
                logger::warn("launcher: history file too large; kept as is, history off")
            }
            Ok(bytes) => match serde_json::from_slice::<HistoryFile>(&bytes) {
                Ok(file) if file.version == HISTORY_VERSION => {
                    h.records = file.apps.into_iter().collect();
                    h.prune();
                    h.writable = true;
                }
                Ok(_) => logger::warn("launcher: history has an unknown version; kept as is, history off"),
                Err(e) => logger::warn(format!(
                    "launcher: history is corrupt ({:?}); kept as is, history off",
                    e.classify()
                )),
            },
        }
        h
    }

    pub fn get(&self, id: &str) -> Option<&HistoryRecord> {
        self.records.get(id)
    }

    /// Counts one launch of `id` at `now` (unix seconds) and saves.
    pub fn record(&mut self, id: &str, now: u64) -> Result<(), String> {
        let rec = self.records.entry(id.to_string()).or_default();
        rec.count = rec.count.saturating_add(1).min(1_000_000);
        rec.last = now;
        self.prune();
        self.save()
    }

    fn prune(&mut self) {
        if self.records.len() <= HISTORY_MAX_ENTRIES {
            return;
        }
        let mut by_age: Vec<(u64, String)> = self.records.iter().map(|(k, r)| (r.last, k.clone())).collect();
        by_age.sort();
        let excess = self.records.len() - HISTORY_MAX_ENTRIES;
        for (_, k) in by_age.into_iter().take(excess) {
            self.records.remove(&k);
        }
    }

    fn save(&self) -> Result<(), String> {
        let Some(path) = self.path.as_deref().filter(|_| self.writable) else {
            return Ok(());
        };
        let file = HistoryFile {
            version: HISTORY_VERSION,
            apps: self.records.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        };
        let bytes = serde_json::to_vec(&file).map_err(|e| format!("serialize failed ({:?})", e.classify()))?;
        crate::notes::write_bytes_atomic(path, &bytes)
    }
}

fn history_lock() -> &'static Mutex<History> {
    static HISTORY: OnceLock<Mutex<History>> = OnceLock::new();
    // Tests never read or write the real %USERPROFILE%\.margin.
    #[cfg(test)]
    return HISTORY.get_or_init(|| Mutex::new(History::empty()));
    #[cfg(not(test))]
    HISTORY.get_or_init(|| Mutex::new(History::load(config::config_dir().join("launcher.json"))))
}

/// Runs `f` with the shared history (short lock; never call the main thread inside).
pub fn with_history<R>(f: impl FnOnce(&History) -> R) -> R {
    let guard = history_lock().lock().unwrap_or_else(|p| p.into_inner());
    f(&guard)
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

// ---------------------------------------------------------------------------
// Shared index and the indexer thread
// ---------------------------------------------------------------------------

static INDEX: Mutex<Option<(Index, Instant)>> = Mutex::new(None);
static REINDEX_TX: OnceLock<Mutex<Sender<()>>> = OnceLock::new();

/// The latest index, or `None` before the first build finished.
pub fn snapshot() -> Option<Index> {
    INDEX.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|(i, _)| i.clone())
}

pub fn request_reindex() {
    if let Some(tx) = REINDEX_TX.get() {
        let _ = tx.lock().unwrap_or_else(|p| p.into_inner()).send(());
    }
}

/// Rebuilds when the index is older than [`STALE_AFTER`] (catches Store installs, which the
/// Start Menu watcher does not see).
pub fn reindex_if_stale() {
    let stale = INDEX
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .is_some_and(|(_, at)| at.elapsed() >= STALE_AFTER);
    if stale {
        request_reindex();
    }
}

fn publish(entries: Vec<Arc<Entry>>, app: AppHandle) {
    *INDEX.lock().unwrap_or_else(|p| p.into_inner()) = Some((Arc::new(entries), Instant::now()));
    let _ = app.run_on_main_thread(|| {
        crate::ui::launcher_panel::index_updated();
        crate::dock::index_updated();
    });
}

fn start_menu_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for var in ["ProgramData", "APPDATA"] {
        if let Some(base) = std::env::var_os(var) {
            let p = PathBuf::from(base).join(r"Microsoft\Windows\Start Menu\Programs");
            if p.is_dir() {
                roots.push(p);
            }
        }
    }
    roots
}

/// Every `.lnk` under `roots` as `(file stem, path)`, depth- and count-bounded.
pub fn collect_shortcuts(roots: &[PathBuf]) -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<(String, PathBuf)>) {
        if depth > MAX_WALK_DEPTH || out.len() >= MAX_SHORTCUT_FILES {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for item in rd.flatten() {
            if out.len() >= MAX_SHORTCUT_FILES {
                return;
            }
            let Ok(ft) = item.file_type() else {
                continue;
            };
            let path = item.path();
            if ft.is_dir() {
                walk(&path, depth + 1, out);
            } else if ft.is_file()
                && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    out.push((stem.to_string(), path.clone()));
                }
            }
        }
    }
    let mut out = Vec::new();
    for root in roots {
        walk(root, 0, &mut out);
    }
    out
}

/// `(display name, AUMID)` of every packaged app in `shell:AppsFolder` (COM STA thread).
fn enumerate_store_apps() -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(folder) = SHGetKnownFolderItem::<_, IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) else {
            logger::warn("launcher: AppsFolder unavailable; Store apps not indexed");
            return out;
        };
        let Ok(items) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else {
            return out;
        };
        loop {
            let mut batch = [None];
            let mut fetched = 0u32;
            if items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = batch[0].take() else {
                break;
            };
            let read = |sigdn| -> Option<String> {
                let p = item.GetDisplayName(sigdn).ok()?;
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0.cast()));
                s
            };
            if let (Some(parsing), Some(name)) = (read(SIGDN_PARENTRELATIVEPARSING), read(SIGDN_NORMALDISPLAY)) {
                if is_store_aumid(&parsing) {
                    out.push((name, parsing));
                }
            }
            if out.len() >= MAX_ENTRIES {
                break;
            }
        }
    }
    out
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn com_init_sta() -> ComGuard {
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    ComGuard(hr.is_ok() && hr != RPC_E_CHANGED_MODE)
}

fn build_index(wic: Option<&IWICImagingFactory>, icons: &mut HashMap<String, Arc<ImageData>>, app: AppHandle) {
    let started = Instant::now();
    let mut entries = merge_entries(collect_shortcuts(&start_menu_roots()), enumerate_store_apps());
    icons.retain(|id, _| entries.iter().any(|e| &e.id == id));
    for e in &mut entries {
        e.icon = icons.get(&e.id).cloned();
    }
    let missing = entries.iter().any(|e| e.icon.is_none());
    publish(entries.iter().cloned().map(Arc::new).collect(), app);
    logger::info(format!(
        "launcher: indexed {} apps in {} ms",
        entries.len(),
        started.elapsed().as_millis()
    ));
    let (Some(wic), true) = (wic, missing) else {
        return;
    };
    for e in entries.iter_mut().filter(|e| e.icon.is_none()) {
        if let Some(img) =
            crate::active_window::extract_shell_item_icon(&e.target.parsing_name(), ICON_PX, wic)
        {
            let img = Arc::new(img);
            icons.insert(e.id.clone(), img.clone());
            e.icon = Some(img);
        }
    }
    publish(entries.into_iter().map(Arc::new).collect(), app);
}

fn indexer_main(rx: Receiver<()>, tx: Sender<()>, app: AppHandle) {
    let _com = com_init_sta();
    let wic: Option<IWICImagingFactory> =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };
    // Load history off the main thread.
    drop(history_lock().lock());
    let _watcher = start_watcher(tx);
    let mut icons = HashMap::new();
    loop {
        build_index(wic.as_ref(), &mut icons, app);
        if rx.recv().is_err() {
            return;
        }
        // Coalesce a burst of changes (an installer writes many files) into one rebuild.
        while rx.recv_timeout(REINDEX_DEBOUNCE).is_ok() {}
    }
}

fn start_watcher(tx: Sender<()>) -> Option<notify::RecommendedWatcher> {
    use notify::{RecursiveMode, Watcher};
    let tx = Mutex::new(tx);
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok() {
            let _ = tx.lock().unwrap_or_else(|p| p.into_inner()).send(());
        }
    })
    .map_err(|e| logger::warn(format!("launcher: Start Menu watcher failed: {e}")))
    .ok()?;
    for root in start_menu_roots() {
        if let Err(e) = watcher.watch(&root, RecursiveMode::Recursive) {
            logger::warn(format!("launcher: cannot watch a Start Menu folder: {e}"));
        }
    }
    Some(watcher)
}

// ---------------------------------------------------------------------------
// Launching
// ---------------------------------------------------------------------------

/// Opens `entry` on a worker thread and records it in history on success; `done(ok)` runs on
/// that worker. Only indexed entries can be launched: the target comes from the index, never
/// from typed text.
pub fn launch(entry: Arc<Entry>, done: impl FnOnce(bool) + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("margin-launch".into())
        .spawn(move || {
            let ok = shell_open(&entry.target);
            if ok {
                let mut h = history_lock().lock().unwrap_or_else(|p| p.into_inner());
                if let Err(e) = h.record(&entry.id, unix_now()) {
                    logger::warn(format!("launcher: could not save history: {e}"));
                }
            } else {
                logger::warn("launcher: launch failed");
                // The shortcut may have been removed since indexing.
                request_reindex();
            }
            done(ok);
        });
    if spawned.is_err() {
        logger::error("launcher: could not start the launch thread");
    }
}

fn shell_open(target: &Target) -> bool {
    match target {
        Target::Shortcut(p) if !p.is_file() => return false,
        Target::Store(aumid) if !is_store_aumid(aumid) => return false,
        _ => {}
    }
    let _com = com_init_sta();
    let file: Vec<u16> = target.parsing_name().encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        // Let the launched app take the foreground from Margin.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let r = ShellExecuteW(None, PCWSTR::null(), PCWSTR(file.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
        r.0 as isize > 32
    }
}

// ---------------------------------------------------------------------------
// Hotkey and startup
// ---------------------------------------------------------------------------

const HOTKEY_CLASS: PCWSTR = w!("MarginLauncherHotkey");
const HOTKEY_ID: i32 = 1;
const HOTKEY_ESC: i32 = 2;
static REGISTER_CLASS: Once = Once::new();

struct HotkeyState {
    hwnd: HWND,
    current: Option<(u32, u32)>,
}

thread_local! {
    static HOTKEY: RefCell<Option<HotkeyState>> = const { RefCell::new(None) };
}

/// Main thread, once at startup: hotkey window and the indexer thread.
pub fn init(app: AppHandle, cfg: &LauncherConfig) {
    let hwnd = create_hotkey_window().unwrap_or_else(|e| {
        logger::error(format!("launcher: hotkey window failed: {e}"));
        HWND::default()
    });
    let current = register(hwnd, &cfg.hotkey);
    HOTKEY.with(|h| *h.borrow_mut() = Some(HotkeyState { hwnd, current }));

    let (tx, rx) = mpsc::channel();
    let _ = REINDEX_TX.set(Mutex::new(tx.clone()));
    if std::thread::Builder::new()
        .name("margin-launcher-index".into())
        .spawn(move || indexer_main(rx, tx, app))
        .is_err()
    {
        logger::error("launcher: could not start the indexer thread");
    }
}

/// Re-registers the hotkey after `[launcher] hotkey` changed (main thread).
pub fn apply_config(cfg: &LauncherConfig) {
    let wanted = config::parse_hotkey(&cfg.hotkey).ok();
    HOTKEY.with(|h| {
        let mut guard = h.borrow_mut();
        let Some(st) = guard.as_mut() else {
            return;
        };
        if st.current == wanted || st.hwnd.is_invalid() {
            return;
        }
        if st.current.take().is_some() {
            let _ = unsafe { UnregisterHotKey(st.hwnd, HOTKEY_ID) };
        }
        st.current = register(st.hwnd, &cfg.hotkey);
    });
}

/// Esc is global only while the panel is open, so it closes even when the field lacks focus.
/// Main thread.
pub fn set_esc_hotkey(on: bool) {
    if on {
        crate::dock::yield_escape();
    }
    let hwnd = HOTKEY.with(|h| h.borrow().as_ref().map(|st| st.hwnd).unwrap_or_default());
    if hwnd.is_invalid() {
        return;
    }
    unsafe {
        if !on {
            let _ = UnregisterHotKey(hwnd, HOTKEY_ESC);
        } else if let Err(e) = RegisterHotKey(hwnd, HOTKEY_ESC, MOD_NOREPEAT, VK_ESCAPE.0 as u32) {
            // Edit Widgets mode may hold Esc; the field's own Esc still closes.
            logger::warn(format!("launcher: Esc hotkey unavailable: {e}"));
        }
    }
}

fn register(hwnd: HWND, spec: &str) -> Option<(u32, u32)> {
    if hwnd.is_invalid() {
        return None;
    }
    let (mods, vk) = match config::parse_hotkey(spec) {
        Ok(v) => v,
        Err(e) => {
            logger::warn(format!("launcher: {e}"));
            return None;
        }
    };
    match unsafe { RegisterHotKey(hwnd, HOTKEY_ID, HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT, vk) } {
        Ok(()) => {
            logger::info(format!("launcher: hotkey {spec} registered"));
            Some((mods, vk))
        }
        Err(e) => {
            logger::warn(format!(
                "launcher: hotkey {spec} is taken by another app ({e}); use the bar button or tray"
            ));
            None
        }
    }
}

/// True while a Direct3D exclusive-fullscreen app (a game) runs: the hotkey then does nothing.
pub(crate) fn game_running() -> bool {
    matches!(unsafe { SHQueryUserNotificationState() }, Ok(s) if s == QUNS_RUNNING_D3D_FULL_SCREEN)
}

fn create_hotkey_window() -> windows::core::Result<HWND> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        REGISTER_CLASS.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(hotkey_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: HOTKEY_CLASS,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            HOTKEY_CLASS,
            w!("Margin launcher"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            hinst,
            None,
        )
    }
}

unsafe extern "system" fn hotkey_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_HOTKEY && wparam.0 as i32 == HOTKEY_ID {
        let _ = AppHandle.run_on_main_thread(|| {
            if !crate::ui::launcher_panel::is_open() && game_running() {
                logger::info("launcher: hotkey ignored while a fullscreen game runs");
                return;
            }
            crate::ui::launcher_panel::toggle();
        });
        return LRESULT(0);
    }
    if msg == WM_HOTKEY && wparam.0 as i32 == HOTKEY_ESC {
        let _ = AppHandle.run_on_main_thread(|| crate::ui::launcher_panel::close(true));
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Opens the launcher from the bar button or tray (any thread).
pub fn request_open() {
    let _ = AppHandle.run_on_main_thread(crate::ui::launcher_panel::open);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(names: &[&str]) -> Vec<Arc<Entry>> {
        names
            .iter()
            .map(|n| Arc::new(Entry::new(n, Target::Shortcut(PathBuf::from(format!(r"C:\sm\{n}.lnk"))))))
            .collect()
    }

    fn ranked(names: &[&str], q: &str, h: &History) -> Vec<String> {
        let es = entries(names);
        rank(&es, q, h).into_iter().map(|i| es[i].name.clone()).collect()
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "margin-launcher-test-{tag}-{}-{}",
                std::process::id(),
                unix_now()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn folding_strips_vietnamese_and_latin_diacritics() {
        assert_eq!(LATIN_EXT_A.len(), 128);
        let fold = |s: &str| s.chars().filter_map(fold_char).collect::<String>();
        assert_eq!(fold("Tiếng Việt"), "tieng viet");
        assert_eq!(fold("Điện thoại Ứng dụng Ơn"), "dien thoai ung dung on");
        assert_eq!(fold("Łódź Ñandú Øre"), "lodz nandu ore");
        // Decomposed (NFD) input: combining marks are dropped.
        assert_eq!(fold("Vie\u{0323}\u{0302}t"), "viet");
        assert_eq!(fold_query("  Ti ếng "), vec!['t', 'i', 'e', 'n', 'g']);
    }

    #[test]
    fn fuzzy_ranks_prefix_then_word_start_then_mid_word_and_runs() {
        let h = History::empty();
        assert_eq!(fuzzy_score("xyz", "Notepad"), None);
        assert_eq!(fuzzy_score("padnote", "Notepad"), None);
        assert!(fuzzy_score("", "Anything").is_some());
        // Prefix beats word start beats mid-word.
        assert_eq!(ranked(&["Determinant Tool", "Windows Terminal", "Terminal"], "term", &h)[..2], ["Terminal", "Windows Terminal"]);
        assert_eq!(ranked(&["Determinant Tool", "Windows Terminal"], "term", &h)[0], "Windows Terminal");
        // A consecutive run beats scattered letters.
        assert_eq!(ranked(&["Paint Program", "Paint"], "pain", &h)[0], "Paint");
        assert_eq!(ranked(&["Code Composer", "Visual Studio Code"], "vsc", &h)[0], "Visual Studio Code");
        // camelCase humps are word starts.
        assert_eq!(ranked(&["Oneshot Notes", "OneNote"], "on", &h).len(), 2);
        assert!(fuzzy_score("on", "OneNote").unwrap() > fuzzy_score("oe", "OneNote").unwrap());
        // Accents on either side.
        assert!(fuzzy_score("tieng viet", "Bộ gõ Tiếng Việt").is_some());
        assert!(fuzzy_score("việt", "Viet Tool").is_some());
        assert!(fuzzy_score("dien", "Điện thoại").is_some());
        // Ties fall back to the shorter, then alphabetical name.
        assert_eq!(ranked(&["Zoom", "Zoo"], "zoo", &h), ["Zoo", "Zoom"]);
        // Empty query: everything, alphabetical without history.
        assert_eq!(ranked(&["b", "a", "c"], "", &h), ["a", "b", "c"]);
    }

    #[test]
    fn frequency_boost_reorders_close_matches_and_persists_across_reloads() {
        let dir = TempDir::new("history");
        let path = dir.0.join("launcher.json");
        let es = entries(&["Notepad", "Notes", "Paint"]);
        let id = |name: &str| es.iter().find(|e| e.name == name).unwrap().id.clone();

        let mut h = History::load(path.clone());
        assert!(h.writable);
        assert_eq!(ranked(&["Notepad", "Notes", "Paint"], "not", &h)[0], "Notes");
        for t in 0..3 {
            h.record(&id("Notepad"), 100 + t).unwrap();
        }
        h.record(&id("Paint"), 500).unwrap();

        let reloaded = History::load(path.clone());
        assert_eq!(reloaded.get(&id("Notepad")), Some(&HistoryRecord { count: 3, last: 102 }));
        assert_eq!(ranked(&["Notepad", "Notes", "Paint"], "not", &reloaded)[0], "Notepad");
        // Empty query: most launched first, then recency, then name.
        assert_eq!(ranked(&["Notepad", "Notes", "Paint"], "", &reloaded), ["Notepad", "Paint", "Notes"]);
        // The boost is bounded: a heavy history never lifts a scattered match over a prefix one.
        let mut heavy = History::empty();
        for t in 0..500 {
            heavy.record(&id("Paint"), t).unwrap();
        }
        assert_eq!(ranked(&["Notepad", "Paint"], "pa", &heavy)[0], "Paint");
        let mut heavy2 = History::empty();
        for t in 0..500 {
            heavy2.record(&id("Notepad"), t).unwrap();
        }
        assert_eq!(ranked(&["Notepad", "Paint"], "pa", &heavy2)[0], "Paint");
        // The file is bounded.
        let mut big = History::load(path.clone());
        for i in 0..(HISTORY_MAX_ENTRIES + 50) {
            big.records.insert(format!("app:x!{i}"), HistoryRecord { count: 1, last: 1000 + i as u64 });
        }
        big.record("app:newest!App", 9999).unwrap();
        let pruned = History::load(path.clone());
        assert_eq!(pruned.records.len(), HISTORY_MAX_ENTRIES);
        assert!(pruned.get("app:newest!App").is_some() && pruned.get("app:x!0").is_none());
    }

    #[test]
    fn corrupt_history_is_kept_untouched_and_never_overwritten() {
        let dir = TempDir::new("corrupt");
        let path = dir.0.join("launcher.json");
        let raw = b"{ this is not json \"secret app name\"";
        std::fs::write(&path, raw).unwrap();
        let mut h = History::load(path.clone());
        assert!(!h.writable);
        h.record("app:a!b", 1).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        // In memory it still counts for this session.
        assert_eq!(h.get("app:a!b").map(|r| r.count), Some(1));
        std::fs::write(&path, br#"{"version":99,"apps":{}}"#).unwrap();
        assert!(!History::load(path).writable);
    }

    #[test]
    fn non_apps_are_dropped_and_duplicates_prefer_the_shortcut() {
        for name in ["Uninstall Foo", "Foo Uninstaller", "unins000", "Foo Help", "README", "Read Me First", "Foo Website", "License", "Release Notes", "Foo Documentation"] {
            assert!(is_non_app(name), "{name}");
        }
        for name in ["Helper Tool Pro", "Notepad++", "Uninstallable Game Deluxe Edition", "Docker Desktop", "Manuscript"] {
            assert!(!is_non_app(name), "{name}");
        }
        assert!(is_store_aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        for bad in ["C:\\x.exe", "{6D809377-6AF0-444B-8957-A3773F02200E}\\a.exe", "Chrome", "a!b\\c", "cmd /c x!y", "!x", "x!y\"&calc"] {
            assert!(!is_store_aumid(bad), "{bad}");
        }
        let merged = merge_entries(
            vec![
                ("Calculator".into(), PathBuf::from(r"C:\a\Calculator.lnk")),
                ("Uninstall Calculator".into(), PathBuf::from(r"C:\a\u.lnk")),
                ("calculator".into(), PathBuf::from(r"C:\b\calculator.lnk")),
                ("Zalo".into(), PathBuf::from(r"C:\a\Zalo.lnk")),
            ],
            vec![
                ("Calculator".into(), "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()),
                ("Ảnh".into(), "Microsoft.Windows.Photos_8wekyb3d8bbwe!App".into()),
                ("Not packaged".into(), "C:\\x.exe".into()),
                ("Name\u{0007}With\ncontrols".into(), "Pub.App_1!App".into()),
            ],
        );
        let names: Vec<(&str, &str)> = merged.iter().map(|e| (e.name.as_str(), e.target.tag())).collect();
        assert_eq!(
            names,
            [("Ảnh", "Store"), ("Calculator", "App"), ("Name With controls", "Store"), ("Zalo", "App")]
        );
        assert_eq!(merged[1].target, Target::Shortcut(PathBuf::from(r"C:\a\Calculator.lnk")));
    }

    #[test]
    fn shortcut_walk_finds_only_lnk_files() {
        let dir = TempDir::new("walk");
        std::fs::create_dir_all(dir.0.join("Sub")).unwrap();
        std::fs::write(dir.0.join("App.lnk"), b"").unwrap();
        std::fs::write(dir.0.join("Sub").join("Tool.LNK"), b"").unwrap();
        std::fs::write(dir.0.join("Site.url"), b"").unwrap();
        std::fs::write(dir.0.join("desktop.ini"), b"").unwrap();
        let mut found: Vec<String> = collect_shortcuts(std::slice::from_ref(&dir.0)).into_iter().map(|(n, _)| n).collect();
        found.sort();
        assert_eq!(found, ["App", "Tool"]);
    }
}
