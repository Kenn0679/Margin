//! App Launcher (N9): app index, fuzzy search, launch history, launching and the global hotkey.
//!
//! - **Index:** Start Menu and Desktop shortcuts plus AppsFolder. Built on a COM STA worker
//!   at startup and after watched folders change. Opening a stale index schedules a refresh.
//!   Icons are cached for indexed targets only.
//! - **Search:** subsequence fuzzy match on accent-folded text (Vietnamese and other Latin
//!   diacritics match without accents) with bonuses for the name start, word starts and runs.
//! - **History:** `%USERPROFILE%\.margin\launcher.json`, atomic writes, bounded; a corrupt file is
//!   kept untouched (history is then off for the session) and its contents are never logged.
//! - **Launching:** only entries from the index, by shortcut path or AppUserModelID, through
//!   `ShellExecuteW` on a worker thread. Typed text is never executed.
//!
//! The panel itself lives in [`crate::ui::panels::search`]. Locks here are only held for short
//! copies and never across a call to the main thread.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::io::Read;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::{w, Interface, GUID, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_SUCCESS, HWND, LPARAM, LRESULT, RPC_E_CHANGED_MODE, WPARAM,
};
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_CLASSES_ROOT, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT, VK_ESCAPE,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, ExtractIconExW, FOLDERID_AppsFolder, FOLDERID_CommonStartMenu,
    FOLDERID_Desktop, FOLDERID_PublicDesktop, FOLDERID_StartMenu, IEnumShellItems, IShellItem,
    IShellLinkW, SHGetFileInfoW, SHGetKnownFolderItem, SHGetKnownFolderPath, SHGetNameFromIDList,
    SHParseDisplayName, SHQueryUserNotificationState, ShellExecuteExW, ShellExecuteW, ShellLink,
    KF_FLAG_DEFAULT, QUNS_RUNNING_D3D_FULL_SCREEN, SEE_MASK_IDLIST, SEE_MASK_NOASYNC,
    SHELLEXECUTEINFOW, SHFILEINFOW, SHGFI_ICON, SHGFI_USEFILEATTRIBUTES, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
    SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyIcon, RegisterClassExW,
    ASFW_ANY, HICON, HWND_MESSAGE, SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY,
    WNDCLASSEXW,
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
const MAX_URL_BYTES: usize = 64 * 1024;
const MAX_URI_BYTES: usize = 8 * 1024;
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

