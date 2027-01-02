//! Audiobookshelf's JSON, as the server's `toOldJSON*` methods write it (ABS 2.26 to 3.0.1).
//! Only what the read-only clients use. Every field is optional or defaulted, because ABS adds
//! and drops fields between versions and we'd rather show a book with a missing detail than fail.

use serde::{Deserialize, Serialize};

use crate::secret::Secret;

/// `GET /status` (no sign-in needed).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Status {
    pub app: Option<String>,
    pub server_version: Option<String>,
    pub is_init: Option<bool>,
    pub auth_methods: Vec<String>,
}

/// `POST /login`.
#[derive(Debug, Serialize)]
pub struct LoginRequest<'a> {
    pub username: &'a str,
    pub password: &'a Secret,
}

/// `POST /login` and `POST /auth/refresh`: the user, with tokens when `x-return-tokens` (or
/// `x-refresh-token`) was sent.
#[derive(Debug, Deserialize)]
pub struct LoginResponse {
    pub user: User,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct User {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub access_token: Option<Secret>,
    pub refresh_token: Option<Secret>,
    pub media_progress: Vec<Progress>,
    pub bookmarks: Vec<Bookmark>,
}

/// `GET /api/libraries`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Libraries {
    pub libraries: Vec<Library>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Library {
    pub id: String,
    pub name: String,
    pub media_type: Option<String>,
    pub created_at: Option<i64>,
}

/// A paged list: library items, authors, series, collections.
#[derive(Debug, Deserialize)]
#[serde(bound = "T: Deserialize<'de>", default)]
pub struct Paged<T> {
    /// `authors` is what ABS before 2.18 called `results` for the authors list.
    #[serde(alias = "authors")]
    pub results: Vec<T>,
    pub total: Option<usize>,
}

impl<T> Default for Paged<T> {
    fn default() -> Self {
        Self {
            results: Vec::new(),
            total: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LibraryItem {
    pub id: String,
    pub library_id: String,
    pub media_type: Option<String>,
    pub media: Media,
    pub library_files: Vec<LibraryFile>,
    pub user_media_progress: Option<Progress>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Media {
    pub metadata: Metadata,
    pub cover_path: Option<String>,
    pub duration: Option<f64>,
    pub num_tracks: Option<u32>,
    pub num_audio_files: Option<u32>,
    /// Minified items: the ebook's format, if there is one.
    pub ebook_format: Option<String>,
    pub audio_files: Vec<AudioFile>,
    pub chapters: Vec<Chapter>,
    pub ebook_file: Option<EbookFile>,
    pub tracks: Vec<AudioTrack>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Metadata {
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub author_name: Option<String>,
    pub narrator_name: Option<String>,
    pub series_name: Option<String>,
    pub authors: Vec<Named>,
    pub narrators: Vec<String>,
    pub series: Vec<SeriesRef>,
    pub description: Option<String>,
    pub publisher: Option<String>,
    pub published_year: Option<String>,
    pub published_date: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Named {
    pub id: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SeriesRef {
    pub id: Option<String>,
    pub name: String,
    pub sequence: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FileMetadata {
    pub filename: Option<String>,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioFile {
    pub index: Option<i64>,
    pub ino: String,
    pub duration: Option<f64>,
    pub mime_type: Option<String>,
    pub exclude: bool,
    pub metadata: FileMetadata,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EbookFile {
    pub ino: String,
    pub ebook_format: Option<String>,
    pub metadata: FileMetadata,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LibraryFile {
    pub ino: String,
    pub file_type: Option<String>,
    pub metadata: FileMetadata,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Chapter {
    pub start: f64,
    pub end: f64,
    pub title: String,
}

/// A track in a play session (and in expanded items' `media.tracks`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioTrack {
    pub index: Option<i64>,
    pub start_offset: f64,
    pub duration: f64,
    pub title: Option<String>,
    pub content_url: String,
    pub mime_type: Option<String>,
    pub metadata: FileMetadata,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Progress {
    pub library_item_id: String,
    pub episode_id: Option<String>,
    pub duration: f64,
    pub progress: f64,
    pub current_time: f64,
    pub is_finished: bool,
    pub ebook_location: Option<String>,
    pub ebook_progress: Option<f64>,
    pub last_update: i64,
    /// Taken off "Continue listening" (the server clears this when the progress changes).
    pub hide_from_continue_listening: bool,
}

/// `GET /api/me/items-in-progress`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ItemsInProgress {
    pub library_items: Vec<LibraryItem>,
}

/// `PATCH /api/me/progress/:id`. Absent fields are left alone by the server.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_time: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_finished: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ebook_location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ebook_progress: Option<f64>,
    /// When the change was made; the server keeps it as the progress's `lastUpdate`.
    pub last_update: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Bookmark {
    pub library_item_id: String,
    pub title: String,
    pub time: f64,
    pub created_at: i64,
}

#[derive(Debug, Serialize)]
pub struct BookmarkRequest<'a> {
    pub time: f64,
    pub title: &'a str,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Author {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub num_books: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Series {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub books: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Collection {
    pub id: String,
    pub library_id: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub books: Vec<LibraryItem>,
}

/// `GET /api/libraries/:id/search`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Search {
    pub book: Vec<SearchBook>,
    pub series: Vec<SearchSeries>,
    pub authors: Vec<Author>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchBook {
    pub library_item: LibraryItem,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SearchSeries {
    pub series: Series,
    pub books: Vec<serde_json::Value>,
}

/// `POST /api/items/:id/play`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayRequest<'a> {
    pub device_info: DeviceInfo<'a>,
    pub force_direct_play: bool,
    pub force_transcode: bool,
    pub supported_mime_types: &'a [&'a str],
    pub media_player: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo<'a> {
    pub device_id: &'a str,
    pub client_name: &'a str,
    pub client_version: &'a str,
    pub manufacturer: &'a str,
    pub model: &'a str,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlaybackSession {
    pub id: String,
    pub library_item_id: String,
    pub episode_id: Option<String>,
    pub display_title: Option<String>,
    pub display_author: Option<String>,
    pub duration: f64,
    /// 0 direct play, 1 direct stream, 2 transcode (HLS), 3 local.
    pub play_method: Option<u8>,
    pub current_time: f64,
    pub chapters: Vec<Chapter>,
    pub audio_tracks: Vec<AudioTrack>,
}

/// `POST /api/session/:id/sync` and `/close`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncRequest {
    pub current_time: f64,
    pub time_listened: f64,
    pub duration: f64,
}
