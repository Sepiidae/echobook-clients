//! Positions in a book, in a form that can be saved locally now and sent to the server's progress
//! sync later (ARCHITECTURE §4 "Progress sync").
//!
//! Reflowable text (EPUB) is addressed like a much simplified EPUB CFI: the **spine index** and a
//! **character offset** into that spine item's plain text. The plain text is the chapter's block
//! texts (paragraphs, headings, list items) with whitespace collapsed, joined by a blank line, and
//! offsets count Unicode scalar values. That is the same convention as the server's generated
//! read-along alignment (`Chapter.source_text` in echobook-server), so the two line up.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// A place in reflowable text: spine item `spine`, character `offset` in its plain text.
///
/// Serialised compactly as `"<spine>:<offset>"` by [`fmt::Display`]/[`FromStr`], and as a
/// `{ "spine": n, "offset": n }` object by serde.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct TextLocator {
    pub spine: usize,
    pub offset: usize,
}

impl TextLocator {
    pub const fn new(spine: usize, offset: usize) -> Self {
        Self { spine, offset }
    }

    /// How far through the chapter this is, 0.0–1.0, given the chapter's length in characters.
    pub fn progression(&self, chapter_chars: usize) -> f32 {
        if chapter_chars == 0 {
            0.0
        } else {
            (self.offset.min(chapter_chars) as f32) / (chapter_chars as f32)
        }
    }
}

impl fmt::Display for TextLocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.spine, self.offset)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a text position: {0:?}")]
pub struct ParseLocatorError(pub String);

impl FromStr for TextLocator {
    type Err = ParseLocatorError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseLocatorError(s.chars().take(40).collect());
        let (spine, offset) = s.split_once(':').ok_or_else(err)?;
        Ok(Self {
            spine: spine.trim().parse().map_err(|_| err())?,
            offset: offset.trim().parse().map_err(|_| err())?,
        })
    }
}

/// A place in audio: track (file) `track`, `ms` milliseconds in.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct AudioPosition {
    pub track: usize,
    pub ms: u64,
}

/// Where the reader is in a book of any kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Position {
    /// Reflowable text (EPUB).
    Text(TextLocator),
    /// A fixed page (comics, PDFs), counted from 0.
    Page { page: usize },
    /// Audio.
    Audio(AudioPosition),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_locator_round_trips_as_string_and_json() {
        let loc = TextLocator::new(3, 1200);
        assert_eq!(loc.to_string(), "3:1200");
        assert_eq!("3:1200".parse::<TextLocator>().unwrap(), loc);
        assert!("3".parse::<TextLocator>().is_err());
        assert!("a:b".parse::<TextLocator>().is_err());
        let json = serde_json::to_string(&Position::Text(loc)).unwrap();
        assert_eq!(json, r#"{"type":"text","spine":3,"offset":1200}"#);
        assert_eq!(
            serde_json::from_str::<Position>(&json).unwrap(),
            Position::Text(loc)
        );
        let audio = Position::Audio(AudioPosition { track: 1, ms: 5 });
        let json = serde_json::to_string(&audio).unwrap();
        assert_eq!(serde_json::from_str::<Position>(&json).unwrap(), audio);
    }

    #[test]
    fn locators_order_by_spine_then_offset() {
        assert!(TextLocator::new(1, 900) < TextLocator::new(2, 0));
        assert!(TextLocator::new(2, 1) > TextLocator::new(2, 0));
        assert_eq!(TextLocator::new(0, 50).progression(100), 0.5);
        assert_eq!(TextLocator::new(0, 500).progression(100), 1.0);
        assert_eq!(TextLocator::new(0, 5).progression(0), 0.0);
    }
}
