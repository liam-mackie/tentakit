//! Tab persistence: scratch buffers survive a restart.
//!
//! Each tab's text lives in its own `tabs/<id>.txt`; a small `tabs.toml` index
//! records the order, titles, syntax, and which tab was active. Writes are
//! atomic (temp + rename), clean tabs aren't rewritten, and anything unreadable
//! resolves to "start fresh" rather than an error — the store never blocks boot.
//!
//! The index is TOML rather than JSON only because `toml` is the serializer in
//! this crate's dependency budget; the schema is otherwise as specified.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{self, atomic_write};

/// Bumped if the on-disk layout ever changes shape.
const INDEX_VERSION: u32 = 1;
const INDEX_FILE: &str = "tabs.toml";
const TABS_SUBDIR: &str = "tabs";

/// A tab as it should be handed back to the app after a restart.
pub struct RestoredTab {
    pub id: u64,
    pub title: String,
    pub syntax: String,
    pub content: String,
    pub saved_path: Option<String>,
}

/// The full restored session: the tabs in order and which one was active.
pub struct Restored {
    pub tabs: Vec<RestoredTab>,
    pub active: usize,
}

/// One tab's metadata, borrowed from live app state to write the index.
pub struct IndexEntry<'a> {
    pub id: u64,
    pub title: &'a str,
    pub syntax: &'a str,
    pub saved_path: Option<&'a str>,
}

#[derive(Serialize, Deserialize)]
struct Index {
    version: u32,
    active: usize,
    tabs: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    id: u64,
    title: String,
    syntax: String,
    order: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_path: Option<String>,
}

/// The tab store, rooted at the data dir. When disabled every operation is a
/// no-op and `restore` yields nothing, so hermetic runs touch no user state.
pub struct TabStore {
    root: PathBuf,
    tabs_dir: PathBuf,
    enabled: bool,
}

impl TabStore {
    /// Opens the store. `enabled` is decided by the caller (persistence is off
    /// for screenshot captures unless explicitly forced). A store that can't
    /// resolve a data dir disables itself with a warning.
    pub fn open(enabled: bool) -> TabStore {
        match config::data_dir() {
            Some(root) if enabled => {
                let tabs_dir = root.join(TABS_SUBDIR);
                TabStore { root, tabs_dir, enabled: true }
            }
            root => TabStore {
                enabled: false,
                tabs_dir: root.clone().unwrap_or_default().join(TABS_SUBDIR),
                root: root.unwrap_or_default(),
            },
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The data root, for showing users where their state lives.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Reads the last session. Missing or corrupt state yields `None`, which the
    /// caller turns into a single fresh scratch tab. Tabs whose text file is
    /// gone come back empty; `.txt` files not named in the index are ignored.
    pub fn restore(&self) -> Option<Restored> {
        if !self.enabled {
            return None;
        }
        let path = self.root.join(INDEX_FILE);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return None,
            Err(e) => {
                eprintln!("tentakit: could not read tab index ({e}); starting fresh");
                return None;
            }
        };
        let index: Index = match toml::from_str(&text) {
            Ok(index) => index,
            Err(e) => {
                eprintln!("tentakit: tab index is invalid ({e}); starting fresh");
                return None;
            }
        };

        let mut ordered = index.tabs;
        ordered.sort_by_key(|e| e.order);
        let tabs: Vec<RestoredTab> = ordered
            .into_iter()
            .map(|e| RestoredTab {
                content: self.read_tab(e.id),
                id: e.id,
                title: e.title,
                syntax: e.syntax,
                saved_path: e.saved_path,
            })
            .collect();

        if tabs.is_empty() {
            return None;
        }
        let active = index.active.min(tabs.len() - 1);
        Some(Restored { tabs, active })
    }

    /// Rewrites the index. `order` is taken from the slice position, so the
    /// caller just passes tabs in display order.
    pub fn write_index(&self, active: usize, entries: &[IndexEntry]) {
        if !self.enabled {
            return;
        }
        if let Err(e) = fs::create_dir_all(&self.root) {
            eprintln!("tentakit: could not create data dir ({e})");
            return;
        }
        let index = Index {
            version: INDEX_VERSION,
            active,
            tabs: entries
                .iter()
                .enumerate()
                .map(|(order, e)| Entry {
                    id: e.id,
                    title: e.title.to_string(),
                    syntax: e.syntax.to_string(),
                    order,
                    saved_path: e.saved_path.map(str::to_string),
                })
                .collect(),
        };
        match toml::to_string_pretty(&index) {
            Ok(text) => {
                if let Err(e) = atomic_write(&self.root.join(INDEX_FILE), text.as_bytes()) {
                    eprintln!("tentakit: could not write tab index ({e})");
                }
            }
            Err(e) => eprintln!("tentakit: could not encode tab index ({e})"),
        }
    }

    /// Writes one tab's text. Callers only invoke this for dirty tabs.
    pub fn write_tab(&self, id: u64, content: &str) {
        if !self.enabled {
            return;
        }
        if let Err(e) = fs::create_dir_all(&self.tabs_dir) {
            eprintln!("tentakit: could not create tabs dir ({e})");
            return;
        }
        if let Err(e) = atomic_write(&self.tab_path(id), content.as_bytes()) {
            eprintln!("tentakit: could not write tab {id} ({e})");
        }
    }

    /// Deletes a closed tab's text file.
    pub fn remove_tab(&self, id: u64) {
        if !self.enabled {
            return;
        }
        match fs::remove_file(self.tab_path(id)) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => eprintln!("tentakit: could not remove tab {id} ({e})"),
        }
    }

