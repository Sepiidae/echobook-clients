//! The player's state machine. It owns the decoder and the sample pipeline and fills output
//! buffers on request, so it runs the same with a sound card ([`crate::output`]) or in a test that
//! calls [`Engine::render`] itself.

use crate::book::{AudioBook, Chapter};
use crate::dsp::{Resampler, Stretcher, map_channels};
use crate::error::Result;
use crate::source::PcmSource;

pub const MIN_SPEED: f32 = 0.5;
pub const MAX_SPEED: f32 = 3.0;
/// How far the skip buttons jump.
pub const SKIP_MS: u64 = 30_000;
/// "Previous chapter" within this far of a chapter's start goes to the one before.
const RESTART_GRACE_MS: u64 = 3_000;

/// Opens track `n` of the loaded book. Lets tests replace files with generated audio.
pub trait Opener: Send {
    fn open(&self, track: usize) -> Result<Box<dyn PcmSource>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Nothing loaded.
    Empty,
    Paused,
    Playing,
    /// Played to the end of the last track.
    Ended,
}

/// A snapshot for the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub state: State,
    /// Position in the whole book.
    pub position_ms: u64,
    pub duration_ms: u64,
    pub track: usize,
    /// Position within the current track.
    pub track_position_ms: u64,
    pub chapter: Option<usize>,
    pub speed: f32,
    /// Time left on the sleep timer, in playing time.
    pub sleep_left_ms: Option<u64>,
    /// The last error (a file that wouldn't decode), if any.
    pub error: Option<String>,
    /// Waiting for audio still arriving from a server.
    pub buffering: bool,
}

pub struct Engine {
    out_rate: u32,
    out_channels: usize,
    book: AudioBook,
    opener: Box<dyn Opener>,
    state: State,
    source: Option<Box<dyn PcmSource>>,
    track: usize,
    /// Frames of the current track taken from the source (at the source's rate).
    source_frames: u64,
    /// Where the source started (after a seek), in ms of the track.
    source_base_ms: u64,
    resampler: Resampler,
    stretcher: Stretcher,
    speed: f32,
    /// Output samples ready to play.
    pending: Vec<f32>,
    pending_at: usize,
    scratch: Vec<f32>,
    sleep_left_ms: Option<f64>,
    /// Gain applied to what is heard (1.0, or lower while another app's sound ducks us).
    volume: f32,
    /// Set when the sleep timer paused playback; the UI clears it.
    pub slept: bool,
    error: Option<String>,
}

impl Engine {
    pub fn new(out_rate: u32, out_channels: usize, opener: Box<dyn Opener>) -> Self {
        Self {
            out_rate,
            out_channels: out_channels.max(1),
            book: AudioBook::default(),
            opener,
            state: State::Empty,
            source: None,
            track: 0,
            source_frames: 0,
            source_base_ms: 0,
            resampler: Resampler::new(out_rate, out_rate, out_channels.max(1)),
            stretcher: Stretcher::new(out_rate, out_channels.max(1)),
            speed: 1.0,
            pending: Vec::new(),
            pending_at: 0,
            scratch: Vec::new(),
            sleep_left_ms: None,
            volume: 1.0,
            slept: false,
            error: None,
        }
    }

    pub fn output_format(&self) -> (u32, usize) {
        (self.out_rate, self.out_channels)
    }

    /// Load a book, paused at `start_ms` (of the whole book).
    pub fn load(&mut self, book: AudioBook, opener: Box<dyn Opener>, start_ms: u64) {
        self.book = book;
        self.opener = opener;
        self.source = None;
        self.state = if self.book.tracks.is_empty() {
            State::Empty
        } else {
            State::Paused
        };
        self.error = None;
        if self.state != State::Empty {
            self.seek(start_ms);
        }
    }

