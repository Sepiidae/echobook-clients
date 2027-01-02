//! The JSON calibre's content server answers with (`src/calibre/srv/ajax.py`). Every field is
//! optional or defaulted: calibre leaves out or nulls fields a book doesn't have.

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

/// `GET ajax/library-info`.
#[derive(Debug, Clone, Deserialize)]
pub struct LibraryInfo {
    pub library_map: BTreeMap<String, String>,
    #[serde(default)]
    pub default_library: Option<String>,
}

/// `GET ajax/search/{library_id}`.
#[derive(Debug, Clone, Deserialize)]
pub struct SearchResult {
    #[serde(default)]
    pub total_num: usize,
    #[serde(default)]
    pub book_ids: Vec<u64>,
}

/// One book from `ajax/books` or `ajax/book`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Book {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub authors: Option<Vec<String>>,
    #[serde(default)]
    pub series: Option<String>,
    #[serde(default)]
    pub series_index: Option<f64>,
    #[serde(default)]
    pub formats: Option<Vec<String>>,
    /// Keyed by lower-case format.
    #[serde(default)]
    pub format_metadata: Option<HashMap<String, FormatMeta>>,
    #[serde(default)]
    pub comments: Option<String>,
    #[serde(default)]
    pub publisher: Option<String>,
    #[serde(default)]
    pub pubdate: Option<String>,
    /// The cover's URL, when the book has one.
    #[serde(default)]
    pub cover: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FormatMeta {
    #[serde(default)]
    pub size: Option<u64>,
}

/// `GET ajax/category/{encoded_name}/{library_id}`.
#[derive(Debug, Clone, Deserialize)]
pub struct Category {
    #[serde(default)]
    pub total_num: Option<usize>,
    #[serde(default)]
    pub items: Vec<CategoryItem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CategoryItem {
    pub name: String,
    #[serde(default)]
    pub count: Option<usize>,
}
