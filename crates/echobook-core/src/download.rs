//! The offline cache for books from a server, and fetching an audiobook's tracks in the
//! background so listening can start as soon as the first track needed is on disk.
//!
//! The player decodes files on the sound card's thread, where a network stall would be heard and
//! would block the screen, so server audio is **downloaded, then played**: tracks are fetched in
//! listening order (the one playing first), each resumable with HTTP Range requests, and the
//! player only opens tracks that are complete. Once every track is in, the book also works
//! offline.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::source::{LibrarySource, MediaFile};

/// Where a server book's file is cached: `<cache>/<account>/<item>/<name>.<ext>`. The account
/// part is a hash of the account's store key, so different servers and users never share files.
pub fn cache_path(
    cache_dir: &Path,
    account: &str,
    item_id: &str,
    name: &str,
    ext: &str,
) -> PathBuf {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in account.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let safe = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(80)
            .collect()
    };
    cache_dir
        .join(format!("{h:016x}"))
        .join(safe(item_id))
        .join(format!("{}.{}", safe(name), safe(ext)))
}

/// Downloads go in pieces of this size, each its own Range request, so a stalled connection
/// times out instead of hanging and a broken download resumes where it stopped.
pub const DOWNLOAD_CHUNK: u64 = 8 * 1024 * 1024;
/// How long one piece may take.
pub const CHUNK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Fetch a file to `dest` in [`DOWNLOAD_CHUNK`]-sized Range requests, resuming a `dest.part`
/// left by an earlier attempt. `fetch(from, to)` sends one request for bytes `from..=to` (with
/// whatever sign-in the server needs); a server that ignores Range and sends the whole file is
/// fine too. `size` is the file's size when known; `progress` is told bytes done and the total.
pub fn ranged_download(
    dest: &Path,
    size: Option<u64>,
    progress: &dyn Fn(u64, Option<u64>),
    fetch: &dyn Fn(u64, u64) -> crate::Result<reqwest::blocking::Response>,
) -> crate::Result<()> {
    use std::io::Write;

    use crate::Error;
    use reqwest::StatusCode;
    use reqwest::header::CONTENT_RANGE;

    let storage = |e: std::io::Error| Error::Storage(e.to_string());
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(storage)?;
    }
    let part = dest.with_file_name(format!(
        "{}.part",
        dest.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download")
    ));
    let mut have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let mut total = size;
    loop {
        if total.is_some_and(|t| have >= t) {
            break;
        }
        let end = have + DOWNLOAD_CHUNK - 1;
        let resp = match fetch(have, end) {
            // Asked for bytes past the end: the file is complete.
            Err(Error::Api { status: 416, .. }) if have > 0 => break,
            other => other?,
        };
        let ranged = resp.status() == StatusCode::PARTIAL_CONTENT;
        if ranged {
            total = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next())
                .and_then(|n| n.parse().ok())
                .or(total);
        } else {
            // The server ignored the Range: this is the whole file, from the start.
            have = 0;
            total = resp.content_length().or(total);
        }
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .append(ranged)
            .write(true)
            .truncate(!ranged)
            .open(&part)
            .map_err(storage)?;
        let bytes = resp
            .bytes()
            .map_err(|e| Error::Network(crate::api::http::error_chain(&e)))?;
        out.write_all(&bytes).map_err(storage)?;
        out.flush().map_err(storage)?;
        have += bytes.len() as u64;
        progress(have, total);
        if !ranged || bytes.is_empty() || total.is_none() {
            break;
        }
    }
    std::fs::rename(&part, dest).map_err(storage)
}

#[derive(Debug, Clone, PartialEq)]
pub enum TrackState {
    Waiting,
    Downloading { done: u64, total: Option<u64> },
    Done,
    Failed(String),
}

/// Downloads an audiobook's tracks on a background thread.
#[derive(Debug)]
pub struct TrackFetcher {
    paths: Vec<PathBuf>,
    states: Mutex<Vec<TrackState>>,
    changed: Condvar,
    cancelled: AtomicBool,
}

