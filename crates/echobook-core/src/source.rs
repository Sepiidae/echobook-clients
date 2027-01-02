//! [`LibrarySource`]: one account on one library server, whatever kind of server it is.
//!
//! The kinds: EchoBook ([`crate::echobook`]), Audiobookshelf ([`crate::abs`]), any OPDS 1.2 or
//! 2.0 catalog ([`crate::opds`]), and the native APIs of Kavita ([`crate::kavita`]), Komga
//! ([`crate::komga`]), the Calibre content server ([`crate::calibre`]) and Jellyfin
//! ([`crate::jellyfin`]). They are all implementations of the same trait, so the screens, offline
//! cache and progress queue work the same for all of them.
//!
//! Everything here is read-only for library content. The only writes are the user's own state:
//! progress, bookmarks and play sessions. Browsing, playback, progress and bookmarks have
//! default implementations that answer [`Error::Unsupported`], so a kind of server can grow into
//! them one at a time.
//!
//! Every method blocks on the network; the UI calls them from a background thread
//! ([`crate::task`]).

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::meta::Compatibility;
use crate::secret::Secret;

/// The kinds of server the app can talk to. Saved in the accounts file, so variants are
/// named explicitly and never renamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    EchoBook,
    Audiobookshelf,
    Opds,
    Kavita,
    Komga,
    Calibre,
    Jellyfin,
}

impl SourceKind {
    pub const ALL: [SourceKind; 7] = [
        SourceKind::EchoBook,
        SourceKind::Audiobookshelf,
        SourceKind::Opds,
        SourceKind::Kavita,
        SourceKind::Komga,
        SourceKind::Calibre,
        SourceKind::Jellyfin,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SourceKind::EchoBook => "EchoBook",
            SourceKind::Audiobookshelf => "Audiobookshelf",
            SourceKind::Opds => "OPDS catalog",
            SourceKind::Kavita => "Kavita",
            SourceKind::Komga => "Komga",
            SourceKind::Calibre => "Calibre",
            SourceKind::Jellyfin => "Jellyfin",
        }
    }

    /// What the sign-in form calls the user name.
    pub fn username_label(self) -> &'static str {
        match self {
            SourceKind::EchoBook => "Username or email",
            SourceKind::Komga => "Email",
            _ => "Username",
        }
    }

    /// Where the user finds an API key for [`LibrarySource::sign_in_with_key`], when the kind
    /// of server has them.
    pub fn api_key_help(self) -> &'static str {
        match self {
            SourceKind::Audiobookshelf => {
                "Make an API key in Audiobookshelf under Settings → API Keys, then paste it here."
            }
            SourceKind::Kavita => {
                "Copy your API key from Kavita's user settings (Account → API Key / OPDS), then \
                 paste it here."
            }
            SourceKind::Komga => {
                "Make an API key in Komga under Account Settings → API Keys, then paste it here."
            }
            _ => "Paste the API key from the server's settings.",
        }
    }

    /// An example of the address to type, for the server form.
    pub fn address_hint(self) -> &'static str {
        match self {
            SourceKind::Opds => "https://books.example.com/opds",
            _ => "https://books.example.com",
        }
    }
}

/// What the app learns about a server before signing in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStatus {
    pub server_version: String,
    pub compatibility: Compatibility,
    /// The server has no administrator yet; setup happens in the web app, not here.
    pub needs_setup: bool,
}

/// The result of the first sign-in step.
#[derive(Debug, Clone)]
pub enum SignInStep {
    SignedIn,
    /// Two-factor sign-in is on: ask for a code and call
    /// [`LibrarySource::submit_second_factor`].
    SecondFactor(Challenge),
}

/// A pending two-factor sign-in. Opaque; it carries a short-lived ticket.
#[derive(Debug, Clone)]
pub struct Challenge {
    pub(crate) ticket: Secret,
    pub(crate) username: String,
    pub(crate) device_name: String,
}

/// The signed-in user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountInfo {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub email: Option<String>,
    pub two_factor: bool,
}

impl AccountInfo {
    pub fn name(&self) -> &str {
        if self.display_name.trim().is_empty() {
            &self.username
        } else {
            &self.display_name
        }
    }
}

