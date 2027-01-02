//! The streaming cache: one sparse file per track that is both what the player reads and what the
//! downloader writes, so listening starts as soon as the first bytes arrive and the book ends up
//! on disk for offline use.
//!
//! - A track's bytes go to `<name>.<ext>.part` at their own offsets; which byte ranges are there is
//!   kept in `<name>.<ext>.ranges` (JSON), saved after the data is flushed. A restart (or an app
//!   killed mid-download) carries on from the map. A `.part` without a map, left by the older
//!   sequential download, counts as its first `len` bytes.
//! - When every byte is there and the size checks out, the `.part` is renamed to the final name and
//!   the map deleted: from then on the track is an ordinary local file.
//! - [`CacheReader`] is `Read + Seek` over the track. A read of bytes that aren't there yet asks for
//!   them ([`TrackCache`]'s `wanted` offset, which the fetcher serves first) and waits.
//!
//! Only one [`TrackCache`] exists per file in the process (they're shared through a registry), so
//! streaming a book and downloading it for offline use never write the same file twice.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Byte ranges of a file, as sorted, disjoint, half-open `(start, end)` pairs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeSet(Vec<(u64, u64)>);

impl RangeSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ranges(&self) -> &[(u64, u64)] {
        &self.0
    }

    /// Add `start..end`, merging it with the ranges it touches.
    pub fn insert(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let (mut s, mut e) = (start, end);
        let mut out = Vec::with_capacity(self.0.len() + 1);
        let mut placed = false;
        for &(a, b) in &self.0 {
            if b < s {
                out.push((a, b));
            } else if a > e {
                if !placed {
                    out.push((s, e));
                    placed = true;
                }
                out.push((a, b));
            } else {
                s = s.min(a);
                e = e.max(b);
            }
        }
        if !placed {
            out.push((s, e));
        }
        self.0 = out;
    }

    /// Bytes present.
    pub fn covered(&self) -> u64 {
        self.0.iter().map(|(a, b)| b - a).sum()
    }

    /// How many bytes from `pos` on are present without a gap.
    pub fn contiguous_from(&self, pos: u64) -> u64 {
        self.0
            .iter()
            .find(|(a, b)| *a <= pos && pos < *b)
            .map(|(_, b)| b - pos)
            .unwrap_or(0)
    }

    pub fn contains(&self, start: u64, end: u64) -> bool {
        start >= end || self.contiguous_from(start) >= end - start
    }

    /// The first missing stretch at or after `from`: its start, and its end (`None`: to the end
    /// of a file whose length isn't known).
    pub fn first_gap(&self, from: u64, total: Option<u64>) -> Option<(u64, Option<u64>)> {
        let mut p = from;
        for &(a, b) in &self.0 {
            if b <= p {
                continue;
            }
            if a <= p {
                p = b;
                continue;
            }
            return Some((p, Some(total.map_or(a, |t| a.min(t)))))
                .filter(|(p, e)| e.is_none_or(|e| *p < e));
        }
        match total {
            Some(t) if p >= t => None,
            _ => Some((p, total)),
        }
    }

    pub fn is_complete(&self, total: u64) -> bool {
        self.contains(0, total)
    }
}

/// What is saved next to a `.part` file.
#[derive(Debug, Default, Serialize, Deserialize)]
struct MapFile {
    total: Option<u64>,
    ranges: RangeSet,
    #[serde(default)]
    no_range: bool,
}

/// How far into a file the fetcher should look before deciding where an MP4's index is.
pub const HEAD_BYTES: u64 = 256 * 1024;

/// For an MP4/M4B whose index (`moov`) comes after the audio (`mdat`), where the part after the
/// audio starts: that tail has to be fetched before the file can be opened. `None` when the index
/// is at the front, or `head` (the file's first bytes) doesn't say.
pub fn mp4_tail_start(head: &[u8], total: u64) -> Option<u64> {
    let mut at: u64 = 0;
    loop {
        let i = usize::try_from(at).ok()?;
        let b = head.get(i..i + 8)?;
        let mut size = u64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        let kind = &b[4..8];
        if size == 1 {
            let l = head.get(i + 8..i + 16)?;
            size = u64::from_be_bytes(l.try_into().ok()?);
        } else if size == 0 {
            // The box runs to the end of the file.
            return None;
        }
        if size < 8 {
            return None;
        }
        match kind {
            b"moov" => return None,
            b"mdat" => return Some(at + size).filter(|t| *t < total),
            _ => at += size,
        }
    }
}

/// Whether the file is probably an MP4 (by its extension).
pub fn is_mp4(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("m4b" | "m4a" | "mp4" | "aac")
    )
}

