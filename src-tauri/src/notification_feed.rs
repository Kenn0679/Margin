use std::cmp::Reverse;
use std::collections::HashMap;

pub const MAX_ENTRIES: usize = 50;
pub const TICKS_PER_SECOND: i64 = 10_000_000;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Key {
    pub created: i64,
    pub id: u32,
}
const MAX_APP_CHARS: usize = 100;
const MAX_TITLE_CHARS: usize = 256;
const MAX_BODY_CHARS: usize = 4096;

#[derive(Clone)]
pub struct Entry {
    pub id: u32,
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub created: i64,
    pub unread: bool,
}

impl Entry {
    pub fn key(&self) -> Key {
        Key { created: self.created, id: self.id }
    }
    pub fn new(
        id: u32,
        app_id: String,
        app_name: &str,
        title: &str,
        body: &str,
        created: i64,
    ) -> Self {
        Self {
            id,
            app_id,
            app_name: clean_text(app_name, MAX_APP_CHARS, false),
            title: clean_text(title, MAX_TITLE_CHARS, false),
            body: clean_text(body, MAX_BODY_CHARS, true),
            created,
            unread: true,
        }
    }
}

pub fn clean_text(value: &str, limit: usize, multiline: bool) -> String {
    let mut text = String::new();
    let mut separator = None;
    let mut remaining = limit;
    for ch in value.chars() {
        if ch.is_whitespace() {
            if !text.is_empty() {
                separator = Some(if multiline && (ch == '\n' || separator == Some('\n')) {
                    '\n'
                } else {
                    ' '
                });
            }
        } else if !ch.is_control() {
            if let Some(space) = separator.take() {
                if remaining < 2 {
                    break;
                }
                text.push(space);
                remaining -= 1;
            }
            if remaining == 0 {
                break;
            }
            text.push(ch);
            remaining -= 1;
        }
    }
    text
}

#[derive(Clone, PartialEq, Eq)]
pub struct Options {
    pub blocked_apps: Vec<String>,
    pub max_entries: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self { blocked_apps: Vec::new(), max_entries: MAX_ENTRIES }
    }
}

impl Options {
    pub fn allows(&self, app_id: &str) -> bool {
        !self.blocked_apps.iter().any(|blocked| blocked.eq_ignore_ascii_case(app_id))
    }

    pub fn limit(&self) -> usize {
        self.max_entries.clamp(1, MAX_ENTRIES)
    }
}

#[derive(Default)]
pub struct Feed {
    entries: Vec<Entry>,
}

impl Feed {
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn apply_options(&mut self, options: &Options) {
        self.entries.retain(|entry| options.allows(&entry.app_id));
        self.entries.truncate(options.limit());
    }

    /// The Windows snapshot is authoritative for removals. A repeated ID updates its
    /// content while preserving its read state. Returns the newest newly visible ID.
    pub fn replace(&mut self, snapshot: Vec<Entry>, options: &Options) -> Option<u32> {
        let mut by_id = HashMap::with_capacity(snapshot.len());
        for entry in snapshot {
            by_id.insert(entry.id, entry);
        }
        let previous: HashMap<_, _> = self.entries.iter().map(|entry| ((entry.id, entry.created), entry.unread)).collect();
        let mut entries: Vec<_> = by_id.into_values().filter(|entry| options.allows(&entry.app_id)).collect();
        entries.sort_unstable_by_key(|entry| Reverse((entry.created, entry.id)));
        entries.truncate(options.limit());
        for entry in &mut entries {
            entry.unread = previous.get(&(entry.id, entry.created)).copied().unwrap_or(true);
        }
        let newest = entries.iter().find(|entry| !previous.contains_key(&(entry.id, entry.created))).map(|entry| entry.id);
        self.entries = entries;
        newest
    }

    pub fn mark_read(&mut self, id: u32) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) else { return false };
        entry.unread = false;
        true
    }

}

pub fn relative_time(created: i64, now: i64) -> String {
    match now.saturating_sub(created).max(0) {
        0..=59 => "now".into(),
        elapsed @ 60..=3599 => format!("{}m", elapsed / 60),
        elapsed @ 3600..=86399 => format!("{}h", elapsed / 3600),
        86400..=172799 => "Yesterday".into(),
        elapsed @ 172800..=604799 => format!("{}d", elapsed / 86400),
        elapsed => format!("{}w", elapsed / 604800),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(id: u32, app_id: &str, title: &str) -> Entry {
        Entry::new(id, app_id.into(), "Sender", title, "Body", i64::from(id))
    }

    #[test]
    fn deduplicates_updates_and_preserves_read_state() {
        let mut feed = Feed::default();
        let options = Options::default();
        assert_eq!(feed.replace(vec![fixture(3, "A", "First")], &options), Some(3));
        assert!(feed.entries()[0].unread);
        assert!(feed.mark_read(3));
        assert_eq!(feed.replace(vec![fixture(3, "A", "First"), fixture(3, "A", "New")], &options), None);
        assert_eq!(feed.entries().len(), 1);
        assert_eq!(feed.entries()[0].title, "New");
        assert!(!feed.entries()[0].unread);
        assert!(!feed.mark_read(4));
    }

    #[test]
    fn sorts_limits_filters_and_drops_removed_ids() {
        let mut feed = Feed::default();
        let options = Options { blocked_apps: vec!["Hide!App".into()], ..Options::default() };
        let mut snapshot: Vec<_> = (1..=53).map(|id| fixture(id, "A", "Title")).collect();
        snapshot.push(fixture(54, "HIDE!APP", "Blocked"));
        assert_eq!(feed.replace(snapshot, &options), Some(53));
        assert_eq!(feed.entries().len(), 50);
        assert_eq!(feed.entries().first().unwrap().id, 53);
        assert_eq!(feed.entries().last().unwrap().id, 4);
        feed.replace(vec![fixture(50, "A", "Title")], &options);
        assert_eq!(feed.entries().iter().map(|e| e.id).collect::<Vec<_>>(), vec![50]);
    }

    #[test]
    fn clean_text_handles_empty_lines_and_scalars() {
        assert_eq!(clean_text(" \r\n\t", 12, false), "");
        assert_eq!(clean_text("Tiếng Việt\r\n🪷 xyz", 12, false), "Tiếng Việt 🪷");
        assert_eq!(clean_text("Dòng 1\r\nDòng 2", 80, true), "Dòng 1\nDòng 2");
        let entry = Entry::new(1, "A".into(), "Sender", &"a".repeat(300), &"😃".repeat(5000), 0);
        assert_eq!(entry.title.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(entry.body.chars().count(), MAX_BODY_CHARS);
    }

    #[test]
    fn formats_relative_time_using_the_supplied_clock() {
        let now = 2_000_000;
        for (age, expected) in [(0, "now"), (59, "now"), (300, "5m"), (7200, "2h"), (86400, "Yesterday"), (604800, "1w")] {
            assert_eq!(relative_time(now - age, now), expected);
        }
        assert_eq!(relative_time(now + 5, now), "now");
    }
}
