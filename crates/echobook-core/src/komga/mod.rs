//! Komga as a [`LibrarySource`]: sign-in, libraries, books, series, read lists, authors, search,
//! covers, downloads and reading progress.
//!
//! Written against Komga 1.x (gotson/komga `interfaces/api/rest`: `BookController`,
//! `CommonBookController`, `SeriesController`, `ReadListController`, `ClaimController`,
//! `UserController`, `ReferentialV2Controller`, and the DTOs in `rest/dto`).
//!
//! ## Signing in
//!
//! Komga has no refresh tokens, so the whole sign-in is kept in the secure store
//! ([`crate::credential`]) and sent with every request; no session cookie is relied on.
//!
//! - **Email and password**: HTTP Basic auth.
//! - **API key** (Komga 1.13 and newer, Account Settings → API Keys): the `X-API-Key` header.
//!
//! Both are checked with `GET api/v2/users/me`. A 401 later means the password was changed or the
//! key revoked: the saved sign-in is forgotten and [`Error::SignInRequired`] returned.
//!
//! ## What maps to what
//!
//! - A Komga *book* is one file, so an item id is the book id.
//! - Browsing by series uses `api/v1/series/{id}/books`.
//! - **Collections are Komga read lists** (`api/v1/readlists`), because those are lists of books.
//!   Komga's own "collections" are lists of series, which the series view already covers.
//! - Browsing by author: authors come from `api/v2/authors` (role `writer`), and their books from
//!   `POST api/v1/books/list` with an author condition (Komga 1.19 and newer).
//! - Listing and searching books use `GET api/v1/books` and `GET api/v1/series`, which Komga
//!   1.19 marks deprecated in favour of `POST …/list` but still serves; they work on every 1.x.
//! - Progress: Komga keeps a 1-based page (`readProgress.page`) and `completed`. For comics and
//!   PDFs the page is shared as [`MediaProgress::ebook_location`] ([`page_location`]); for EPUBs
//!   Komga's "pages" are its own reading positions, so only the fraction
//!   ([`MediaProgress::ebook_progress`]) is shared.
//! - CBR and CB7 books are listed, but have no readable file: the reader opens ZIP comics only.
//!
//! ## Not verified against a running server
//!
//! The shapes here come from reading Komga's source, not from a live server. In particular
//! `actuator/info` (the version, only answered for administrators, so it is usually empty) and
//! whether `name` in a book is always without its extension.

pub mod models;

use std::path::Path;
use std::sync::Arc;

use reqwest::Method;
use reqwest::blocking::RequestBuilder;
use reqwest::header::RANGE;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::abs::client_user_agent;
use crate::api::http::{Http, error_chain, normalize_with_suffixes};
use crate::credential::{Credential, CredentialKind, SavedCredential, account_key};
use crate::download::CHUNK_TIMEOUT;
use crate::echobook::ClientInfo;
use crate::error::{Error, Result};
use crate::meta::Compatibility;
use crate::progress::{page_from_location, page_location};
use crate::secret::Secret;
use crate::source::{
    AccountInfo, Browse, Challenge, Group, ItemDetail, ItemKind, ItemSummary, Library,
    LibrarySource, MediaFile, MediaProgress, Page, ProgressUpdate, SearchResults, ServerStatus,
    SignInStep, SourceKind,
};
use crate::store::SecretStore;

use models::{
    ActuatorInfo, Author, Book, ClaimStatus, LibraryDto, ReadList, ReadProgress,
    ReadProgressUpdate, Series, SpringPage, User,
};

/// The secure-store key prefix for Komga accounts.
pub const KEY_PREFIX: &str = "komga";

/// Lists fetched whole (series, read lists, authors) are read in pages of this size, up to
/// `MAX_PAGES` pages.
const LIST_PAGE: usize = 500;
const MAX_PAGES: usize = 40;

#[derive(Debug)]
pub struct KomgaSource {
    http: Http,
    auth: SavedCredential,
}

