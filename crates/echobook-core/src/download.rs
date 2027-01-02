//! The offline cache for books from a server, and fetching an audiobook's tracks in the
//! background so listening can start as soon as the first track needed is on disk.
//!
//! Server audio **streams while it caches**: [`TrackFetcher`] fills one sparse file per track
//! ([`crate::stream`]) with HTTP Range requests, the part being listened to first, and the player
//! reads the same file as it fills (on its own decoding thread, so a network stall is a pause,
//! not a frozen screen). A seek ahead fetches that range next. Complete tracks become ordinary
//! files, so the book goes on working offline.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::Error;
use crate::source::{LibrarySource, MediaFile};
use crate::stream::{CacheReader, HEAD_BYTES, TrackCache, is_mp4, mp4_tail_start};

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

/// When background downloading may run. Fetching what the player is waiting for (the position
/// being listened to) is always allowed; `background` says whether the rest of the book may be
/// fetched now (false on a metered network when the user chose "Wi-Fi only").
#[derive(Clone)]
pub struct FetchPolicy {
    pub background: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Default for FetchPolicy {
    fn default() -> Self {
        Self {
            background: Arc::new(|| true),
        }
    }
}

impl std::fmt::Debug for FetchPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FetchPolicy")
    }
}

/// Each streaming request asks for this much; a seek elsewhere interrupts it.
pub const STREAM_CHUNK: u64 = 2 * 1024 * 1024;
/// On a metered network, how far ahead of the listening position to fetch.
pub const METERED_AHEAD: u64 = 4 * 1024 * 1024;
/// The longest wait between retries after a network failure.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// What to fetch next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Job {
    track: usize,
    start: u64,
    /// Exclusive.
    end: u64,
}

/// Downloads a book's files (audio tracks, an ebook) into the streaming cache
/// ([`crate::stream`]) on a background thread. What a reader is waiting for comes first; then the
/// current track from where it's being read; then the following tracks, then the ones before.
#[derive(Debug)]
pub struct TrackFetcher {
    files: Vec<MediaFile>,
    paths: Vec<PathBuf>,
    caches: Vec<Arc<TrackCache>>,
    current: AtomicUsize,
    /// Where sequential filling of each track has got to.
    cursors: Mutex<Vec<u64>>,
    cancelled: AtomicBool,
    policy: FetchPolicy,
    held_back: AtomicBool,
}

