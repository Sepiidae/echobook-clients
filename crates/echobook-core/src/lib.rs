//! Shared core for the EchoBook desktop and mobile apps.
//!
//! Native clients are **read-only**: they browse, read, listen and download to an offline cache.
//! The only things they write to the server are reading/listening progress, bookmarks and device
//! registration. Uploads and metadata edits belong to the web client.

pub mod date;
pub mod features;
pub mod license;
pub mod meta;

/// The `/api/v1` major version this build speaks.
pub const SUPPORTED_API: u32 = 1;
