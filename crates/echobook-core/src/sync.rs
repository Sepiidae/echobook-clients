//! Incremental sync: what changed on the server (progress, bookmarks and highlights) since the
//! last time, from [`LibrarySource::changes_since`](crate::source::LibrarySource::changes_since).
//!
//! The server's cursor lags its clock on purpose (EchoBook's by 10 seconds), so a change made
//! just before a sync is not missed by a transaction that commits late. The price is that some
//! changes come back again next time. [`SyncStore::apply`] remembers the last update time seen
//! for each book's progress and each annotation, and passes on only what is new.
//!
//! The cursor and those times are kept per account in `sync-state.json` in the data folder, so
//! a restart carries on where it stopped instead of fetching everything again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::source::{Annotation, Changes, MediaProgress};

/// One account's place in the server's change feed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct SyncState {
    #[serde(default)]
    cursor: Option<String>,
    /// Item id → the newest progress update seen, in ms since the epoch.
    #[serde(default)]
    progress: HashMap<String, i64>,
    /// Annotation id → its newest update seen.
    #[serde(default)]
    annotations: HashMap<String, i64>,
}

/// What [`SyncStore::apply`] found new.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Applied {
    pub progress: Vec<MediaProgress>,
    pub annotations: Vec<Annotation>,
    /// Books taken off Continue elsewhere: item id, and when (ms since the epoch).
    pub hidden: Vec<(String, i64)>,
}

impl Applied {
    pub fn is_empty(&self) -> bool {
        self.progress.is_empty() && self.annotations.is_empty() && self.hidden.is_empty()
    }

    /// Whether anything about `item_id` changed.
    pub fn touches(&self, item_id: &str) -> bool {
        self.progress.iter().any(|p| p.item_id == item_id)
            || self.annotations.iter().any(|a| a.item_id == item_id)
    }
}

#[derive(Debug, Default)]
pub struct SyncStore {
    path: Option<PathBuf>,
    accounts: HashMap<String, SyncState>,
}

impl SyncStore {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("sync-state.json");
        let accounts = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path: Some(path),
            accounts,
        }
    }

    pub fn in_memory() -> Self {
        Self::default()
    }

    /// The cursor to send for `account`; `None` the first time (everything).
    pub fn cursor(&self, account: &str) -> Option<String> {
        self.accounts.get(account).and_then(|s| s.cursor.clone())
    }

    /// Take in a batch of changes: keep its cursor, and return only the changes not seen before.
    pub fn apply(&mut self, account: &str, changes: Changes) -> Result<Applied> {
        let state = self.accounts.entry(account.to_string()).or_default();
        let mut applied = Applied::default();
        for p in changes.progress {
            let known = state.progress.get(&p.item_id).copied();
            if known.is_some_and(|k| k >= p.last_update_ms) {
                continue;
            }
            state.progress.insert(p.item_id.clone(), p.last_update_ms);
            // A batch can hold the same book twice; only the newest counts.
            applied.progress.retain(|q| q.item_id != p.item_id);
            applied.progress.push(p);
        }
        for a in changes.annotations {
            let known = state.annotations.get(&a.id).copied();
            if known.is_some_and(|k| k >= a.updated_ms) {
                continue;
            }
            state.annotations.insert(a.id.clone(), a.updated_ms);
            applied.annotations.retain(|b| b.id != a.id);
            applied.annotations.push(a);
        }
        applied.hidden = changes.hidden;
        if changes.cursor.is_some() {
            state.cursor = changes.cursor;
        }
        self.save()?;
        Ok(applied)
    }

    /// Forget an account (signed out): next time starts from the beginning.
    pub fn forget(&mut self, account: &str) -> Result<()> {
        if self.accounts.remove(account).is_some() {
            self.save()?;
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let storage = |e: std::io::Error| Error::Storage(e.to_string());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(storage)?;
        }
        let json = serde_json::to_vec(&self.accounts).map_err(|e| Error::Storage(e.to_string()))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(storage)?;
        std::fs::rename(&tmp, path).map_err(storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(item: &str, ms: i64) -> MediaProgress {
        MediaProgress {
            item_id: item.into(),
            last_update_ms: ms,
            ..Default::default()
        }
    }

    fn note(id: &str, ms: i64) -> Annotation {
        Annotation {
            id: id.into(),
            item_id: "b".into(),
            highlight: true,
            place: None,
            text: None,
            note: None,
            created_ms: 1,
            updated_ms: ms,
            deleted: false,
        }
    }

    #[test]
    fn repeated_changes_are_passed_on_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SyncStore::load(dir.path());
        assert_eq!(store.cursor("acc"), None);
        let first = store
            .apply(
                "acc",
                Changes {
                    progress: vec![progress("a", 10), progress("b", 20), progress("a", 15)],
                    annotations: vec![note("n1", 5)],
                    hidden: Vec::new(),
                    cursor: Some("c1".into()),
                },
            )
            .unwrap();
        assert_eq!(first.progress.len(), 2);
        assert_eq!(first.progress[1].last_update_ms, 15);
        assert!(first.touches("b"));

        // The lagging cursor sends "b" and "n1" again, plus something new.
        let mut store = SyncStore::load(dir.path());
        assert_eq!(store.cursor("acc").as_deref(), Some("c1"));
        let again = store
            .apply(
                "acc",
                Changes {
                    progress: vec![progress("b", 20), progress("c", 30)],
                    annotations: vec![note("n1", 5), note("n1", 6)],
                    hidden: Vec::new(),
                    cursor: Some("c2".into()),
                },
            )
            .unwrap();
        assert_eq!(again.progress, vec![progress("c", 30)]);
        assert_eq!(again.annotations, vec![note("n1", 6)]);
        assert_eq!(store.cursor("acc").as_deref(), Some("c2"));
        // Other accounts are separate.
        assert_eq!(store.cursor("other"), None);
        store.forget("acc").unwrap();
        assert_eq!(SyncStore::load(dir.path()).cursor("acc"), None);
    }
}