impl KomgaSource {
    pub fn new(server_url: &str, client: ClientInfo, store: Arc<dyn SecretStore>) -> Result<Self> {
        let base = normalize_with_suffixes(server_url, &["/api/v1", "/api"])?;
        Ok(Self {
            http: Http::new(base, &client_user_agent(&client))?,
            auth: SavedCredential::new(store),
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

    /// `req` with the sign-in added.
    fn with_auth(req: RequestBuilder, c: &Credential) -> RequestBuilder {
        match c.kind {
            CredentialKind::ApiKey => req.header("X-API-Key", c.secret.expose()),
            _ => req.basic_auth(&c.username, Some(c.secret.expose())),
        }
    }

    /// Run `call` with the saved sign-in. A 401 means it no longer works: it is forgotten.
    fn authed<T>(&self, call: impl Fn(&Credential) -> Result<T>) -> Result<T> {
        let c = self.auth.get()?;
        match call(&c) {
            Err(Error::Unauthorized(_)) => {
                self.auth.forget();
                Err(Error::SignInRequired)
            }
            other => other,
        }
    }

    fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T> {
        self.authed(|c| {
            let req = self.http.request(Method::GET, path)?.query(query);
            self.http.json(Self::with_auth(req, c)).map_err(not_found)
        })
    }

    fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        body: &serde_json::Value,
    ) -> Result<T> {
        self.authed(|c| {
            let req = self
                .http
                .request(Method::POST, path)?
                .query(query)
                .json(body);
            self.http.json(Self::with_auth(req, c)).map_err(not_found)
        })
    }

    /// Every entry of a paged list, `LIST_PAGE` at a time.
    fn all_pages<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Vec<T>> {
        let mut out = Vec::new();
        for page in 0..MAX_PAGES {
            let mut q = query.to_vec();
            q.push(("page", page.to_string()));
            q.push(("size", LIST_PAGE.to_string()));
            let data: SpringPage<T> = self.get(path, &q)?;
            let n = data.content.len();
            out.extend(data.content);
            if n < LIST_PAGE || out.len() >= data.total_elements {
                break;
            }
        }
        Ok(out)
    }

    fn me_with(&self, c: &Credential) -> Result<User> {
        let req = self.http.request(Method::GET, "api/v2/users/me")?;
        self.http.json(Self::with_auth(req, c))
    }

    fn book(&self, id: &str) -> Result<Book> {
        self.get(&format!("api/v1/books/{}", seg(id)?), &[])
    }

    fn books_page(
        &self,
        path: &str,
        query: &[(&str, String)],
        page: usize,
        per_page: usize,
    ) -> Result<Page<ItemSummary>> {
        let mut q = query.to_vec();
        q.push(("page", page.to_string()));
        q.push(("size", per_page.to_string()));
        let data: SpringPage<Book> = self.get(path, &q)?;
        Ok(to_page(data))
    }
}

fn to_page(data: SpringPage<Book>) -> Page<ItemSummary> {
    let items: Vec<ItemSummary> = data.content.iter().map(summary).collect();
    Page {
        total: data.total_elements.max(items.len()),
        items,
    }
}

/// Komga answers 404 and 403 without much of a message; say what happened.
fn not_found(e: Error) -> Error {
    match e {
        Error::Api { status: 404, .. } => Error::Api {
            status: 404,
            detail: "Komga couldn't find that. It may have been removed.".into(),
        },
        Error::Api { status: 403, .. } => Error::Api {
            status: 403,
            detail: "Your Komga account isn't allowed to do that.".into(),
        },
        other => other,
    }
}

/// An id from the server as one safe path segment. Komga ids are short alphanumeric strings.
fn seg(id: &str) -> Result<&str> {
    if !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Ok(id)
    } else {
        Err(Error::Api {
            status: 404,
            detail: "Not found.".into(),
        })
    }
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// The file format for a Komga media type, and whether the app can open it.
fn format_of(media_type: &str) -> (Option<&'static str>, bool) {
    let mt = media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match mt.as_str() {
        "application/epub+zip" => (Some("epub"), true),
        "application/pdf" => (Some("pdf"), true),
        "application/zip" | "application/vnd.comicbook+zip" | "application/x-cbz" => {
            (Some("cbz"), true)
        }
        m if m.contains("rar") => (Some("cbr"), false),
        m if m.contains("7z") => (Some("cb7"), false),
        _ => (None, false),
    }
}

/// Whether Komga's page number is a real page (comics, PDFs) rather than an EPUB position.
fn page_based(book: &Book) -> bool {
    match book.media.media_profile.as_str() {
        "DIVINA" | "PDF" => true,
        "EPUB" => false,
        _ => matches!(format_of(&book.media.media_type).0, Some("cbz" | "pdf")),
    }
}

/// Writers, or everyone credited when no one is a writer.
fn authors_line(authors: &[Author]) -> String {
    let mut names: Vec<&str> = Vec::new();
    let writers: Vec<&Author> = authors
        .iter()
        .filter(|a| a.role.eq_ignore_ascii_case("writer"))
        .collect();
    let pick: Vec<&Author> = if writers.is_empty() {
        authors.iter().collect()
    } else {
        writers
    };
    for a in pick {
        let n = a.name.trim();
        if !n.is_empty() && !names.contains(&n) {
            names.push(n);
        }
    }
    names.join(", ")
}

fn summary(book: &Book) -> ItemSummary {
    let m = &book.metadata;
    let (format, readable) = format_of(&book.media.media_type);
    let series = (!book.oneshot && !book.series_title.trim().is_empty()).then(|| {
        match non_empty(&m.number) {
            Some(n) => format!("{} #{n}", book.series_title.trim()),
            None => book.series_title.trim().to_string(),
        }
    });
    ItemSummary {
        id: book.id.clone(),
        library_id: book.library_id.clone(),
        title: non_empty(&m.title).unwrap_or_else(|| book.name.clone()),
        subtitle: None,
        authors: authors_line(&m.authors),
        narrators: String::new(),
        series,
        kind: ItemKind::Ebook,
        duration_secs: None,
        ebook_format: format.filter(|_| readable).map(str::to_string),
        has_cover: true,
    }
}

fn progress_from(book: &Book, p: &ReadProgress) -> MediaProgress {
    let pages = book.media.pages_count;
    let fraction = if p.completed {
        1.0
    } else if pages > 0 {
        (f64::from(p.page) / f64::from(pages)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let location = (page_based(book) && p.page > 0).then(|| page_location(p.page as usize - 1));
    MediaProgress {
        item_id: book.id.clone(),
        finished: p.completed,
        ebook_location: location,
        ebook_progress: Some(fraction),
        last_update_ms: p
            .last_modified
            .as_deref()
            .or(p.read_date.as_deref())
            .and_then(parse_time_ms)
            .unwrap_or(0),
        ..Default::default()
    }
}

fn group_from_series(s: &Series) -> Group {
    Group {
        id: s.id.clone(),
        name: non_empty(&s.metadata.title).unwrap_or_else(|| s.name.clone()),
        description: non_empty(&s.metadata.summary),
        book_count: s.books_count,
    }
}

fn group_from_author(a: &Author) -> Group {
    Group {
        id: a.name.clone(),
        name: a.name.clone(),
        description: None,
        book_count: None,
    }
}

/// Milliseconds since the epoch for `YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM]` (UTC when no offset).
pub(crate) fn parse_time_ms(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date, time) = text.split_once(['T', ' '])?;
    let days = i64::from(crate::date::parse_ymd(date)?);
    let (clock, offset_secs) = if let Some(c) = time.strip_suffix(['Z', 'z']) {
        (c, 0)
    } else if let Some(i) = time.rfind(['+', '-']) {
        let (c, off) = time.split_at(i);
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let off = off[1..].replace(':', "");
        let h: i64 = off.get(..2)?.parse().ok()?;
        let m: i64 = off.get(2..4).unwrap_or("00").parse().ok()?;
        (c, sign * (h * 3600 + m * 60))
    } else {
        (time, 0)
    };
    let (hms, frac) = clock.split_once('.').unwrap_or((clock, ""));
    let mut parts = hms.split(':');
    let h: i64 = parts.next()?.parse().ok()?;
    let mi: i64 = parts.next()?.parse().ok()?;
    let s: i64 = parts.next().unwrap_or("0").parse().ok()?;
    if h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let ms: i64 = if frac.is_empty() {
        0
    } else {
        format!("{:0<3}", &frac[..frac.len().min(3)]).parse().ok()?
    };
    Some(((days * 86_400 + h * 3600 + mi * 60 + s) - offset_secs) * 1000 + ms)
}

impl LibrarySource for KomgaSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Komga
    }

    fn server_url(&self) -> String {
        self.http.base().to_string()
    }

    fn check_server(&self) -> Result<ServerStatus> {
        let not_komga = || Error::Api {
            status: 404,
            detail: "There's no Komga server at this address.".into(),
        };
        let req = self.http.request(Method::GET, "api/v1/claim")?;
        let claim: Option<ClaimStatus> = self.http.json(req).map_err(|e| match e {
            Error::Api {
                status: 404 | 405, ..
            }
            | Error::Decode(_) => not_komga(),
            other => other,
        })?;
        let claim = claim.ok_or_else(not_komga)?;
        // The version is only told to administrators; anyone else sees it empty.
        let server_version = self
            .auth
            .get()
            .ok()
            .and_then(|c| {
                let req = self.http.request(Method::GET, "actuator/info").ok()?;
                self.http
                    .json::<ActuatorInfo>(Self::with_auth(req, &c))
                    .ok()
            })
            .and_then(|i| i.build)
            .and_then(|b| b.version)
            .unwrap_or_default();
        Ok(ServerStatus {
            server_version,
            compatibility: Compatibility::Ok,
            needs_setup: !claim.is_claimed,
        })
    }

    fn has_session(&self) -> bool {
        self.auth.has_session()
    }

    fn store_key(&self) -> Option<String> {
        self.auth.key()
    }

    fn take_warning(&self) -> Option<String> {
        self.auth.take_warning()
    }

    fn sign_in(&self, username: &str, password: &Secret, _device: &str) -> Result<SignInStep> {
        let email = username.trim();
        if email.is_empty() || password.is_empty() {
            return Err(Error::Unauthorized("Enter your email and password.".into()));
        }
        let cred = Credential::new(email, password.clone(), CredentialKind::Password);
        let me = self.me_with(&cred).map_err(|e| match e {
            Error::Unauthorized(_) => Error::Unauthorized("Wrong email or password.".into()),
            other => other,
        })?;
        let name = if me.email.is_empty() {
            email
        } else {
            &me.email
        };
        self.auth
            .accept(account_key(KEY_PREFIX, self.http.base(), name), cred);
        Ok(SignInStep::SignedIn)
    }

    fn supports_api_key(&self) -> bool {
        true
    }

    fn sign_in_with_key(&self, key: &Secret) -> Result<String> {
        let key = Secret::new(key.expose().trim());
        if key.is_empty() {
            return Err(Error::Unauthorized("Enter an API key.".into()));
        }
        let mut cred = Credential::new("", key, CredentialKind::ApiKey);
        let me = self.me_with(&cred).map_err(|e| match e {
            Error::Unauthorized(_) => {
                Error::Unauthorized("Komga didn't accept that API key.".into())
            }
            other => other,
        })?;
        cred.username = me.email.clone();
        self.auth.accept(
            account_key(
                KEY_PREFIX,
                self.http.base(),
                &format!("{} (API key)", me.email),
            ),
            cred,
        );
        Ok(me.email)
    }

    fn submit_second_factor(&self, _challenge: &Challenge, _code: &str) -> Result<()> {
        Err(Error::Unsupported("two-factor codes"))
    }

    fn sign_out(&self) -> Result<()> {
        // Basic auth and API keys leave no session on the server to end.
        self.auth.forget();
        Ok(())
    }

    fn account(&self) -> Result<AccountInfo> {
        let me: User = self.get("api/v2/users/me", &[])?;
        Ok(AccountInfo {
            id: me.id,
            username: me.email.clone(),
            display_name: me.email.clone(),
            email: non_empty(&me.email),
            two_factor: false,
        })
    }

    fn libraries(&self) -> Result<Vec<Library>> {
        let libs: Vec<LibraryDto> = self.get("api/v1/libraries", &[])?;
        Ok(libs.into_iter().map(library_from).collect())
    }

    fn library(&self, id: &str) -> Result<Library> {
        let lib: LibraryDto = self.get(&format!("api/v1/libraries/{}", seg(id)?), &[])?;
        Ok(library_from(lib))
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
        let lib = seg(library_id)?.to_string();
        let per_page = per_page.clamp(1, 500);
        match browse {
            Browse::All => self.books_page(
                "api/v1/books",
                &[("library_id", lib), ("sort", "metadata.title,asc".into())],
                page,
                per_page,
            ),
            Browse::Series(id) => self.books_page(
                &format!("api/v1/series/{}/books", seg(id)?),
                &[("sort", "metadata.numberSort,asc".into())],
                page,
                per_page,
            ),
            Browse::Collection(id) => self.books_page(
                &format!("api/v1/readlists/{}/books", seg(id)?),
                &[("library_id", lib)],
                page,
                per_page,
            ),
            Browse::Author(name) => {
                let body = json!({
                    "condition": {"allOf": [
                        {"libraryId": {"operator": "is", "value": lib}},
                        {"author": {"operator": "is", "value": {"name": name}}},
                    ]}
                });
                let data: SpringPage<Book> = self.post(
                    "api/v1/books/list",
                    &[
                        ("page", page.to_string()),
                        ("size", per_page.to_string()),
                        ("sort", "metadata.title,asc".into()),
                    ],
                    &body,
                )?;
                Ok(to_page(data))
            }
        }
    }

    fn authors(&self, library_id: &str) -> Result<Vec<Group>> {
        let lib = seg(library_id)?;
        let authors: Vec<Author> = self.all_pages(
            "api/v2/authors",
            &[("library_id", lib.to_string()), ("role", "writer".into())],
        )?;
        let mut out: Vec<Group> = Vec::new();
        for a in &authors {
            if !a.name.trim().is_empty() && !out.iter().any(|g| g.id == a.name) {
                out.push(group_from_author(a));
            }
        }
        Ok(out)
    }

    fn series(&self, library_id: &str) -> Result<Vec<Group>> {
        let lib = seg(library_id)?;
        let series: Vec<Series> = self.all_pages(
            "api/v1/series",
            &[
                ("library_id", lib.to_string()),
                ("sort", "metadata.titleSort,asc".into()),
            ],
        )?;
        Ok(series.iter().map(group_from_series).collect())
    }

    /// Komga's read lists (lists of books); see the module notes.
    fn collections(&self, library_id: &str) -> Result<Vec<Group>> {
        let lib = seg(library_id)?;
        let lists: Vec<ReadList> =
            self.all_pages("api/v1/readlists", &[("library_id", lib.to_string())])?;
        Ok(lists
            .iter()
            .map(|r| Group {
                id: r.id.clone(),
                name: r.name.clone(),
                description: non_empty(&r.summary),
                book_count: Some(r.book_ids.len()),
            })
            .collect())
    }

    fn search(&self, library_id: &str, query: &str) -> Result<SearchResults> {
        let lib = seg(library_id)?.to_string();
        let query = query.trim();
        if query.is_empty() {
            return Ok(SearchResults::default());
        }
        let books: SpringPage<Book> = self.get(
            "api/v1/books",
            &[
                ("search", query.to_string()),
                ("library_id", lib.clone()),
                ("size", "25".into()),
            ],
        )?;
        let series: SpringPage<Series> = self.get(
            "api/v1/series",
            &[
                ("search", query.to_string()),
                ("library_id", lib.clone()),
                ("size", "25".into()),
            ],
        )?;
        // Author search is a nicety: an older server without api/v2/authors still searches.
        let authors: Vec<Group> = self
            .get::<SpringPage<Author>>(
                "api/v2/authors",
                &[
                    ("search", query.to_string()),
                    ("library_id", lib),
                    ("role", "writer".into()),
                    ("size", "25".into()),
                ],
            )
            .map(|p| p.content.iter().map(group_from_author).collect())
            .or_else(|e| match e {
                Error::Api { status: 404, .. } => Ok(Vec::new()),
                other => Err(other),
            })?;
        Ok(SearchResults {
            items: books.content.iter().map(summary).collect(),
            authors,
            series: series.content.iter().map(group_from_series).collect(),
        })
    }

    fn item(&self, id: &str) -> Result<ItemDetail> {
        let book = self.book(id)?;
        let id = seg(id)?.to_string();
        let (format, readable) = format_of(&book.media.media_type);
        let mut description = non_empty(&book.metadata.summary);
        let ebook = if readable {
            let ext = format.unwrap_or("bin");
            let base = if book.name.trim().is_empty() {
                book.metadata.title.trim()
            } else {
                book.name.trim()
            };
            let name = if base.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
                base.to_string()
            } else {
                format!("{base}.{ext}")
            };
            Some(MediaFile {
                id: id.clone(),
                name,
                url: format!("api/v1/books/{id}/file"),
                mime: non_empty(book.media.media_type.split(';').next().unwrap_or_default()),
                size: book.size_bytes,
                duration_secs: 0.0,
                start_secs: 0.0,
            })
        } else {
            let note = match format {
                Some(f) => format!(
                    "This book is a {} file, which EchoBook can't open. Komga can convert it \
                     to CBZ.",
                    f.to_ascii_uppercase()
                ),
                None => "EchoBook can't open this book's file.".to_string(),
            };
            description = Some(match description {
                Some(d) => format!("{d}\n\n{note}"),
                None => note,
            });
            None
        };
        Ok(ItemDetail {
            summary: summary(&book),
            description,
            publisher: None,
            published: book.metadata.release_date.as_deref().and_then(non_empty),
            chapters: Vec::new(),
            tracks: Vec::new(),
            ebook,
            progress: book.read_progress.as_ref().map(|p| progress_from(&book, p)),
        })
    }

