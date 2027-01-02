//! The parts of Jellyfin's JSON that EchoBook reads. Jellyfin writes PascalCase names and leaves
//! out nulls, but lists may still come as `null`, so every list and map tolerates that.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};

use crate::secret::Secret;

/// A `null` (or missing) value as the type's default.
fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// `GET System/Info/Public`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct PublicSystemInfo {
    pub version: Option<String>,
    pub product_name: Option<String>,
    pub startup_wizard_completed: Option<bool>,
}

/// `POST Users/AuthenticateByName`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct AuthenticationResult {
    pub user: Option<UserDto>,
    pub access_token: Option<Secret>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct UserDto {
    pub id: String,
    pub name: String,
}

/// A page of items (`GET Items`, `GET Users/{id}/Views`).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct ItemsResult {
    #[serde(deserialize_with = "null_default")]
    pub items: Vec<BaseItem>,
    pub total_record_count: Option<usize>,
}

/// `BaseItemDto`, the fields we use.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct BaseItem {
    pub id: String,
    pub name: Option<String>,
    /// `Book`, `AudioBook`, `Audio`, `MusicAlbum`, `Folder`, `CollectionFolder`…
    #[serde(rename = "Type")]
    pub kind: Option<String>,
    /// For libraries: `books`, `music`, `movies`…
    pub collection_type: Option<String>,
    pub parent_id: Option<String>,
    pub container: Option<String>,
    pub path: Option<String>,
    pub run_time_ticks: Option<i64>,
    #[serde(deserialize_with = "null_default")]
    pub people: Vec<Person>,
    pub album_artist: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub artists: Vec<String>,
    pub series_name: Option<String>,
    pub index_number: Option<i64>,
    #[serde(deserialize_with = "null_default")]
    pub image_tags: BTreeMap<String, String>,
    pub album_primary_image_tag: Option<String>,
    pub overview: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub chapters: Vec<Chapter>,
    #[serde(deserialize_with = "null_default")]
    pub media_sources: Vec<MediaSource>,
    #[serde(deserialize_with = "null_default")]
    pub studios: Vec<NameId>,
    pub premiere_date: Option<String>,
    pub production_year: Option<i32>,
    pub user_data: Option<UserData>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct Person {
    pub name: String,
    /// `Author`, `Writer`, `Narrator`, `Actor`… (a `PersonKind`).
    #[serde(rename = "Type")]
    pub kind: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct NameId {
    pub name: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct Chapter {
    pub start_position_ticks: i64,
    pub name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct MediaSource {
    pub container: Option<String>,
    pub path: Option<String>,
    pub size: Option<u64>,
}

/// The user's state for one item.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub(crate) struct UserData {
    pub playback_position_ticks: i64,
    pub played: bool,
    pub played_percentage: Option<f64>,
    pub last_played_date: Option<String>,
}
