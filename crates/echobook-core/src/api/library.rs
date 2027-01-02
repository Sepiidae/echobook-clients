//! The library and reading parts of `/api/v1`: books, authors and series (`library.py` on the
//! server), and progress and bookmarks (`reading.py`, milestone M3). Unknown fields are ignored.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Someone credited on a book.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct PersonOut {
    /// The author id, for `/repos/{id}/books?author_id=`.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub sort_name: String,
    /// `author`, `narrator`, `editor`, `illustrator` or `translator`.
    pub role: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct SeriesRef {
    pub id: String,
    pub name: String,
    pub index: Option<f64>,
}

/// A book in a list: `GET /repos/{id}/books`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct BookOut {
    pub id: String,
    pub repo_id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub contributors: Vec<PersonOut>,
    #[serde(default)]
    pub series: Option<SeriesRef>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub published: Option<String>,
    /// `epub`, `m4b`, `mp3`…
    #[serde(default)]
    pub formats: Vec<String>,
    /// All the audio files together.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub has_cover: bool,
    #[serde(default)]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct BookPage {
    pub items: Vec<BookOut>,
    pub total: usize,
}

/// One of a book's files: `GET /books/{book_id}/files/{id}`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct BookFileOut {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub position: i64,
    pub format: String,
    #[serde(default)]
    pub media_type: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub page_count: Option<u64>,
    /// Audio: `{title, start, end}` in seconds from the start of this file.
    #[serde(default)]
    pub chapters: Vec<Value>,
    #[serde(default)]
    pub media_overlays: bool,
}

/// `GET /books/{id}`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct BookDetail {
    #[serde(flatten)]
    pub book: BookOut,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub publisher: Option<String>,
    #[serde(default)]
    pub subjects: Vec<String>,
    #[serde(default)]
    pub files: Vec<BookFileOut>,
}

/// An author (anyone credited) with how many books they have in the repo.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct AuthorOut {
    pub id: String,
    pub name: String,
    pub books: usize,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SeriesOut {
    pub id: String,
    pub name: String,
    pub books: usize,
}

/// `{items, total}`, as the author and series lists come.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ListPage<T> {
    pub items: Vec<T>,
    pub total: usize,
}

/// The user's place in a book: `GET /books/{id}/progress`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ProgressOut {
    pub book_id: String,
    #[serde(default)]
    pub file_id: Option<String>,
    /// A place, stored as the client sent it: `{type: epub, spine, char, total_progression}`,
    /// `{type: comic|pdf, page}` (1-based) or `{type: audio, file_id, ms}`.
    #[serde(default)]
    pub locator: Option<Value>,
    #[serde(default)]
    pub percent: f64,
    #[serde(default)]
    pub finished: bool,
    #[serde(default)]
    pub audio_file_id: Option<String>,
    #[serde(default)]
    pub audio_seconds: Option<f64>,
    #[serde(default)]
    pub audio_total_seconds: Option<f64>,
    /// How far through the text and the audio, each 0–1 (servers from #88 on).
    #[serde(default)]
    pub read_fraction: Option<f64>,
    #[serde(default)]
    pub listen_fraction: Option<f64>,
    /// When the book was taken off Continue (RFC 3339); any later progress clears it.
    #[serde(default)]
    pub hidden_at: Option<String>,
    #[serde(default)]
    pub device_name: String,
    /// Set by the server; sent back as `base_updated_at`.
    pub updated_at: String,
}

/// `PUT /books/{id}/progress`.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProgressIn {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    pub locator: Option<Value>,
    pub percent: f64,
    /// The `updated_at` this device last saw, or `None` the first time.
    pub base_updated_at: Option<String>,
    pub finished: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_file_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_total_seconds: Option<f64>,
}

/// The 409 answer to a stale progress write: the progress the server kept.
#[derive(Debug, Clone, Deserialize)]
pub struct ProgressConflict {
    pub current: ProgressOut,
}

/// A book in `GET /me/continue`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ContinueBook {
    pub id: String,
    pub repo_id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub contributors: Vec<PersonOut>,
    #[serde(default)]
    pub formats: Vec<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub has_cover: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ContinueOut {
    pub book: ContinueBook,
    pub progress: ProgressOut,
}

/// A bookmark or highlight: `/books/{id}/bookmarks`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct BookmarkOut {
    pub id: String,
    pub book_id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub locator: Option<Value>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub deleted: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct BookmarkIn {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    pub locator: Value,
    pub note: String,
}
