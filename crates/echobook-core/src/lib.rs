//! Shared core for the EchoBook desktop and mobile apps.
//!
//! Native clients are **read-only**: they browse, read, listen and download to an offline cache.
//! The only things they write to the server are reading/listening progress, bookmarks and device
//! registration. Uploads and metadata edits belong to the web client.

pub mod abs;
pub mod accounts;
pub mod api;
pub mod calibre;
pub mod credential;
pub mod date;
pub mod detect;
pub mod download;
pub mod echobook;
pub mod error;
pub mod features;
pub mod import;
pub mod jellyfin;
pub mod kavita;
pub mod komga;
pub mod license;
pub mod locator;
pub mod meta;
pub mod opds;
pub mod progress;
pub mod recents;
pub mod secret;
pub mod source;
pub mod storage;
pub mod store;
pub mod stream;
pub mod sync;
pub mod task;
pub mod update;

pub use error::{Error, Result};
pub use secret::Secret;

/// The `/api/v1` major version this build speaks.
pub const SUPPORTED_API: u32 = 1;