/// What launching a Launcher entry or Dock pin opens.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    /// A local Windows Shell Link from a watched folder.
    Shortcut(PathBuf),
    /// An explicit local executable from the Dock configuration.
    Executable(PathBuf),
    DesktopFolder(PathBuf),
    /// A validated game or app protocol from an Internet Shortcut or AppsFolder.
    Protocol {
        path: Option<PathBuf>,
        url: String,
        icon: Option<IconLocation>,
    },
    /// A packaged app's AppUserModelID.
    Store(String),
    /// A desktop application identified by the AppsFolder namespace.
    FolderApp(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IconLocation {
    file: String,
    index: i32,
}

impl Target {
    /// Source tag shown at the right of the row.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Store(_) => "Store",
            Self::DesktopFolder(_) => "Folder",
            _ => "App",
        }
    }

    /// Stable key for launch history. Existing Shell Link and Store keys retain their format.
    pub fn history_id(&self) -> String {
        match self {
            Self::Shortcut(p) => format!("lnk:{}", p.to_string_lossy().to_lowercase()),
            Self::DesktopFolder(p) => format!("folder:{}", p.to_string_lossy().to_lowercase()),
            Self::Executable(p) => format!("exe:{}", p.to_string_lossy().to_lowercase()),
            Self::Protocol {
                path: Some(path), ..
            } => format!("url:{}", path.to_string_lossy().to_lowercase()),
            Self::Protocol {
                path: None, url, ..
            } => format!("url:{url}"),
            Self::Store(id) | Self::FolderApp(id) => format!("app:{id}"),
        }
    }

    fn parsing_name(&self) -> String {
        match self {
            Self::Shortcut(p) | Self::Executable(p) | Self::DesktopFolder(p) => p.to_string_lossy().into_owned(),
            Self::Protocol { url, .. } => url.clone(),
            Self::Store(id) | Self::FolderApp(id) => format!("shell:AppsFolder\\{id}"),
        }
    }

    pub(crate) fn extract_icon(&self, px: u32, wic: &IWICImagingFactory) -> Option<ImageData> {
        if let Self::Protocol { path, url, icon } = self {
            let scheme = launch_protocol(url)?;
            let from_shortcut = icon.as_ref().and_then(|icon| {
                icon.resolve(path.as_deref())
                    .and_then(|file| extract_icon_resource(&file, icon.index, px, wic))
            });
            from_shortcut
                .or_else(|| {
                    let icon = protocol_icon(scheme)?;
                    extract_icon_resource(&icon.resolve(None)?, icon.index, px, wic)
                })
                .or_else(|| {
                    // AppsFolder can provide an icon for a registered game even if its protocol
                    // does not have a DefaultIcon value.
                    path.is_none()
                        .then(|| format!("shell:AppsFolder\\{url}"))
                        .and_then(|name| {
                            crate::active_window::extract_shell_item_icon(&name, px, wic)
                        })
                })
        } else {
            crate::active_window::extract_shell_item_icon(&self.parsing_name(), px, wic)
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

/// Shortcut candidates already arrive in precedence order. Shell items are the final fallback.
fn merge_entries(shortcuts: Vec<(String, Target)>, shell: Vec<(String, String)>) -> Vec<Entry> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let candidates = shortcuts.into_iter().chain(
        shell
            .into_iter()
            .filter_map(|(name, id)| apps_folder_target(id).map(|target| (name, target))),
    );
    for (name, target) in candidates {
        let e = Entry::new(&name, target);
        let key = fold_key(&e.name);
        if key.is_empty() || is_non_app(&e.name) || !seen.insert(key) {
            continue;
        }
        out.push(e);
    }
    out.sort_by(|a, b| a.folded.cmp(&b.folded).then_with(|| a.name.cmp(&b.name)));
    out.truncate(MAX_ENTRIES);
    out
}

/// AppsFolder enumerates app IDs, executable paths, and Internet Shortcuts. Accept only supported
/// app shapes, keeping documents and web bookmarks out even if their display name looks like an app.
fn apps_folder_target(id: String) -> Option<Target> {
    if launch_protocol(&id).is_some() {
        return Some(Target::Protocol {
            path: None,
            url: id,
            icon: None,
        });
    }
    if is_store_aumid(&id) {
        return Some(Target::Store(id));
    }
    if is_desktop_app_id(&id) {
        return Some(Target::FolderApp(id));
    }
    None
}

/// Resolve a configured AppUserModelID through the Shell, including entries omitted from
/// Launcher search by name deduplication.
pub(crate) fn resolve_app_id(id: &str) -> Option<Entry> {
    use windows::Win32::UI::Shell::SHCreateItemFromParsingName;
    let target = if is_store_aumid(id) {
        Target::Store(id.to_owned())
    } else if is_desktop_app_id(id) {
        Target::FolderApp(id.to_owned())
    } else {
        return None;
    };
    let path: Vec<u16> = target.parsing_name().encode_utf16().chain([0]).collect();
    let name = unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None).ok()?;
        let raw = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let name = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0.cast()));
        name?
    };
    Some(Entry::new(&name, target))
}

fn id_character(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '+' | ' ')
}

fn is_store_aumid(id: &str) -> bool {
    id.len() < 512
        && id.split_once('!').is_some_and(|(family, app)| {
            !family.is_empty()
                && !app.is_empty()
                && family.chars().chain(app.chars()).all(id_character)
        })
}

fn is_desktop_app_id(id: &str) -> bool {
    if id.is_empty() || id.len() >= 512 || id.trim() != id || id.chars().any(char::is_control) {
        return false;
    }
    if id.chars().any(char::is_alphanumeric) && id.chars().all(id_character) {
        return !Path::new(id)
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "txt" | "pdf" | "url" | "html" | "htm" | "lnk"
                )
            });
    }
    let path = Path::new(id);
    let executable = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "exe" | "com" | "msc"));
    executable && (is_local_absolute(path) || known_folder_executable(id))
}

pub(crate) fn is_local_absolute(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
}

fn known_folder_executable(id: &str) -> bool {
    let Some((folder, tail)) = id.split_once('\\') else {
        return false;
    };
    let Some(guid) = folder.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return false;
    };
    guid.len() == 36
        && guid.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
        && !tail.is_empty()
        && tail.split('\\').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.contains(['/', ':', '"', '<', '>', '|', '?', '*'])
        })
}

fn launch_protocol(url: &str) -> Option<&str> {
    const PROTOCOLS: &[&str] = &[
        "uplay",
        "upc",
        "steam",
        "com.epicgames.launcher",
        "battlenet",
        "origin",
        "origin2",
        "eadm",
        "xbox",
        "ms-xbox-gamebar",
        "riotclient",
        "gog",
        "itch",
    ];
    let (scheme, payload) = url.split_once(':')?;
    (url.len() <= MAX_URI_BYTES
        && !payload.is_empty()
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
        && PROTOCOLS.iter().any(|p| scheme.eq_ignore_ascii_case(p)))
    .then_some(scheme)
}

#[derive(Debug, PartialEq, Eq)]
struct InternetShortcut {
    url: String,
    icon: Option<IconLocation>,
}