    fn tab_path(&self, id: u64) -> PathBuf {
        self.tabs_dir.join(format!("{id}.txt"))
    }

    fn read_tab(&self, id: u64) -> String {
        fs::read_to_string(self.tab_path(id)).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Serialises env-var mutation (process-global) and points the data dir at a
    /// scratch path for the closure.
    fn with_data_dir<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
        static LOCK: Mutex<()> = Mutex::new(());
        let _guard = LOCK.lock().unwrap();
        // SAFETY: guarded by LOCK so no other test mutates the environment concurrently.
        unsafe { std::env::set_var("TENTAKIT_DATA_DIR", dir) };
        let out = f();
        unsafe { std::env::remove_var("TENTAKIT_DATA_DIR") };
        out
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tentakit-persist-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn round_trips_tabs_content_order_and_active() {
        let dir = scratch("round-trip");
        with_data_dir(&dir, || {
            let store = TabStore::open(true);
            store.write_tab(10, "first buffer");
            store.write_tab(20, "second\nbuffer");
            store.write_index(
                1,
                &[
                    IndexEntry { id: 10, title: "Scratch 1", syntax: "plain", saved_path: None },
                    IndexEntry {
                        id: 20,
                        title: "Tokens",
                        syntax: "json",
                        saved_path: Some("/tmp/tokens.json"),
                    },
                ],
            );

            let restored = TabStore::open(true).restore().expect("session restores");
            assert_eq!(restored.active, 1);
            assert_eq!(restored.tabs.len(), 2);
            assert_eq!(restored.tabs[0].id, 10);
            assert_eq!(restored.tabs[0].title, "Scratch 1");
            assert_eq!(restored.tabs[0].syntax, "plain");
            assert_eq!(restored.tabs[0].content, "first buffer");
            assert_eq!(restored.tabs[0].saved_path, None);
            assert_eq!(restored.tabs[1].id, 20);
            assert_eq!(restored.tabs[1].syntax, "json");
            assert_eq!(restored.tabs[1].content, "second\nbuffer");
            assert_eq!(restored.tabs[1].saved_path.as_deref(), Some("/tmp/tokens.json"));
        });
    }

    #[test]
    fn atomic_write_leaves_no_temp_and_overwrites() {
        let dir = scratch("atomic");
        with_data_dir(&dir, || {
            let store = TabStore::open(true);
            store.write_tab(1, "v1");
            store.write_tab(1, "v2");
            let tabs_dir = dir.join(TABS_SUBDIR);
            assert_eq!(fs::read_to_string(tabs_dir.join("1.txt")).unwrap(), "v2");
            // No leftover temp files from the atomic swap.
            let leftovers: Vec<_> = fs::read_dir(&tabs_dir)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
                .collect();
            assert!(leftovers.is_empty(), "temp files lingered: {leftovers:?}");
        });
    }

    #[test]
    fn corrupt_index_falls_back_to_fresh() {
        let dir = scratch("corrupt");
        with_data_dir(&dir, || {
            fs::write(dir.join(INDEX_FILE), b"]]] not toml [[[").unwrap();
            assert!(TabStore::open(true).restore().is_none());
        });
    }

    #[test]
    fn missing_index_restores_nothing() {
        let dir = scratch("missing");
        with_data_dir(&dir, || {
            assert!(TabStore::open(true).restore().is_none());
        });
    }

    #[test]
    fn missing_tab_file_restores_as_empty() {
        let dir = scratch("missing-txt");
        with_data_dir(&dir, || {
            let store = TabStore::open(true);
            // Index references id 99 but its .txt was never written.
            store.write_index(0, &[IndexEntry { id: 99, title: "Ghost", syntax: "plain", saved_path: None }]);
            let restored = TabStore::open(true).restore().unwrap();
            assert_eq!(restored.tabs.len(), 1);
            assert_eq!(restored.tabs[0].content, "");
        });
    }

    #[test]
    fn disabled_store_is_inert() {
        let dir = scratch("disabled");
        with_data_dir(&dir, || {
            let store = TabStore::open(false);
            store.write_tab(1, "should not land");
            store.write_index(0, &[IndexEntry { id: 1, title: "x", syntax: "plain", saved_path: None }]);
            assert!(store.restore().is_none());
            assert!(!dir.join(INDEX_FILE).exists());
            assert!(!dir.join(TABS_SUBDIR).exists());
        });
    }
}