impl TrackFetcher {
    /// Start fetching `files` to `paths` (same order), beginning with track `first` and going on
    /// to the end, then the tracks before it. Files already complete are not fetched again.
    /// `wake` is called whenever something changes (the UI repaints).
    pub fn start(
        source: Arc<dyn LibrarySource>,
        files: Vec<MediaFile>,
        paths: Vec<PathBuf>,
        first: usize,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Self> {
        let states = paths
            .iter()
            .map(|p| {
                if p.exists() {
                    TrackState::Done
                } else {
                    TrackState::Waiting
                }
            })
            .collect();
        let fetcher = Arc::new(Self {
            paths,
            states: Mutex::new(states),
            changed: Condvar::new(),
            cancelled: AtomicBool::new(false),
        });
        let f = fetcher.clone();
        let wake = Arc::new(wake);
        std::thread::spawn(move || {
            let n = files.len();
            let first = first.min(n.saturating_sub(1));
            for i in (first..n).chain(0..first) {
                if f.cancelled.load(Ordering::Relaxed) {
                    break;
                }
                if f.state(i) == TrackState::Done {
                    continue;
                }
                f.set(
                    i,
                    TrackState::Downloading {
                        done: 0,
                        total: files[i].size,
                    },
                );
                wake();
                let w = wake.clone();
                let last = Mutex::new(Instant::now());
                let result = source.download(&files[i], &f.paths[i], &|done, total| {
                    f.set(i, TrackState::Downloading { done, total });
                    let mut l = last.lock().unwrap_or_else(|p| p.into_inner());
                    if l.elapsed() > Duration::from_millis(250) {
                        *l = Instant::now();
                        w();
                    }
                });
                f.set(
                    i,
                    match result {
                        Ok(()) => TrackState::Done,
                        Err(e) => TrackState::Failed(e.to_string()),
                    },
                );
                wake();
            }
        });
        fetcher
    }

    fn set(&self, i: usize, state: TrackState) {
        let mut s = self.states.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(slot) = s.get_mut(i) {
            *slot = state;
        }
        self.changed.notify_all();
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn state(&self, i: usize) -> TrackState {
        self.states
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(i)
            .cloned()
            .unwrap_or(TrackState::Failed("no such track".into()))
    }

    pub fn all_done(&self) -> bool {
        self.states
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .all(|s| *s == TrackState::Done)
    }

    /// Wait until track `i` is on disk. Errors with the download's problem, or after `timeout`.
    pub fn wait(&self, i: usize, timeout: Duration) -> Result<&Path, String> {
        let deadline = Instant::now() + timeout;
        let mut s = self.states.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            match s.get(i) {
                None => return Err(format!("there's no track {}", i + 1)),
                Some(TrackState::Done) => return Ok(&self.paths[i]),
                Some(TrackState::Failed(e)) => return Err(e.clone()),
                _ => {}
            }
            let now = Instant::now();
            if now >= deadline {
                return Err("the track is still downloading".into());
            }
            s = self
                .changed
                .wait_timeout(s, deadline - now)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }

    /// A line for the screen: "Downloading track 2 of 5 (40%)".
    pub fn describe(&self) -> Option<String> {
        let s = self.states.lock().unwrap_or_else(|p| p.into_inner());
        let n = s.len();
        s.iter().enumerate().find_map(|(i, st)| match st {
            TrackState::Downloading { done, total } => {
                let pct = total
                    .filter(|t| *t > 0)
                    .map(|t| format!(" ({}%)", done * 100 / t))
                    .unwrap_or_default();
                Some(if n == 1 {
                    format!("Downloading the audio{pct}")
                } else {
                    format!("Downloading track {} of {n}{pct}", i + 1)
                })
            }
            _ => None,
        })
    }

    /// Stop after the track being fetched now.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_paths_are_safe_and_per_account() {
        let a = cache_path(Path::new("/c"), "acc one", "li/../1", "../x", "mp3");
        assert!(a.starts_with("/c"));
        assert!(!a.to_string_lossy().contains(".."));
        let b = cache_path(Path::new("/c"), "acc two", "li/../1", "../x", "mp3");
        assert_ne!(a.parent(), b.parent());
    }
}
