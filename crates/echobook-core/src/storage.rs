//! How much room the offline cache takes, and keeping it inside the user's budget.
//!
//! The cache holds one folder per book (`<cache>/<account>/<item>/`, see
//! [`crate::download::cache_path`]). `index.json` in the cache remembers when each book was last
//! used and whether the user asked to keep it (a "Download" is pinned; a book that was only
//! streamed is not). Over budget, the least recently used unpinned books go first; a book that
//! is playing or downloading now ([`crate::stream::in_use`]), or that the caller protects, is
//! never removed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    used_ms: i64,
    pinned: bool,
}

/// One book's folder in the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookUsage {
    pub dir: PathBuf,
    pub bytes: u64,
    pub used_ms: i64,
    pub pinned: bool,
}

/// The cache's index of books: last use and pins.
#[derive(Debug)]
pub struct CacheIndex {
    root: PathBuf,
    books: BTreeMap<String, Entry>,
}

/// The default budget: 4 GB.
pub const DEFAULT_BUDGET_MB: u64 = 4 * 1024;

impl CacheIndex {
    pub fn load(root: &Path) -> Self {
        let books = std::fs::read(root.join("index.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            root: root.to_path_buf(),
            books,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn key(&self, dir: &Path) -> Option<String> {
        let rel = dir.strip_prefix(&self.root).ok()?;
        let parts: Vec<_> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        (parts.len() == 2).then(|| parts.join("/"))
    }

    fn save(&self) {
        let _ = std::fs::create_dir_all(&self.root);
        let tmp = self.root.join("index.json.tmp");
        if std::fs::write(&tmp, serde_json::to_vec(&self.books).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(tmp, self.root.join("index.json"));
        }
    }

    /// The book holding `file` was used now.
    pub fn touch(&mut self, file: &Path, now_ms: i64) {
        let Some(key) = file.parent().and_then(|d| self.key(d)) else {
            return;
        };
        self.books.entry(key).or_default().used_ms = now_ms;
        self.save();
    }

    /// Keep (or stop keeping) the book holding `file` whatever the budget.
    pub fn pin(&mut self, file: &Path, pinned: bool, now_ms: i64) {
        let Some(key) = file.parent().and_then(|d| self.key(d)) else {
            return;
        };
        let e = self.books.entry(key).or_default();
        e.pinned = pinned;
        e.used_ms = e.used_ms.max(now_ms);
        self.save();
    }

    pub fn is_pinned(&self, file: &Path) -> bool {
        file.parent()
            .and_then(|d| self.key(d))
            .and_then(|k| self.books.get(&k))
            .is_some_and(|e| e.pinned)
    }

    /// Every book folder in the cache with its size. Books the index doesn't know (saved before
    /// it existed) count as pinned, so nothing the user downloaded is removed by surprise.
    pub fn usage(&self) -> Vec<BookUsage> {
        let mut out = Vec::new();
        let Ok(accounts) = std::fs::read_dir(&self.root) else {
            return out;
        };
        for acc in accounts.flatten().filter(|e| e.path().is_dir()) {
            let Ok(books) = std::fs::read_dir(acc.path()) else {
                continue;
            };
            for book in books.flatten().filter(|e| e.path().is_dir()) {
                let dir = book.path();
                let entry = self.key(&dir).and_then(|k| self.books.get(&k).copied());
                out.push(BookUsage {
                    bytes: dir_bytes(&dir),
                    used_ms: entry.map(|e| e.used_ms).unwrap_or(0),
                    pinned: entry.is_none_or(|e| e.pinned),
                    dir,
                });
            }
        }
        out
    }

    /// Remove least recently used books until the cache fits `budget` bytes. Pinned books, books
    /// in use and those under `protect` stay. Returns the folders removed.
    pub fn evict(&mut self, budget: u64, protect: &[PathBuf]) -> Vec<PathBuf> {
        let mut books = self.usage();
        let mut total: u64 = books.iter().map(|b| b.bytes).sum();
        books.sort_by_key(|b| b.used_ms);
        let mut removed = Vec::new();
        for b in books {
            if total <= budget {
                break;
            }
            if b.pinned
                || crate::stream::in_use(&b.dir)
                || protect
                    .iter()
                    .any(|p| p.starts_with(&b.dir) || b.dir.starts_with(p))
            {
                continue;
            }
            if std::fs::remove_dir_all(&b.dir).is_ok() {
                total = total.saturating_sub(b.bytes);
                if let Some(k) = self.key(&b.dir) {
                    self.books.remove(&k);
                }
                removed.push(b.dir);
            }
        }
        if !removed.is_empty() {
            self.save();
        }
        removed
    }

    /// Remove every book that isn't pinned or in use (Settings → "Clear streamed books").
    pub fn clear_unpinned(&mut self, protect: &[PathBuf]) -> Vec<PathBuf> {
        self.evict(0, protect)
    }
}

/// Bytes a book folder takes: complete files, plus what's downloaded of partial ones.
fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0;
    for e in entries.flatten() {
        let p = e.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if let Some(stem) = name.strip_suffix(".part") {
            total += crate::stream::partial_bytes(&p.with_file_name(stem));
        } else if name.ends_with(".ranges") || name.ends_with(".tmp") {
            continue;
        } else if let Ok(m) = e.metadata() {
            total += if m.is_dir() { dir_bytes(&p) } else { m.len() };
        }
    }
    total
}

/// "1.2 GB", "340 MB".
pub fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = bytes as f64 / MB;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{mb:.1} MB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(root: &Path, id: &str, bytes: usize) -> PathBuf {
        let f = root.join("acc").join(id).join("001.mp3");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, vec![0u8; bytes]).unwrap();
        f
    }

    #[test]
    fn least_recently_used_goes_first_and_pins_stay() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut ix = CacheIndex::load(root);
        let old = book(root, "old", 1000);
        let pinned = book(root, "pinned", 1000);
        let playing = book(root, "playing", 1000);
        let recent = book(root, "recent", 1000);
        let legacy = book(root, "legacy", 1000);
        ix.touch(&old, 1);
        ix.pin(&pinned, true, 0);
        ix.touch(&playing, 2);
        ix.touch(&recent, 3);
        assert!(ix.is_pinned(&pinned));
        assert_eq!(ix.usage().iter().map(|b| b.bytes).sum::<u64>(), 5000);

        let removed = ix.evict(4000, &[playing.parent().unwrap().to_path_buf()]);
        assert_eq!(removed, vec![old.parent().unwrap().to_path_buf()]);
        let removed = ix.evict(0, std::slice::from_ref(&playing));
        assert_eq!(removed, vec![recent.parent().unwrap().to_path_buf()]);
        assert!(pinned.exists() && playing.exists() && legacy.exists());

        // The index survives a restart.
        let ix = CacheIndex::load(root);
        assert!(ix.is_pinned(&pinned));
    }

    #[test]
    fn a_book_being_streamed_is_never_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut ix = CacheIndex::load(root);
        let f = book(root, "live", 100);
        ix.touch(&f, 1);
        let _live = crate::stream::TrackCache::open(&f);
        assert!(ix.evict(0, &[]).is_empty());
        drop(_live);
        assert_eq!(ix.evict(0, &[]).len(), 1);
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(300 * 1024 * 1024), "300 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }
}