    fn cover(&self, item_id: &str) -> Result<Vec<u8>> {
        let id = seg(item_id)?;
        self.authed(|c| {
            let req = self
                .http
                .request(Method::GET, &format!("api/v1/books/{id}/thumbnail"))?;
            let resp = self.http.send(Self::with_auth(req, c)).map_err(not_found)?;
            let bytes = resp.bytes().map_err(|e| Error::Network(error_chain(&e)))?;
            Ok(bytes.to_vec())
        })
    }

    fn download(
        &self,
        file: &MediaFile,
        dest: &Path,
        progress: &dyn Fn(u64, Option<u64>),
    ) -> Result<()> {
        // Only this server's own URLs get the sign-in (`Http::request` refuses other hosts).
        crate::download::ranged_download(dest, file.size, progress, &|from, to| {
            self.authed(|c| {
                let req = self
                    .http
                    .request(Method::GET, &file.url)?
                    .header(RANGE, format!("bytes={from}-{to}"))
                    .timeout(CHUNK_TIMEOUT);
                self.http
                    .send(Self::with_auth(req, c))
                    .map_err(|e| match e {
                        Error::Api { status: 403, .. } => Error::Api {
                            status: 403,
                            detail: "Your Komga account isn't allowed to download books. An \
                                 administrator can allow it in Komga's user settings."
                                .into(),
                        },
                        other => not_found(other),
                    })
            })
        })
    }

