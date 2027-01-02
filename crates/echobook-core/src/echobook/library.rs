//! An EchoBook server's library through the [`LibrarySource`](crate::source::LibrarySource)
//! methods: books, authors and series, covers, downloads, and the user's progress and bookmarks.
//!
//! EchoBook has no play sessions: the app plays the files it downloads, and "listening" is
//! progress written with `PUT /books/{id}/progress`. Progress and bookmarks came with the
//! server's milestone M3. An older server answers those routes with a bare 404 (`Not Found`),
//! and they become [`Error::Unsupported`], so the app keeps progress on the device instead.
//!
//! ## Progress writes
//!
//! The server keeps one progress row per book and user, with optimistic concurrency: a write
//! carries the `updated_at` the device last saw (`base_updated_at`) and a stale one gets 409
//! with the server's copy. The last copy seen of each book is kept here, so a write only changes
//! what it is about. A listening update keeps the ebook's place, and the other way round. On a
//! 409 the latest change wins: ours is sent again on top of theirs if it is newer, otherwise the
//! server's stays.

use std::collections::HashMap;
use std::sync::MutexGuard;

use reqwest::Method;
use reqwest::header::RANGE;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{EchoBookSource, path_id};
use crate::api::http::error_chain;
use crate::api::library::{
    AuthorOut, BookDetail, BookOut, BookPage, BookmarkIn, BookmarkOut, ContinueOut, ListPage,
    PersonOut, ProgressConflict, ProgressIn, ProgressOut, SeriesOut,
};
use crate::date::parse_rfc3339_ms;
use crate::download::CHUNK_TIMEOUT;
use crate::error::{Error, Result};
use crate::progress::{epub_cfi, page_from_location, spine_from_cfi};
use crate::source::{
    Annotation, Bookmark, Browse, Changes, ChapterInfo, ContinueItem, Group, ItemDetail, ItemKind,
    ItemSummary, ListenSync, MediaFile, MediaProgress, Page, Place, PlaySession, ProgressUpdate,
    SearchResults,
};

/// Changes asked for per `?since=` request.
const SINCE_PAGE: usize = 500;
/// The response header carrying the cursor for the next `?since=` request.
const CURSOR_HEADER: &str = "EchoBook-Cursor";

/// The cursor handed to the app: one for progress and one for bookmarks.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct Cursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    p: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    b: Option<String>,
}

/// File formats the player handles.
const AUDIO: &[&str] = &[
    "m4b", "m4a", "mp3", "flac", "ogg", "opus", "aac", "wav", "mp4",
];
/// Ebook formats, the ones the reader opens first.
const EBOOK: &[&str] = &["epub", "cbz", "pdf", "cbr", "cb7", "mobi"];
/// How many authors or series one request lists.
const GROUP_PAGE: usize = 500;

/// What the source remembers about books it has seen.
#[derive(Debug, Default)]
pub(super) struct Seen {
    /// The last progress the server sent for each book.
    progress: HashMap<String, ProgressOut>,
    /// Each book's audio tracks, for turning a place on the book's timeline into a file and an
    /// offset (the server's audio locators are per file).
    tracks: HashMap<String, Vec<MediaFile>>,
}

fn is_audio(format: &str) -> bool {
    AUDIO.contains(&format.to_ascii_lowercase().as_str())
}

fn ebook_rank(format: &str) -> Option<usize> {
    let f = format.to_ascii_lowercase();
    EBOOK.iter().position(|e| *e == f)
}

