//! Kavita as a [`LibrarySource`]: sign-in, libraries, series and their chapters, collections,
//! search, covers, downloads and reading progress.
//!
//! Written against Kavita's source (Kareadita/Kavita, `develop` at the end of 2026, which still
//! serves the 0.8.x API: `Kavita.Server/Controllers`, `Kavita.Models/DTOs`).
//!
//! ## Signing in
//!
//! - **Password**: `POST api/Account/login` `{username, password}` returns a `UserDto` with a JWT
//!   (`token`), a refresh token and the user's `apiKey`. Only the API key is kept, in the secure
//!   store ([`crate::store`]) as a [`CredentialKind::ApiKey`] credential; the password and the
//!   refresh token are dropped at once.
//! - **API key** (Kavita's user settings): `POST api/Plugin/authenticate?apiKey=…&pluginName=…`
//!   returns a `UserDto` with a fresh JWT. This is also how a saved account gets its JWT.
//!
//! The JWT lives in memory only. A 401 gets one fresh JWT from the API key and a retry; a second
//! 401, or a refused API key, forgets the saved sign-in ([`Error::SignInRequired`]). Signing out
//! only forgets the key here: it stays valid on the server until the user rotates it in Kavita.
//! Cover images are fetched with the API key as the `apiKey` query parameter, as Kavita's web app
//! does. Keys and tokens are [`Secret`]s, and the key is scrubbed from network errors, whose text
//! can include the request URL.
//!
//! ## Ids
//!
//! A Kavita *series* is what the user browses: its item id is `s<seriesId>`. Its chapters (from
//! `GET api/Series/volumes`) are items `c<chapterId>`. Opening a series opens its first chapter
//! that isn't fully read (or the first one); progress for `s…` goes to the chapter chosen the same
//! way, so once that chapter is finished `s…` moves on to the next one.
//!
//! Progress is Kavita's page number (`pageNum`, 0-based, equal to the page count once read). For
//! archives and PDFs it is shared with the readers as the 1-based page in `ebook_location`
//! ([`progress::page_location`]); EPUBs use `ebook_progress` only, since Kavita's EPUB pages are
//! its own split of the book.
//!
//! ## Not verified against a running server
//!
//! - `POST api/Series/all-v2` with a `Libraries` (19) / `Equal` (0) filter statement is what
//!   Kavita's web app sends for a library; `Equal` = 0 is from the web app, not the server source.
//!   Servers without `all-v2` (0.7.x before the v2 filters) fall back to
//!   `POST api/Series/all?libraryId=` with an empty filter, which is from memory.
//! - `GET api/Chapter?chapterId=` is 0.8; older servers fall back to `GET api/Series/chapter`.
//! - `GET api/Library` (the 0.7 list of libraries) is only a fallback for `api/Library/libraries`.
//! - Whether enums arrive as numbers or names: both are accepted.
//!
//! Images-only chapters (a folder of pictures) and chapters split over several files are
//! downloaded by Kavita as a zip of the originals, which no reader here opens; they are refused
//! with [`Error::Unsupported`].

pub mod models;

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use reqwest::Method;
use reqwest::blocking::RequestBuilder;
use reqwest::header::RANGE;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::abs::client_user_agent;
use crate::api::http::{Http, error_chain, normalize_with_suffixes};
use crate::credential::{Credential, CredentialKind, SavedCredential, account_key};
use crate::download::CHUNK_TIMEOUT;
use crate::echobook::ClientInfo;
use crate::error::{Error, Result};
use crate::meta::Compatibility;
use crate::progress;
use crate::secret::Secret;
use crate::source::{
    AccountInfo, Browse, Challenge, Group, ItemDetail, ItemKind, ItemSummary, Library,
    LibrarySource, MediaFile, MediaProgress, Page, ProgressUpdate, SearchResults, ServerStatus,
    SignInStep, SourceKind,
};
use crate::store::SecretStore;

use models::*;

/// The secure-store prefix for Kavita accounts.
pub const KEY_PREFIX: &str = "kavita";
/// What Kavita's plugin log calls us.
const PLUGIN_NAME: &str = "EchoBook";
/// Kavita's volume number for chapters that aren't in a volume.
const LOOSE_LEAF_VOLUME: f64 = -100_000.0;
/// Kavita's chapter range for a file that is a whole volume.
const DEFAULT_CHAPTER: &str = "-100000";

/// What a Kavita item id names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Series(i64),
    Chapter(i64),
}

/// The chapter an item id reads, with what Kavita needs to save progress on it.
#[derive(Debug, Clone)]
struct Resolved {
    chapter: ChapterDto,
    volume_id: i64,
    series_id: i64,
    library_id: i64,
    title: String,
}

#[derive(Debug)]
pub struct KavitaSource {
    http: Http,
    auth: SavedCredential,
    /// The JWT for this run, from the API key. Never saved.
    jwt: Mutex<Option<Secret>>,
    /// The server's version, once a sign-in has said it.
    version: Mutex<String>,
}