/// A library the account can read: an EchoBook repo, an OPDS catalog root, a Kavita library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    pub id: String,
    pub name: String,
    pub description: String,
    /// What the account may do there, in words ("Can read").
    pub access: Option<String>,
    /// When it was created, as the server wrote it (RFC 3339 for EchoBook).
    pub created: Option<String>,
}

/// What kind of book an item is. A book with both audio and an ebook file is [`ItemKind::Both`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Audiobook,
    Ebook,
    Both,
}

impl ItemKind {
    pub fn has_audio(self) -> bool {
        matches!(self, ItemKind::Audiobook | ItemKind::Both)
    }

    pub fn has_ebook(self) -> bool {
        matches!(self, ItemKind::Ebook | ItemKind::Both)
    }
}

/// A book in a list.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemSummary {
    pub id: String,
    pub library_id: String,
    pub title: String,
    pub subtitle: Option<String>,
    /// Authors as one line ("Ann Leckie, Becky Chambers").
    pub authors: String,
    pub narrators: String,
    /// "The Expanse #3".
    pub series: Option<String>,
    pub kind: ItemKind,
    /// Seconds of audio, when there is audio.
    pub duration_secs: Option<f64>,
    /// `epub`, `pdf`, `cbz`… when there is an ebook file.
    pub ebook_format: Option<String>,
    pub has_cover: bool,
}

/// A chapter on the book's timeline, in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct ChapterInfo {
    pub title: String,
    pub start_secs: f64,
    pub end_secs: f64,
}

/// A file that can be downloaded from the server (an audio track, an ebook).
#[derive(Debug, Clone, PartialEq)]
pub struct MediaFile {
    /// The server's id for the file.
    pub id: String,
    pub name: String,
    /// Where to fetch it with [`LibrarySource::download`]; on the same server.
    pub url: String,
    pub mime: Option<String>,
    pub size: Option<u64>,
    /// For audio: length, and where it starts on the book's timeline.
    pub duration_secs: f64,
    pub start_secs: f64,
}

impl MediaFile {
    /// A lower-case file extension for the cached copy, from the name or the media type.
    pub fn extension(&self) -> String {
        let from_name = std::path::Path::new(&self.name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()));
        from_name.unwrap_or_else(|| {
            match self.mime.as_deref().unwrap_or_default() {
                "audio/mpeg" | "audio/mp3" => "mp3",
                "audio/mp4" | "audio/x-m4b" | "audio/aac" | "audio/x-m4a" => "m4b",
                "audio/flac" | "audio/x-flac" => "flac",
                "audio/ogg" => "ogg",
                "audio/opus" => "opus",
                "application/epub+zip" => "epub",
                "application/pdf" => "pdf",
                "application/vnd.comicbook+zip" | "application/x-cbz" => "cbz",
                _ => "bin",
            }
            .to_string()
        })
    }
}

/// The user's place in a book, as the server keeps it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaProgress {
    pub item_id: String,
    /// Seconds into the audio.
    pub current_secs: f64,
    pub duration_secs: f64,
    /// 0.0–1.0 through the audio.
    pub progress: f64,
    pub finished: bool,
    /// Where the ebook is open, in the server's own format (an EPUB CFI, a page number).
    pub ebook_location: Option<String>,
    /// 0.0–1.0 through the ebook.
    pub ebook_progress: Option<f64>,
    /// When it last changed, in milliseconds since the Unix epoch.
    pub last_update_ms: i64,
}

/// A change to the user's place in a book. Fields left `None` are not changed.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct ProgressUpdate {
    pub current_secs: Option<f64>,
    pub duration_secs: Option<f64>,
    pub progress: Option<f64>,
    pub finished: Option<bool>,
    pub ebook_location: Option<String>,
    pub ebook_progress: Option<f64>,
    /// When the change was made on this device, in milliseconds since the Unix epoch. The
    /// latest change wins.
    pub changed_ms: i64,
}

/// A saved place in an audiobook.
#[derive(Debug, Clone, PartialEq)]
pub struct Bookmark {
    pub item_id: String,
    pub time_secs: f64,
    pub title: String,
    pub created_ms: i64,
}