    fn progress(&self, item_id: &str) -> Result<Option<MediaProgress>> {
        let book = self.book(item_id)?;
        Ok(book.read_progress.as_ref().map(|p| progress_from(&book, p)))
    }

    fn update_progress(&self, item_id: &str, update: &ProgressUpdate) -> Result<()> {
        let id = seg(item_id)?;
        let book = self.book(id)?;
        let pages = book.media.pages_count;
        let from_location = page_based(&book)
            .then(|| {
                update
                    .ebook_location
                    .as_deref()
                    .and_then(page_from_location)
            })
            .flatten()
            .map(|p| p as u32 + 1);
        let from_fraction = update
            .ebook_progress
            .filter(|_| pages > 0)
            .map(|f| (f.clamp(0.0, 1.0) * f64::from(pages)).round() as u32);
        let page = from_location
            .or(from_fraction)
            .map(|p| p.clamp(1, pages.max(1)));
        let path = format!("api/v1/books/{id}/read-progress");
        let body = match (page, update.finished) {
            (_, Some(true)) => ReadProgressUpdate {
                page: None,
                completed: Some(true),
            },
            (Some(p), finished) => ReadProgressUpdate {
                page: Some(p),
                completed: finished,
            },
            // Marked unread with no place to keep: clear the progress.
            (None, Some(false)) => {
                return self.authed(|c| {
                    let req = self.http.request(Method::DELETE, &path)?;
                    self.http
                        .send(Self::with_auth(req, c))
                        .map(drop)
                        .map_err(not_found)
                });
            }
            (None, None) => return Ok(()),
        };
        self.authed(|c| {
            let req = self.http.request(Method::PATCH, &path)?.json(&body);
            self.http
                .send(Self::with_auth(req, c))
                .map(drop)
                .map_err(not_found)
        })
    }
}

