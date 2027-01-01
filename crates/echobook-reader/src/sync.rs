//! Read-along: the sync map that ties audio time to text (ADR 0005), built from an EPUB 3 Media
//! Overlay (SMIL) or from EchoBook's generated `alignment.json`.
//!
//! Audio positions are `(track, ms)` where tracks are the audio files in the order
//! [`SyncMap::tracks`] gives; text positions are spine index + character range, as in
//! [`TextLocator`].

use std::collections::HashMap;

use echobook_core::locator::{AudioPosition, TextLocator};
use serde::Deserialize;

use crate::archive::{parent_dir, resolve_href};
use crate::dom;
use crate::epub::Epub;
use crate::error::{ReaderError, Result};

/// Where a sync map came from, best first (ARCHITECTURE §2.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncSource {
    /// The book's own Media Overlays: exact.
    MediaOverlay,
    /// EchoBook's generated audiobook: exact.
    Generated,
}

impl SyncSource {
    /// How the UI describes the precision.
    pub fn describe(self) -> &'static str {
        match self {
            SyncSource::MediaOverlay => "Synced by the book's own narration markers (exact)",
            SyncSource::Generated => "Synced from EchoBook's generated narration (exact)",
        }
    }
}

/// One stretch of narration and the text it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anchor {
    pub track: usize,
    pub start_ms: u64,
    pub end_ms: u64,
    pub spine: usize,
    /// Character range in the spine item's plain text.
    pub text_start: usize,
    pub text_end: usize,
}

impl Anchor {
    pub fn locator(&self) -> TextLocator {
        TextLocator::new(self.spine, self.text_start)
    }