impl KavitaSource {
    pub fn new(server_url: &str, client: ClientInfo, store: Arc<dyn SecretStore>) -> Result<Self> {
        let base = normalize_with_suffixes(server_url, &["/api"])?;
        Ok(Self {
            http: Http::new(base, &client_user_agent(&client))?,
            auth: SavedCredential::new(store),
            jwt: Mutex::new(None),
            version: Mutex::new(String::new()),
        })
    }

    pub fn restore(
        server_url: &str,
        client: ClientInfo,
        store: Arc<dyn SecretStore>,
        key: &str,
    ) -> Result<Self> {
        let mut source = Self::new(server_url, client, store.clone())?;
        source.auth = SavedCredential::restore(store, key);
        Ok(source)
    }

    fn jwt_slot(&self) -> MutexGuard<'_, Option<Secret>> {
        self.jwt.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn remember(&self, user: &User) {
        if let Some(v) = user.kavita_version.as_deref().filter(|v| !v.is_empty()) {
            *self.version.lock().unwrap_or_else(|p| p.into_inner()) = v.to_string();
        }
    }

    /// `POST api/Plugin/authenticate`: a JWT for an API key.
    fn authenticate(&self, key: &Secret) -> Result<User> {
        let req = self
            .http
            .request(Method::POST, "api/Plugin/authenticate")?
            .query(&[("apiKey", key.expose()), ("pluginName", PLUGIN_NAME)]);
        let user: User = self.http.json(req).map_err(|e| redact(e, key))?;
        self.remember(&user);
        Ok(user)
    }

