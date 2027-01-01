//! Progress sync shared by every kind of server: a queue of changes not yet sent (so progress
//! made offline is never dropped), "latest update wins" conflict resolution, and conversion
//! between our positions and the locations other servers keep.
//!
//! Each change carries the time it was made on this device (`changed_ms`). Before a queued change
//! is sent, the server's copy is read; if the server's was updated later (on another device),
//! the server wins and the queued change is dropped.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::source::{LibrarySource, MediaProgress, ProgressUpdate};

/// A change waiting to be sent to one account's server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    /// The account's secure-store key, which names the server and the user.
    pub account: String,
    pub item_id: String,
    pub update: ProgressUpdate,
}

/// Progress not yet sent, saved in `pending-progress.json` in the data folder. One entry per
/// account and book: a newer change replaces an older one.
#[derive(Debug, Default)]
pub struct ProgressQueue {
    path: Option<PathBuf>,
    items: Vec<Pending>,
}

impl ProgressQueue {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("pending-progress.json");
        let items = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path: Some(path),
            items,
        }
    }

    pub fn in_memory() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Queue a change. Fields the new change leaves out keep their queued values.
    pub fn push(&mut self, account: &str, item_id: &str, update: ProgressUpdate) -> Result<()> {
        match self
            .items
            .iter_mut()
            .find(|p| p.account == account && p.item_id == item_id)
        {
            Some(p) if p.update.changed_ms <= update.changed_ms => {
                let old = std::mem::take(&mut p.update);
                p.update = ProgressUpdate {
                    current_secs: update.current_secs.or(old.current_secs),
                    duration_secs: update.duration_secs.or(old.duration_secs),
                    progress: update.progress.or(old.progress),
                    finished: update.finished.or(old.finished),
                    ebook_location: update.ebook_location.or(old.ebook_location),
                    ebook_progress: update.ebook_progress.or(old.ebook_progress),
                    changed_ms: update.changed_ms,
                };
            }
            Some(_) => {}
            None => self.items.push(Pending {
                account: account.to_string(),
                item_id: item_id.to_string(),
                update,
            }),
        }
        self.save()
    }

    /// The queued change for one book, if any.
    pub fn get(&self, account: &str, item_id: &str) -> Option<&ProgressUpdate> {
        self.items
            .iter()
            .find(|p| p.account == account && p.item_id == item_id)
            .map(|p| &p.update)
    }

    /// Everything waiting for `account`.
    pub fn pending(&self, account: &str) -> Vec<Pending> {
        self.items
            .iter()
            .filter(|p| p.account == account)
            .cloned()
            .collect()
    }

    /// Drop a change once it has been dealt with, unless a newer one was queued meanwhile.
    pub fn done(&mut self, account: &str, item_id: &str, changed_ms: i64) -> Result<()> {
        let before = self.items.len();
        self.items.retain(|p| {
            !(p.account == account && p.item_id == item_id && p.update.changed_ms <= changed_ms)
        });
        if self.items.len() != before {
            self.save()?;
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| Error::Storage(e.to_string()))?;
        }
        let json =
            serde_json::to_vec_pretty(&self.items).map_err(|e| Error::Storage(e.to_string()))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| Error::Storage(e.to_string()))?;
        std::fs::rename(&tmp, path).map_err(|e| Error::Storage(e.to_string()))
    }
}

/// What happened to a change sent with [`send`].
#[derive(Debug, Clone, PartialEq)]
pub enum Sent {
    Saved,
    /// The server had a later update from another device, so it was kept.
    ServerNewer(MediaProgress),
}

/// Send one change, unless the server's progress was updated after it was made.
pub fn send(source: &dyn LibrarySource, item_id: &str, update: &ProgressUpdate) -> Result<Sent> {
    if let Some(remote) = source.progress(item_id)?
        && remote.last_update_ms > update.changed_ms
    {
        return Ok(Sent::ServerNewer(remote));
    }
    source.update_progress(item_id, update)?;
    Ok(Sent::Saved)
}

/// One queued change and what happened when it was sent.
pub type Flushed = (Pending, Result<Sent>);

