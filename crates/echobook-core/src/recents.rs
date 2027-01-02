//! Recently opened local files and where the reader left off, saved as `recents.json` in the
//! app's data folder (written the same way as `accounts.json`: a temporary file, then a rename).
//!
//! This is local only. Progress sync with the server builds on the same [`Position`]s later.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::locator::{AudioPosition, Position};

/// How many recent items are kept.
pub const MAX_RECENTS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Epub,
    Comic,
    Pdf,
    Audio,
}

impl ItemKind {
    /// Guess the kind from a file name's extension.
    pub fn from_path(path: &Path) -> Option<ItemKind> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "epub" => ItemKind::Epub,
            "cbz" => ItemKind::Comic,
            "pdf" => ItemKind::Pdf,
            "mp3" | "m4b" | "m4a" | "mp4" | "aac" | "flac" | "ogg" | "oga" | "opus" | "wav" => {
                ItemKind::Audio
            }
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentItem {
    pub kind: ItemKind,
    /// The file that was opened. For audio split into one file per chapter, the first of
    /// [`RecentItem::audio`].
    pub path: PathBuf,
    pub title: String,
    #[serde(default)]
    pub author: Option<String>,
    /// Seconds since the Unix epoch.
    pub opened_at: u64,
    /// Where reading (or, for audio-only items, listening) left off.
    #[serde(default)]
    pub position: Option<Position>,
    /// Audio files that go with this item, in order: the tracks of an audiobook, or the narration
    /// of an ebook for read-along.
    #[serde(default)]
    pub audio: Vec<PathBuf>,
    #[serde(default)]
    pub audio_position: Option<AudioPosition>,
    /// An EchoBook `alignment.json` for read-along, if one was chosen.
    #[serde(default)]
    pub alignment: Option<PathBuf>,
    /// The book on a server this file was downloaded from, whose progress it keeps in sync.
    #[serde(default)]
    pub remote: Option<RemoteLink>,
    /// When `position` (or `audio_position`) last changed, in milliseconds since the Unix epoch.
    /// Compared with the server's progress: the latest update wins.
    #[serde(default)]
    pub changed_ms: Option<i64>,
}

/// A downloaded copy's book on a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteLink {
    /// The account's secure-store key (names the server and the user).
    pub account: String,
    pub item_id: String,
}

impl RecentItem {
    pub fn new(kind: ItemKind, path: PathBuf, title: String) -> Self {
        Self {
            kind,
            path,
            title,
            author: None,
            opened_at: now_secs(),
            position: None,
            audio: Vec::new(),
            audio_position: None,
            alignment: None,
            remote: None,
            changed_ms: None,
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Page colours for the reader. The colours themselves live in `echobook_ui::theme`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageTheme {
    #[default]
    Light,
    Dark,
    Sepia,
}

/// How a comic page is fitted to the screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComicFit {
    /// The whole page (or spread) is visible.
    #[default]
    Page,
    /// As wide as the screen; scroll down the page.
    Width,
    /// One image pixel per screen point.
    Original,
}

/// Basic reading settings. These are free: font size and page colours are what everyone needs to
/// read comfortably. Fonts, margins and spacing (`Feature::ReaderTypography`) are separate.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ReaderPrefs {
    /// Text size as a multiple of the normal size, 0.6–3.0.
    pub font_scale: f32,
    pub theme: PageTheme,
    pub comic_fit: ComicFit,
    /// Show two comic pages side by side.
    pub comic_spread: bool,
    /// The app's light or dark look. Kept here, with the other settings, so it survives a
    /// restart; files saved before it existed get the default (dark).
    #[serde(default)]
    pub app_theme: AppTheme,
    /// How much room books streamed from a server may take in the cache, in MB (0: no limit).
    /// Books downloaded on purpose don't count against it; see [`crate::storage`].
    #[serde(default = "default_budget")]
    pub cache_budget_mb: u64,
    /// On a metered network (mobile data), only fetch what is being listened to; the rest of the
    /// book waits for Wi-Fi.
    #[serde(default = "yes")]
    pub wifi_only: bool,
}

fn default_budget() -> u64 {
    crate::storage::DEFAULT_BUDGET_MB
}

fn yes() -> bool {
    true
}

/// The app's colour scheme, chosen in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppTheme {
    /// Follow the system's light or dark setting.
    System,
    Light,
    /// The first-run default, like the web app.
    #[default]
    Dark,
}

impl Default for ReaderPrefs {
    fn default() -> Self {
        Self {
            font_scale: 1.0,
            theme: PageTheme::Light,
            comic_fit: ComicFit::Page,
            comic_spread: false,
            app_theme: AppTheme::Dark,
            cache_budget_mb: default_budget(),
            wifi_only: true,
        }
    }
}

impl ReaderPrefs {
    pub const MIN_SCALE: f32 = 0.6;
    pub const MAX_SCALE: f32 = 3.0;