    pub fn book(&self) -> &AudioBook {
        &self.book
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn play(&mut self) {
        match self.state {
            State::Empty | State::Playing => {}
            State::Paused => self.state = State::Playing,
            State::Ended => {
                self.seek(0);
                self.state = State::Playing;
            }
        }
    }

    pub fn pause(&mut self) {
        if self.state == State::Playing {
            self.state = State::Paused;
        }
    }

    pub fn toggle(&mut self) {
        if self.state == State::Playing {
            self.pause()
        } else {
            self.play()
        }
    }

    pub fn set_speed(&mut self, speed: f32) {
        let speed =
            ((speed.clamp(MIN_SPEED, MAX_SPEED) * 20.0).round() / 20.0).clamp(MIN_SPEED, MAX_SPEED);
        if speed != self.speed {
            let at = self.position_ms();
            self.speed = speed;
            self.stretcher.set_speed(f64::from(speed));
            // Start from the heard position so the change is immediate.
            if self.state != State::Empty {
                self.seek(at);
            }
        }
    }

    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// Gain for what is heard, 0.0–1.0 (lowered while a navigation prompt speaks, say).
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    /// Start (or with `None`, cancel) the basic sleep timer: pause after this much playing time.
    pub fn set_sleep_timer(&mut self, ms: Option<u64>) {
        self.sleep_left_ms = ms.map(|m| m as f64);
    }

    /// Jump to `ms` in the whole book.
    pub fn seek(&mut self, ms: u64) {
        if self.book.tracks.is_empty() {
            return;
        }
        let ms = ms.min(self.book.duration_ms());
        let (track, in_track) = self.book.locate(ms);
        self.seek_track(track, in_track);
        if self.state == State::Ended {
            self.state = State::Paused;
        }
    }

    pub fn skip(&mut self, forward: bool) {
        let at = self.position_ms();
        self.seek(if forward {
            at.saturating_add(SKIP_MS)
        } else {
            at.saturating_sub(SKIP_MS)
        });
    }

    pub fn next_chapter(&mut self) {
        let at = self.position_ms();
        if let Some(c) = self.book.chapters.iter().find(|c| c.start_ms > at + 500) {
            self.seek(c.start_ms);
        }
    }

    /// Back to the start of this chapter, or to the previous one if just past the start.
    pub fn previous_chapter(&mut self) {
        let at = self.position_ms();
        let Some(i) = self.book.chapter_at(at) else {
            self.seek(0);
            return;
        };
        let start = self.book.chapters[i].start_ms;
        if at.saturating_sub(start) < RESTART_GRACE_MS && i > 0 {
            self.seek(self.book.chapters[i - 1].start_ms);
        } else {
            self.seek(start);
        }
    }

    pub fn go_to_chapter(&mut self, index: usize) {
        if let Some(c) = self.book.chapters.get(index) {
            let start = c.start_ms;
            self.seek(start);
        }
    }

    fn seek_track(&mut self, track: usize, ms: u64) {
        self.pending.clear();
        self.pending_at = 0;
        self.stretcher.reset();
        self.resampler.reset();
        if self.track != track || self.source.is_none() {
            self.source = None;
            self.track = track;
            self.open_current();
        }
        self.source_frames = 0;
        self.source_base_ms = 0;
        if let Some(src) = &mut self.source {
            match src.seek(ms) {
                Ok(landed) => self.source_base_ms = landed,
                Err(e) => self.error = Some(e.to_string()),
            }
        }
    }

    fn open_current(&mut self) {
        match self.opener.open(self.track) {
            Ok(src) => {
                self.resampler =
                    Resampler::new(src.sample_rate(), self.out_rate, self.out_channels);
                // Learn the real duration when the book only had an estimate.
                if let Some(d) = src.duration_ms()
                    && let Some(t) = self.book.tracks.get_mut(self.track)
                    && t.duration_ms == 0
                {
                    t.duration_ms = d;
                }
                self.source = Some(src);
                self.error = None;
            }
            Err(e) => {
                self.error = Some(format!("Track {}: {e}", self.track + 1));
                self.source = None;
            }
        }
    }

    /// Output samples buffered but not yet played, expressed as source time.
    fn latency_ms(&self) -> f64 {
        let pending_frames = (self.pending.len() - self.pending_at) / self.out_channels;
        let out_ms = pending_frames as f64 * 1000.0 / f64::from(self.out_rate);
        let stretch_ms =
            self.stretcher.buffered_frames() as f64 * 1000.0 / f64::from(self.out_rate);
        out_ms * f64::from(self.speed) + stretch_ms
    }

    fn track_position_ms(&self) -> u64 {
        let rate = self
            .source
            .as_ref()
            .map(|s| s.sample_rate())
            .unwrap_or(self.out_rate);
        let decoded =
            self.source_base_ms as f64 + self.source_frames as f64 * 1000.0 / f64::from(rate);
        (decoded - self.latency_ms()).max(0.0) as u64
    }

    /// Position in the whole book, as heard.
    pub fn position_ms(&self) -> u64 {
        if self.state == State::Ended {
            return self.book.duration_ms();
        }
        self.book.track_start_ms(self.track) + self.track_position_ms()
    }

    pub fn status(&self) -> Status {
        let position_ms = self.position_ms();
        Status {
            state: self.state,
            position_ms,
            duration_ms: self.book.duration_ms(),
            track: self.track,
            track_position_ms: self.track_position_ms(),
            chapter: self.book.chapter_at(position_ms),
            speed: self.speed,
            sleep_left_ms: self.sleep_left_ms.map(|m| m as u64),
            error: self.error.clone(),
            buffering: self.state == State::Playing
                && self.source.as_ref().is_some_and(|s| s.buffering()),
        }
    }

    pub fn chapters(&self) -> &[Chapter] {
        &self.book.chapters
    }

    /// Fill `out` (interleaved, at the output format) with what should be heard next. Silence
    /// when paused.
    pub fn render(&mut self, out: &mut [f32]) {
        let frames = out.len() / self.out_channels;
        if self.state != State::Playing {
            out.fill(0.0);
            return;
        }
        let mut written = 0;
        while written < out.len() {
            if self.pending_at >= self.pending.len() {
                self.pending.clear();
                self.pending_at = 0;
                if !self.fill() {
                    // End of the book.
                    self.state = State::Ended;
                    break;
                }
                continue;
            }
            let n = (out.len() - written).min(self.pending.len() - self.pending_at);
            out[written..written + n]
                .copy_from_slice(&self.pending[self.pending_at..self.pending_at + n]);
            self.pending_at += n;
            written += n;
        }
        out[written..].fill(0.0);
        if self.volume < 1.0 {
            for x in &mut out[..written] {
                *x *= self.volume;
            }
        }

        if let Some(left) = &mut self.sleep_left_ms {
            *left -= frames as f64 * 1000.0 / f64::from(self.out_rate);
            if *left <= 0.0 {
                self.sleep_left_ms = None;
                self.state = State::Paused;
                self.slept = true;
            }
        }
    }

    /// Decode more audio into `pending`. False at the end of the last track.
    fn fill(&mut self) -> bool {
        for _ in 0..16 {
            let Some(src) = &mut self.source else {
                if !self.next_track() {
                    return false;
                }
                continue;
            };
            self.scratch.clear();
            // A source that streams learns its real format once it's open.
            let rate = src.sample_rate();
            if rate != self.resampler.from_rate() {
                self.resampler = Resampler::new(rate, self.out_rate, self.out_channels);
            }
            let src_channels = src.channels();
            match src.read(&mut self.scratch) {
                Ok(true) => {
                    self.source_frames += (self.scratch.len() / src_channels.max(1)) as u64;
                    let mut mapped = Vec::with_capacity(self.scratch.len());
                    map_channels(&self.scratch, src_channels, self.out_channels, &mut mapped);
                    let mut resampled = Vec::with_capacity(mapped.len());
                    self.resampler.process(&mapped, &mut resampled);
                    self.stretcher.process(&resampled, &mut self.pending);
                    if !self.pending.is_empty() {
                        return true;
                    }
                }
                Ok(false) => {
                    if !self.next_track() {
                        return false;
                    }
                }
                Err(e) => {
                    self.error = Some(format!("Track {}: {e}", self.track + 1));
                    if !self.next_track() {
                        return false;
                    }
                }
            }
        }
        // Nothing came out of several reads (a silent stretch being buffered): play silence
        // briefly rather than block the sound card.
        self.pending
            .extend(std::iter::repeat_n(0.0, 256 * self.out_channels));
        true
    }

    fn next_track(&mut self) -> bool {
        if self.track + 1 >= self.book.tracks.len() {
            return false;
        }
        // Record the real length of the finished track if it was only estimated.
        let rate = self
            .source
            .as_ref()
            .map(|s| s.sample_rate())
            .unwrap_or(self.out_rate);
        let played = self.source_base_ms + self.source_frames * 1000 / u64::from(rate);
        if let Some(t) = self.book.tracks.get_mut(self.track)
            && t.duration_ms == 0
        {
            t.duration_ms = played;
        }
        self.track += 1;
        self.source = None;
        self.source_frames = 0;
        self.source_base_ms = 0;
        self.resampler.reset();
        self.open_current();
        true
    }
}