fn decode_shortcut(bytes: &[u8]) -> Option<String> {
    if let Some(utf16) = bytes.strip_prefix(&[0xff, 0xfe]) {
        let (pairs, remainder) = utf16.as_chunks::<2>();
        if !remainder.is_empty() {
            return None;
        }
        return String::from_utf16(
            &pairs
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect::<Vec<_>>(),
        )
        .ok();
    }
    if let Some(utf8) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return std::str::from_utf8(utf8).ok().map(str::to_owned);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some(text.to_owned());
    }
    // Windows-1252 differs from ISO-8859-1 only in this range.
    const CP1252: [char; 32] = [
        '\u{20ac}', '\u{0081}', '\u{201a}', '\u{0192}', '\u{201e}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02c6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008d}',
        '\u{017d}', '\u{008f}', '\u{0090}', '\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02dc}', '\u{2122}', '\u{0161}', '\u{203a}',
        '\u{0153}', '\u{009d}', '\u{017e}', '\u{0178}',
    ];
    Some(
        bytes
            .iter()
            .map(|&b| match b {
                0x80..=0x9f => CP1252[usize::from(b - 0x80)],
                _ => char::from(b),
            })
            .collect(),
    )
}

fn parse_internet_shortcut(bytes: &[u8]) -> Option<InternetShortcut> {
    if bytes.len() > MAX_URL_BYTES {
        return None;
    }
    let text = decode_shortcut(bytes)?;
    let (mut section, mut url, mut file, mut index) = (false, None, None, 0);
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line.eq_ignore_ascii_case("[InternetShortcut]");
        } else if section && !line.starts_with([';', '#']) {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value) = (key.trim(), value.trim());
            if key.eq_ignore_ascii_case("URL") {
                if url.is_some() {
                    return None;
                }
                launch_protocol(value)?;
                url = Some(value.to_owned());
            } else if key.eq_ignore_ascii_case("IconFile") {
                file = (!value.is_empty() && !value.chars().any(char::is_control))
                    .then(|| value.to_owned());
            } else if key.eq_ignore_ascii_case("IconIndex") {
                index = value.parse().unwrap_or(0);
            }
        }
    }
    Some(InternetShortcut {
        url: url?,
        icon: file.map(|file| IconLocation { file, index }),
    })
}

fn read_internet_shortcut(path: &Path) -> Option<InternetShortcut> {
    let mut data = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_URL_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .ok()?;
    parse_internet_shortcut(&data)
}

impl IconLocation {
    fn resolve(&self, shortcut: Option<&Path>) -> Option<PathBuf> {
        let path = self.file.trim().trim_matches('"');
        if path.is_empty() || path.chars().any(char::is_control) {
            return None;
        }
        let mut wide = [0u16; 2048];
        let input: Vec<_> = path.encode_utf16().chain([0]).collect();
        let len =
            unsafe { ExpandEnvironmentStringsW(PCWSTR(input.as_ptr()), Some(&mut wide)) } as usize;
        if !(2..=wide.len()).contains(&len) {
            return None;
        }
        let path = PathBuf::from(OsString::from_wide(&wide[..len - 1]));
        let path = if path.is_relative() && !path.has_root() {
            shortcut?.parent()?.join(path)
        } else {
            path
        };
        // A shortcut can name a remote resource. Avoid opening it just to paint an icon.
        if !is_local_absolute(&path) {
            return None;
        }
        let file = path.canonicalize().ok()?;
        (is_local_absolute(&file) && file.is_file()).then_some(file)
    }
}

fn parse_default_icon(value: &str) -> Option<IconLocation> {
    let (file, index) = value
        .rsplit_once(',')
        .and_then(|(name, index)| index.trim().parse().ok().map(|index| (name, index)))
        .unwrap_or((value, 0));
    let file = file.trim().trim_matches('"');
    (!file.is_empty()).then(|| IconLocation {
        file: file.to_owned(),
        index,
    })
}

fn protocol_icon(scheme: &str) -> Option<IconLocation> {
    let key: Vec<_> = format!(r"{scheme}\DefaultIcon")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut data = [0u16; 2048];
    let mut size = std::mem::size_of_val(&data) as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            PCWSTR(key.as_ptr()),
            None,
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if result != ERROR_SUCCESS {
        return None;
    }
    let len = data.iter().position(|&unit| unit == 0)?;
    parse_default_icon(&String::from_utf16(&data[..len]).ok()?)
}