#[derive(Debug, Default)]
pub(crate) struct Inner {
    pub ranges: RangeSet,
    pub total: Option<u64>,
    pub complete: bool,
    pub failed: Option<String>,
    /// A reader is waiting for the byte at this offset.
    pub wanted: Option<u64>,
    /// Where the last read was, for fetching just ahead of it on a metered network.
    pub read_pos: Option<u64>,
    /// The server ignored Range requests for this file.
    pub no_range: bool,
    /// For an MP4 with its index at the end: where the tail to fetch first starts.
    pub tail_from: Option<u64>,
    /// The head of an MP4 has been looked at.
    pub head_checked: bool,
    /// A network problem being retried.
    pub problem: Option<String>,
}

#[derive(Debug, Default)]
struct Writer {
    file: Option<File>,
    /// Bytes written since the map was last saved.
    unsaved: u64,
}

/// One track (or ebook) in the cache. Shared by the fetcher that fills it and the readers.
#[derive(Debug)]
pub struct TrackCache {
    path: PathBuf,
    part: PathBuf,
    map: PathBuf,
    st: Mutex<Inner>,
    cv: Condvar,
    claimed: AtomicBool,
    writer: Mutex<Writer>,
}

/// Save the range map after this much new data (and at the end of every request).
const SAVE_EVERY: u64 = 2 * 1024 * 1024;

fn registry() -> MutexGuard<'static, HashMap<PathBuf, Weak<TrackCache>>> {
    static R: LazyLock<Mutex<HashMap<PathBuf, Weak<TrackCache>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    R.lock().unwrap_or_else(|p| p.into_inner())
}

/// Whether any cached file under `dir` is open for streaming or downloading now.
pub fn in_use(dir: &Path) -> bool {
    let mut r = registry();
    r.retain(|_, w| w.strong_count() > 0);
    r.keys().any(|p| p.starts_with(dir))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download");
    path.with_file_name(format!("{name}.{suffix}"))
}

/// The `.part` file of a cached file.
pub fn part_path(path: &Path) -> PathBuf {
    with_suffix(path, "part")
}

/// The range map of a cached file.
pub fn map_path(path: &Path) -> PathBuf {
    with_suffix(path, "ranges")
}

/// Bytes of a partly downloaded file actually on disk (its `.part` is sparse).
pub fn partial_bytes(path: &Path) -> u64 {
    let part = part_path(path);
    let Ok(meta) = std::fs::metadata(&part) else {
        return 0;
    };
    match std::fs::read(map_path(path))
        .ok()
        .and_then(|b| serde_json::from_slice::<MapFile>(&b).ok())
    {
        Some(m) => m.ranges.covered(),
        None => meta.len(),
    }
}

fn load(path: &Path) -> Inner {
    let mut st = Inner::default();
    if let Ok(m) = std::fs::metadata(path) {
        st.total = Some(m.len());
        st.ranges.insert(0, m.len());
        st.complete = true;
        return st;
    }
    let part = part_path(path);
    let Ok(meta) = std::fs::metadata(&part) else {
        return st;
    };
    match std::fs::read(map_path(path))
        .ok()
        .and_then(|b| serde_json::from_slice::<MapFile>(&b).ok())
    {
        Some(m) => {
            st.total = m.total;
            st.no_range = m.no_range;
            // Only ranges that fit in the file on disk.
            for &(a, b) in m.ranges.ranges() {
                st.ranges.insert(a, b.min(meta.len()));
            }
        }
        // Left by the sequential download: its first `len` bytes.
        None => st.ranges.insert(0, meta.len()),
    }
    st
}

impl TrackCache {
    /// The cache entry for `path` (the final, complete file's name), shared with anyone else who
    /// has it open.
    pub fn open(path: &Path) -> Arc<Self> {
        let mut r = registry();
        if let Some(c) = r.get(path).and_then(Weak::upgrade) {
            // Deleted behind our back (the user removed the download): start again.
            let gone = {
                let st = c.lock();
                st.complete && !path.exists()
            };
            if gone {
                *c.lock() = load(path);
            }
            return c;
        }
        let c = Arc::new(Self {
            path: path.to_path_buf(),
            part: part_path(path),
            map: map_path(path),
            st: Mutex::new(load(path)),
            cv: Condvar::new(),
            claimed: AtomicBool::new(false),
            writer: Mutex::new(Writer::default()),
        });
        r.insert(path.to_path_buf(), Arc::downgrade(&c));
        c
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.st.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn notify(&self) {
        self.cv.notify_all();
    }

    /// The complete file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_complete(&self) -> bool {
        self.lock().complete
    }

