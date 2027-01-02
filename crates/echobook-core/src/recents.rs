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
    /// How far through the text (or pages) the reader is, 0–1, when known.
    #[serde(default)]
    pub read_progress: Option<f32>,
    /// How far through the audio (an audiobook, or an ebook's narration) the listener is, 0–1,
    /// when known.
    #[serde(default)]
    pub listen_progress: Option<f32>,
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
            read_progress: None,
            listen_progress: None,
        }
    }

    /// Whether this is something to listen to, something to read, or (an ebook with its
    /// narration) both.
    pub fn listens(&self) -> bool {
        self.kind == ItemKind::Audio || !self.audio.is_empty()
    }

    pub fn reads(&self) -> bool {
        self.kind != ItemKind::Audio
    }
}

/// One book on the Continue shelf: every recent item that is the same book (the audiobook and
/// the ebook of one server item), the most recently opened first.
#[derive(Debug, Clone, PartialEq)]
pub struct ContinueBook {
    /// Indices into [`Recents::list`], newest first; never empty.
    pub items: Vec<usize>,
    pub title: String,
    pub author: Option<String>,
    pub remote: Option<RemoteLink>,
    pub listen_progress: Option<f32>,
    pub read_progress: Option<f32>,
    pub listens: bool,
    pub reads: bool,
}

/// The recent items grouped into books, most recently opened first. Items that name the same
/// server book go together; other files are books of their own.
pub fn continue_books(items: &[RecentItem]) -> Vec<ContinueBook> {
    let mut books: Vec<ContinueBook> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let same = item
            .remote
            .as_ref()
            .and_then(|link| books.iter_mut().find(|b| b.remote.as_ref() == Some(link)));
        let book = match same {
            Some(book) => {
                book.items.push(i);
                book
            }
            None => {
                books.push(ContinueBook {
                    items: vec![i],
                    title: item.title.clone(),
                    author: item.author.clone(),
                    remote: item.remote.clone(),
                    listen_progress: None,
                    read_progress: None,
                    listens: false,
                    reads: false,
                });
                books.last_mut().expect("just pushed")
            }
        };
        // The newest item's progress wins; older ones only fill gaps.
        book.listens |= item.listens();
        book.reads |= item.reads();
        book.listen_progress = book.listen_progress.or(item.listen_progress);
        book.read_progress = book.read_progress.or(item.read_progress);
        if book.author.is_none() {
            book.author = item.author.clone();
        }
    }
    books
}

/// A book taken off the Continue shelf on this device, until newer progress arrives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hidden {
    pub account: String,
    pub item_id: String,
    /// When it was hidden, in milliseconds since the Unix epoch.
    pub at_ms: i64,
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
    #[serde(default)]
    hidden: Vec<Hidden>,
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
            item.read_progress = item.read_progress.or(old.read_progress);
            item.listen_progress = item.listen_progress.or(old.listen_progress);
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

    /// Take a server book off the Continue shelf (see [`Recents::is_hidden`]).
    pub fn hide(&mut self, account: &str, item_id: &str, at_ms: i64) -> Result<()> {
        self.data
            .hidden
            .retain(|h| !(h.account == account && h.item_id == item_id));
        self.data.hidden.push(Hidden {
            account: account.into(),
            item_id: item_id.into(),
            at_ms,
        });
        self.save()
    }

    /// Put a hidden book back (undo).
    pub fn unhide(&mut self, account: &str, item_id: &str) -> Result<()> {
        let before = self.data.hidden.len();
        self.data
            .hidden
            .retain(|h| !(h.account == account && h.item_id == item_id));
        if self.data.hidden.len() == before {
            return Ok(());
        }
        self.save()
    }

    /// Whether a server book with progress last changed at `last_update_ms` stays off the
    /// Continue shelf: it was hidden, and hasn't moved on since.
    pub fn is_hidden(&self, account: &str, item_id: &str, last_update_ms: i64) -> bool {
        self.data
            .hidden
            .iter()
            .any(|h| h.account == account && h.item_id == item_id && last_update_ms <= h.at_ms)
    }

    /// Put items back exactly as they were (undoing a removal), keeping the list newest first.
    pub fn restore(&mut self, items: Vec<RecentItem>) -> Result<()> {
        for item in items {
            self.data.items.retain(|i| i.path != item.path);
            let at = self
                .data
                .items
                .iter()
                .position(|i| i.opened_at < item.opened_at)
                .unwrap_or(self.data.items.len());
            self.data.items.insert(at, item);
        }
        self.data.items.truncate(MAX_RECENTS);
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

    fn linked(kind: ItemKind, path: &str, id: &str) -> RecentItem {
        let mut item = RecentItem::new(kind, path.into(), "Ancillary Justice".into());
        item.remote = Some(RemoteLink {
            account: "acc".into(),
            item_id: id.into(),
        });
        item
    }

    #[test]
    fn a_books_audio_and_ebook_are_one_continue_book() {
        let mut audio = linked(ItemKind::Audio, "/c/li_1/a.m4b", "li_1");
        audio.listen_progress = Some(0.42);
        let mut ebook = linked(ItemKind::Epub, "/c/li_1/b.epub", "li_1");
        ebook.read_progress = Some(0.17);
        let other = linked(ItemKind::Epub, "/c/li_2/c.epub", "li_2");
        let local = RecentItem::new(ItemKind::Comic, "/books/d.cbz".into(), "D".into());
        let books = continue_books(&[audio, other, ebook, local]);
        assert_eq!(books.len(), 3);
        assert_eq!(books[0].items, [0, 2]);
        assert!(books[0].listens && books[0].reads);
        assert_eq!(books[0].listen_progress, Some(0.42));
        assert_eq!(books[0].read_progress, Some(0.17));
        assert!(!books[1].listens && books[1].reads);
        assert_eq!(books[2].items, [3]);
    }

    #[test]
    fn hidden_books_come_back_with_newer_progress() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut r = Recents::load(dir.path());
            r.hide("acc", "li_1", 1_000).unwrap();
        }
        let mut r = Recents::load(dir.path());
        assert!(r.is_hidden("acc", "li_1", 900));
        assert!(r.is_hidden("acc", "li_1", 1_000));
        assert!(!r.is_hidden("acc", "li_1", 1_001));
        assert!(!r.is_hidden("other", "li_1", 900));
        r.unhide("acc", "li_1").unwrap();
        assert!(!r.is_hidden("acc", "li_1", 900));
    }

    #[test]
    fn removed_items_can_be_restored_in_place() {
        let mut r = Recents::in_memory();
        let mut a = RecentItem::new(ItemKind::Epub, "/a.epub".into(), "A".into());
        a.opened_at = 10;
        let mut b = RecentItem::new(ItemKind::Epub, "/b.epub".into(), "B".into());
        b.opened_at = 20;
        r.opened(a).unwrap();
        r.opened(b).unwrap();
        let removed = r.list()[1].clone();
        let opened_at = removed.opened_at;
        r.remove(&removed.path).unwrap();
        r.restore(vec![removed]).unwrap();
        assert_eq!(r.list()[1].path, PathBuf::from("/a.epub"));
        assert_eq!(r.list()[1].opened_at, opened_at);
    }
}
