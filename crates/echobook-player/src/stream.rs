//! Decoding on a thread of its own, a few seconds ahead, for sources that may have to wait (a track
//! still arriving from a server). The sound card's thread only takes what is ready, so a slow
//! network is heard as a pause while the source is [`PcmSource::buffering`], never as a blocked
//! sound card or a frozen screen.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use crate::error::{PlayerError, Result};
use crate::source::PcmSource;

/// Opens the real source. Called on the decoding thread, again after a failed seek. The flag is
/// set when the reader should stop waiting for data (a seek, or the track closing): a source
/// built on [`std::io::Read`] should then fail its read promptly.
pub type OpenFn = dyn Fn(Arc<AtomicBool>) -> Result<Box<dyn PcmSource>> + Send + Sync;

/// How much decoded audio to keep ready.
const AHEAD_MS: u64 = 5_000;

#[derive(Default)]
struct Shared {
    chunks: VecDeque<Vec<f32>>,
    frames: usize,
    /// Sample rate, channels and duration, once the source is open.
    format: Option<(u32, usize, Option<u64>)>,
    eof: bool,
    error: Option<String>,
    seek: Option<u64>,
    /// Bumped by every seek; chunks decoded before it are dropped.
    generation: u64,
    stop: bool,
}

/// A [`PcmSource`] decoded ahead on another thread.
pub struct Prefetch {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    abort: Arc<AtomicBool>,
    hint: (u32, usize),
}

