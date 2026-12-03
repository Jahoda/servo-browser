/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Browsing history and the address bar suggestions made from it.
//!
//! The history is a JSON file in `~/Library/Application Support/ServoBrowser`.
//! Suggestions rank the visited pages that match what was typed by how well they match
//! and how often and how recently they were visited ("frecency").

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use url::Url;

/// Older entries are dropped beyond this many pages.
const MAX_ENTRIES: usize = 5000;
const DAY: f64 = 24.0 * 60.0 * 60.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub url: String,
    pub title: String,
    pub visits: u32,
    /// Seconds since the Unix epoch.
    pub last_visit: u64,
}

/// One address bar suggestion.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Suggestion {
    pub url: String,
    pub title: String,
    /// The URL as shown: without scheme, `www.` and a lone trailing slash.
    pub display_url: String,
}

#[derive(Debug, Default)]
pub struct History {
    entries: Vec<Entry>,
    path: Option<PathBuf>,
}

impl History {
    /// The default history file of the browser.
    pub fn default_path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/Application Support/ServoBrowser/history.json"))
    }

    /// Loads the history from `path`; a missing or unreadable file gives an empty
    /// history that is saved to `path`.
    pub fn load(path: PathBuf) -> Self {
        let entries = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                eprintln!("Ignoring unreadable history {}: {error}", path.display());
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        Self { entries, path: Some(path) }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Records a visit of `url`. Returns `false` for pages that are not kept (new tab
    /// page, `about:`, `data:` URLs).
    pub fn record_visit(&mut self, url: &Url, now: u64) -> bool {
        let Some(key) = key(url) else { return false };
        match self.entries.iter_mut().find(|entry| entry.url == key) {
            Some(entry) => {
                // Reloads and history.replaceState() report the same URL again.
                if now.saturating_sub(entry.last_visit) >= 2 {
                    entry.visits += 1;
                }
                entry.last_visit = now;
            },
            None => {
                self.entries.push(Entry { url: key, title: String::new(), visits: 1, last_visit: now });
                if self.entries.len() > MAX_ENTRIES {
                    let oldest = (0..self.entries.len())
                        .min_by_key(|&index| self.entries[index].last_visit)
                        .expect("not empty");
                    self.entries.swap_remove(oldest);
                }
            },
        }
        true
    }

    /// Stores the title of a visited page. Returns whether anything changed.
    pub fn set_title(&mut self, url: &Url, title: &str) -> bool {
        let (Some(key), title) = (key(url), title.trim()) else { return false };
        match self.entries.iter_mut().find(|entry| entry.url == key) {
            Some(entry) if entry.title != title && !title.is_empty() => {
                entry.title = title.to_owned();
                true
            },
            _ => false,
        }
    }

    /// Writes the history to its file (atomically, through a temporary file).
    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, serde_json::to_vec(&self.entries)?)?;
        std::fs::rename(&temporary, path)
    }

    /// The best `limit` visited pages for the typed `query`.
    pub fn suggest(&self, query: &str, now: u64, limit: usize) -> Vec<Suggestion> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return Vec::new();
        }
        let words: Vec<&str> = query.split_whitespace().collect();
        let mut scored: Vec<(f64, &Entry)> = self
            .entries
            .iter()
            .filter_map(|entry| Some((match_score(entry, &query, &words)? * frecency(entry, now), entry)))
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, entry)| Suggestion {
                url: entry.url.clone(),
                title: entry.title.clone(),
                display_url: display_url(&entry.url),
            })
            .collect()
    }

    /// Text to complete `typed` to in the address field, if a visited page starts with
    /// it: a host while no `/` was typed (like Safari), the whole page URL after that.
    /// The result starts with `typed` exactly, so only the rest gets selected.
    pub fn inline_completion(&self, typed: &str, now: u64) -> Option<String> {
        if typed.is_empty() || typed.contains(char::is_whitespace) {
            return None;
        }
        let lower = typed.to_lowercase();
        let best = self
            .entries
            .iter()
            .filter_map(|entry| {
                let candidate = if lower.contains('/') { display_url(&entry.url) } else { host_of(&entry.url)? };
                candidate.to_lowercase().starts_with(&lower).then(|| (frecency(entry, now), candidate))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))?;
        let rest = best.1.get(typed.len()..)?;
        (!rest.is_empty()).then(|| format!("{typed}{rest}"))
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|time| time.as_secs()).unwrap_or(0)
}

/// The history key of a page: its URL without the fragment, for web and file pages.
fn key(url: &Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https" | "file") {
        return None;
    }
    let mut url = url.clone();
    url.set_fragment(None);
    Some(url.into())
}

/// `https://www.example.com/` → `example.com`, `https://example.com/a?b` → `example.com/a?b`.
pub fn display_url(url: &str) -> String {
    let bare = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let bare = bare.strip_prefix("www.").unwrap_or(bare);
    bare.strip_suffix('/').filter(|host| !host.contains('/')).unwrap_or(bare).to_owned()
}