    /// Bytes present and the total, when known.
    pub fn progress(&self) -> (u64, Option<u64>) {
        let st = self.lock();
        (st.ranges.covered(), st.total)
    }

    pub fn failed(&self) -> Option<String> {
        self.lock().failed.clone()
    }

    pub fn problem(&self) -> Option<String> {
        self.lock().problem.clone()
    }

    /// Someone is fetching into this file now.
    pub fn is_claimed(&self) -> bool {
        self.claimed.load(Ordering::Acquire)
    }

    /// Take the right to write, if no one else has it.
    pub(crate) fn claim(self: &Arc<Self>) -> Option<Claim> {
        self.claimed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Claim(self.clone()))
    }

    /// Ask for the bytes at `pos` before anything else.
    pub fn want(&self, pos: u64) {
        let mut st = self.lock();
        if !st.complete && st.ranges.contiguous_from(pos) == 0 {
            st.wanted = Some(pos);
        }
    }

    pub(crate) fn set_problem(&self, problem: Option<String>) {
        self.lock().problem = problem;
        self.notify();
    }

    pub(crate) fn fail(&self, why: String) {
        self.lock().failed = Some(why);
        self.notify();
    }

    fn writer(&self) -> MutexGuard<'_, Writer> {
        self.writer.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn open_part(&self, w: &mut Writer) -> std::io::Result<()> {
        if w.file.is_none() {
            if let Some(dir) = self.part.parent() {
                std::fs::create_dir_all(dir)?;
            }
            w.file = Some(
                std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(&self.part)?,
            );
        }
        Ok(())
    }

    /// The file's length, learnt from the server. Makes the `.part` that long (sparse).
    pub(crate) fn learn_total(&self, total: u64) -> std::io::Result<()> {
        {
            let mut st = self.lock();
            if st.total == Some(total) {
                return Ok(());
            }
            st.total = Some(total);
        }
        let mut w = self.writer();
        self.open_part(&mut w)?;
        if let Some(f) = &w.file
            && f.metadata()?.len() < total
        {
            f.set_len(total)?;
        }
        drop(w);
        self.notify();
        Ok(())
    }

    pub(crate) fn set_no_range(&self) {
        self.lock().no_range = true;
    }

    /// Write `data` at `offset` and record it as present.
    pub(crate) fn write(&self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut w = self.writer();
        self.open_part(&mut w)?;
        let f = w.file.as_mut().expect("opened");
        f.seek(SeekFrom::Start(offset))?;
        f.write_all(data)?;
        w.unsaved += data.len() as u64;
        let save = w.unsaved >= SAVE_EVERY;
        drop(w);
        {
            let mut st = self.lock();
            st.ranges.insert(offset, offset + data.len() as u64);
            if st.wanted.is_some_and(|p| st.ranges.contiguous_from(p) > 0) {
                st.wanted = None;
            }
        }
        self.notify();
        if save {
            self.save()?;
        }
        Ok(())
    }

    /// Flush the data, then save the range map (so the map never claims bytes that aren't on
    /// disk).
    pub(crate) fn save(&self) -> std::io::Result<()> {
        let mut w = self.writer();
        let Some(f) = &w.file else {
            return Ok(());
        };
        f.sync_data()?;
        w.unsaved = 0;
        drop(w);
        let map = {
            let st = self.lock();
            if st.complete {
                return Ok(());
            }
            MapFile {
                total: st.total,
                ranges: st.ranges.clone(),
                no_range: st.no_range,
            }
        };
        let tmp = with_suffix(&self.map, "tmp");
        std::fs::write(&tmp, serde_json::to_vec(&map).unwrap_or_default())?;
        std::fs::rename(&tmp, &self.map)
    }

    /// If every byte is here, check the size and make it the complete file. Returns whether it
    /// is complete.
    pub(crate) fn finish(&self) -> std::io::Result<bool> {
        let total = {
            let st = self.lock();
            if st.complete {
                return Ok(true);
            }
            match st.total {
                Some(t) if st.ranges.is_complete(t) => t,
                _ => return Ok(false),
            }
        };
        let mut w = self.writer();
        self.open_part(&mut w)?;
        let f = w.file.take().expect("opened");
        f.sync_all()?;
        let len = f.metadata()?.len();
        drop(f);
        if len != total {
            // The file doesn't match what the server said: throw it away and start again.
            drop(w);
            self.discard();
            return Err(std::io::Error::other(format!(
                "the download was {len} bytes, not {total}"
            )));
        }
        std::fs::rename(&self.part, &self.path)?;
        let _ = std::fs::remove_file(&self.map);
        drop(w);
        self.lock().complete = true;
        self.notify();
        Ok(true)
    }

    /// Forget everything downloaded for this file.
    pub(crate) fn discard(&self) {
        let mut w = self.writer();
        w.file = None;
        w.unsaved = 0;
        let _ = std::fs::remove_file(&self.part);
        let _ = std::fs::remove_file(&self.map);
        drop(w);
        let mut st = self.lock();
        st.ranges = RangeSet::new();
        st.total = None;
        st.head_checked = false;
        st.tail_from = None;
    }

    /// The first `n` bytes, if they're here.
    pub(crate) fn read_head(&self, n: u64) -> Option<Vec<u8>> {
        let _w = self.writer();
        let mut f = File::open(&self.part)
            .or_else(|_| File::open(&self.path))
            .ok()?;
        let mut buf = Vec::new();
        (&mut f).take(n).read_to_end(&mut buf).ok()?;
        Some(buf)
    }

    /// Wait until `done` says yes or `timeout` passes.
    fn wait_until(&self, timeout: Duration, done: impl Fn(&Inner) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        let mut st = self.lock();
        loop {
            if done(&st) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            st = self
                .cv
                .wait_timeout(st, (deadline - now).min(Duration::from_millis(250)))
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }

    /// Wait until the file is complete (or failed).
    pub fn wait_complete(&self, timeout: Duration) -> Result<(), String> {
        self.wait_until(timeout, |s| s.complete || s.failed.is_some());
        let st = self.lock();
        match (&st.failed, st.complete) {
            (_, true) => Ok(()),
            (Some(e), _) => Err(e.clone()),
            _ => Err("the file is still downloading".into()),
        }
    }
}