fn extract_icon_resource(
    file: &Path,
    index: i32,
    px: u32,
    wic: &IWICImagingFactory,
) -> Option<ImageData> {
    let file: Vec<_> = file.as_os_str().encode_wide().chain([0]).collect();
    let mut icon = HICON::default();
    unsafe {
        let count = ExtractIconExW(PCWSTR(file.as_ptr()), index, Some(&mut icon), None, 1);
        if !icon.is_invalid() && (count == 0 || count == u32::MAX) {
            let _ = DestroyIcon(icon);
            icon = HICON::default();
        }
        if icon.is_invalid() {
            let mut info = SHFILEINFOW::default();
            let result = SHGetFileInfoW(
                PCWSTR(file.as_ptr()),
                FILE_ATTRIBUTE_NORMAL,
                Some(&mut info),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_USEFILEATTRIBUTES,
            );
            if result == 0 {
                return None;
            }
            icon = info.hIcon;
        }
        if icon.is_invalid() {
            return None;
        }
        let image = crate::active_window::hicon_to_image_data(icon, px, wic);
        let _ = DestroyIcon(icon);
        image
    }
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
        crate::kept::write_bytes_atomic(path, &bytes)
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

pub fn recent(index: &Index, history: &History) -> Vec<usize> {
    let mut entries: Vec<_> = index.iter().enumerate().filter_map(|(i, entry)| {
        history.get(&entry.id).map(|record| (i, record.last))
    }).collect();
    entries.sort_by_key(|&(i, timestamp)| (std::cmp::Reverse(timestamp), i));
    entries.into_iter().take(10).map(|(i, _)| i).collect()
}

pub fn search_web(query: &str) -> bool {
    let mut url = String::from("https://www.google.com/search?q=");
    for byte in query.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            url.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(url, "%{byte:02X}");
        }
    }
    open_uri(&url)
}

pub const SETTINGS_PAGES: &[(&str, &str)] = &[
    ("Display settings", "ms-settings:display"),
    ("Sound settings", "ms-settings:sound"),
    ("Wi-Fi settings", "ms-settings:network-wifi"),
    ("Bluetooth settings", "ms-settings:bluetooth"),
    ("Windows Update", "ms-settings:windowsupdate"),
    ("Installed apps", "ms-settings:appsfeatures"),
    ("Power & battery settings", "ms-settings:powersleep"),
];

pub(crate) fn open_settings_uri(uri: &'static str) -> bool {
    open_uri(uri)
}

pub fn open_settings_page(index: usize) -> bool {
    SETTINGS_PAGES.get(index).is_some_and(|(_, uri)| open_uri(uri))
}

pub fn open_uri(uri: &str) -> bool {
    let wide: Vec<_> = uri.encode_utf16().chain([0]).collect();
    unsafe {
        ShellExecuteW(HWND::default(), w!("open"), PCWSTR(wide.as_ptr()),
            PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL).0 as isize > 32
    }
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
        crate::ui::panels::search::index_updated();
        crate::dock::index_updated();
    });
}

fn known_roots(folders: &[GUID]) -> Vec<PathBuf> {
    folders
        .iter()
        .filter_map(|folder| unsafe {
            let raw = SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None).ok()?;
            let path = PathBuf::from(OsString::from_wide(raw.as_wide()));
            CoTaskMemFree(Some(raw.0.cast()));
            path.is_dir().then_some(path)
        })
        .collect()
}

fn start_menu_roots() -> Vec<PathBuf> {
    known_roots(&[FOLDERID_StartMenu, FOLDERID_CommonStartMenu])
}

fn desktop_roots() -> Vec<PathBuf> {
    known_roots(&[FOLDERID_Desktop, FOLDERID_PublicDesktop])
}