fn library_from(l: LibraryDto) -> Library {
    Library {
        description: if l.unavailable {
            "This library's folder can't be reached by the server right now.".into()
        } else {
            String::new()
        },
        id: l.id,
        name: l.name,
        access: None,
        created: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_are_checked() {
        assert!(seg("0FZ8W3V1K9X2A").is_ok());
        assert!(seg("../x").is_err());
        assert!(seg("").is_err());
    }

    #[test]
    fn times_parse() {
        assert_eq!(parse_time_ms("1970-01-01T00:00:01Z"), Some(1000));
        assert_eq!(
            parse_time_ms("2024-03-05T10:20:30Z"),
            Some(1_709_634_030_000)
        );
        assert_eq!(
            parse_time_ms("2024-03-05T11:20:30.5+01:00"),
            Some(1_709_634_030_500)
        );
        assert_eq!(parse_time_ms("yesterday"), None);
    }

    #[test]
    fn formats() {
        assert_eq!(format_of("application/zip"), (Some("cbz"), true));
        assert_eq!(
            format_of("application/x-rar-compressed; version=4"),
            (Some("cbr"), false)
        );
        assert_eq!(format_of("application/epub+zip"), (Some("epub"), true));
        assert_eq!(format_of("image/png"), (None, false));
    }

    #[test]
    fn writers_first() {
        let a = |n: &str, r: &str| Author {
            name: n.into(),
            role: r.into(),
        };
        assert_eq!(
            authors_line(&[
                a("Pen", "penciller"),
                a("Wri", "writer"),
                a("Wri", "writer")
            ]),
            "Wri"
        );
        assert_eq!(authors_line(&[a("Pen", "penciller")]), "Pen");
    }
}
