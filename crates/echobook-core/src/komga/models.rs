//! Komga's JSON, as far as EchoBook reads it (Komga 1.x DTOs in
//! `komga/src/main/kotlin/org/gotson/komga/interfaces/api/rest/dto`). Every field has a default so
//! a newer server that adds or drops fields still decodes.

use serde::{Deserialize, Serialize};

/// A Spring Data page: `{content, totalElements, …}`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpringPage<T> {
    #[serde(default = "Vec::new")]
    pub content: Vec<T>,
    #[serde(default)]
    pub total_elements: usize,
}

/// `GET api/v1/claim` (anonymous).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimStatus {
    pub is_claimed: bool,
}

/// `GET actuator/info` (administrators only).
#[derive(Debug, Default, Deserialize)]
pub struct ActuatorInfo {
    #[serde(default)]
    pub build: Option<BuildInfo>,
}

#[derive(Debug, Default, Deserialize)]
pub struct BuildInfo {
    #[serde(default)]
    pub version: Option<String>,
}

/// `GET api/v2/users/me`.
#[derive(Debug, Default, Deserialize)]
pub struct User {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub email: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct LibraryDto {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub unavailable: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Book {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub series_id: String,
    #[serde(default)]
    pub series_title: String,
    #[serde(default)]
    pub library_id: String,
    /// The file name without its extension.
    #[serde(default)]
    pub name: String,
    /// The file's path (only its name for non-administrators).
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub media: Media,
    #[serde(default)]
    pub metadata: BookMetadata,
    #[serde(default)]
    pub read_progress: Option<ReadProgress>,
    #[serde(default)]
    pub oneshot: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Media {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub media_type: String,
    /// Pages for comics and PDFs; positions for EPUBs.
    #[serde(default)]
    pub pages_count: u32,
    /// `DIVINA` (comics), `PDF` or `EPUB`.
    #[serde(default)]
    pub media_profile: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookMetadata {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub number: String,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub authors: Vec<Author>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct Author {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub role: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadProgress {
    /// 1-based.
    #[serde(default)]
    pub page: u32,
    #[serde(default)]
    pub completed: bool,
    /// `yyyy-MM-ddTHH:mm:ssZ`, UTC.
    #[serde(default)]
    pub last_modified: Option<String>,
    #[serde(default)]
    pub read_date: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Series {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub books_count: Option<usize>,
    #[serde(default)]
    pub metadata: SeriesMetadata,
}

#[derive(Debug, Default, Deserialize)]
pub struct SeriesMetadata {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub summary: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadList {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub book_ids: Vec<String>,
}

/// `PATCH api/v1/books/{id}/read-progress`. `page` may be left out when `completed` is true;
/// `completed` left out is worked out by the server from the page.
#[derive(Debug, Serialize)]
pub struct ReadProgressUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed: Option<bool>,
}