    pub fn audio(&self) -> AudioPosition {
        AudioPosition {
            track: self.track,
            ms: self.start_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SyncMap {
    pub source: SyncSource,
    /// Sorted by (track, start).
    pub anchors: Vec<Anchor>,
    /// For Media Overlays: the audio files' entry names inside the EPUB, in track order.
    pub tracks: Vec<String>,
}

impl SyncMap {
    fn sorted(source: SyncSource, mut anchors: Vec<Anchor>, tracks: Vec<String>) -> Self {
        anchors.sort_by_key(|a| (a.track, a.start_ms));
        Self {
            source,
            anchors,
            tracks,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }

    /// The narration playing at `pos`. Between two anchors (a pause in the narration) the
    /// previous one stays current.
    pub fn at_audio(&self, pos: AudioPosition) -> Option<&Anchor> {
        let i = self
            .anchors
            .partition_point(|a| (a.track, a.start_ms) <= (pos.track, pos.ms));
        let a = self.anchors.get(i.checked_sub(1)?)?;
        (a.track == pos.track).then_some(a)
    }

    /// The narration for the text at `loc`: the anchor covering it, else the next one.
    pub fn at_text(&self, loc: TextLocator) -> Option<&Anchor> {
        self.anchors
            .iter()
            .filter(|a| {
                a.spine == loc.spine && a.text_start <= loc.offset && loc.offset < a.text_end
            })
            .min_by_key(|a| a.text_end - a.text_start)
            .or_else(|| {
                self.anchors
                    .iter()
                    .filter(|a| (a.spine, a.text_start) >= (loc.spine, loc.offset))
                    .min_by_key(|a| (a.spine, a.text_start))
            })
    }

    /// Build from the book's Media Overlays. Errors if it has none.
    pub fn from_media_overlays(book: &mut Epub) -> Result<Self> {
        let mut anchors = Vec::new();
        let mut tracks: Vec<String> = Vec::new();
        for spine in 0..book.spine.len() {
            let idref = book.spine[spine].idref.clone();
            let Some(smil_id) = book
                .manifest_item(&idref)
                .and_then(|m| m.media_overlay.clone())
            else {
                continue;
            };
            let Some(smil_href) = book.manifest_item(&smil_id).map(|m| m.href.clone()) else {
                continue;
            };
            let clips = parse_smil(&book.resource_text(&smil_href)?, &smil_href)?;
            if clips.is_empty() {
                continue;
            }
            let chapter = book.chapter(spine)?;
            for clip in clips {
                let Some(fragment) = &clip.fragment else {
                    continue;
                };
                // Clips are for this spine item; anything else is skipped.
                if !clip.text.is_empty() && clip.text != chapter.href {
                    continue;
                }
                let Some((text_start, text_end)) = chapter.range_of(fragment) else {
                    continue;
                };
                let track = match tracks.iter().position(|t| *t == clip.audio) {
                    Some(t) => t,
                    None => {
                        tracks.push(clip.audio.clone());
                        tracks.len() - 1
                    }
                };
                anchors.push(Anchor {
                    track,
                    start_ms: clip.begin_ms,
                    end_ms: clip.end_ms.max(clip.begin_ms),
                    spine,
                    text_start,
                    text_end: text_end.max(text_start + 1),
                });
            }
        }
        if anchors.is_empty() {
            return Err(ReaderError::Missing(
                "narration markers (Media Overlays)".into(),
            ));
        }
        Ok(Self::sorted(SyncSource::MediaOverlay, anchors, tracks))
    }

    /// Build from EchoBook's `alignment.json`. `audio_names` are the file names of the audio the
    /// user has, in play order: one file means the book's M4B (chapter starts from
    /// `m4b_start_ms`); several are matched to the chapters' MP3 names, or taken in order.
    pub fn from_alignment(
        book: &mut Epub,
        alignment: &Alignment,
        audio_names: &[String],
    ) -> Result<Self> {
        let single = audio_names.len() == 1;
        let mut anchors = Vec::new();
        let audible: Vec<&AlignedChapter> = alignment
            .chapters
            .iter()
            .filter(|c| !c.segments.is_empty())
            .collect();
        for (n, ch) in audible.iter().enumerate() {
            let Some(spine) = spine_for(book, ch) else {
                continue;
            };
            let (track, base) = if single {
                let Some(start) = ch.m4b_start_ms else {
                    continue;
                };
                (0, start)
            } else {
                let by_name = ch.mp3.as_deref().and_then(|mp3| {
                    let mp3 = mp3.rsplit('/').next().unwrap_or(mp3);
                    audio_names.iter().position(|a| a == mp3)
                });
                match by_name.or((n < audio_names.len()).then_some(n)) {
                    Some(t) => (t, 0),
                    None => continue,
                }
            };
            let chapter = book.chapter(spine)?;
            // If this app's plain text differs in length from the server's, scale the offsets.
            let scale = if ch.text_length > 0 && ch.text_length != chapter.chars {
                chapter.chars as f64 / ch.text_length as f64
            } else {
                1.0
            };
            for seg in ch.segments.iter().filter(|s| s.kind != "title") {
                let s = (seg.char_start as f64 * scale) as usize;
                let e = ((seg.char_end as f64 * scale) as usize).max(s + 1);
                anchors.push(Anchor {
                    track,
                    start_ms: base + seg.start_ms,
                    end_ms: base + seg.end_ms.max(seg.start_ms),
                    spine,
                    text_start: s.min(chapter.chars),
                    text_end: e.min(chapter.chars.max(1)),
                });
            }
        }
        if anchors.is_empty() {
            return Err(ReaderError::Malformed(
                "the alignment doesn't match this book or its audio".into(),
            ));
        }
        Ok(Self::sorted(SyncSource::Generated, anchors, Vec::new()))
    }
}

fn spine_for(book: &Epub, ch: &AlignedChapter) -> Option<usize> {
    if let Some(href) = ch.href.as_deref() {
        let path = href.split('#').next().unwrap_or(href);
        if let Some(i) = book.spine_index(path) {
            return Some(i);
        }
        // Relative to the package document, or just the file name.
        if let Some((full, _)) = resolve_href(parent_dir(&book.opf), path)
            && let Some(i) = book.spine_index(&full)
        {
            return Some(i);
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        if let Some(i) = book
            .spine
            .iter()
            .position(|s| s.href.rsplit('/').next() == Some(name))
        {
            return Some(i);
        }
        return None;
    }
    // No href: chapter n is the n-th spine item in reading order.
    let linear: Vec<usize> = (0..book.spine.len())
        .filter(|&i| book.spine[i].linear)
        .collect();
    linear.get(ch.index).copied()
}

/// EchoBook's `alignment.json` (echobook-server `tts/engine.py`, version 1). Fields this client
/// doesn't use are ignored.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Alignment {
    pub version: u32,
    #[serde(default)]
    pub m4b: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    pub chapters: Vec<AlignedChapter>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AlignedChapter {
    pub index: usize,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub href: Option<String>,
    #[serde(default)]
    pub text_length: usize,
    #[serde(default)]
    pub mp3: Option<String>,
    #[serde(default)]
    pub m4b_start_ms: Option<u64>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub segments: Vec<Segment>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Segment {
    /// `"text"` or `"title"` (a spoken chapter title, whose offsets index the title).
    pub kind: String,
    pub char_start: usize,
    pub char_end: usize,
    pub start_ms: u64,
    pub end_ms: u64,
}

impl Alignment {
    pub const SUPPORTED_VERSION: u32 = 1;

    pub fn parse(json: &[u8]) -> Result<Self> {
        let a: Alignment = serde_json::from_slice(json)
            .map_err(|e| ReaderError::Malformed(format!("alignment.json: {e}")))?;
        if a.version > Self::SUPPORTED_VERSION {
            return Err(ReaderError::Unsupported(format!(
                "alignment version {} (this app reads version {})",
                a.version,
                Self::SUPPORTED_VERSION
            )));
        }
        Ok(a)
    }
}

/// One `<par>` of a Media Overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clip {
    /// The text document's entry name (empty: the SMIL didn't say).
    pub text: String,
    pub fragment: Option<String>,
    /// The audio file's entry name.
    pub audio: String,
    pub begin_ms: u64,
    pub end_ms: u64,
}

/// Parse a SMIL Media Overlay document. `href` is its entry name (paths inside are relative).
pub fn parse_smil(xml: &str, href: &str) -> Result<Vec<Clip>> {
    let root = dom::parse(xml)?;
    let base = parent_dir(href);
    let mut clips = Vec::new();
    let mut last_end: HashMap<String, u64> = HashMap::new();
    for par in root.descendants().into_iter().filter(|e| e.is("par")) {
        let (Some(text), Some(audio)) = (par.child("text"), par.child("audio")) else {
            continue;
        };
        let Some((text_href, fragment)) = text.attr("src").and_then(|s| resolve_href(base, s))
        else {
            continue;
        };
        let Some((audio_href, _)) = audio.attr("src").and_then(|s| resolve_href(base, s)) else {
            continue;
        };
        let begin = audio
            .attr("clipBegin")
            .and_then(parse_clock)
            .unwrap_or_else(|| last_end.get(&audio_href).copied().unwrap_or(0));
        let end = audio.attr("clipEnd").and_then(parse_clock).unwrap_or(begin);
        last_end.insert(audio_href.clone(), end);
        clips.push(Clip {
            text: text_href,
            fragment,
            audio: audio_href,
            begin_ms: begin,
            end_ms: end,
        });
    }
    Ok(clips)
}

/// A SMIL clock value in milliseconds: `"1:02:03.5"`, `"02:03"`, `"4.25s"`, `"7500ms"`,
/// `"1.5min"`, `"1h"`, or plain seconds.
pub fn parse_clock(v: &str) -> Option<u64> {
    let v = v.trim();
    let secs = |s: &str| s.parse::<f64>().ok().filter(|x| x.is_finite() && *x >= 0.0);
    let ms = if v.contains(':') {
        let parts: Vec<&str> = v.split(':').collect();
        let (h, m, s) = match parts.as_slice() {
            [h, m, s] => (secs(h)?, secs(m)?, secs(s)?),
            [m, s] => (0.0, secs(m)?, secs(s)?),
            _ => return None,
        };
        (h * 3600.0 + m * 60.0 + s) * 1000.0
    } else if let Some(x) = v.strip_suffix("ms") {
        secs(x)?
    } else if let Some(x) = v.strip_suffix("min") {
        secs(x)? * 60_000.0
    } else if let Some(x) = v.strip_suffix('h') {
        secs(x)? * 3_600_000.0
    } else if let Some(x) = v.strip_suffix('s') {
        secs(x)? * 1000.0
    } else {
        secs(v)? * 1000.0
    };
    Some(ms.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_values() {
        assert_eq!(parse_clock("1.5s"), Some(1_500));
        assert_eq!(parse_clock("7500ms"), Some(7_500));
        assert_eq!(parse_clock("00:00:04.250"), Some(4_250));
        assert_eq!(parse_clock("0:00:07.5"), Some(7_500));
        assert_eq!(parse_clock("02:03"), Some(123_000));
        assert_eq!(parse_clock("1.5min"), Some(90_000));
        assert_eq!(parse_clock("1h"), Some(3_600_000));
        assert_eq!(parse_clock("4.25"), Some(4_250));
        assert_eq!(parse_clock("-1s"), None);
        assert_eq!(parse_clock("abc"), None);
        assert_eq!(parse_clock("1:2:3:4"), None);
    }

    #[test]
    fn lookups_in_both_directions() {
        let a = |track, start_ms, end_ms, spine, text_start, text_end| Anchor {
            track,
            start_ms,
            end_ms,
            spine,
            text_start,
            text_end,
        };
        let map = SyncMap::sorted(
            SyncSource::Generated,
            vec![
                a(1, 0, 1000, 2, 0, 10),
                a(0, 1000, 2000, 0, 12, 20),
                a(0, 0, 900, 0, 0, 10),
            ],
            Vec::new(),
        );
        let at = |track, ms| {
            map.at_audio(AudioPosition { track, ms })
                .map(|a| a.text_start)
        };
        assert_eq!(at(0, 0), Some(0));
        assert_eq!(at(0, 950), Some(0), "a pause keeps the last sentence");
        assert_eq!(at(0, 1500), Some(12));
        assert_eq!(at(1, 10), Some(0));
        assert_eq!(
            map.at_audio(AudioPosition { track: 1, ms: 5 })
                .unwrap()
                .spine,
            2
        );
        assert_eq!(map.at_text(TextLocator::new(0, 15)).unwrap().start_ms, 1000);
        assert_eq!(
            map.at_text(TextLocator::new(0, 11)).unwrap().start_ms,
            1000,
            "a gap: the next one"
        );
        assert_eq!(map.at_text(TextLocator::new(1, 0)).unwrap().spine, 2);
        assert!(map.at_text(TextLocator::new(3, 0)).is_none());
    }
}