fn names(people: &[PersonOut], role: &str) -> String {
    people
        .iter()
        .filter(|p| p.role == role)
        .map(|p| p.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// "The Expanse #3" (or "#2.5"; no number when there is none).
fn series_line(name: &str, index: Option<f64>) -> String {
    match index {
        Some(i) if i.fract() == 0.0 => format!("{name} #{}", i as i64),
        Some(i) => format!("{name} #{i}"),
        None => name.to_string(),
    }
}

fn kind_of(formats: &[String]) -> (ItemKind, Option<String>) {
    let audio = formats.iter().any(|f| is_audio(f));
    let ebook = formats
        .iter()
        .filter(|f| ebook_rank(f).is_some())
        .min_by_key(|f| ebook_rank(f))
        .map(|f| f.to_ascii_lowercase());
    let kind = match (audio, ebook.is_some()) {
        (true, true) => ItemKind::Both,
        (true, false) => ItemKind::Audiobook,
        _ => ItemKind::Ebook,
    };
    (kind, ebook)
}

impl From<BookOut> for ItemSummary {
    fn from(b: BookOut) -> Self {
        let (kind, ebook_format) = kind_of(&b.formats);
        ItemSummary {
            authors: names(&b.contributors, "author"),
            narrators: names(&b.contributors, "narrator"),
            series: b.series.as_ref().map(|s| series_line(&s.name, s.index)),
            kind,
            duration_secs: b.duration_ms.map(|ms| ms as f64 / 1000.0),
            ebook_format,
            has_cover: b.has_cover,
            id: b.id,
            library_id: b.repo_id,
            title: b.title,
            subtitle: b.subtitle.filter(|s| !s.trim().is_empty()),
        }
    }
}

/// The server's progress as the app's.
pub(crate) fn media_progress(p: &ProgressOut) -> MediaProgress {
    let loc = p.locator.as_ref();
    let kind = loc.and_then(|l| l.get("type")).and_then(Value::as_str);
    let num = |key: &str| loc.and_then(|l| l.get(key)).and_then(Value::as_f64);
    let ebook_location = match kind {
        Some("epub") => num("spine").map(|s| epub_cfi(s.max(0.0) as usize)),
        Some("comic" | "pdf") => num("page").map(|p| (p.max(1.0) as u64).to_string()),
        _ => None,
    };
    let ebook_progress = match kind {
        Some("epub" | "comic" | "pdf") => Some(num("total_progression").unwrap_or(p.percent)),
        _ => None,
    };
    // The server's own fractions, where it sends them, over what the locator suggests.
    let ebook_progress = p.read_fraction.or(ebook_progress);
    let duration = p.audio_total_seconds.unwrap_or(0.0);
    MediaProgress {
        item_id: p.book_id.clone(),
        current_secs: p.audio_seconds.unwrap_or(0.0),
        duration_secs: duration,
        progress: p.listen_fraction.unwrap_or(p.percent).clamp(0.0, 1.0),
        finished: p.finished,
        ebook_location,
        ebook_progress,
        last_update_ms: parse_rfc3339_ms(&p.updated_at).unwrap_or(0),
    }
}

/// An audio locator for `secs` on the book's timeline: the file and the offset into it.
fn audio_locator(tracks: &[MediaFile], secs: f64) -> (Option<String>, Value) {
    let i = tracks.iter().rposition(|t| t.start_secs <= secs);
    match i.and_then(|i| tracks.get(i)) {
        Some(t) => {
            let ms = ((secs - t.start_secs).max(0.0) * 1000.0).round() as u64;
            (
                Some(t.id.clone()),
                json!({"type": "audio", "file_id": t.id, "ms": ms}),
            )
        }
        None => (
            None,
            json!({"type": "audio", "ms": (secs.max(0.0) * 1000.0).round() as u64}),
        ),
    }
}

/// Seconds on the book's timeline for an audio locator.
fn locator_secs(tracks: &[MediaFile], loc: &Value) -> Option<f64> {
    if loc.get("type").and_then(Value::as_str) != Some("audio") {
        return None;
    }
    let ms = loc.get("ms").and_then(Value::as_f64)?;
    let start = loc
        .get("file_id")
        .and_then(Value::as_str)
        .and_then(|id| tracks.iter().find(|t| t.id == id))
        .map_or(0.0, |t| t.start_secs);
    Some(start + ms / 1000.0)
}

/// Where a locator points, whatever reader wrote it (ours keeps `spine`; the web's keeps
/// `href` and `progression`; `char` is a character offset in the chapter's text).
pub(crate) fn place_of(loc: &Value, tracks: &[MediaFile]) -> Option<Place> {
    let num = |k: &str| loc.get(k).and_then(Value::as_f64);
    match loc.get("type").and_then(Value::as_str)? {
        "epub" => {
            let href = loc
                .get("href")
                .and_then(Value::as_str)
                .filter(|h| !h.is_empty())
                .map(str::to_string);
            let spine = num("spine").map(|s| s.max(0.0) as usize);
            (spine.is_some() || href.is_some()).then(|| Place::Epub {
                spine,
                href,
                offset: num("char").map(|c| c.max(0.0) as usize),
                progression: num("progression"),
            })
        }
        "comic" | "pdf" => num("page").map(|p| Place::Page((p.max(1.0) as usize) - 1)),
        "audio" => locator_secs(tracks, loc).map(Place::Audio),
        _ => None,
    }
}

fn annotation(b: BookmarkOut, tracks: &[MediaFile]) -> Annotation {
    let created = parse_rfc3339_ms(&b.created_at).unwrap_or(0);
    Annotation {
        place: b.locator.as_ref().and_then(|l| place_of(l, tracks)),
        highlight: b.kind == "highlight",
        updated_ms: b
            .updated_at
            .as_deref()
            .and_then(parse_rfc3339_ms)
            .unwrap_or(created),
        created_ms: created,
        deleted: b.deleted,
        text: b.text.filter(|t| !t.trim().is_empty()),
        note: b.note.filter(|t| !t.trim().is_empty()),
        id: b.id,
        item_id: b.book_id,
    }
}

/// The write for `update`, on top of what the server last had (`prev`).
pub(crate) fn progress_in(
    update: &ProgressUpdate,
    prev: Option<&ProgressOut>,
    tracks: &[MediaFile],
) -> ProgressIn {
    let mut out = ProgressIn {
        file_id: prev.and_then(|p| p.file_id.clone()),
        locator: prev.and_then(|p| p.locator.clone()),
        percent: prev.map_or(0.0, |p| p.percent),
        base_updated_at: prev.map(|p| p.updated_at.clone()),
        finished: prev.is_some_and(|p| p.finished),
        audio_file_id: prev.and_then(|p| p.audio_file_id.clone()),
        audio_seconds: prev.and_then(|p| p.audio_seconds),
        audio_total_seconds: prev.and_then(|p| p.audio_total_seconds),
    };
    let prev_is_audio = out
        .locator
        .as_ref()
        .and_then(|l| l.get("type"))
        .is_none_or(|t| t == "audio");
    if let Some(secs) = update.current_secs {
        let (file, loc) = audio_locator(tracks, secs);
        out.audio_seconds = Some(secs.max(0.0));
        out.audio_file_id = file.clone();
        if let Some(d) = update.duration_secs {
            out.audio_total_seconds = Some(d.max(0.0));
        }
        // The one locator is the ebook's place when there is one; listening has its own fields.
        if prev_is_audio {
            out.locator = Some(loc);
            out.file_id = file;
        }
        if let Some(p) = update.progress {
            out.percent = p;
        }
    }
    if let Some(location) = &update.ebook_location {
        let through = update.ebook_progress.unwrap_or(out.percent);
        out.locator = if let Some(spine) = spine_from_cfi(location) {
            Some(json!({"type": "epub", "spine": spine, "total_progression": through}))
        } else {
            page_from_location(location)
                .map(|p| json!({"type": "comic", "page": p + 1, "total_progression": through}))
        };
        out.percent = through;
        // The file a previous ebook place was in is still the ebook; an audio one isn't.
        if prev_is_audio {
            out.file_id = None;
        }
    } else if let Some(p) = update.ebook_progress {
        out.percent = p;
    }
    if let Some(f) = update.finished {
        out.finished = f;
    }
    out.percent = out.percent.clamp(0.0, 1.0);
    out
}

/// A route the server doesn't have (older than the feature): FastAPI's bare `Not Found`. The
/// server's own "not found" (a book you can't see) is lower case.
fn missing_route(e: Error, what: &'static str) -> Error {
    match e {
        Error::Api {
            status: 404,
            detail,
        } if detail == "Not Found" => Error::Unsupported(what),
        other => other,
    }
}

impl EchoBookSource {
    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn get_query<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T> {
        self.authed(|t| {
            let req = self
                .http
                .request(Method::GET, path)?
                .query(query)
                .bearer_auth(t.expose());
            self.http.json(req)
        })
    }

    pub(super) fn book_list(
        &self,
        library_id: &str,
        browse: &Browse,
        page: usize,
        per_page: usize,
    ) -> Result<Page<ItemSummary>> {
        let repo = path_id(library_id)?;
        let per_page = per_page.clamp(1, 500);
        let mut query = vec![
            ("limit", per_page.to_string()),
            ("offset", (page * per_page).to_string()),
        ];
        match browse {
            Browse::All => query.push(("sort", "title".into())),
            Browse::Author(id) => {
                query.push(("author_id", path_id(id)?.to_string()));
                query.push(("sort", "series".into()));
            }
            Browse::Series(id) => {
                query.push(("series_id", path_id(id)?.to_string()));
                query.push(("sort", "series".into()));
            }
            Browse::Collection(_) => return Err(Error::Unsupported("collections yet")),
        }
        let page: BookPage = self.get_query(&format!("api/v1/repos/{repo}/books"), &query)?;
        Ok(Page {
            items: page.items.into_iter().map(Into::into).collect(),
            total: page.total,
        })
    }

    pub(super) fn recent_books(&self, library_id: &str, limit: usize) -> Result<Vec<ItemSummary>> {
        let repo = path_id(library_id)?;
        let page: BookPage = self.get_query(
            &format!("api/v1/repos/{repo}/books"),
            &[
                ("sort", "-added".into()),
                ("limit", limit.clamp(1, 500).to_string()),
            ],
        )?;
        Ok(page.items.into_iter().map(Into::into).collect())
    }

    fn all_pages<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>> {
        let mut out = Vec::new();
        loop {
            let page: ListPage<T> = self.get_query(
                path,
                &[
                    ("limit", GROUP_PAGE.to_string()),
                    ("offset", out.len().to_string()),
                ],
            )?;
            let got = page.items.len();
            out.extend(page.items);
            if got == 0 || out.len() >= page.total {
                return Ok(out);
            }
        }
    }

    pub(super) fn author_list(&self, library_id: &str) -> Result<Vec<Group>> {
        let repo = path_id(library_id)?;
        let list: Vec<AuthorOut> = self.all_pages(&format!("api/v1/repos/{repo}/authors"))?;
        Ok(list.into_iter().map(author_group).collect())
    }

    pub(super) fn series_list(&self, library_id: &str) -> Result<Vec<Group>> {
        let repo = path_id(library_id)?;
        let list: Vec<SeriesOut> = self.all_pages(&format!("api/v1/repos/{repo}/series"))?;
        Ok(list.into_iter().map(series_group).collect())
    }

    pub(super) fn find(&self, library_id: &str, q: &str) -> Result<SearchResults> {
        let repo = path_id(library_id)?;
        let q = q.trim().chars().take(200).collect::<String>();
        let query = |limit: usize| vec![("q", q.clone()), ("limit", limit.to_string())];
        let books: BookPage = self.get_query(&format!("api/v1/repos/{repo}/books"), &query(50))?;
        let authors: ListPage<AuthorOut> =
            self.get_query(&format!("api/v1/repos/{repo}/authors"), &query(20))?;
        let series: ListPage<SeriesOut> =
            self.get_query(&format!("api/v1/repos/{repo}/series"), &query(20))?;
        Ok(SearchResults {
            items: books.items.into_iter().map(Into::into).collect(),
            authors: authors.items.into_iter().map(author_group).collect(),
            series: series.items.into_iter().map(series_group).collect(),
        })
    }

    pub(super) fn book(&self, id: &str) -> Result<ItemDetail> {
        let id = path_id(id)?;
        let d: BookDetail =
            self.authed(|t| self.http.get(&format!("api/v1/books/{id}"), Some(t)))?;
        let mut files = d.files.clone();
        files.sort_by_key(|f| f.position);
        let mut start = 0.0;
        let mut chapters = Vec::new();
        let mut tracks = Vec::new();
        for f in files.iter().filter(|f| is_audio(&f.format)) {
            let duration = f.duration_ms.unwrap_or(0) as f64 / 1000.0;
            for c in &f.chapters {
                let num = |k: &str| c.get(k).and_then(Value::as_f64);
                if let Some(s) = num("start") {
                    chapters.push(ChapterInfo {
                        title: c
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        start_secs: start + s,
                        end_secs: start + num("end").unwrap_or(duration),
                    });
                }
            }
            tracks.push(MediaFile {
                id: f.id.clone(),
                name: f.name.clone(),
                url: format!("api/v1/books/{id}/files/{}", f.id),
                mime: f.media_type.clone(),
                size: f.size,
                duration_secs: duration,
                start_secs: start,
            });
            start += duration;
        }
        let ebook = files
            .iter()
            .filter(|f| ebook_rank(&f.format).is_some())
            .min_by_key(|f| (ebook_rank(&f.format), f.position))
            .map(|f| MediaFile {
                id: f.id.clone(),
                name: f.name.clone(),
                url: format!("api/v1/books/{id}/files/{}", f.id),
                mime: f.media_type.clone(),
                size: f.size,
                duration_secs: 0.0,
                start_secs: 0.0,
            });
        self.seen().tracks.insert(id.to_string(), tracks.clone());
        // Progress is a separate request; a server without it (or offline for it) still opens.
        let progress = self.book_progress(id).ok().flatten();
        Ok(ItemDetail {
            description: d.description.clone().filter(|s| !s.trim().is_empty()),
            publisher: d.publisher.clone().filter(|s| !s.trim().is_empty()),
            published: d.book.published.clone(),
            summary: d.book.into(),
            chapters,
            tracks,
            ebook,
            progress,
        })
    }

    pub(super) fn cover_bytes(&self, id: &str) -> Result<Vec<u8>> {
        let id = path_id(id)?;
        self.authed(|t| {
            let req = self
                .http
                .request(Method::GET, &format!("api/v1/books/{id}/cover"))?
                .bearer_auth(t.expose());
            let resp = self.http.send(req)?;
            let bytes = resp.bytes().map_err(|e| Error::Network(error_chain(&e)))?;
            Ok(bytes.to_vec())
        })
    }

    pub(super) fn ranged_get(
        &self,
        file: &MediaFile,
        start: u64,
        end: u64,
    ) -> Result<reqwest::blocking::Response> {
        self.authed(|t| {
            let req = self
                .http
                .request(Method::GET, &file.url)?
                .header(RANGE, format!("bytes={start}-{end}"))
                .timeout(CHUNK_TIMEOUT)
                .bearer_auth(t.expose());
            self.http.send(req)
        })
    }

    fn tracks_of(&self, id: &str) -> Result<Vec<MediaFile>> {
        if let Some(t) = self.seen().tracks.get(id) {
            return Ok(t.clone());
        }
        Ok(self.book(id)?.tracks)
    }

    /// "Listening" to an EchoBook book: the files to play and where the user left off. The
    /// session id is the book's id.
    pub(super) fn listen(&self, id: &str) -> Result<PlaySession> {
        let d = self.book(id)?;
        if d.tracks.is_empty() {
            return Err(Error::Api {
                status: 404,
                detail: "This book has no audio.".into(),
            });
        }
        let duration = d.tracks.iter().map(|t| t.duration_secs).sum();
        let start = d
            .progress
            .as_ref()
            .filter(|p| !p.finished)
            .map_or(0.0, |p| p.current_secs);
        Ok(PlaySession {
            id: d.summary.id.clone(),
            item_id: d.summary.id.clone(),
            title: d.summary.title.clone(),
            author: (!d.summary.authors.is_empty()).then(|| d.summary.authors.clone()),
            tracks: d.tracks,
            chapters: d.chapters,
            start_secs: start,
            duration_secs: duration,
        })
    }

    pub(super) fn listened(&self, id: &str, sync: &ListenSync) -> Result<()> {
        let update = ProgressUpdate {
            current_secs: Some(sync.current_secs),
            duration_secs: (sync.duration_secs > 0.0).then_some(sync.duration_secs),
            progress: (sync.duration_secs > 0.0)
                .then(|| (sync.current_secs / sync.duration_secs).clamp(0.0, 1.0)),
            changed_ms: crate::progress::now_ms(),
            ..Default::default()
        };
        self.save_progress(id, &update)
    }

    pub(super) fn book_progress(&self, id: &str) -> Result<Option<MediaProgress>> {
        let id = path_id(id)?;
        let got: Result<ProgressOut> = self.authed(|t| {
            self.http
                .get(&format!("api/v1/books/{id}/progress"), Some(t))
        });
        match got.map_err(|e| missing_route(e, "progress sync")) {
            Ok(p) => {
                let out = media_progress(&p);
                self.seen().progress.insert(id.to_string(), p);
                Ok(Some(out))
            }
            Err(Error::Api { status: 404, .. }) => {
                self.seen().progress.remove(id);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    pub(super) fn save_progress(&self, id: &str, update: &ProgressUpdate) -> Result<()> {
        let id = path_id(id)?;
        let tracks = if update.current_secs.is_some() {
            self.tracks_of(id).unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut prev = self.seen().progress.get(id).cloned();
        // At most one retry: a 409 brings the server's copy, and ours goes on top if newer.
        for _ in 0..2 {
            let body = progress_in(update, prev.as_ref(), &tracks);
            let resp = self.authed(|t| {
                let req = self
                    .http
                    .request(Method::PUT, &format!("api/v1/books/{id}/progress"))?
                    .bearer_auth(t.expose())
                    .json(&body);
                self.http.send_keeping(req, &[409])
            });
            let resp = resp.map_err(|e| missing_route(e, "progress sync"))?;
            let conflict = resp.status().as_u16() == 409;
            let text = resp.text().map_err(|e| Error::Network(error_chain(&e)))?;
            if conflict {
                let c: ProgressConflict =
                    serde_json::from_str(&text).map_err(|e| Error::Decode(e.to_string()))?;
                let theirs = parse_rfc3339_ms(&c.current.updated_at).unwrap_or(0);
                self.seen()
                    .progress
                    .insert(id.to_string(), c.current.clone());
                if theirs > update.changed_ms {
                    // Another device's later change stays.
                    return Ok(());
                }
                prev = Some(c.current);
                continue;
            }
            let saved: ProgressOut =
                serde_json::from_str(&text).map_err(|e| Error::Decode(e.to_string()))?;
            self.seen().progress.insert(id.to_string(), saved);
            return Ok(());
        }
        Err(Error::Api {
            status: 409,
            detail: "Another device keeps saving its place in this book; try again.".into(),
        })
    }

    pub(super) fn continue_list(&self, limit: usize) -> Result<Vec<ContinueItem>> {
        let list: Vec<ContinueOut> = self
            .get_query(
                "api/v1/me/continue",
                &[("limit", limit.clamp(1, 100).to_string())],
            )
            .map_err(|e| missing_route(e, "a continue shelf"))?;
        let mut seen = self.seen();
        Ok(list
            .into_iter()
            .map(|c| {
                let progress = media_progress(&c.progress);
                seen.progress.insert(c.book.id.clone(), c.progress);
                let b = c.book;
                let (kind, ebook_format) = kind_of(&b.formats);
                ContinueItem {
                    item: ItemSummary {
                        authors: names(&b.contributors, "author"),
                        narrators: names(&b.contributors, "narrator"),
                        series: None,
                        kind,
                        duration_secs: b.duration_ms.map(|ms| ms as f64 / 1000.0),
                        ebook_format,
                        has_cover: b.has_cover,
                        id: b.id,
                        library_id: b.repo_id,
                        title: b.title,
                        subtitle: b.subtitle,
                    },
                    progress,
                }
            })
            .collect())
    }

    fn bookmark_list(&self, id: &str) -> Result<Vec<BookmarkOut>> {
        let id = path_id(id)?;
        self.authed(|t| {
            self.http
                .get(&format!("api/v1/books/{id}/bookmarks"), Some(t))
        })
        .map_err(|e| missing_route(e, "bookmarks"))
    }

    pub(super) fn all_annotations(&self, id: &str) -> Result<Vec<Annotation>> {
        let list = self.bookmark_list(id)?;
        let tracks = self.seen().tracks.get(id).cloned().unwrap_or_default();
        let mut out: Vec<Annotation> = list
            .into_iter()
            .filter(|b| !b.deleted)
            .map(|b| annotation(b, &tracks))
            .collect();
        out.sort_by_key(|a| a.created_ms);
        Ok(out)
    }

    /// One `?since=` listing, followed page after page: everything changed after `since`, and
    /// the cursor for next time.
    fn since<T: DeserializeOwned>(
        &self,
        path: &str,
        mut since: Option<String>,
    ) -> Result<(Vec<T>, Option<String>)> {
        let mut out = Vec::new();
        // Enough pages for 50 000 changes; a bigger backlog continues next time.
        for _ in 0..100 {
            let mut query = vec![("limit", SINCE_PAGE.to_string())];
            if let Some(c) = &since {
                query.push(("since", c.clone()));
            }
            let (items, cursor): (Vec<T>, Option<String>) = self
                .authed(|t| {
                    let req = self
                        .http
                        .request(Method::GET, path)?
                        .query(&query)
                        .bearer_auth(t.expose());
                    let resp = self.http.send(req)?;
                    let cursor = resp
                        .headers()
                        .get(CURSOR_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let text = resp.text().map_err(|e| Error::Network(error_chain(&e)))?;
                    let items =
                        serde_json::from_str(&text).map_err(|e| Error::Decode(e.to_string()))?;
                    Ok((items, cursor))
                })
                .map_err(|e| missing_route(e, "syncing changes"))?;
            let full = items.len() >= SINCE_PAGE;
            out.extend(items);
            // A server without a cursor header: keep the old one rather than start over.
            let moved = cursor.is_some() && cursor != since;
            if cursor.is_some() {
                since = cursor;
            }
            if !full || !moved {
                break;
            }
        }
        Ok((out, since))
    }

    pub(super) fn changes(&self, cursor: Option<&str>) -> Result<Changes> {
        let cur: Cursor = cursor
            .and_then(|c| serde_json::from_str(c).ok())
            .unwrap_or_default();
        let (progress, p) = self.since::<ProgressOut>("api/v1/me/progress", cur.p)?;
        let (bookmarks, b) = self.since::<BookmarkOut>("api/v1/me/bookmarks", cur.b)?;
        let mut seen = self.seen();
        // A progress row with `hidden_at` is a book taken off Continue on another device.
        let hidden = progress
            .iter()
            .filter_map(|p| {
                let at = parse_rfc3339_ms(p.hidden_at.as_deref()?)?;
                Some((p.book_id.clone(), at))
            })
            .collect();
        let progress = progress
            .into_iter()
            .map(|p| {
                let out = media_progress(&p);
                // Newer than what a write would send as its base: keep it, so writes don't 409.
                let newer = seen.progress.get(&p.book_id).is_none_or(|old| {
                    parse_rfc3339_ms(&old.updated_at) <= parse_rfc3339_ms(&p.updated_at)
                });
                if newer {
                    seen.progress.insert(p.book_id.clone(), p);
                }
                out
            })
            .collect();
        let annotations = bookmarks
            .into_iter()
            .map(|b| {
                let tracks = seen.tracks.get(&b.book_id).cloned().unwrap_or_default();
                annotation(b, &tracks)
            })
            .collect();
        let cursor = serde_json::to_string(&Cursor { p, b }).ok();
        Ok(Changes {
            progress,
            annotations,
            hidden,
            cursor,
        })
    }

    pub(super) fn audio_bookmarks(&self, id: &str) -> Result<Vec<Bookmark>> {
        let list = self.bookmark_list(id)?;
        let tracks = self.tracks_of(id).unwrap_or_default();
        let mut out: Vec<Bookmark> = list
            .into_iter()
            .filter(|b| !b.deleted && b.kind != "highlight")
            .filter_map(|b| {
                let secs = locator_secs(&tracks, b.locator.as_ref()?)?;
                Some(Bookmark {
                    item_id: b.book_id,
                    time_secs: secs,
                    title: b.note.or(b.text).unwrap_or_default(),
                    created_ms: parse_rfc3339_ms(&b.created_at).unwrap_or(0),
                })
            })
            .collect();
        out.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
        Ok(out)
    }

    pub(super) fn bookmark(&self, id: &str, secs: f64, title: &str) -> Result<Bookmark> {
        let id = path_id(id)?;
        let tracks = self.tracks_of(id)?;
        let (file_id, locator) = audio_locator(&tracks, secs);
        let body = BookmarkIn {
            kind: "bookmark",
            file_id,
            locator,
            note: title.to_string(),
        };
        let b: BookmarkOut = self
            .authed(|t| {
                self.http
                    .post(&format!("api/v1/books/{id}/bookmarks"), Some(t), &body)
            })
            .map_err(|e| missing_route(e, "bookmarks"))?;
        Ok(Bookmark {
            item_id: b.book_id,
            time_secs: secs,
            title: title.to_string(),
            created_ms: parse_rfc3339_ms(&b.created_at).unwrap_or(0),
        })
    }

    /// `DELETE /api/v1/me/continue/{id}`. A server without the route can't hide books.
    pub(super) fn hide_continue(&self, id: &str) -> Result<()> {
        let id = path_id(id)?;
        self.authed(|t| {
            self.http
                .delete(&format!("api/v1/me/continue/{id}"), Some(t))
        })
        .map_err(|e| missing_route(e, "hiding books from Continue"))
    }

    pub(super) fn unbookmark(&self, id: &str, secs: f64) -> Result<()> {
        let id = path_id(id)?;
        let tracks = self.tracks_of(id).unwrap_or_default();
        for b in self.bookmark_list(id)? {
            let at = b.locator.as_ref().and_then(|l| locator_secs(&tracks, l));
            if !b.deleted && at.is_some_and(|t| (t - secs).abs() < 0.5) {
                let bid = path_id(&b.id)?;
                self.authed(|t| {
                    self.http
                        .delete(&format!("api/v1/books/{id}/bookmarks/{bid}"), Some(t))
                })?;
            }
        }
        Ok(())
    }
}

fn author_group(a: AuthorOut) -> Group {
    Group {
        id: a.id,
        name: a.name,
        description: None,
        book_count: Some(a.books),
    }
}

fn series_group(s: SeriesOut) -> Group {
    Group {
        id: s.id,
        name: s.name,
        description: None,
        book_count: Some(s.books),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str, start: f64, dur: f64) -> MediaFile {
        MediaFile {
            id: id.into(),
            name: id.into(),
            url: String::new(),
            mime: None,
            size: None,
            duration_secs: dur,
            start_secs: start,
        }
    }

    fn prev(locator: Value) -> ProgressOut {
        ProgressOut {
            book_id: "b".into(),
            file_id: Some("e".into()),
            locator: Some(locator),
            percent: 0.4,
            finished: false,
            audio_file_id: None,
            audio_seconds: Some(5.0),
            audio_total_seconds: Some(100.0),
            read_fraction: None,
            listen_fraction: None,
            hidden_at: None,
            device_name: String::new(),
            updated_at: "2027-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn the_servers_fractions_win() {
        let mut p = prev(json!({"type": "epub", "spine": 3, "total_progression": 0.4}));
        p.read_fraction = Some(0.17);
        p.listen_fraction = Some(0.42);
        let m = media_progress(&p);
        assert_eq!(m.ebook_progress, Some(0.17));
        assert_eq!(m.progress, 0.42);
    }

    #[test]
    fn listening_keeps_the_ebook_place() {
        let tracks = [track("t1", 0.0, 10.0), track("t2", 10.0, 90.0)];
        let p = prev(json!({"type": "epub", "spine": 3, "total_progression": 0.4}));
        let u = ProgressUpdate {
            current_secs: Some(12.5),
            duration_secs: Some(100.0),
            progress: Some(0.125),
            ..Default::default()
        };
        let body = progress_in(&u, Some(&p), &tracks);
        assert_eq!(body.locator, p.locator);
        assert_eq!(body.file_id.as_deref(), Some("e"));
        assert_eq!(body.audio_file_id.as_deref(), Some("t2"));
        assert_eq!(body.audio_seconds, Some(12.5));
        assert_eq!(
            body.base_updated_at.as_deref(),
            Some("2027-01-01T00:00:00Z")
        );
    }

    #[test]
    fn audio_locators_are_per_file() {
        let tracks = [track("t1", 0.0, 10.0), track("t2", 10.0, 90.0)];
        let u = ProgressUpdate {
            current_secs: Some(12.5),
            ..Default::default()
        };
        let body = progress_in(&u, None, &tracks);
        let loc = body.locator.unwrap();
        assert_eq!(loc, json!({"type": "audio", "file_id": "t2", "ms": 2500}));
        assert_eq!(locator_secs(&tracks, &loc), Some(12.5));
        assert_eq!(body.base_updated_at, None);
    }

    #[test]
    fn reading_places_round_trip() {
        let u = ProgressUpdate {
            ebook_location: Some(epub_cfi(2)),
            ebook_progress: Some(0.5),
            ..Default::default()
        };
        let body = progress_in(&u, Some(&prev(json!({"type": "audio", "ms": 1}))), &[]);
        assert_eq!(
            body.locator,
            Some(json!({"type": "epub", "spine": 2, "total_progression": 0.5}))
        );
        assert_eq!(body.audio_seconds, Some(5.0));
        let mut out = prev(body.locator.unwrap());
        out.percent = 0.5;
        let m = media_progress(&out);
        assert_eq!(m.ebook_location.as_deref(), Some("epubcfi(/6/6!/4)"));
        assert_eq!(m.ebook_progress, Some(0.5));
        assert_eq!(m.current_secs, 5.0);

        let comic = ProgressUpdate {
            ebook_location: Some("4".into()),
            ebook_progress: Some(0.2),
            ..Default::default()
        };
        let body = progress_in(&comic, None, &[]);
        assert_eq!(body.locator.as_ref().unwrap()["page"], 4);
        assert_eq!(
            media_progress(&prev(body.locator.unwrap()))
                .ebook_location
                .as_deref(),
            Some("4")
        );
    }

    #[test]
    fn kinds_and_series() {
        let f = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(kind_of(&f(&["m4b"])).0, ItemKind::Audiobook);
        assert_eq!(
            kind_of(&f(&["pdf", "epub", "mp3"])),
            (ItemKind::Both, Some("epub".into()))
        );
        assert_eq!(series_line("Dune", Some(2.0)), "Dune #2");
        assert_eq!(series_line("Dune", Some(2.5)), "Dune #2.5");
        assert_eq!(series_line("Dune", None), "Dune");
    }
}