fn lock(m: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Prefetch {
    /// Start decoding what `open` opens. Until it's open, the format is taken to be `hint`
    /// (sample rate, channels) and reads give nothing.
    pub fn spawn(open: Box<OpenFn>, hint: (u32, usize)) -> Self {
        let shared = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let abort = Arc::new(AtomicBool::new(false));
        let (s, a) = (shared.clone(), abort.clone());
        std::thread::spawn(move || worker(&s, &a, &*open));
        Self {
            shared,
            abort,
            hint,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        lock(&self.shared.0)
    }
}

impl Drop for Prefetch {
    fn drop(&mut self) {
        self.lock().stop = true;
        self.abort.store(true, Ordering::Relaxed);
        self.shared.1.notify_all();
    }
}

fn worker(shared: &(Mutex<Shared>, Condvar), abort: &Arc<AtomicBool>, open: &OpenFn) {
    let (m, cv) = shared;
    let reopen = || loop {
        if lock(m).stop {
            return None;
        }
        abort.store(false, Ordering::Relaxed);
        match open(abort.clone()) {
            Ok(src) => return Some(src),
            // Interrupted by a seek: the source is opened again and seeks after.
            Err(_) if abort.load(Ordering::Relaxed) => continue,
            Err(e) => {
                let mut s = lock(m);
                s.error = Some(e.to_string());
                cv.notify_all();
                return None;
            }
        }
    };
    let Some(mut src) = reopen() else {
        return;
    };
    {
        let mut s = lock(m);
        s.format = Some((src.sample_rate(), src.channels(), src.duration_ms()));
    }
    let ahead = |rate: u32| (u64::from(rate) * AHEAD_MS / 1000) as usize;
    loop {
        let mut s = lock(m);
        if s.stop {
            return;
        }
        if let Some(ms) = s.seek.take() {
            let generation = s.generation;
            drop(s);
            abort.store(false, Ordering::Relaxed);
            if src.seek(ms).is_err() && !abort.load(Ordering::Relaxed) {
                // A seek that broke the decoder's state: start afresh.
                let Some(fresh) = reopen() else { return };
                src = fresh;
                let _ = src.seek(ms);
            }
            let mut s = lock(m);
            if s.generation == generation {
                s.chunks.clear();
                s.frames = 0;
            }
            continue;
        }
        if s.eof || s.error.is_some() || s.frames >= ahead(src.sample_rate()) {
            let _s = cv.wait(s).unwrap_or_else(|p| p.into_inner());
            continue;
        }
        let generation = s.generation;
        drop(s);
        let mut chunk = Vec::new();
        let r = src.read(&mut chunk);
        let mut s = lock(m);
        if s.generation != generation || s.seek.is_some() || s.stop {
            continue;
        }
        match r {
            Ok(true) => {
                if !chunk.is_empty() {
                    s.frames += chunk.len() / src.channels().max(1);
                    s.chunks.push_back(chunk);
                }
            }
            Ok(false) => s.eof = true,
            Err(_) if abort.load(Ordering::Relaxed) => {}
            Err(e) => s.error = Some(e.to_string()),
        }
        cv.notify_all();
    }
}

impl PcmSource for Prefetch {
    fn sample_rate(&self) -> u32 {
        self.lock().format.map_or(self.hint.0, |f| f.0)
    }

    fn channels(&self) -> usize {
        self.lock().format.map_or(self.hint.1, |f| f.1)
    }

    fn duration_ms(&self) -> Option<u64> {
        self.lock().format.and_then(|f| f.2)
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        let mut s = self.lock();
        if let Some(chunk) = s.chunks.pop_front() {
            let ch = s.format.map_or(1, |f| f.1).max(1);
            s.frames = s.frames.saturating_sub(chunk.len() / ch);
            out.extend_from_slice(&chunk);
            self.shared.1.notify_all();
            return Ok(true);
        }
        if s.eof {
            return Ok(false);
        }
        if let Some(e) = &s.error {
            return Err(PlayerError::Decode(e.clone()));
        }
        // Nothing yet: the engine plays a moment of silence and asks again.
        Ok(true)
    }

    fn seek(&mut self, ms: u64) -> Result<u64> {
        let mut s = self.lock();
        s.seek = Some(ms);
        s.generation += 1;
        s.chunks.clear();
        s.frames = 0;
        s.eof = false;
        if s.format.is_some() {
            s.error = None;
        }
        self.abort.store(true, Ordering::Relaxed);
        self.shared.1.notify_all();
        Ok(ms)
    }

    fn buffering(&self) -> bool {
        let s = self.lock();
        s.format.is_none() || (s.chunks.is_empty() && !s.eof && s.error.is_none())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A counting source that waits `delay` per chunk (a slow network).
    struct Slow {
        at: u64,
        len: u64,
        delay: Duration,
    }

    impl PcmSource for Slow {
        fn sample_rate(&self) -> u32 {
            1000
        }
        fn channels(&self) -> usize {
            1
        }
        fn duration_ms(&self) -> Option<u64> {
            Some(self.len)
        }
        fn read(&mut self, out: &mut Vec<f32>) -> Result<bool> {
            std::thread::sleep(self.delay);
            if self.at >= self.len {
                return Ok(false);
            }
            let n = 100.min(self.len - self.at);
            out.extend((self.at..self.at + n).map(|x| x as f32));
            self.at += n;
            Ok(true)
        }
        fn seek(&mut self, ms: u64) -> Result<u64> {
            self.at = ms.min(self.len);
            Ok(self.at)
        }
    }

    fn slow(delay: Duration) -> Prefetch {
        Prefetch::spawn(
            Box::new(move |_| {
                Ok(Box::new(Slow {
                    at: 0,
                    len: 2000,
                    delay,
                }) as Box<dyn PcmSource>)
            }),
            (48_000, 2),
        )
    }

    fn read_some(p: &mut Prefetch) -> Vec<f32> {
        let end = Instant::now() + Duration::from_secs(5);
        let mut out = Vec::new();
        while out.is_empty() && Instant::now() < end {
            assert!(p.read(&mut out).unwrap());
            std::thread::sleep(Duration::from_millis(1));
        }
        out
    }

    #[test]
    fn reads_never_wait_and_seeks_drop_stale_audio() {
        let mut p = slow(Duration::from_millis(20));
        // Nothing decoded yet: a read returns at once with nothing, and says it's buffering.
        let t = Instant::now();
        let mut out = Vec::new();
        assert!(p.read(&mut out).unwrap());
        assert!(t.elapsed() < Duration::from_millis(15));
        assert!(p.buffering());
        let first = read_some(&mut p);
        assert_eq!(first[0], 0.0);
        assert_eq!(p.sample_rate(), 1000);
        p.seek(1500).unwrap();
        let after = read_some(&mut p);
        assert_eq!(after[0], 1500.0);
    }

    #[test]
    fn the_end_comes_through() {
        let mut p = slow(Duration::ZERO);
        let end = Instant::now() + Duration::from_secs(5);
        let mut n = 0;
        loop {
            let mut out = Vec::new();
            if !p.read(&mut out).unwrap() {
                break;
            }
            n += out.len();
            assert!(Instant::now() < end);
        }
        assert_eq!(n, 2000);
    }
}