/// Host (with port) of a web page without `www.`.
fn host_of(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

/// How well an entry matches; `None` when some typed word is not in its URL or title.
fn match_score(entry: &Entry, query: &str, words: &[&str]) -> Option<f64> {
    let url = display_url(&entry.url).to_lowercase();
    let title = entry.title.to_lowercase();
    if !words.iter().all(|word| url.contains(word) || title.contains(word)) {
        return None;
    }
    let starts_word =
        |text: &str, word: &str| text.split(|c: char| !c.is_alphanumeric()).any(|part| part.starts_with(word));
    Some(if url.starts_with(query) {
        8.0
    } else if words.iter().all(|word| starts_word(&url, word) || starts_word(&title, word)) {
        3.0
    } else {
        1.0
    })
}

/// More visits and more recent visits rank higher.
fn frecency(entry: &Entry, now: u64) -> f64 {
    let days = now.saturating_sub(entry.last_visit) as f64 / DAY;
    (1.0 + (entry.visits as f64).ln()) / (1.0 + days / 7.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn history(pages: &[(&str, &str, u32, u64)]) -> History {
        History {
            entries: pages
                .iter()
                .map(|&(url, title, visits, days_ago)| Entry {
                    url: url.to_owned(),
                    title: title.to_owned(),
                    visits,
                    last_visit: NOW - days_ago * DAY as u64,
                })
                .collect(),
            path: None,
        }
    }

    fn urls(suggestions: Vec<Suggestion>) -> Vec<String> {
        suggestions.into_iter().map(|suggestion| suggestion.url).collect()
    }

    #[test]
    fn records_visits_and_titles() {
        let mut history = History::default();
        let url = Url::parse("https://jecas.cz/clanek#kotva").unwrap();
        assert!(history.record_visit(&url, NOW));
        assert!(history.record_visit(&url, NOW + 1), "reload within a second");
        assert!(history.record_visit(&url, NOW + 60));
        assert!(history.set_title(&url, " Je čas "));
        assert_eq!(history.entries, vec![Entry {
            url: "https://jecas.cz/clanek".into(),
            title: "Je čas".into(),
            visits: 2,
            last_visit: NOW + 60,
        }]);
    }

    #[test]
    fn skips_internal_pages() {
        let mut history = History::default();
        assert!(!history.record_visit(&crate::address::new_tab_url(), NOW));
        assert!(!history.record_visit(&Url::parse("about:blank").unwrap(), NOW));
        assert_eq!(history.len(), 0);
    }

    #[test]
    fn suggests_by_url_and_title() {
        let history = history(&[
            ("https://jecas.cz/", "Je čas.cz – moderní tvorba", 3, 1),
            ("https://servo.org/", "Servo, the embeddable web engine", 1, 1),
            ("https://example.com/servis", "Autoservis", 1, 1),
        ]);
        assert_eq!(urls(history.suggest("jec", NOW, 5)), ["https://jecas.cz/"]);
        assert_eq!(urls(history.suggest("tvorba", NOW, 5)), ["https://jecas.cz/"]);
        // URL prefix ranks first, then word starts, then substrings.
        assert_eq!(urls(history.suggest("serv", NOW, 5)), ["https://servo.org/", "https://example.com/servis"]);
        assert_eq!(urls(history.suggest("web servo", NOW, 5)), ["https://servo.org/"]);
        assert!(history.suggest("", NOW, 5).is_empty());
        assert!(history.suggest("nic", NOW, 5).is_empty());
    }

    #[test]
    fn frequent_and_recent_pages_rank_higher() {
        let history = history(&[
            ("https://github.com/old", "", 1, 300),
            ("https://github.com/often", "", 40, 2),
            ("https://github.com/new", "", 1, 0),
        ]);
        assert_eq!(urls(history.suggest("github", NOW, 2)), [
            "https://github.com/often",
            "https://github.com/new"
        ]);
    }

    #[test]
    fn completes_hosts_then_whole_urls() {
        let history = history(&[
            ("https://www.jecas.cz/clanek", "", 5, 1),
            ("http://localhost:8080/admin", "", 1, 1),
        ]);
        assert_eq!(history.inline_completion("jec", NOW).as_deref(), Some("jecas.cz"));
        assert_eq!(history.inline_completion("JEC", NOW).as_deref(), Some("JECas.cz"));
        assert_eq!(history.inline_completion("jecas.cz/c", NOW).as_deref(), Some("jecas.cz/clanek"));
        assert_eq!(history.inline_completion("local", NOW).as_deref(), Some("localhost:8080"));
        assert_eq!(history.inline_completion("jecas.cz", NOW), None, "nothing left to add");
        assert_eq!(history.inline_completion("cas", NOW), None, "only prefixes");
        assert_eq!(history.inline_completion("je cas", NOW), None);
    }

    #[test]
    fn display_urls() {
        assert_eq!(display_url("https://www.example.com/"), "example.com");
        assert_eq!(display_url("https://example.com/a/?b=1"), "example.com/a/?b=1");
        assert_eq!(display_url("file:///tmp/a.html"), "file:///tmp/a.html");
    }

    #[test]
    fn saves_and_loads() {
        let dir = std::env::temp_dir().join(format!("browser-history-test-{}", std::process::id()));
        let path = dir.join("history.json");
        let mut history = History::load(path.clone());
        history.record_visit(&Url::parse("https://servo.org/").unwrap(), NOW);
        history.save().unwrap();
        assert_eq!(History::load(path).entries, history.entries);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
