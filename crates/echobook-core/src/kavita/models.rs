//! Kavita's JSON (camelCase, as ASP.NET writes it). Only what the read-only clients use. Every
//! field is defaulted, because Kavita adds and drops fields between versions and we'd rather show
//! a book with a missing detail than fail.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::secret::Secret;

/// `POST api/Account/login`.
#[derive(Debug, Serialize)]
pub struct LoginRequest<'a> {
    pub username: &'a str,
    pub password: &'a Secret,
}

/// `UserDto`: from `POST api/Account/login`, `POST api/Plugin/authenticate` and `GET api/Account`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub email: Option<String>,
    /// The JWT for `Authorization: Bearer`.
    pub token: Option<Secret>,
    /// The user's API key (the OPDS key in newer versions).
    pub api_key: Option<Secret>,
    pub kavita_version: Option<String>,
}

/// `LibraryDto`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LibraryDto {
    pub id: i64,
    pub name: Option<String>,
    /// `LibraryType`: a number (0 Manga, 1 Comic, 2 Book, 3 Image, 4 Light novel, 5 Comic), or
    /// its name on servers that write enums as strings.
    #[serde(rename = "type")]
    pub kind: Value,
}

/// `SeriesDto`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SeriesDto {
    pub id: i64,
    pub name: Option<String>,
    pub localized_name: Option<String>,
    pub pages: i64,
    pub pages_read: i64,
    /// `MangaFormat`: 0 Image, 1 Archive, 2 Unknown, 3 EPUB, 4 PDF.
    pub format: Value,
    pub library_id: i64,
}

/// `SeriesMetadataDto`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SeriesMetadata {
    pub summary: Option<String>,
    pub writers: Vec<Person>,
    pub publishers: Vec<Person>,
    pub release_year: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Person {
    pub name: String,
}

/// `VolumeDto`, with its chapters.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VolumeDto {
    pub id: i64,
    pub name: String,
    pub min_number: f64,
    pub series_id: i64,
    pub chapters: Vec<ChapterDto>,
}

/// `ChapterDto`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChapterDto {
    pub id: i64,
    pub range: String,
    pub is_special: bool,
    pub title: String,
    pub title_name: String,
    pub pages: i64,
    pub pages_read: i64,
    pub volume_id: i64,
    pub volume_title: String,
    pub summary: Option<String>,
    pub files: Vec<MangaFileDto>,
    pub writers: Vec<Person>,
    pub publishers: Vec<Person>,
    pub last_reading_progress_utc: Option<String>,
}

/// `MangaFileDto`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MangaFileDto {
    pub id: i64,
    pub file_path: String,
    pub pages: i64,
    pub bytes: u64,
    pub format: Value,
    pub extension: Option<String>,
}

/// `ProgressDto`: read from `GET api/Reader/get-progress` and sent to `POST api/Reader/progress`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProgressDto {
    pub volume_id: i64,
    pub chapter_id: i64,
    pub page_num: i64,
    pub series_id: i64,
    pub library_id: i64,
    pub book_scroll_id: Option<String>,
    #[serde(skip_serializing)]
    pub last_modified_utc: Option<String>,
}

/// `AppUserCollectionDto` (0.8) or `CollectionTagDto` (0.7).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CollectionDto {
    pub id: i64,
    pub title: String,
    pub summary: Option<String>,
    pub item_count: Option<i64>,
}

/// `SearchResultGroupDto`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchResults {
    pub series: Vec<SearchSeries>,
}

/// `SearchResultDto`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchSeries {
    pub series_id: i64,
    pub name: String,
    pub localized_name: Option<String>,
    pub format: Value,
    pub library_id: i64,
}

/// The `Pagination` response header.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PaginationHeader {
    pub total_items: usize,
}

/// One statement of a `SeriesFilterV2Dto`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterStatement {
    /// `FilterComparison.Equal` = 0.
    pub comparison: u8,
    /// `SeriesFilterField.Libraries` = 19.
    pub field: u8,
    pub value: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SortOptions {
    /// `SortField.SortName` = 1.
    pub sort_field: u8,
    pub is_ascending: bool,
}

/// `SeriesFilterV2Dto`: the series in one library, by sort name.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesFilter {
    pub id: i64,
    pub name: Option<String>,
    pub statements: Vec<FilterStatement>,
    /// `FilterCombination.And` = 1.
    pub combination: u8,
    pub sort_options: SortOptions,
    pub limit_to: i64,
}

impl SeriesFilter {
    pub fn library(library_id: i64) -> Self {
        Self {
            id: 0,
            name: None,
            statements: vec![FilterStatement {
                comparison: 0,
                field: 19,
                value: library_id.to_string(),
            }],
            combination: 1,
            sort_options: SortOptions {
                sort_field: 1,
                is_ascending: true,
            },
            limit_to: 0,
        }
    }
}