/// Where a bookmark or highlight is, as whichever reader made it wrote it down.
#[derive(Debug, Clone, PartialEq)]
pub enum Place {
    /// In an EPUB: the spine item (by index, or by the chapter file's path when the other reader
    /// only kept that), and how far into it.
    Epub {
        spine: Option<usize>,
        href: Option<String>,
        /// Characters into the chapter's text, as our reader counts them.
        offset: Option<usize>,
        /// 0.0–1.0 through the chapter.
        progression: Option<f64>,
    },
    /// A page of a comic or PDF, counted from 0.
    Page(usize),
    /// Seconds into the audiobook.
    Audio(f64),
}

/// A bookmark or highlight made on any device, the web app included.
#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
    pub id: String,
    pub item_id: String,
    pub highlight: bool,
    pub place: Option<Place>,
    /// The highlighted words.
    pub text: Option<String>,
    pub note: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
    /// Deleted on another device (only in [`LibrarySource::changes_since`]).
    pub deleted: bool,
}

/// What changed on the server since a cursor: see [`LibrarySource::changes_since`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Changes {
    pub progress: Vec<MediaProgress>,
    pub annotations: Vec<Annotation>,
    /// Books taken off the Continue shelf elsewhere: item id, and when (ms since the epoch).
    pub hidden: Vec<(String, i64)>,
    /// Pass back next time. Opaque; the server's cursor may lag, so some changes come twice.
    pub cursor: Option<String>,
}

/// A book with what is needed to read or play it.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemDetail {
    pub summary: ItemSummary,
    pub description: Option<String>,
    pub publisher: Option<String>,
    pub published: Option<String>,
    pub chapters: Vec<ChapterInfo>,
    /// Audio tracks in play order.
    pub tracks: Vec<MediaFile>,
    pub ebook: Option<MediaFile>,
    pub progress: Option<MediaProgress>,
}

/// One page of a longer list.
#[derive(Debug, Clone, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// How many there are in all.
    pub total: usize,
}

/// A way of narrowing the books in a library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Browse {
    All,
    Author(String),
    Series(String),
    Collection(String),
}

/// An author, series or collection: something that groups books.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub book_count: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SearchResults {
    pub items: Vec<ItemSummary>,
    pub authors: Vec<Group>,
    pub series: Vec<Group>,
}

/// A listening session the server knows about, with the audio to play.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaySession {
    pub id: String,
    pub item_id: String,
    pub title: String,
    pub author: Option<String>,
    pub tracks: Vec<MediaFile>,
    pub chapters: Vec<ChapterInfo>,
    /// Where the server says listening left off.
    pub start_secs: f64,
    pub duration_secs: f64,
}

/// Listening since the last sync, sent with [`LibrarySource::sync_playback`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ListenSync {
    /// Position in the whole book.
    pub current_secs: f64,
    /// Seconds actually listened since the previous sync.
    pub listened_secs: f64,
    pub duration_secs: f64,
}

/// A book the user is part way through, for the "Continue" shelf.
#[derive(Debug, Clone, PartialEq)]
pub struct ContinueItem {
    pub item: ItemSummary,
    pub progress: MediaProgress,
}

/// A device signed in to the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSession {
    pub id: String,
    pub device_name: String,
    pub last_active: String,
    pub expires: String,
}

impl PlaySession {
    /// A play session made on this device for servers that have none of their own: the book's
    /// tracks and chapters, starting where the server's progress says. Its id is the item's, so
    /// [`LibrarySource::sync_playback`] can turn into [`LibrarySource::update_progress`].
    pub fn from_detail(detail: &ItemDetail) -> Result<Self> {
        if detail.tracks.is_empty() {
            return Err(Error::Api {
                status: 404,
                detail: "This book has no audio to play.".into(),
            });
        }
        let duration_secs = detail
            .summary
            .duration_secs
            .filter(|d| *d > 0.0)
            .unwrap_or_else(|| detail.tracks.iter().map(|t| t.duration_secs).sum());
        let start_secs = detail
            .progress
            .as_ref()
            .filter(|p| !p.finished)
            .map(|p| p.current_secs)
            .unwrap_or(0.0);
        Ok(Self {
            id: detail.summary.id.clone(),
            item_id: detail.summary.id.clone(),
            title: detail.summary.title.clone(),
            author: (!detail.summary.authors.is_empty()).then(|| detail.summary.authors.clone()),
            tracks: detail.tracks.clone(),
            chapters: detail.chapters.clone(),
            start_secs,
            duration_secs,
        })
    }
}