    /// The JWT, getting one from the saved API key when there is none yet.
    fn token(&self) -> Result<Secret> {
        if let Some(t) = self.jwt_slot().clone() {
            return Ok(t);
        }
        let cred = self.auth.get()?;
        let user = match self.authenticate(&cred.secret) {
            Ok(u) => u,
            Err(Error::Unauthorized(_)) | Err(Error::Api { status: 400, .. }) => {
                self.auth.forget();
                return Err(Error::SignInRequired);
            }
            Err(e) => return Err(e),
        };
        let token = user
            .token
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::Decode("sign-in without a token".into()))?;
        *self.jwt_slot() = Some(token.clone());
        Ok(token)
    }

    /// Run a request with the JWT. On a 401 a fresh JWT is fetched once and the request retried;
    /// a second 401 ends the session.
    fn authed<T>(&self, call: impl Fn(&Secret) -> Result<T>) -> Result<T> {
        let token = self.token()?;
        match call(&token) {
            Err(Error::Unauthorized(_)) => {
                {
                    let mut slot = self.jwt_slot();
                    if slot.as_ref() == Some(&token) {
                        *slot = None;
                    }
                }
                let token = self.token()?;
                match call(&token) {
                    Err(Error::Unauthorized(_)) => {
                        *self.jwt_slot() = None;
                        self.auth.forget();
                        Err(Error::SignInRequired)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T> {
        self.authed(|t| {
            let req = self
                .http
                .request(Method::GET, path)?
                .query(query)
                .bearer_auth(t.expose());
            self.http.json(req).map_err(friendly)
        })
    }

    /// A POST whose JSON answer is decoded, with the `Pagination` header's total when there is
    /// one.
    fn post_paged<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        body: &B,
    ) -> Result<(T, Option<usize>)> {
        self.authed(|t| {
            let req = self
                .http
                .request(Method::POST, path)?
                .query(query)
                .json(body)
                .bearer_auth(t.expose());
            self.paged(req)
        })
    }

    fn get_paged<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<(T, Option<usize>)> {
        self.authed(|t| {
            let req = self
                .http
                .request(Method::GET, path)?
                .query(query)
                .bearer_auth(t.expose());
            self.paged(req)
        })
    }

    fn paged<T: DeserializeOwned>(&self, req: RequestBuilder) -> Result<(T, Option<usize>)> {
        let resp = self.http.send(req).map_err(friendly)?;
        let total = resp
            .headers()
            .get("Pagination")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| serde_json::from_str::<PaginationHeader>(v).ok())
            .map(|p| p.total_items);
        let text = resp.text().map_err(|e| Error::Network(error_chain(&e)))?;
        let text = if text.trim().is_empty() {
            "null"
        } else {
            &text
        };
        let data = serde_json::from_str(text).map_err(|e| Error::Decode(e.to_string()))?;
        Ok((data, total))
    }

    /// One page (from 0) of a library's series, and how many there are.
    fn series_page(&self, library: i64, page: usize, per_page: usize) -> Result<Page<SeriesDto>> {
        let query = [
            ("PageNumber", (page + 1).to_string()),
            ("PageSize", per_page.max(1).to_string()),
        ];
        let (list, total): (Vec<SeriesDto>, _) =
            match self.post_paged("api/Series/all-v2", &query, &SeriesFilter::library(library)) {
                Err(Error::Api { status: 404, .. }) => {
                    let mut q = query.to_vec();
                    q.push(("libraryId", library.to_string()));
                    self.post_paged("api/Series/all", &q, &serde_json::json!({}))?
                }
                other => other?,
            };
        let total = total.unwrap_or(page * per_page + list.len());
        Ok(Page { items: list, total })
    }

    fn series_dto(&self, id: i64) -> Result<SeriesDto> {
        self.get(&format!("api/Series/{id}"), &[])
    }

    fn volumes(&self, series_id: i64) -> Result<Vec<VolumeDto>> {
        self.get("api/Series/volumes", &[("seriesId", series_id.to_string())])
    }

    fn chapter_dto(&self, id: i64) -> Result<ChapterDto> {
        let q = [("chapterId", id.to_string())];
        match self.get("api/Chapter", &q) {
            Err(Error::Api { status: 404, .. }) => self.get("api/Series/chapter", &q),
            other => other,
        }
    }

    /// The chapter an id reads, with its series (when it is a chapter id, the series it is in).
    fn resolve(&self, target: Target) -> Result<(Resolved, SeriesDto, Vec<VolumeDto>)> {
        let (series, volumes, chapter_id) = match target {
            Target::Series(id) => (self.series_dto(id)?, self.volumes(id)?, None),
            Target::Chapter(id) => {
                let series: SeriesDto = self.get(
                    "api/Search/series-for-chapter",
                    &[("chapterId", id.to_string())],
                )?;
                if series.id == 0 {
                    return Err(not_found());
                }
                let volumes = self.volumes(series.id)?;
                (series, volumes, Some(id))
            }
        };
        let resolved = match chapter_id {
            Some(id) => match find_chapter(&volumes, id) {
                Some(r) => r,
                // Not in the volume list (an odd server): ask for the chapter itself.
                None => {
                    let chapter = self.chapter_dto(id)?;
                    let title = chapter_title(None, &chapter);
                    (chapter.clone(), chapter.volume_id, title)
                }
            },
            None => pick_chapter(&volumes).ok_or_else(|| Error::Api {
                status: 404,
                detail: "This series has no chapters to read.".into(),
            })?,
        };
        let (chapter, volume_id, title) = resolved;
        Ok((
            Resolved {
                chapter,
                volume_id,
                series_id: series.id,
                library_id: series.library_id,
                title,
            },
            series,
            volumes,
        ))
    }

    fn metadata(&self, series_id: i64) -> Result<Option<SeriesMetadata>> {
        match self.get(
            "api/Series/metadata",
            &[("seriesId", series_id.to_string())],
        ) {
            Ok(m) => Ok(m),
            Err(e @ (Error::SignInRequired | Error::RateLimited { .. })) => Err(e),
            Err(_) => Ok(None),
        }
    }

    fn chapter_summary(&self, r: &Resolved, series: &SeriesDto) -> ItemSummary {
        ItemSummary {
            id: format!("c{}", r.chapter.id),
            library_id: series.library_id.to_string(),
            title: r.title.clone(),
            subtitle: None,
            authors: names(&r.chapter.writers),
            narrators: String::new(),
            series: Some(series_name(series)),
            kind: ItemKind::Ebook,
            duration_secs: None,
            ebook_format: chapter_format(&r.chapter),
            has_cover: true,
        }
    }
}

/// Kavita's 404s and 403s, in words.
fn friendly(e: Error) -> Error {
    match e {
        Error::Api { status: 404, .. } => Error::Api {
            status: 404,
            detail: "Kavita couldn't find that. It may have been removed.".into(),
        },
        Error::Api { status: 403, .. } => Error::Api {
            status: 403,
            detail: "Your Kavita account isn't allowed to do that.".into(),
        },
        other => other,
    }
}

fn not_found() -> Error {
    Error::Api {
        status: 404,
        detail: "Not found.".into(),
    }
}

/// Network errors can quote the request URL; take the key out of them.
fn redact(e: Error, key: &Secret) -> Error {
    let k = key.expose();
    if k.is_empty() {
        return e;
    }
    let encoded: String = url_encode(k);
    let scrub = |s: String| s.replace(k, "[redacted]").replace(&encoded, "[redacted]");
    match e {
        Error::Network(s) => Error::Network(scrub(s)),
        Error::Api { status, detail } => Error::Api {
            status,
            detail: scrub(detail),
        },
        Error::Unauthorized(s) => Error::Unauthorized(scrub(s)),
        Error::Decode(s) => Error::Decode(scrub(s)),
        other => other,
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A Kavita id (a positive number) from a string, or "not found".
fn number(id: &str) -> Result<i64> {
    if id.is_empty() || id.len() > 18 || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err(not_found());
    }
    id.parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(not_found)
}

fn parse_item(id: &str) -> Result<Target> {
    if let Some(n) = id.strip_prefix('s') {
        Ok(Target::Series(number(n)?))
    } else if let Some(n) = id.strip_prefix('c') {
        Ok(Target::Chapter(number(n)?))
    } else {
        Err(not_found())
    }
}

/// A series id as [`LibrarySource::series`] gives it (`s12`), or a bare number.
fn parse_series(id: &str) -> Result<i64> {
    number(id.strip_prefix('s').unwrap_or(id))
}

/// A `MangaFormat` as its number, whether the server wrote a number or a name.
fn format_code(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "image" => Some(0),
            "archive" => Some(1),
            "unknown" => Some(2),
            "epub" => Some(3),
            "pdf" => Some(4),
            _ => None,
        },
        _ => None,
    }
}

/// The ebook format a series or file's `MangaFormat` stands for. Images and unknown files have
/// none.
fn format_name(v: &Value) -> Option<String> {
    match format_code(v)? {
        1 => Some("cbz"),
        3 => Some("epub"),
        4 => Some("pdf"),
        _ => None,
    }
    .map(str::to_string)
}

/// Whether readers keep a page number for this format (archives and PDFs).
fn is_paged(v: &Value) -> bool {
    matches!(format_code(v), Some(1) | Some(4))
}

fn file_extension(f: &MangaFileDto) -> Option<String> {
    let from = f.extension.clone().filter(|e| !e.is_empty()).or_else(|| {
        Path::new(&f.file_path.replace('\\', "/"))
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_string)
    })?;
    let e = from.trim_start_matches('.').to_ascii_lowercase();
    (!e.is_empty() && e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric())).then_some(e)
}