/// Send everything queued for `account`. Returns how each went; the caller drops the ones that
/// were dealt with ([`ProgressQueue::done`]) and keeps the rest for next time. Stops at the first
/// network error, since the rest would fail the same way.
pub fn flush(source: &dyn LibrarySource, pending: &[Pending]) -> Vec<Flushed> {
    let mut out = Vec::new();
    for p in pending {
        let result = send(source, &p.item_id, &p.update);
        let offline = matches!(
            result,
            Err(Error::Network(_) | Error::RateLimited { .. } | Error::SignInRequired)
        );
        out.push((p.clone(), result));
        if offline {
            break;
        }
    }
    out
}

/// Latest update wins: whether the server's progress is newer than ours (changed at
/// `local_ms`, or never if `None`).
pub fn remote_wins(local_ms: Option<i64>, remote: Option<&MediaProgress>) -> bool {
    match (local_ms, remote) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(local), Some(r)) => r.last_update_ms > local,
    }
}

/// Milliseconds since the Unix epoch, now.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// An EPUB CFI for the start of spine item `spine` (its `<body>`), the form epub.js-based readers
/// (Audiobookshelf's) keep as `ebookLocation`. Our own offsets within a chapter don't map onto
/// other readers' CFIs, so only the chapter is shared.
pub fn epub_cfi(spine: usize) -> String {
    format!("epubcfi(/6/{}!/4)", (spine + 1) * 2)
}

/// The spine item an EPUB CFI points into.
pub fn spine_from_cfi(cfi: &str) -> Option<usize> {
    let rest = cfi.trim().strip_prefix("epubcfi(/6/")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let step: usize = digits.parse().ok()?;
    (step >= 2 && step.is_multiple_of(2)).then(|| step / 2 - 1)
}

/// A page (counted from 0) as the 1-based page number comic and PDF readers keep.
pub fn page_location(page: usize) -> String {
    (page + 1).to_string()
}

pub fn page_from_location(location: &str) -> Option<usize> {
    location.trim().parse::<usize>().ok()?.checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(ms: i64, secs: Option<f64>, loc: Option<&str>) -> ProgressUpdate {
        ProgressUpdate {
            current_secs: secs,
            ebook_location: loc.map(str::to_string),
            changed_ms: ms,
            ..Default::default()
        }
    }

    #[test]
    fn queue_keeps_the_latest_and_merges_fields() {
        let dir = tempfile::tempdir().unwrap();
        let mut q = ProgressQueue::load(dir.path());
        q.push("acc", "b1", update(10, Some(5.0), None)).unwrap();
        q.push("acc", "b1", update(20, None, Some("epubcfi(/6/4!/4)")))
            .unwrap();
        q.push("acc", "b1", update(15, Some(99.0), None)).unwrap();
        q.push("other", "b1", update(30, Some(1.0), None)).unwrap();
        let again = ProgressQueue::load(dir.path());
        let got = again.get("acc", "b1").unwrap();
        assert_eq!(got.changed_ms, 20);
        assert_eq!(got.current_secs, Some(5.0));
        assert_eq!(got.ebook_location.as_deref(), Some("epubcfi(/6/4!/4)"));
        assert_eq!(again.pending("acc").len(), 1);

        let mut q = again;
        q.done("acc", "b1", 19).unwrap();
        assert_eq!(q.len(), 2, "a newer change stays queued");
        q.done("acc", "b1", 20).unwrap();
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn latest_update_wins() {
        let remote = MediaProgress {
            last_update_ms: 100,
            ..Default::default()
        };
        assert!(remote_wins(None, Some(&remote)));
        assert!(remote_wins(Some(99), Some(&remote)));
        assert!(!remote_wins(Some(100), Some(&remote)));
        assert!(!remote_wins(Some(1), None));
    }

    #[test]
    fn locations_round_trip() {
        assert_eq!(epub_cfi(0), "epubcfi(/6/2!/4)");
        assert_eq!(spine_from_cfi(&epub_cfi(7)), Some(7));
        assert_eq!(spine_from_cfi("epubcfi(/6/14!/4/2/1:0)"), Some(6));
        assert_eq!(spine_from_cfi("epubcfi(/6/3!/4)"), None);
        assert_eq!(spine_from_cfi("12"), None);
        assert_eq!(page_from_location(&page_location(4)), Some(4));
        assert_eq!(page_from_location("0"), None);
    }
}