/// Returns links before protocol shortcuts across a group of roots. The caller scans Start Menu
/// roots before Desktop roots so the four source priorities are independent of traversal order.
fn collect_shortcuts(roots: &[PathBuf]) -> Vec<(String, Target)> {
    fn walk(
        dir: &Path,
        depth: usize,
        visited: &mut usize,
        links: &mut Vec<(String, Target)>,
        urls: &mut Vec<(String, Target)>,
    ) {
        if depth > MAX_WALK_DEPTH || *visited >= MAX_SHORTCUT_FILES {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for item in rd.flatten() {
            if *visited >= MAX_SHORTCUT_FILES {
                break;
            }
            let Ok(ft) = item.file_type() else { continue };
            let path = item.path();
            if ft.is_dir() {
                if item
                    .metadata()
                    .is_ok_and(|meta| meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0)
                {
                    walk(&path, depth + 1, visited, links, urls);
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let (Some(ext), Some(stem)) = (
                path.extension(),
                path.file_stem().and_then(|name| name.to_str()),
            ) else {
                continue;
            };
            if ext.eq_ignore_ascii_case("lnk") {
                *visited += 1;
                links.push((stem.to_owned(), Target::Shortcut(path)));
            } else if ext.eq_ignore_ascii_case("url") {
                *visited += 1;
                if !is_non_app(stem) {
                    if let Some(shortcut) = read_internet_shortcut(&path) {
                        urls.push((
                            stem.to_owned(),
                            Target::Protocol {
                                path: Some(path),
                                url: shortcut.url,
                                icon: shortcut.icon,
                            },
                        ));
                    }
                }
            }
        }
    }
    let mut links = Vec::new();
    let mut urls = Vec::new();
    let mut visited = 0;
    for root in roots {
        walk(root, 0, &mut visited, &mut links, &mut urls);
    }
    links.extend(urls);
    links
}

/// Display names and parent-relative parsing IDs from the Windows AppsFolder namespace.
fn enumerate_apps_folder() -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(folder) =
            SHGetKnownFolderItem::<_, IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
        else {
            logger::warn("launcher: AppsFolder unavailable");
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
            if let (Some(parsing), Some(name)) =
                (read(SIGDN_PARENTRELATIVEPARSING), read(SIGDN_NORMALDISPLAY))
            {
                if !is_non_app(&name) && apps_folder_target(parsing.clone()).is_some() {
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

fn discover_entries() -> Vec<Entry> {
    let mut shortcuts = collect_shortcuts(&start_menu_roots());
    let roots = desktop_roots();
    shortcuts.extend(collect_shortcuts(&roots));
    for root in roots {
        let Ok(children) = std::fs::read_dir(root) else { continue };
        use std::os::windows::fs::MetadataExt;
        for child in children.flatten().take(MAX_SHORTCUT_FILES) {
            if child.metadata().is_ok_and(|meta| meta.is_dir() && meta.file_attributes() & 0x406 == 0) {
                shortcuts.push((child.file_name().to_string_lossy().into_owned(), Target::DesktopFolder(child.path())));
            }
        }
    }
    merge_entries(shortcuts, enumerate_apps_folder())
}

fn build_index(
    wic: Option<&IWICImagingFactory>,
    icons: &mut HashMap<Target, Arc<ImageData>>,
    app: AppHandle,
) {
    let started = Instant::now();
    let mut entries = discover_entries();
    let targets: HashSet<_> = entries.iter().map(|e| e.target.clone()).collect();
    icons.retain(|target, _| targets.contains(target));
    for e in &mut entries {
        e.icon = icons.get(&e.target).cloned();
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
        if let Some(img) = e.target.extract_icon(ICON_PX, wic) {
            let img = Arc::new(img);
            icons.insert(e.target.clone(), img.clone());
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

fn changes_index(event: &notify::Event) -> bool {
    use notify::{event::ModifyKind, EventKind};
    match event.kind {
        EventKind::Access(_) => false,
        EventKind::Modify(ModifyKind::Name(_)) => true,
        EventKind::Modify(_) => event.paths.iter().any(|path| {
            path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("url"))
        }),
        _ => true,
    }
}

fn start_watcher(tx: Sender<()>) -> Option<notify::RecommendedWatcher> {
    use notify::{RecursiveMode, Watcher};
    let tx = Mutex::new(tx);
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok_and(|event| changes_index(&event)) {
            let _ = tx.lock().unwrap_or_else(|p| p.into_inner()).send(());
        }
    })
    .map_err(|e| logger::warn(format!("launcher: shortcut watcher failed: {e}")))
    .ok()?;
    let mut watched = HashSet::new();
    for root in start_menu_roots().into_iter().chain(desktop_roots()) {
        if watched.contains(&root) {
            continue;
        }
        if let Err(e) = watcher.watch(&root, RecursiveMode::Recursive) {
            logger::warn(format!("launcher: cannot watch a shortcut folder: {e}"));
        } else {
            watched.insert(root);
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
    spawn_open(entry, false, move |opened| done(opened == Opened::Launched(true)));
}

/// What [`open`] did: found a running window of the app (the caller focuses it on the main
/// thread), or launched it (`true` on success).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    Running(isize),
    Launched(bool),
}

/// Like [`launch`], but raises the app instead when it already has a taskbar window (the Dock's
/// identity rules). Either way the open counts in history. `done` runs on the worker thread.
pub fn open(entry: Arc<Entry>, done: impl FnOnce(Opened) + Send + 'static) {
    spawn_open(entry, true, done);
}

fn spawn_open(entry: Arc<Entry>, raise: bool, done: impl FnOnce(Opened) + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("margin-launch".into())
        .spawn(move || {
            let _com = com_init_sta();
            if let Some(hwnd) = raise.then(|| crate::dock::running_window_for(&entry)).flatten() {
                record_launch(&entry);
                let _ = AppHandle.run_on_main_thread(crate::overlay::dismiss);
                done(Opened::Running(hwnd));
                return;
            }
            let ok = shell_open(&entry.target);
            if ok {
                record_launch(&entry);
                let _ = AppHandle.run_on_main_thread(crate::overlay::dismiss);
            } else {
                logger::warn("launcher: launch failed");
                // The shortcut may have been removed since indexing.
                request_reindex();
            }
            done(Opened::Launched(ok));
        });
    if spawned.is_err() {
        logger::error("launcher: could not start the launch thread");
    }
}

fn record_launch(entry: &Entry) {
    let mut h = history_lock().lock().unwrap_or_else(|p| p.into_inner());
    if let Err(e) = h.record(&entry.id, unix_now()) {
        logger::warn(format!("launcher: could not save history: {e}"));
    }
}

fn shell_open(target: &Target) -> bool {
    match target {
        Target::Shortcut(p) if !p.is_file() => return false,
        Target::DesktopFolder(p) if !p.is_dir() => return false,
        Target::Executable(path)
            if !is_local_absolute(path)
                || !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                || !path.is_file() =>
        {
            return false;
        }
        Target::Store(aumid) if !is_store_aumid(aumid) => return false,
        Target::FolderApp(id) if !is_desktop_app_id(id) => return false,
        Target::Protocol { path, url, .. }
            if launch_protocol(url).is_none()
                || path.as_ref().is_some_and(|path| {
                    read_internet_shortcut(path).is_none_or(|shortcut| shortcut.url != *url)
                }) =>
        {
            return false;
        }
        _ => {}
    }
    let _com = com_init_sta();
    let file: Vec<u16> = match target {
        Target::Shortcut(path) | Target::Executable(path) | Target::DesktopFolder(path) => {
            path.as_os_str().encode_wide().chain([0]).collect()
        }
        _ => target.parsing_name().encode_utf16().chain([0]).collect(),
    };
    unsafe {
        // Let the launched app take the foreground from Margin.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if matches!(target, Target::FolderApp(_)) {
            // Open the namespace item itself so Explorer retains the application's registered
            // command, including arguments attached to a desktop AppUserModelID.
            let mut pidl = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(file.as_ptr()), None, &mut pidl, 0, None).is_err()
                || pidl.is_null()
            {
                return false;
            }
            let mut info = SHELLEXECUTEINFOW {
                cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_IDLIST | SEE_MASK_NOASYNC,
                lpIDList: pidl.cast(),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            let result = ShellExecuteExW(&mut info);
            CoTaskMemFree(Some(pidl.cast()));
            return result.is_ok();
        }
        let r = ShellExecuteW(
            None,
            PCWSTR::null(),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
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

/// Releases the hotkey while Settings records a shortcut, and takes it back after (main thread).
pub fn suspend_hotkey(suspended: bool) {
    if !suspended {
        apply_config(&config::current_payload().config.launcher);
        return;
    }
    HOTKEY.with(|h| {
        if let Some(st) = h.borrow_mut().as_mut() {
            if st.current.take().is_some() {
                let _ = unsafe { UnregisterHotKey(st.hwnd, HOTKEY_ID) };
            }
        }
    });
}

/// Esc is global only while the panel is open, so it closes even when the field lacks focus.
/// Main thread.
pub fn set_esc_hotkey(on: bool) {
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
            crate::ui::panels::search::toggle();
        });
        return LRESULT(0);
    }
    if msg == WM_HOTKEY && wparam.0 as i32 == HOTKEY_ESC {
        let _ = AppHandle.run_on_main_thread(|| crate::ui::panels::search::close(true));
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Opens the launcher from the bar button or tray (any thread).
pub fn request_open() {
    let _ = AppHandle.run_on_main_thread(crate::ui::panels::search::open);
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
        for name in [
            "Uninstall Foo",
            "Foo Uninstaller",
            "unins000",
            "Foo Help",
            "README",
            "Read Me First",
            "Foo Website",
            "License",
            "Release Notes",
            "Foo Documentation",
        ] {
            assert!(is_non_app(name), "{name}");
        }
        for name in [
            "Helper Tool Pro",
            "Notepad++",
            "Uninstallable Game Deluxe Edition",
            "Docker Desktop",
            "Manuscript",
        ] {
            assert!(!is_non_app(name), "{name}");
        }
        let link = |path: &str| Target::Shortcut(PathBuf::from(path));
        let merged = merge_entries(
            vec![
                ("Calculator".into(), link(r"C:\a\Calculator.lnk")),
                ("Uninstall Calculator".into(), link(r"C:\a\u.lnk")),
                ("calculator".into(), link(r"C:\b\calculator.lnk")),
                ("Zalo".into(), link(r"C:\a\Zalo.lnk")),
            ],
            vec![
                (
                    "Calculator".into(),
                    "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
                ),
                (
                    "Photos".into(),
                    "Microsoft.Windows.Photos_8wekyb3d8bbwe!App".into(),
                ),
                (
                    "Desktop Utility".into(),
                    r"C:\Program Files\Utility\utility.exe".into(),
                ),
                ("Utility Help".into(), "Utility.Help".into()),
                (
                    "Manual".into(),
                    r"C:\Program Files\Utility\guide.pdf".into(),
                ),
                ("Name\u{0007}With\ncontrols".into(), "Pub.App_1!App".into()),
            ],
        );
        let names: Vec<_> = merged
            .iter()
            .map(|e| (e.name.as_str(), e.target.tag()))
            .collect();
        assert_eq!(
            names,
            [
                ("Calculator", "App"),
                ("Desktop Utility", "App"),
                ("Name With controls", "Store"),
                ("Photos", "Store"),
                ("Zalo", "App")
            ]
        );
        assert_eq!(merged[0].target, link(r"C:\a\Calculator.lnk"));
    }

    #[test]
    fn internet_shortcuts_decode_utf8_utf16le_and_windows_1252() {
        let text = "[InternetShortcut]\r\nURL=steam://rungameid/2208920\r\nIconFile=C:\\Jeux\\Caf\u{e9}.exe\r\nIconIndex=-123\r\n";
        let utf8_bom = [b"\xef\xbb\xbf".as_slice(), text.as_bytes()].concat();
        let utf16: Vec<u8> = [0xff, 0xfe]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let ansi: Vec<u8> = text.chars().map(|c| c as u8).collect();
        for bytes in [text.as_bytes(), &utf8_bom, &utf16, &ansi] {
            let shortcut = parse_internet_shortcut(bytes).unwrap();
            assert_eq!(shortcut.url, "steam://rungameid/2208920");
            assert_eq!(
                shortcut.icon.unwrap(),
                IconLocation {
                    file: "C:\\Jeux\\Caf\u{e9}.exe".into(),
                    index: -123
                }
            );
        }
        assert_eq!(
            parse_default_icon(r#""C:\a,b\game.exe",-5"#).unwrap().index,
            -5
        );
    }

    #[test]
    fn internet_shortcuts_require_one_allowlisted_url_in_the_right_section() {
        for protocol in [
            "uplay",
            "upc",
            "steam",
            "com.epicgames.launcher",
            "battlenet",
            "origin",
            "origin2",
            "eadm",
            "xbox",
            "ms-xbox-gamebar",
            "riotclient",
            "gog",
            "itch",
        ] {
            let url = format!("{protocol}:launch");
            assert_eq!(launch_protocol(&url), Some(protocol));
            let ini = format!("[InternetShortcut]\n URL = {url}\n");
            assert_eq!(parse_internet_shortcut(ini.as_bytes()).unwrap().url, url);
        }
        assert!(parse_internet_shortcut(b"[internetshortcut]\nurl=STEAM://rungameid/1").is_some());
        for url in [
            "http://example.com",
            "hTtPs://example.com",
            "file:///C:/game.exe",
            "ms-settings:privacy",
            "javascript:alert(0)",
            "steam:",
            "steamx:launch",
            "steam://rungameid/1\0foo",
            "steam://run bad",
        ] {
            assert!(launch_protocol(url).is_none(), "{url:?}");
        }
        assert!(parse_internet_shortcut(b"[Other]\nURL=steam://rungameid/1").is_none());
        assert!(parse_internet_shortcut(
            b"[InternetShortcut]\nURL=steam:run\nURL=https://example.com"
        )
        .is_none());
        assert!(parse_internet_shortcut(&[0xff, 0xfe, 0x00]).is_none());
        assert!(parse_internet_shortcut(&vec![b'a'; MAX_URL_BYTES + 1]).is_none());
    }

    #[test]
    fn start_menu_and_desktop_dedupe_obeys_link_and_source_precedence() {
        let dir = TempDir::new("shortcut-priority");
        let start = dir.0.join("Start");
        let desktop = dir.0.join("Desktop");
        std::fs::create_dir_all(start.join("Sub")).unwrap();
        std::fs::create_dir_all(&desktop).unwrap();
        let ini = b"[InternetShortcut]\nURL=steam://rungameid/42";
        for (path, bytes) in [
            (start.join("Sub").join("Game A.lnk"), b"".as_slice()),
            (start.join("game a.url"), ini),
            (start.join("Game B.url"), ini),
            (desktop.join("game a.lnk"), b""),
            (desktop.join("game b.LNK"), b""),
            (desktop.join("Game C.lnk"), b""),
            (desktop.join("game c.url"), ini),
            (desktop.join("Game D.URL"), ini),
            (
                desktop.join("Bookmark.url"),
                b"[InternetShortcut]\nURL=https://example.com",
            ),
        ] {
            std::fs::write(path, bytes).unwrap();
        }
        let start_candidates = collect_shortcuts(std::slice::from_ref(&start));
        assert_eq!(start_candidates.len(), 3);
        let mut shortcuts = start_candidates;
        shortcuts.extend(collect_shortcuts(std::slice::from_ref(&desktop)));
        let entries = merge_entries(
            shortcuts,
            vec![
                ("GAME D".into(), "steam://rungameid/42".into()),
                ("Game E".into(), "Ubisoft.UPC.MainProcess".into()),
            ],
        );
        assert_eq!(
            entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["Game A", "Game B", "Game C", "Game D", "Game E"]
        );
        assert_eq!(
            entries[0].target,
            Target::Shortcut(start.join("Sub").join("Game A.lnk"))
        );
        assert!(
            matches!(&entries[1].target, Target::Protocol { path: Some(path), .. } if *path == start.join("Game B.url"))
        );
        assert_eq!(
            entries[2].target,
            Target::Shortcut(desktop.join("Game C.lnk"))
        );
        assert!(
            matches!(&entries[3].target, Target::Protocol { path: Some(path), .. } if *path == desktop.join("Game D.URL"))
        );
        assert!(matches!(&entries[4].target, Target::FolderApp(_)));
    }

    #[test]
    fn apps_folder_accepts_desktop_and_game_ids_but_rejects_web_and_documents() {
        assert!(matches!(
            apps_folder_target("Xbox.Game_abc!Game".into()),
            Some(Target::Store(_))
        ));
        for id in [
            "Valve.Steam.Client",
            "com.squirrel.bg launcher.bglauncher",
            r"C:\Dev-Cpp\devcpp.exe",
            r"{6D809377-6AF0-444B-8957-A3773F02200E}\Epic Games\Launcher\EpicGamesLauncher.exe",
        ] {
            assert_eq!(
                apps_folder_target(id.into()),
                Some(Target::FolderApp(id.into()))
            );
        }
        assert!(matches!(
            apps_folder_target("steam://rungameid/2208920".into()),
            Some(Target::Protocol { path: None, .. })
        ));
        for bad in [
            "https://example.com",
            "file:///C:/Test.exe",
            "notes.txt",
            r"C:\Dev-Cpp\copying.txt",
            r"C:\Dev-Cpp\docs\index.html",
            "a!b\\c",
            "cmd /c x!y",
            "!x",
            "x!y\"&calc",
        ] {
            assert!(apps_folder_target(bad.into()).is_none(), "{bad}");
        }
    }

    #[test]
    fn changed_url_shortcut_is_not_executed_from_a_stale_entry() {
        let dir = TempDir::new("stale-url");
        let path = dir.0.join("Test Game.url");
        std::fs::write(&path, b"[InternetShortcut]\nURL=https://example.com").unwrap();
        assert!(!shell_open(&Target::Protocol {
            path: Some(path),
            url: "steam://rungameid/1".into(),
            icon: None,
        }));
    }

    #[test]
    #[ignore = "requires an interactive Windows AppsFolder"]
    fn live_apps_folder_and_game_discovery() {
        let _com = com_init_sta();
        let entries = discover_entries();
        let desktop: Vec<_> = entries
            .iter()
            .filter(|e| matches!(e.target, Target::FolderApp(_)))
            .collect();
        assert!(
            !desktop.is_empty(),
            "no standalone AppsFolder desktop entry was discovered"
        );
        let resolvable = desktop
            .iter()
            .filter(|entry| {
                let wide: Vec<_> = entry
                    .target
                    .parsing_name()
                    .encode_utf16()
                    .chain([0])
                    .collect();
                let mut pidl = std::ptr::null_mut();
                let parsed = unsafe {
                    SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None).is_ok()
                };
                if !pidl.is_null() {
                    unsafe { CoTaskMemFree(Some(pidl.cast())) };
                }
                parsed
            })
            .count();
        println!(
            "{resolvable}/{} desktop AppsFolder targets resolve through the Windows shell",
            desktop.len()
        );
        assert!(resolvable > 0);

        if let Ok(expected) = std::env::var("MARGIN_VERIFY_LAUNCHER_ENTRY") {
            let matches: Vec<_> = entries
                .iter()
                .filter(|e| fold_key(&e.name) == fold_key(&expected))
                .collect();
            assert_eq!(
                matches.len(),
                1,
                "expected exactly one entry named {expected}"
            );
            let entry = matches[0];
            let kind = match &entry.target {
                Target::Protocol { path: Some(_), .. } => "Internet Shortcut",
                Target::Protocol { path: None, .. } => "AppsFolder game protocol",
                Target::Shortcut(_) => "Shell Link",
                Target::Store(_) => "Store app",
                Target::FolderApp(_) => "AppsFolder desktop app",
                Target::Executable(_) => "Dock executable",
                Target::DesktopFolder(_) => "Desktop folder",
            };
            println!("Found exactly one {expected} entry via {kind}");
            let wic: IWICImagingFactory =
                unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                    .unwrap();
            println!(
                "Icon available: {}",
                entry.target.extract_icon(ICON_PX, &wic).is_some()
            );
        }
    }
}

#[cfg(test)]
mod watcher_filter_tests {
    use notify::event::{CreateKind, DataChange, ModifyKind};
    use notify::{Event, EventKind};

    #[test]
    fn only_new_removed_renamed_or_shortcut_changes_rebuild_the_index() {
        let data = EventKind::Modify(ModifyKind::Data(DataChange::Any));
        let event = |kind, path: &str| Event::new(kind).add_path(path.into());
        assert!(!super::changes_index(&event(data, "a.log")));
        assert!(super::changes_index(&event(data, "a.LNK")));
        assert!(super::changes_index(&event(EventKind::Create(CreateKind::Any), "a.log")));
    }
}