/// The right to write a [`TrackCache`], released when dropped.
pub(crate) struct Claim(Arc<TrackCache>);

impl Drop for Claim {
    fn drop(&mut self) {
        self.0.claimed.store(false, Ordering::Release);
        self.0.notify();
    }
}

/// How long a read waits for bytes that don't come before it gives up.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(300);

/// `Read + Seek` over a cached track, waiting for bytes still on their way.
#[derive(Debug)]
pub struct CacheReader {
    cache: Arc<TrackCache>,
    file: Option<File>,
    pos: u64,
    abort: Arc<AtomicBool>,
    stall: Duration,
}

impl CacheReader {
    /// A reader at the start. Setting `abort` makes a waiting read give up at once (with
    /// [`std::io::ErrorKind::Interrupted`]), so a seek or a closed book doesn't wait for the
    /// network.
    pub fn new(cache: Arc<TrackCache>, abort: Arc<AtomicBool>) -> Self {
        Self {
            cache,
            file: None,
            pos: 0,
            abort,
            stall: STALL_TIMEOUT,
        }
    }

    pub fn with_stall_timeout(mut self, stall: Duration) -> Self {
        self.stall = stall;
        self
    }

    pub fn cache(&self) -> &Arc<TrackCache> {
        &self.cache
    }

    fn interrupted() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::Interrupted, "stopped waiting")
    }

    /// Wait for `ready`, asking for `pos` meanwhile.
    fn wait(&self, pos: u64, ready: impl Fn(&Inner) -> bool) -> std::io::Result<()> {
        let c = &self.cache;
        let deadline = Instant::now() + self.stall;
        let mut st = c.lock();
        loop {
            if let Some(e) = &st.failed {
                return Err(std::io::Error::other(e.clone()));
            }
            if ready(&st) {
                return Ok(());
            }
            if self.abort.load(Ordering::Relaxed) {
                return Err(Self::interrupted());
            }
            if Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "the audio stopped arriving",
                ));
            }
            if !st.complete && st.ranges.contiguous_from(pos) == 0 {
                st.wanted = Some(pos);
            }
            st =
                c.cv.wait_timeout(st, Duration::from_millis(100))
                    .unwrap_or_else(|p| p.into_inner())
                    .0;
        }
    }

    /// The file's length, once the server has said.
    pub fn wait_len(&self) -> std::io::Result<u64> {
        self.wait(0, |s| s.total.is_some())?;
        Ok(self.cache.lock().total.unwrap_or(0))
    }

    fn file(&mut self) -> std::io::Result<&mut File> {
        if self.file.is_none() {
            let f = File::open(&self.cache.part).or_else(|_| File::open(&self.cache.path))?;
            self.file = Some(f);
        }
        Ok(self.file.as_mut().expect("opened"))
    }
}