impl ListenSync {
    /// The same position as a progress update, for servers without play sessions.
    pub fn to_update(&self, changed_ms: i64) -> ProgressUpdate {
        let progress = if self.duration_secs > 0.0 {
            (self.current_secs / self.duration_secs).clamp(0.0, 1.0)
        } else {
            0.0
        };
        ProgressUpdate {
            current_secs: Some(self.current_secs.max(0.0)),
            duration_secs: Some(self.duration_secs),
            progress: Some(progress),
            finished: None,
            ebook_location: None,
            ebook_progress: None,
            changed_ms,
        }
    }
}

pub trait LibrarySource: Send + Sync + std::fmt::Debug {
    fn kind(&self) -> SourceKind;

    /// The server's base URL, as shown to the user.
    fn server_url(&self) -> String;

    /// Whether this server speaks our API version, and whether it is ready to sign in to.
    fn check_server(&self) -> Result<ServerStatus>;

    /// True once signed in, or when a saved sign-in exists that may still work.
    fn has_session(&self) -> bool;

    /// The secure-store entry holding this account's saved sign-in, once signed in. Saved in the
    /// accounts file so the account can be reopened after a restart.
    fn store_key(&self) -> Option<String>;

    /// A problem worth telling the user about once, such as a sign-in that couldn't be saved.
    fn take_warning(&self) -> Option<String> {
        None
    }

    fn sign_in(&self, username: &str, password: &Secret, device_name: &str) -> Result<SignInStep>;

    /// Whether [`LibrarySource::sign_in`] may be called with an empty username and password (a
    /// public OPDS catalog, say).
    fn allows_anonymous(&self) -> bool {
        false
    }

    /// Whether [`LibrarySource::sign_in_with_key`] works for this kind of server.
    fn supports_api_key(&self) -> bool {
        false
    }

    /// Sign in with an API key made in the server's own settings instead of a password.
    fn sign_in_with_key(&self, _key: &Secret) -> Result<String> {
        Err(Error::Unsupported("signing in with an API key"))
    }

    fn submit_second_factor(&self, challenge: &Challenge, code: &str) -> Result<()>;

    /// Sign this device out and forget the saved sign-in. The local sign-in is forgotten even
    /// when the server can't be reached; the error says so.
    fn sign_out(&self) -> Result<()>;

    fn account(&self) -> Result<AccountInfo>;

    fn libraries(&self) -> Result<Vec<Library>>;

    fn library(&self, id: &str) -> Result<Library>;

    /// Whether [`LibrarySource::sessions`] lists the account's signed-in devices.
    fn supports_device_list(&self) -> bool {
        true
    }

    fn sessions(&self) -> Result<Vec<DeviceSession>> {
        Err(Error::Unsupported("listing signed-in devices"))
    }

    fn revoke_session(&self, _id: &str) -> Result<()> {
        Err(Error::Unsupported("signing other devices out"))
    }

    /// A page of the books in a library (pages count from 0). Podcasts are left out.
    fn items(
        &self,
        _library_id: &str,
        _browse: &Browse,
        _page: usize,
        _per_page: usize,
    ) -> Result<Page<ItemSummary>> {
        Err(Error::Unsupported("browsing books yet"))
    }

    fn authors(&self, _library_id: &str) -> Result<Vec<Group>> {
        Err(Error::Unsupported("browsing by author yet"))
    }

    fn series(&self, _library_id: &str) -> Result<Vec<Group>> {
        Err(Error::Unsupported("browsing by series yet"))
    }

    fn collections(&self, _library_id: &str) -> Result<Vec<Group>> {
        Err(Error::Unsupported("collections yet"))
    }

