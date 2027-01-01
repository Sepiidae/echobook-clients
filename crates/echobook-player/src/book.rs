//! An audiobook as the player sees it: tracks (files) in order and chapters on one timeline.

use std::path::{Path, PathBuf};

use crate::engine::Opener;
use crate::error::{PlayerError, Result};
use crate::mp4;
use crate::source::{FileSource, PcmSource};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub path: PathBuf,
    pub title: String,
    /// 0 when unknown (learnt while playing).
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chapter {
    pub title: String,
    /// Start on the whole book's timeline.
    pub start_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioBook {
    pub title: String,
    pub author: Option<String>,
    pub tracks: Vec<Track>,
    /// Sorted by start. Never empty for a loaded book: without markers, each track is a chapter.
    pub chapters: Vec<Chapter>,
}

impl AudioBook {
    /// Read the files' lengths, tags and chapter markers. Files are played in the order given.
    pub fn open(paths: &[PathBuf]) -> Result<(Self, FileOpener)> {
        if paths.is_empty() {
            return Err(PlayerError::Unsupported("an empty list of files".into()));
        }
        let mut book = AudioBook::default();
        let mut per_file: Vec<Vec<mp4::FileChapter>> = Vec::new();
        for path in paths {
            let src = FileSource::open(path)?;
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if book.title.is_empty() {
                book.title = src
                    .tags
                    .album
                    .clone()
                    .or(src.tags.title.clone())
                    .unwrap_or_default();
            }
            if book.author.is_none() {
                book.author = src.tags.artist.clone();
            }
            book.tracks.push(Track {
                path: path.clone(),
                title: src.tags.title.clone().unwrap_or(stem),
                duration_ms: src.duration_ms().unwrap_or(0),
            });
            per_file.push(file_chapters(path));
        }
        if book.title.is_empty() {
            book.title = book.tracks[0].title.clone();
        }
        book.build_chapters(per_file);
        let opener = FileOpener {
            paths: paths.to_vec(),
        };
        Ok((book, opener))
    }

    /// Chapters from each file's markers, or one per file.
    pub fn build_chapters(&mut self, per_file: Vec<Vec<mp4::FileChapter>>) {
        self.chapters.clear();
        for (i, markers) in per_file.into_iter().enumerate() {
            let base = self.track_start_ms(i);
            if markers.is_empty() {
                self.chapters.push(Chapter {
                    title: self.tracks[i].title.clone(),
                    start_ms: base,
                });
            } else {
                for m in markers {
                    self.chapters.push(Chapter {
                        title: m.title,
                        start_ms: base + m.start_ms,
                    });
                }
            }
        }
        self.chapters.sort_by_key(|c| c.start_ms);
    }

    pub fn duration_ms(&self) -> u64 {
        self.tracks.iter().map(|t| t.duration_ms).sum()
    }

    pub fn track_start_ms(&self, track: usize) -> u64 {
        self.tracks.iter().take(track).map(|t| t.duration_ms).sum()
    }

    /// The track and position in it for a position in the book.
    pub fn locate(&self, ms: u64) -> (usize, u64) {
        let mut start = 0;
        for (i, t) in self.tracks.iter().enumerate() {
            if ms < start + t.duration_ms || i + 1 == self.tracks.len() {
                return (i, ms.saturating_sub(start));
            }
            start += t.duration_ms;
        }
        (0, 0)
    }

    pub fn chapter_at(&self, ms: u64) -> Option<usize> {
        let i = self.chapters.partition_point(|c| c.start_ms <= ms);
        i.checked_sub(1)
    }
}

fn file_chapters(path: &Path) -> Vec<mp4::FileChapter> {
    let is_mp4 = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "m4b" | "m4a" | "mp4" | "aac"
        )
    });
    if !is_mp4 {
        return Vec::new();
    }
    match std::fs::File::open(path) {
        Ok(f) => mp4::chapters(&mut std::io::BufReader::new(f)),
        Err(_) => Vec::new(),
    }
}

/// Opens the book's files with symphonia.
#[derive(Debug, Clone)]
pub struct FileOpener {
    pub paths: Vec<PathBuf>,
}

impl Opener for FileOpener {
    fn open(&self, track: usize) -> Result<Box<dyn PcmSource>> {
        let path = self
            .paths
            .get(track)
            .ok_or_else(|| PlayerError::Io(format!("no track {}", track + 1)))?;
        Ok(Box::new(FileSource::open(path)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> AudioBook {
        let mut b = AudioBook {
            tracks: vec![
                Track {
                    path: "a".into(),
                    title: "A".into(),
                    duration_ms: 1000,
                },
                Track {
                    path: "b".into(),
                    title: "B".into(),
                    duration_ms: 2000,
                },
            ],
            ..Default::default()
        };
        b.build_chapters(vec![
            vec![],
            vec![
                mp4::FileChapter {
                    title: "B1".into(),
                    start_ms: 0,
                },
                mp4::FileChapter {
                    title: "B2".into(),
                    start_ms: 1500,
                },
            ],
        ]);
        b
    }

    #[test]
    fn timeline() {
        let b = book();
        assert_eq!(b.duration_ms(), 3000);
        assert_eq!(b.locate(0), (0, 0));
        assert_eq!(b.locate(999), (0, 999));
        assert_eq!(b.locate(1000), (1, 0));
        assert_eq!(b.locate(9999), (1, 8999));
        let titles: Vec<_> = b
            .chapters
            .iter()
            .map(|c| (c.title.as_str(), c.start_ms))
            .collect();
        assert_eq!(titles, [("A", 0), ("B1", 1000), ("B2", 2500)]);
        assert_eq!(b.chapter_at(2499), Some(1));
        assert_eq!(b.chapter_at(2500), Some(2));
    }
}