fn chapter_format(ch: &ChapterDto) -> Option<String> {
    let file = ch.files.first()?;
    let name = format_name(&file.format)?;
    if name == "cbz" {
        // Archives may be cbr, cb7, zip…: the reader wants the real one.
        return Some(file_extension(file).unwrap_or(name));
    }
    Some(name)
}

fn chapter_format_value(ch: &ChapterDto) -> Value {
    ch.files
        .first()
        .map(|f| f.format.clone())
        .unwrap_or(Value::Null)
}

fn names(people: &[Person]) -> String {
    people
        .iter()
        .map(|p| p.name.trim())
        .filter(|n| !n.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn non_empty(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn series_name(s: &SeriesDto) -> String {
    non_empty(s.name.as_deref())
        .or_else(|| non_empty(s.localized_name.as_deref()))
        .unwrap_or_else(|| format!("Series {}", s.id))
}

fn series_summary(s: &SeriesDto) -> ItemSummary {
    ItemSummary {
        id: format!("s{}", s.id),
        library_id: s.library_id.to_string(),
        title: series_name(s),
        subtitle: None,
        authors: String::new(),
        narrators: String::new(),
        series: None,
        kind: ItemKind::Ebook,
        duration_secs: None,
        ebook_format: format_name(&s.format),
        has_cover: true,
    }
}

fn is_loose_leaf(v: &VolumeDto) -> bool {
    (v.min_number - LOOSE_LEAF_VOLUME).abs() < 0.5 || v.name == DEFAULT_CHAPTER
}

/// A chapter's name: its own title, else "Volume 2", "Chapter 5" or "Volume 2, Chapter 5".
fn chapter_title(volume: Option<&VolumeDto>, ch: &ChapterDto) -> String {
    if let Some(t) = non_empty(Some(&ch.title_name)) {
        return t;
    }
    if ch.is_special
        && let Some(t) = non_empty(Some(&ch.title)).or_else(|| non_empty(Some(&ch.range)))
    {
        return t;
    }
    let volume = volume.filter(|v| !is_loose_leaf(v) && !v.name.is_empty());
    let whole_volume = ch.range.is_empty() || ch.range == DEFAULT_CHAPTER;
    match (volume, whole_volume) {
        (Some(v), true) => format!("Volume {}", v.name),
        (Some(v), false) => format!("Volume {}, Chapter {}", v.name, ch.range),
        (None, false) => format!("Chapter {}", ch.range),
        (None, true) => non_empty(Some(&ch.title))
            .or_else(|| non_empty(Some(&ch.volume_title)))
            .unwrap_or_else(|| format!("Chapter {}", ch.id)),
    }
}

/// Every chapter of a series in reading order, with its volume id and title.
fn chapters(volumes: &[VolumeDto]) -> Vec<(ChapterDto, i64, String)> {
    volumes
        .iter()
        .flat_map(|v| {
            v.chapters
                .iter()
                .map(move |c| (c.clone(), v.id, chapter_title(Some(v), c)))
        })
        .collect()
}

/// The chapter to open: the first not fully read, else the first.
fn pick_chapter(volumes: &[VolumeDto]) -> Option<(ChapterDto, i64, String)> {
    let all = chapters(volumes);
    let unread = all.iter().position(|(c, _, _)| c.pages_read < c.pages);
    let i = unread.unwrap_or(0);
    all.into_iter().nth(i)
}

fn find_chapter(volumes: &[VolumeDto], id: i64) -> Option<(ChapterDto, i64, String)> {
    chapters(volumes).into_iter().find(|(c, _, _)| c.id == id)
}

/// `2024-05-01T10:20:30.123Z` (with or without the zone; Kavita's `…Utc` fields are UTC) in
/// milliseconds since the epoch.
fn parse_utc_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, time) = s.split_once('T')?;
    let days = crate::date::parse_ymd(date)?;
    let time = time.trim_end_matches('Z');
    let time = time.split(['+']).next()?;
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut parts = hms.split(':');
    let h: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let sec: i64 = parts.next().unwrap_or("0").parse().ok()?;
    let ms: i64 = format!("{:0<3}", frac.chars().take(3).collect::<String>())
        .parse()
        .unwrap_or(0);
    let ms = i64::from(days) * 86_400_000 + ((h * 60 + m) * 60 + sec) * 1000 + ms;
    // Kavita writes `0001-01-01T00:00:00` for "never"; parse_ymd can't go before 1970.
    (ms > 0).then_some(ms)
}

/// Kavita's page number as the app's progress.
fn progress_from(
    item_id: &str,
    page_num: i64,
    pages: i64,
    paged: bool,
    modified: Option<&str>,
) -> Option<MediaProgress> {
    if page_num <= 0 {
        return None;
    }
    let pages = pages.max(0);
    let finished = pages > 0 && page_num >= pages;
    let fraction = if pages > 0 {
        (page_num as f64 / pages as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let page = if pages > 0 {
        page_num.min(pages - 1)
    } else {
        page_num
    };
    Some(MediaProgress {
        item_id: item_id.to_string(),
        finished,
        progress: fraction,
        ebook_progress: Some(fraction),
        ebook_location: paged.then(|| progress::page_location(page as usize)),
        last_update_ms: modified.and_then(parse_utc_ms).unwrap_or(0),
        ..MediaProgress::default()
    })
}

/// The page number to save for an update, or `None` when the update says nothing about the
/// ebook.
fn page_for_update(update: &ProgressUpdate, pages: i64, paged: bool) -> Option<i64> {
    if update.finished == Some(true) {
        return Some(pages);
    }
    let from_location = update
        .ebook_location
        .as_deref()
        .filter(|_| paged)
        .and_then(progress::page_from_location)
        .map(|p| p as i64);
    let from_fraction = update
        .ebook_progress
        .map(|p| (p.clamp(0.0, 1.0) * pages as f64).round() as i64);
    let page = from_location.or(from_fraction).or_else(|| {
        // Marked not finished with nothing else: back to the start.
        (update.finished == Some(false)).then_some(0)
    })?;
    Some(page.clamp(0, pages.max(0)))
}

fn media_file(r: &Resolved) -> Result<MediaFile> {
    let ch = &r.chapter;
    if !ch.files.is_empty() {
        match format_code(&chapter_format_value(ch)) {
            Some(1) | Some(3) | Some(4) => {}
            Some(0) => {
                return Err(Error::Unsupported(
                    "reading books that are folders of images (download them as a zip from Kavita)",
                ));
            }
            _ => return Err(Error::Unsupported("this kind of file")),
        }
    }
    let [file] = ch.files.as_slice() else {
        if ch.files.is_empty() {
            return Err(Error::Api {
                status: 404,
                detail: "This chapter has no file to read.".into(),
            });
        }
        return Err(Error::Unsupported(
            "reading chapters split across several files",
        ));
    };
    let ext = file_extension(file)
        .or_else(|| format_name(&file.format))
        .unwrap_or_else(|| "bin".into());
    let stem = Path::new(&file.file_path.replace('\\', "/"))
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| r.title.clone());
    let mime = match format_code(&file.format) {
        Some(3) => Some("application/epub+zip"),
        Some(4) => Some("application/pdf"),
        Some(1) if ext == "cbz" => Some("application/vnd.comicbook+zip"),
        _ => None,
    };
    Ok(MediaFile {
        id: format!("c{}", ch.id),
        name: format!("{stem}.{ext}"),
        url: format!("api/Download/chapter?chapterId={}", ch.id),
        mime: mime.map(str::to_string),
        size: (file.bytes > 0).then_some(file.bytes),
        duration_secs: 0.0,
        start_secs: 0.0,
    })
}

fn library_type(v: &Value) -> &'static str {
    let code = match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => match s.to_ascii_lowercase().as_str() {
            "manga" => Some(0),
            "comic" => Some(1),
            "book" => Some(2),
            "image" => Some(3),
            "lightnovel" => Some(4),
            "comicvine" => Some(5),
            _ => None,
        },
        _ => None,
    };
    match code {
        Some(0) => "Manga",
        Some(1) | Some(5) => "Comics",
        Some(2) => "Books",
        Some(3) => "Images",
        Some(4) => "Light novels",
        _ => "",
    }
}