    /// Books the user is part way through, in every library, most recently active first.
    fn continue_items(&self, _limit: usize) -> Result<Vec<ContinueItem>> {
        Err(Error::Unsupported("a continue shelf yet"))
    }

    /// Take a book off the Continue shelf, on every device, until there is newer progress on
    /// it. Servers that can't do this return [`Error::Unsupported`]; the app then hides the
    /// book on this device only.
    fn hide_from_continue(&self, _item_id: &str) -> Result<()> {
        Err(Error::Unsupported("hiding books from Continue yet"))
    }

    /// The books added to a library most recently, newest first.
    fn recent_items(&self, _library_id: &str, _limit: usize) -> Result<Vec<ItemSummary>> {
        Err(Error::Unsupported("listing recently added books yet"))
    }

    fn search(&self, _library_id: &str, _query: &str) -> Result<SearchResults> {
        Err(Error::Unsupported("searching yet"))
    }

    /// One book, with its files, chapters and the user's progress.
    fn item(&self, _id: &str) -> Result<ItemDetail> {
        Err(Error::Unsupported("opening books yet"))
    }

    /// The cover picture's bytes (JPEG, PNG or WebP).
    fn cover(&self, _item_id: &str) -> Result<Vec<u8>> {
        Err(Error::Unsupported("covers yet"))
    }

    /// One HTTP request for bytes `from..=to` of `file`, signed in only when the file is on this
    /// server. A server that ignores Range answers `200` with the whole file. This is what both
    /// [`LibrarySource::download`] and the streaming cache ([`crate::stream`]) build on.
    fn fetch_range(
        &self,
        _file: &MediaFile,
        _from: u64,
        _to: u64,
    ) -> Result<reqwest::blocking::Response> {
        Err(Error::Unsupported("downloads yet"))
    }

    /// Fetch `file` to `dest`. A partial `dest` left by an earlier attempt is resumed with an HTTP
    /// Range request. `progress` is told bytes done and the total, when known.
    fn download(
        &self,
        file: &MediaFile,
        dest: &std::path::Path,
        progress: &dyn Fn(u64, Option<u64>),
    ) -> Result<()> {
        crate::download::ranged_download(dest, file.size, progress, &|from, to| {
            self.fetch_range(file, from, to)
        })
    }

    /// Start listening to a book: the server opens a play session and says which tracks to play.
    fn start_playback(&self, _item_id: &str, _device_name: &str) -> Result<PlaySession> {
        Err(Error::Unsupported("listening yet"))
    }

    /// Report the listening position of an open play session.
    fn sync_playback(&self, _session_id: &str, _sync: &ListenSync) -> Result<()> {
        Err(Error::Unsupported("listening yet"))
    }

    /// End a play session, with a last position if there is one.
    fn close_playback(&self, _session_id: &str, _sync: Option<&ListenSync>) -> Result<()> {
        Err(Error::Unsupported("listening yet"))
    }

    /// The user's progress in one book; `None` if they haven't started it.
    fn progress(&self, _item_id: &str) -> Result<Option<MediaProgress>> {
        Err(Error::Unsupported("progress sync yet"))
    }

    fn update_progress(&self, _item_id: &str, _update: &ProgressUpdate) -> Result<()> {
        Err(Error::Unsupported("progress sync yet"))
    }

    /// Every bookmark and highlight in a book, ebook places included.
    fn annotations(&self, _item_id: &str) -> Result<Vec<Annotation>> {
        Err(Error::Unsupported("highlights yet"))
    }

    /// Progress and annotations changed since `cursor` (everything when `None`), in every book.
    fn changes_since(&self, _cursor: Option<&str>) -> Result<Changes> {
        Err(Error::Unsupported("syncing changes yet"))
    }

    fn bookmarks(&self, _item_id: &str) -> Result<Vec<Bookmark>> {
        Err(Error::Unsupported("bookmarks yet"))
    }

    fn add_bookmark(&self, _item_id: &str, _time_secs: f64, _title: &str) -> Result<Bookmark> {
        Err(Error::Unsupported("bookmarks yet"))
    }

    fn remove_bookmark(&self, _item_id: &str, _time_secs: f64) -> Result<()> {
        Err(Error::Unsupported("bookmarks yet"))
    }
}