fn transient(e: &Error) -> bool {
    match e {
        Error::Network(_) | Error::RateLimited { .. } => true,
        Error::Api { status, .. } => *status >= 500 || *status == 408 || *status == 429,
        _ => false,
    }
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
        Self::start_with(source, files, paths, first, FetchPolicy::default(), wake)
    }

    /// [`TrackFetcher::start`] with a policy for background downloading.
    pub fn start_with(
        source: Arc<dyn LibrarySource>,
        files: Vec<MediaFile>,
        paths: Vec<PathBuf>,
        first: usize,
        policy: FetchPolicy,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Self> {
        let caches: Vec<_> = paths.iter().map(|p| TrackCache::open(p)).collect();
        let n = paths.len();
        let fetcher = Arc::new(Self {
            files,
            paths,
            caches,
            current: AtomicUsize::new(first.min(n.saturating_sub(1))),
            cursors: Mutex::new(vec![0; n]),
            cancelled: AtomicBool::new(false),
            policy,
            held_back: AtomicBool::new(false),
        });
        let f = fetcher.clone();
        std::thread::spawn(move || f.run(&*source, &wake));
        fetcher
    }

    fn run(&self, source: &dyn LibrarySource, wake: &(dyn Fn() + Send + Sync)) {
        let mut failures = 0u32;
        while !self.cancelled.load(Ordering::Relaxed) {
            let Some(job) = self.plan() else {
                if self.finished() {
                    break;
                }
                self.pause(Duration::from_millis(200));
                continue;
            };
            let cache = &self.caches[job.track];
            let Some(claim) = cache.claim() else {
                self.pause(Duration::from_millis(50));
                continue;
            };
            wake();
            let result = self.fetch(source, job, wake);
            let _ = cache.save();
            match result.and_then(|()| {
                cache
                    .finish()
                    .map(|_| ())
                    .map_err(|e| Error::Storage(e.to_string()))
            }) {
                Ok(()) => {
                    failures = 0;
                    if cache.problem().is_some() {
                        cache.set_problem(None);
                    }
                }
                Err(e) if transient(&e) => {
                    failures += 1;
                    cache.set_problem(Some(e.to_string()));
                    drop(claim);
                    wake();
                    let wait = Duration::from_secs(1 << failures.min(5)).min(MAX_BACKOFF);
                    self.pause(wait);
                    continue;
                }
                Err(e) => cache.fail(e.to_string()),
            }
            drop(claim);
            wake();
        }
        wake();
    }

    /// Sleep, waking early for a cancel or for a reader waiting on bytes.
    fn pause(&self, d: Duration) {
        let end = Instant::now() + d;
        while Instant::now() < end && !self.cancelled.load(Ordering::Relaxed) {
            if self.wanted().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25).min(end - Instant::now()));
        }
    }

    /// Nothing more to do: every file is complete or has failed for good.
    fn finished(&self) -> bool {
        self.caches.iter().all(|c| {
            let st = c.lock();
            st.complete || st.failed.is_some()
        })
    }

    fn order(&self) -> impl Iterator<Item = usize> {
        let n = self.caches.len();
        let cur = self
            .current
            .load(Ordering::Relaxed)
            .min(n.saturating_sub(1));
        (cur..n).chain(0..cur)
    }

    /// A reader waiting on bytes that aren't here: (track, offset).
    fn wanted(&self) -> Option<(usize, u64)> {
        self.order().find_map(|i| {
            let st = self.caches[i].lock();
            let w = st.wanted?;
            (!st.complete && st.failed.is_none() && st.ranges.contiguous_from(w) == 0)
                .then_some((i, w))
        })
    }

    fn plan(&self) -> Option<Job> {
        let cap = |st: &crate::stream::Inner, start: u64, limit: u64| -> u64 {
            let gap_end = st
                .ranges
                .first_gap(start, st.total)
                .and_then(|(_, e)| e)
                .unwrap_or(u64::MAX);
            gap_end.min(start.saturating_add(limit))
        };
        if let Some((i, w)) = self.wanted() {
            let st = self.caches[i].lock();
            return Some(Job {
                track: i,
                start: w,
                end: cap(&st, w, STREAM_CHUNK),
            });
        }
        let background = (self.policy.background)();
        self.held_back.store(!background, Ordering::Relaxed);
        let cur = self.current.load(Ordering::Relaxed);
        let cursors = self
            .cursors
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        for i in self.order() {
            let c = &self.caches[i];
            if c.is_claimed() {
                continue;
            }
            let mut st = c.lock();
            if st.complete || st.failed.is_some() {
                continue;
            }
            // An MP4 with its index after the audio: the tail first, so it can be opened.
            if !st.head_checked
                && is_mp4(&self.paths[i])
                && let Some(total) = st.total
                && st.ranges.contains(0, HEAD_BYTES.min(total))
            {
                st.head_checked = true;
                drop(st);
                let tail = c
                    .read_head(HEAD_BYTES)
                    .and_then(|h| mp4_tail_start(&h, total));
                st = c.lock();
                st.tail_from = tail;
            }
            if let (Some(t), Some(total)) = (st.tail_from, st.total)
                && let Some((start, _)) = st.ranges.first_gap(t, Some(total))
            {
                return Some(Job {
                    track: i,
                    start,
                    end: cap(&st, start, STREAM_CHUNK),
                });
            }
            let limit = if st.ranges.covered() == 0 && is_mp4(&self.paths[i]) {
                HEAD_BYTES
            } else {
                STREAM_CHUNK
            };
            if !background {
                // Only just ahead of where the current track is being listened to.
                if i != cur {
                    continue;
                }
                let at = st.read_pos.unwrap_or(0);
                if let Some((start, _)) = st.ranges.first_gap(at, st.total)
                    && start < at + METERED_AHEAD
                {
                    return Some(Job {
                        track: i,
                        start,
                        end: cap(&st, start, limit.min(at + METERED_AHEAD - start)),
                    });
                }
                continue;
            }
            // The current track fills on from where it's being read.
            let from = if i == cur {
                st.read_pos.unwrap_or(cursors[i])
            } else {
                cursors[i]
            };
            let gap = st
                .ranges
                .first_gap(from, st.total)
                .or_else(|| st.ranges.first_gap(0, st.total));
            if let Some((start, _)) = gap {
                return Some(Job {
                    track: i,
                    start,
                    end: cap(&st, start, limit),
                });
            }
        }
        None
    }

    /// Whether to stop the request under way to serve a reader waiting elsewhere.
    fn should_yield(&self, job: Job, at: u64) -> bool {
        match self.wanted() {
            None => false,
            Some((i, w)) => i != job.track || w < at || w >= job.end,
        }
    }

    fn fetch(
        &self,
        source: &dyn LibrarySource,
        job: Job,
        wake: &(dyn Fn() + Send + Sync),
    ) -> crate::Result<()> {
        use std::io::Read;

        use reqwest::StatusCode;
        use reqwest::header::CONTENT_RANGE;

        let storage = |e: std::io::Error| Error::Storage(e.to_string());
        let cache = &self.caches[job.track];
        let to = job.end.saturating_sub(1).max(job.start);
        let mut resp = match source.fetch_range(&self.files[job.track], job.start, to) {
            // Asked for bytes past the end: the file ends where we are.
            Err(Error::Api { status: 416, .. }) if job.start > 0 => {
                let st = cache.lock();
                let done = st.ranges.contains(0, job.start);
                drop(st);
                if done {
                    cache.learn_total(job.start).map_err(storage)?;
                }
                return Ok(());
            }
            other => other?,
        };
        let ranged = resp.status() == StatusCode::PARTIAL_CONTENT;
        let mut at = job.start;
        let total;
        if ranged {
            let cr = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .trim_start_matches("bytes ")
                .to_string();
            let (span, t) = cr.split_once('/').unwrap_or((&cr, "*"));
            total = t.parse().ok();
            if let Some(s) = span.split('-').next().and_then(|s| s.parse().ok()) {
                at = s;
            }
        } else {
            // The server ignored the Range: this is the whole file, from the start.
            cache.set_no_range();
            at = 0;
            total = resp.content_length();
        }
        if let Some(t) = total {
            cache.learn_total(t).map_err(storage)?;
        }
        let mut buf = vec![0u8; 64 * 1024];
        let mut last_wake = Instant::now();
        let mut ended = false;
        loop {
            let n = match resp.read(&mut buf) {
                Ok(0) => {
                    ended = true;
                    break;
                }
                Ok(n) => n,
                Err(e) => {
                    self.set_cursor(job.track, at);
                    return Err(Error::Network(e.to_string()));
                }
            };
            cache.write(at, &buf[..n]).map_err(storage)?;
            at += n as u64;
            if last_wake.elapsed() > Duration::from_millis(250) {
                last_wake = Instant::now();
                wake();
            }
            if self.cancelled.load(Ordering::Relaxed) {
                break;
            }
            // A seek elsewhere: stop here and serve it. (Without Range support, stopping would
            // mean starting again from the beginning, so carry on.)
            if ranged && self.should_yield(job, at) {
                break;
            }
        }
        if ended && !ranged && total.is_none() {
            cache.learn_total(at).map_err(storage)?;
        }
        self.set_cursor(job.track, at);
        Ok(())
    }

    fn set_cursor(&self, track: usize, at: u64) {
        if let Some(c) = self
            .cursors
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(track)
        {
            *c = at;
        }
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// The cache entry for file `i`.
    pub fn cache(&self, i: usize) -> Option<&Arc<TrackCache>> {
        self.caches.get(i)
    }

    /// A reader over file `i`, playable while it downloads. See [`CacheReader::new`] for `abort`.
    pub fn reader(&self, i: usize, abort: Arc<AtomicBool>) -> Option<CacheReader> {
        Some(CacheReader::new(self.caches.get(i)?.clone(), abort))
    }

    /// The player moved to track `i`: fill it first.
    pub fn set_current(&self, i: usize) {
        self.current.store(
            i.min(self.caches.len().saturating_sub(1)),
            Ordering::Relaxed,
        );
    }

    /// The complete local file `i`, once it is.
    pub fn complete_path(&self, i: usize) -> Option<&Path> {
        self.caches
            .get(i)
            .filter(|c| c.is_complete())
            .map(|c| c.path())
    }

    /// Whether some of file `i` has arrived (enough to start opening it).
    pub fn has_data(&self, i: usize) -> bool {
        self.caches.get(i).is_some_and(|c| {
            let st = c.lock();
            st.complete || (st.total.is_some() && st.ranges.covered() > 0)
        })
    }

    pub fn state(&self, i: usize) -> TrackState {
        let Some(c) = self.caches.get(i) else {
            return TrackState::Failed("no such track".into());
        };
        let claimed = c.is_claimed();
        let st = c.lock();
        if st.complete {
            TrackState::Done
        } else if let Some(e) = &st.failed {
            TrackState::Failed(e.clone())
        } else if claimed || st.ranges.covered() > 0 {
            TrackState::Downloading {
                done: st.ranges.covered(),
                total: st.total.or(self.files[i].size),
            }
        } else {
            TrackState::Waiting
        }
    }

    pub fn all_done(&self) -> bool {
        self.caches.iter().all(|c| c.is_complete())
    }

    /// Bytes downloaded and the total, over every file (the total when all are known).
    pub fn totals(&self) -> (u64, Option<u64>) {
        let mut done = 0;
        let mut total = Some(0u64);
        for (c, f) in self.caches.iter().zip(&self.files) {
            let (d, t) = c.progress();
            done += d;
            total = total.zip(t.or(f.size)).map(|(a, b)| a + b);
        }
        (done, total)
    }

    /// Wait until track `i` is complete on disk. Errors with the download's problem, or after
    /// `timeout`.
    pub fn wait(&self, i: usize, timeout: Duration) -> Result<&Path, String> {
        let c = self
            .caches
            .get(i)
            .ok_or_else(|| format!("there's no track {}", i + 1))?;
        c.wait_complete(timeout)?;
        Ok(c.path())
    }

    /// Background downloading is waiting for Wi-Fi.
    pub fn held_back(&self) -> bool {
        self.held_back.load(Ordering::Relaxed) && !self.all_done()
    }

    /// A line for the screen: "Downloading track 2 of 5 (40%)".
    pub fn describe(&self) -> Option<String> {
        if let Some(p) = self.caches.iter().find_map(|c| c.problem()) {
            return Some(format!("Connection problem, retrying: {p}"));
        }
        let n = self.caches.len();
        let busy = (0..n).find(|&i| self.caches[i].is_claimed() && !self.caches[i].is_complete());
        if let Some(i) = busy
            && let TrackState::Downloading { done, total } = self.state(i)
        {
            let pct = total
                .filter(|t| *t > 0)
                .map(|t| format!(" ({}%)", (done * 100 / t).min(100)))
                .unwrap_or_default();
            return Some(if n == 1 {
                format!("Downloading{pct}")
            } else {
                format!("Downloading track {} of {n}{pct}", i + 1)
            });
        }
        if self.held_back() {
            return Some("Waiting for Wi-Fi to download the rest".into());
        }
        None
    }

    /// Stop fetching (after the piece under way).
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