    pub fn with_font_scale(mut self, scale: f32) -> Self {
        self.font_scale = scale.clamp(Self::MIN_SCALE, Self::MAX_SCALE);
        self
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    #[serde(default)]
    items: Vec<RecentItem>,
    #[serde(default)]
    reader: ReaderPrefs,
}

/// The recent items, newest first.
#[derive(Debug)]
pub struct Recents {
    path: Option<PathBuf>,
    data: Data,
}

impl Recents {
    /// Read `recents.json` from `dir`. A missing or unreadable file means no recent items.
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("recents.json");
        let data = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path: Some(path),
            data,
        }
    }

    /// Kept in memory only (tests, or no data folder).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            data: Data::default(),
        }
    }

    pub fn list(&self) -> &[RecentItem] {
        &self.data.items
    }

    pub fn get(&self, path: &Path) -> Option<&RecentItem> {
        self.data.items.iter().find(|i| i.path == path)
    }

    /// Record that `item` was opened: it moves to the front. If the file was opened before, its
    /// saved positions and companions are kept unless `item` has its own.
    pub fn opened(&mut self, mut item: RecentItem) -> Result<&RecentItem> {
        if let Some(i) = self.data.items.iter().position(|x| x.path == item.path) {
            let old = self.data.items.remove(i);
            item.position = item.position.or(old.position);
            item.audio_position = item.audio_position.or(old.audio_position);
            if item.audio.is_empty() {
                item.audio = old.audio;
            }
            item.alignment = item.alignment.or(old.alignment);
            item.remote = item.remote.or(old.remote);
            item.changed_ms = item.changed_ms.or(old.changed_ms);
        }
        item.opened_at = item.opened_at.max(now_secs());
        self.data.items.insert(0, item);
        self.data.items.truncate(MAX_RECENTS);
        self.save()?;
        Ok(&self.data.items[0])
    }

    /// Change a saved item in place (a new position, say) and save. Does nothing for an item
    /// that isn't in the list.
    pub fn update(&mut self, path: &Path, change: impl FnOnce(&mut RecentItem)) -> Result<()> {
        let Some(item) = self.data.items.iter_mut().find(|i| i.path == path) else {
            return Ok(());
        };
        change(item);
        self.save()
    }

    pub fn prefs(&self) -> ReaderPrefs {
        self.data.reader
    }

    pub fn set_prefs(&mut self, prefs: ReaderPrefs) -> Result<()> {
        if prefs == self.data.reader {
            return Ok(());
        }
        self.data.reader = prefs;
        self.save()
    }

    pub fn remove(&mut self, path: &Path) -> Result<()> {
        self.data.items.retain(|i| i.path != path);
        self.save()
    }

    fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| Error::Storage(e.to_string()))?;
        }
        let json =
            serde_json::to_vec_pretty(&self.data).map_err(|e| Error::Storage(e.to_string()))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| Error::Storage(e.to_string()))?;
        std::fs::rename(&tmp, path).map_err(|e| Error::Storage(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::locator::TextLocator;

    #[test]
    fn kinds_from_extensions() {
        assert_eq!(
            ItemKind::from_path(Path::new("a/B.EPUB")),
            Some(ItemKind::Epub)
        );
        assert_eq!(
            ItemKind::from_path(Path::new("x.m4b")),
            Some(ItemKind::Audio)
        );
        assert_eq!(
            ItemKind::from_path(Path::new("x.cbz")),
            Some(ItemKind::Comic)
        );
        assert_eq!(ItemKind::from_path(Path::new("x.txt")), None);
    }

    #[test]
    fn positions_are_saved_and_reopening_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        let book = PathBuf::from("/books/a.epub");
        {
            let mut r = Recents::load(dir.path());
            r.opened(RecentItem::new(ItemKind::Epub, book.clone(), "A".into()))
                .unwrap();
            r.opened(RecentItem::new(
                ItemKind::Comic,
                "/books/b.cbz".into(),
                "B".into(),
            ))
            .unwrap();
            r.update(&book, |i| {
                i.position = Some(Position::Text(TextLocator::new(2, 40)))
            })
            .unwrap();
        }
        let mut r = Recents::load(dir.path());
        assert_eq!(r.list().len(), 2);
        assert_eq!(r.list()[0].title, "B");
        // Opening again moves it to the front and keeps the position.
        let item = r
            .opened(RecentItem::new(ItemKind::Epub, book.clone(), "A".into()))
            .unwrap();
        assert_eq!(item.position, Some(Position::Text(TextLocator::new(2, 40))));
        assert_eq!(r.list()[0].path, book);
        r.remove(&book).unwrap();
        assert_eq!(r.prefs().app_theme, AppTheme::Dark);
        r.set_prefs(ReaderPrefs {
            theme: PageTheme::Sepia,
            app_theme: AppTheme::Light,
            ..ReaderPrefs::default().with_font_scale(9.0)
        })
        .unwrap();
        let r = Recents::load(dir.path());
        assert_eq!(r.list().len(), 1);
        assert_eq!(r.prefs().theme, PageTheme::Sepia);
        assert_eq!(r.prefs().app_theme, AppTheme::Light);
        assert_eq!(r.prefs().font_scale, ReaderPrefs::MAX_SCALE);
    }

    #[test]
    fn settings_saved_before_the_app_theme_load() {
        let old =
            r#"{"font_scale": 1.5, "theme": "sepia", "comic_fit": "page", "comic_spread": false}"#;
        let prefs: ReaderPrefs = serde_json::from_str(old).unwrap();
        assert_eq!(prefs.app_theme, AppTheme::Dark);
        assert_eq!(prefs.font_scale, 1.5);
    }

    #[test]
    fn the_list_is_capped() {
        let mut r = Recents::in_memory();
        for n in 0..(MAX_RECENTS + 5) {
            r.opened(RecentItem::new(
                ItemKind::Epub,
                format!("/{n}.epub").into(),
                n.to_string(),
            ))
            .unwrap();
        }
        assert_eq!(r.list().len(), MAX_RECENTS);
        assert_eq!(r.list()[0].title, (MAX_RECENTS + 4).to_string());
    }
}