impl Read for CacheReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let pos = self.pos;
        self.wait(pos, |s| {
            s.complete || s.total.is_some_and(|t| pos >= t) || s.ranges.contiguous_from(pos) > 0
        })?;
        let avail = {
            let mut st = self.cache.lock();
            st.read_pos = Some(pos);
            if st.wanted == Some(pos) {
                st.wanted = None;
            }
            match st.total {
                Some(t) if pos >= t => 0,
                Some(t) if st.complete => t - pos,
                _ => st.ranges.contiguous_from(pos),
            }
        };
        if avail == 0 {
            return Ok(0);
        }
        let n = buf.len().min(usize::try_from(avail).unwrap_or(usize::MAX));
        let f = self.file()?;
        f.seek(SeekFrom::Start(pos))?;
        let got = f.read(&mut buf[..n])?;
        self.pos += got as u64;
        Ok(got)
    }
}

impl Seek for CacheReader {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.wait_len()?.checked_add_signed(d),
        };
        self.pos = pos.ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before the start")
        })?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_merge_and_find_gaps() {
        let mut r = RangeSet::new();
        r.insert(10, 20);
        r.insert(30, 40);
        r.insert(20, 25);
        assert_eq!(r.ranges(), &[(10, 25), (30, 40)]);
        r.insert(0, 5);
        r.insert(24, 31);
        assert_eq!(r.ranges(), &[(0, 5), (10, 40)]);
        assert_eq!(r.covered(), 35);
        assert_eq!(r.contiguous_from(12), 28);
        assert_eq!(r.contiguous_from(5), 0);
        assert_eq!(r.first_gap(0, Some(50)), Some((5, Some(10))));
        assert_eq!(r.first_gap(12, Some(50)), Some((40, Some(50))));
        assert_eq!(r.first_gap(12, None), Some((40, None)));
        r.insert(40, 50);
        assert_eq!(r.first_gap(12, Some(50)), None);
        assert!(!r.is_complete(50));
        r.insert(5, 10);
        assert!(r.is_complete(50));
    }

    fn mp4_box(kind: &[u8; 4], size: u32) -> Vec<u8> {
        let mut b = size.to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b
    }

    #[test]
    fn finds_an_index_after_the_audio() {
        let mut head = mp4_box(b"ftyp", 16);
        head.extend([0; 8]);
        head.extend(mp4_box(b"mdat", 1000));
        assert_eq!(mp4_tail_start(&head, 2000), Some(1016));
        let mut front = mp4_box(b"ftyp", 8);
        front.extend(mp4_box(b"moov", 100));
        assert_eq!(mp4_tail_start(&front, 2000), None);
        assert_eq!(mp4_tail_start(&[0, 0], 2000), None);
    }

    #[test]
    fn a_reader_waits_for_bytes_and_the_file_completes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp3");
        let c = TrackCache::open(&path);
        c.learn_total(10).unwrap();
        c.write(0, b"hello").unwrap();
        let abort = Arc::new(AtomicBool::new(false));
        let mut r = CacheReader::new(c.clone(), abort.clone());
        let mut buf = [0; 10];
        assert_eq!(r.read(&mut buf).unwrap(), 5);
        let c2 = c.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            c2.write(5, b"world").unwrap();
            c2.save().unwrap();
        });
        assert_eq!(r.read(&mut buf).unwrap(), 5);
        assert_eq!(&buf[..5], b"world");
        t.join().unwrap();
        assert!(c.finish().unwrap());
        assert!(path.exists() && !part_path(&path).exists());
        assert_eq!(r.read(&mut buf).unwrap(), 0);
        r.seek(SeekFrom::End(-5)).unwrap();
        assert_eq!(r.read(&mut buf).unwrap(), 5);

        // A read that waits is stopped by the abort flag.
        let p2 = dir.path().join("b.mp3");
        let c = TrackCache::open(&p2);
        let mut r = CacheReader::new(c.clone(), abort.clone());
        abort.store(true, Ordering::Relaxed);
        assert_eq!(
            r.read(&mut buf).unwrap_err().kind(),
            std::io::ErrorKind::Interrupted
        );
        assert_eq!(c.lock().wanted, None);
    }

    #[test]
    fn the_map_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.mp3");
        {
            let c = TrackCache::open(&path);
            c.learn_total(100).unwrap();
            c.write(0, &[1; 30]).unwrap();
            c.write(60, &[2; 10]).unwrap();
            c.save().unwrap();
        }
        let c = TrackCache::open(&path);
        let st = c.lock();
        assert_eq!(st.total, Some(100));
        assert_eq!(st.ranges.ranges(), &[(0, 30), (60, 70)]);
    }
}