fn paginate<T: Clone>(all: &[T], page: usize, per_page: usize) -> Page<T> {
    let per_page = per_page.max(1);
    let items = all
        .iter()
        .skip(page.saturating_mul(per_page))
        .take(per_page)
        .cloned()
        .collect();
    Page {
        items,
        total: all.len(),
    }
}

impl LibrarySource for KavitaSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Kavita
    }

    fn server_url(&self) -> String {
        self.http.base().to_string()
    }

    fn check_server(&self) -> Result<ServerStatus> {
        let not_kavita = || Error::Api {
            status: 404,
            detail: "There's no Kavita server at this address.".into(),
        };
        let req = self.http.request(Method::GET, "api/Admin/exists")?;
        let exists: Value = self.http.json(req).map_err(|e| match e {
            Error::Api { status: 404, .. } | Error::Decode(_) => not_kavita(),
            other => other,
        })?;
        let Value::Bool(exists) = exists else {
            return Err(not_kavita());
        };
        Ok(ServerStatus {
            server_version: self
                .version
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
            compatibility: Compatibility::Ok,
            needs_setup: !exists,
        })
    }

    fn has_session(&self) -> bool {
        self.jwt_slot().is_some() || self.auth.has_session()
    }

    fn store_key(&self) -> Option<String> {
        self.auth.key()
    }

    fn take_warning(&self) -> Option<String> {
        self.auth.take_warning()
    }

    fn sign_in(&self, username: &str, password: &Secret, _device: &str) -> Result<SignInStep> {
        let username = username.trim();
        let req = self
            .http
            .request(Method::POST, "api/Account/login")?
            .json(&LoginRequest { username, password });
        let user: User = self.http.json(req).map_err(|e| match e {
            Error::Unauthorized(_) => Error::Unauthorized("Wrong username or password.".into()),
            other => other,
        })?;
        self.remember(&user);
        let key = user
            .api_key
            .clone()
            .filter(|k| !k.is_empty())
            .ok_or_else(|| Error::Api {
                status: 400,
                detail: "Kavita signed you in but didn't give EchoBook an API key. Copy one from \
                         Kavita's user settings and sign in with it instead."
                    .into(),
            })?;
        let name = if user.username.is_empty() {
            username.to_string()
        } else {
            user.username.clone()
        };
        *self.jwt_slot() = user.token.clone().filter(|t| !t.is_empty());
        self.auth.accept(
            account_key(KEY_PREFIX, self.http.base(), &name),
            Credential::new(&name, key, CredentialKind::ApiKey),
        );
        Ok(SignInStep::SignedIn)
    }

    fn submit_second_factor(&self, _challenge: &Challenge, _code: &str) -> Result<()> {
        Err(Error::Unsupported("two-factor codes"))
    }

    fn supports_api_key(&self) -> bool {
        true
    }

    fn sign_in_with_key(&self, key: &Secret) -> Result<String> {
        let key = Secret::new(key.expose().trim());
        if key.is_empty() {
            return Err(Error::Unauthorized("Enter an API key.".into()));
        }
        let user = self.authenticate(&key).map_err(|e| match e {
            Error::Unauthorized(_) | Error::Api { status: 400, .. } => Error::Unauthorized(
                "Kavita didn't accept that API key. Copy it again from Kavita's user settings."
                    .into(),
            ),
            other => other,
        })?;
        let token = user
            .token
            .clone()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::Decode("sign-in without a token".into()))?;
        *self.jwt_slot() = Some(token);
        self.auth.accept(
            account_key(KEY_PREFIX, self.http.base(), &user.username),
            Credential::new(&user.username, key, CredentialKind::ApiKey),
        );
        Ok(user.username)
    }

    /// Forgets the API key on this device. It stays valid on the server: Kavita has no way for
    /// a client to revoke it, so the user rotates it in Kavita's settings if they want it gone.
    fn sign_out(&self) -> Result<()> {
        *self.jwt_slot() = None;
        self.auth.forget();
        Ok(())
    }

    fn account(&self) -> Result<AccountInfo> {
        let cred = self.auth.get()?;
        let me: Option<User> = match self.get::<User>("api/Account", &[]) {
            Ok(u) if !u.username.is_empty() => Some(u),
            Ok(_) | Err(Error::Api { .. }) | Err(Error::Decode(_)) => None,
            Err(e) => return Err(e),
        };
        let username = me
            .as_ref()
            .map(|u| u.username.clone())
            .unwrap_or_else(|| cred.username.clone());
        Ok(AccountInfo {
            id: me
                .as_ref()
                .filter(|u| u.id > 0)
                .map(|u| u.id.to_string())
                .unwrap_or_else(|| username.clone()),
            display_name: username.clone(),
            username,
            email: me.and_then(|u| u.email).filter(|e| !e.is_empty()),
            two_factor: false,
        })
    }

    fn libraries(&self) -> Result<Vec<Library>> {
        let list: Vec<LibraryDto> = match self.get("api/Library/libraries", &[]) {
            Err(Error::Api { status: 404, .. }) => self.get("api/Library", &[])?,
            other => other?,
        };
        Ok(list
            .into_iter()
            .map(|l| Library {
                id: l.id.to_string(),
                name: l.name.unwrap_or_else(|| format!("Library {}", l.id)),
                description: library_type(&l.kind).to_string(),
                access: None,
                created: None,
            })
            .collect())
    }

    fn library(&self, id: &str) -> Result<Library> {
        number(id)?;
        self.libraries()?
            .into_iter()
            .find(|l| l.id == id)
            .ok_or_else(|| friendly(not_found()))
    }

    fn supports_device_list(&self) -> bool {
        false
    }

    fn items(
        &self,
        library_id: &str,
        browse: &Browse,
        page: usize,
        per_page: usize,
    ) -> Result<Page<ItemSummary>> {
        let lib = number(library_id)?;
        match browse {
            Browse::All => {
                let p = self.series_page(lib, page, per_page)?;
                Ok(Page {
                    items: p.items.iter().map(series_summary).collect(),
                    total: p.total,
                })
            }
            Browse::Series(sid) => {
                let sid = parse_series(sid)?;
                let series = self.series_dto(sid)?;
                let volumes = self.volumes(sid)?;
                let all: Vec<ItemSummary> = chapters(&volumes)
                    .into_iter()
                    .map(|(chapter, volume_id, title)| {
                        let r = Resolved {
                            chapter,
                            volume_id,
                            series_id: sid,
                            library_id: series.library_id,
                            title,
                        };
                        self.chapter_summary(&r, &series)
                    })
                    .collect();
                Ok(paginate(&all, page, per_page))
            }
            Browse::Collection(cid) => {
                let cid = number(cid)?;
                let query = [
                    ("collectionId", cid.to_string()),
                    ("PageNumber", (page + 1).to_string()),
                    ("PageSize", per_page.max(1).to_string()),
                ];
                let (list, total): (Vec<SeriesDto>, _) =
                    self.get_paged("api/Series/series-by-collection", &query)?;
                let total = total.unwrap_or(page * per_page + list.len());
                Ok(Page {
                    items: list.iter().map(series_summary).collect(),
                    total,
                })
            }
            Browse::Author(_) => Err(Error::Unsupported("browsing Kavita by author")),
        }
    }

    fn series(&self, library_id: &str) -> Result<Vec<Group>> {
        let lib = number(library_id)?;
        let mut out = Vec::new();
        let per_page = 500;
        for page in 0.. {
            let p = self.series_page(lib, page, per_page)?;
            let got = p.items.len();
            out.extend(p.items.iter().map(|s| Group {
                id: format!("s{}", s.id),
                name: series_name(s),
                description: None,
                book_count: None,
            }));
            if got < per_page || out.len() >= p.total {
                break;
            }
        }
        Ok(out)
    }

    fn collections(&self, _library_id: &str) -> Result<Vec<Group>> {
        // Kavita's collections aren't tied to a library: every one the user can see is listed.
        let list: Vec<CollectionDto> = self.get("api/Collection", &[])?;
        Ok(list
            .into_iter()
            .map(|c| Group {
                id: c.id.to_string(),
                name: c.title,
                description: c.summary.filter(|s| !s.trim().is_empty()),
                book_count: c.item_count.filter(|n| *n > 0).map(|n| n as usize),
            })
            .collect())
    }

    fn search(&self, library_id: &str, query: &str) -> Result<SearchResults> {
        let lib = number(library_id)?;
        let query = query.trim();
        if query.is_empty() {
            return Ok(SearchResults::default());
        }
        let found: models::SearchResults = self.get(
            "api/Search/search",
            &[
                ("queryString", query.to_string()),
                ("includeChapterAndFiles", "false".into()),
            ],
        )?;
        let items = found
            .series
            .into_iter()
            .filter(|s| s.library_id == lib)
            .map(|s| {
                series_summary(&SeriesDto {
                    id: s.series_id,
                    name: Some(s.name),
                    localized_name: s.localized_name,
                    format: s.format,
                    library_id: s.library_id,
                    ..SeriesDto::default()
                })
            })
            .collect();
        Ok(SearchResults {
            items,
            ..SearchResults::default()
        })
    }

    fn item(&self, id: &str) -> Result<ItemDetail> {
        let target = parse_item(id)?;
        let (r, series, volumes) = self.resolve(target)?;
        let ebook = media_file(&r)?;
        let meta = self.metadata(series.id)?;
        let paged = is_paged(&chapter_format_value(&r.chapter));
        let progress = progress_from(
            id,
            r.chapter.pages_read,
            r.chapter.pages,
            paged,
            r.chapter.last_reading_progress_utc.as_deref(),
        );
        let chapter_count: usize = volumes.iter().map(|v| v.chapters.len()).sum();
        let (summary, description) = match target {
            Target::Series(_) => {
                let mut s = series_summary(&series);
                s.ebook_format = chapter_format(&r.chapter).or(s.ebook_format);
                s.authors = meta
                    .as_ref()
                    .map(|m| names(&m.writers))
                    .filter(|a| !a.is_empty())
                    .unwrap_or_else(|| names(&r.chapter.writers));
                let about = meta.as_ref().and_then(|m| non_empty(m.summary.as_deref()));
                let which = if chapter_count > 1 {
                    Some(format!("Opens {}.", r.title))
                } else {
                    None
                };
                let text = match (about, which) {
                    (Some(a), Some(w)) => Some(format!("{a}\n\n{w}")),
                    (a, w) => a.or(w),
                };
                (s, text)
            }
            Target::Chapter(_) => {
                let mut s = self.chapter_summary(&r, &series);
                if s.authors.is_empty() {
                    s.authors = meta.as_ref().map(|m| names(&m.writers)).unwrap_or_default();
                }
                let text = non_empty(r.chapter.summary.as_deref())
                    .or_else(|| meta.as_ref().and_then(|m| non_empty(m.summary.as_deref())));
                (s, text)
            }
        };
        let publisher = non_empty(Some(&names(&r.chapter.publishers))).or_else(|| {
            meta.as_ref()
                .and_then(|m| non_empty(Some(&names(&m.publishers))))
        });
        let published = meta
            .as_ref()
            .filter(|m| m.release_year > 0)
            .map(|m| m.release_year.to_string());
        Ok(ItemDetail {
            summary,
            description,
            publisher,
            published,
            chapters: Vec::new(),
            tracks: Vec::new(),
            ebook: Some(ebook),
            progress,
        })
    }

    fn cover(&self, item_id: &str) -> Result<Vec<u8>> {
        let (path, param, id) = match parse_item(item_id)? {
            Target::Series(n) => ("api/Image/series-cover", "seriesId", n),
            Target::Chapter(n) => ("api/Image/chapter-cover", "chapterId", n),
        };
        let cred = self.auth.get()?;
        let key = &cred.secret;
        let req = self.http.request(Method::GET, path)?.query(&[
            (param, id.to_string()),
            ("apiKey", key.expose().to_string()),
        ]);
        let resp = match self.http.send(req) {
            Ok(r) => r,
            Err(Error::Unauthorized(_)) => {
                *self.jwt_slot() = None;
                self.auth.forget();
                return Err(Error::SignInRequired);
            }
            Err(e) => return Err(redact(friendly(e), key)),
        };
        let bytes = resp
            .bytes()
            .map_err(|e| redact(Error::Network(error_chain(&e)), key))?;
        Ok(bytes.to_vec())
    }

    fn download(
        &self,
        file: &MediaFile,
        dest: &Path,
        progress: &dyn Fn(u64, Option<u64>),
    ) -> Result<()> {
        let path = file.url.clone();
        crate::download::ranged_download(dest, file.size, progress, &|from, to| {
            self.authed(|t| {
                let req = self
                    .http
                    .request(Method::GET, &path)?
                    .header(RANGE, format!("bytes={from}-{to}"))
                    .timeout(CHUNK_TIMEOUT)
                    .bearer_auth(t.expose());
                self.http.send(req).map_err(|e| match e {
                    Error::Api { status: 403, .. } => Error::Api {
                        status: 403,
                        detail: "Your Kavita account isn't allowed to download. An admin can \
                                 turn on the Download role for you in Kavita."
                            .into(),
                    },
                    other => friendly(other),
                })
            })
        })
    }

    fn progress(&self, item_id: &str) -> Result<Option<MediaProgress>> {
        let (r, _, _) = self.resolve(parse_item(item_id)?)?;
        let p: ProgressDto = self.get(
            "api/Reader/get-progress",
            &[("chapterId", r.chapter.id.to_string())],
        )?;
        let paged = is_paged(&chapter_format_value(&r.chapter));
        Ok(progress_from(
            item_id,
            p.page_num,
            r.chapter.pages,
            paged,
            p.last_modified_utc.as_deref(),
        ))
    }

    fn update_progress(&self, item_id: &str, update: &ProgressUpdate) -> Result<()> {
        let (r, _, _) = self.resolve(parse_item(item_id)?)?;
        let paged = is_paged(&chapter_format_value(&r.chapter));
        let Some(page_num) = page_for_update(update, r.chapter.pages, paged) else {
            return Ok(());
        };
        let body = ProgressDto {
            volume_id: r.volume_id,
            chapter_id: r.chapter.id,
            page_num,
            series_id: r.series_id,
            library_id: r.library_id,
            book_scroll_id: None,
            last_modified_utc: None,
        };
        self.authed(|t| {
            let req = self
                .http
                .request(Method::POST, "api/Reader/progress")?
                .json(&body)
                .bearer_auth(t.expose());
            self.http.text(req).map(|_| ()).map_err(friendly)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_checked() {
        assert_eq!(parse_item("s12").unwrap(), Target::Series(12));
        assert_eq!(parse_item("c7").unwrap(), Target::Chapter(7));
        for bad in [
            "", "s", "12", "s../1", "c1/2", "s-1", "s0", "x1", "c1%2F", "s 1",
        ] {
            assert!(parse_item(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_series("s3").unwrap(), 3);
        assert_eq!(parse_series("3").unwrap(), 3);
    }

    #[test]
    fn utc_dates() {
        assert_eq!(parse_utc_ms("1970-01-02T00:00:01.5Z"), Some(86_401_500));
        assert_eq!(parse_utc_ms("0001-01-01T00:00:00"), None);
    }

    #[test]
    fn pages_both_ways() {
        let p = progress_from("c1", 5, 20, true, None).unwrap();
        assert_eq!(p.ebook_location.as_deref(), Some("6"));
        assert_eq!(p.ebook_progress, Some(0.25));
        assert!(!p.finished);
        let up = ProgressUpdate {
            ebook_location: p.ebook_location.clone(),
            ebook_progress: Some(0.9),
            ..Default::default()
        };
        assert_eq!(page_for_update(&up, 20, true), Some(5));
        assert_eq!(page_for_update(&up, 20, false), Some(18));
        let done = progress_from("c1", 20, 20, true, None).unwrap();
        assert!(done.finished);
        assert_eq!(done.ebook_location.as_deref(), Some("20"));
        assert!(progress_from("c1", 0, 20, true, None).is_none());
    }

    #[test]
    fn keys_are_scrubbed() {
        let e = redact(
            Error::Network("error for url (http://x/?apiKey=a+b)".into()),
            &Secret::new("a+b"),
        );
        assert!(!e.to_string().contains("a+b"));
        let e = redact(
            Error::Network("error for url (http://x/?apiKey=a%2Bb)".into()),
            &Secret::new("a+b"),
        );
        assert!(!e.to_string().contains("a%2Bb"));
    }
}
