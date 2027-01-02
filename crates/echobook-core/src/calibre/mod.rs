//! The calibre content server (`calibre-server`, calibre 3 or newer) as a [`LibrarySource`]:
//! sign-in (none, HTTP Basic or Digest), libraries, books, authors, series, search, covers and
//! downloads, through calibre's AJAX JSON API.
//!
//! Written against kovidgoyal/calibre `src/calibre/srv/ajax.py` (the `ajax/…` endpoints),
//! `auth.py` (sign-in) and `library_broker.py` (library ids).
//!
//! ## Signing in
//!
//! Many calibre servers need no sign-in at all, so an empty username and password is an
//! anonymous account ([`Credential::anonymous`]; nothing secret is stored). With a user account
//! calibre asks for one of two schemes, never both: **Digest** (MD5, `qop=auth`; calibre's default,
//! always over plain http) or **Basic** (when "prefer basic auth" is set, as is usual behind https).
//! The first request sends Basic; if that is refused, the challenge is read from an unsigned
//! request and, when it is Digest, every request from then on is signed with it. A stale nonce is
//! picked up the same way. Only MD5 Digest is supported (calibre offers nothing else); any other
//! challenge is refused with a message asking for basic auth or https.
//!
//! The password is kept whole in the secure store ([`SavedCredential`]), as a [`Secret`].
//!
//! ## Ids
//!
//! A calibre library id is the library folder's name with spaces made underscores, so it may
//! hold any other character. It is percent-encoded into paths, and ids of only dots are refused.
//! An item id is `<book id>-<library id in lower-case hex>`, so it is always safe in paths and
//! file names and can be read back exactly.
//!
//! ## Not verified against a real server
//!
//! - `get/thumb/{book}/{library}?sz=WxH` for covers and `get/{FMT}/{book}/{library}` for
//!   downloads (`content.py`) and whether they honour HTTP Range.
//! - `ajax/category/{hex name}/{library}` for authors and series: the hex encoding of the
//!   category name (`polyglot.binary.as_hex_unicode`) and the `items[].name/count` shape.
//! - The book fields (`title`, `authors`, `series`, `series_index`, `pubdate`, `cover`, …) come
//!   from calibre's JSON metadata codec, not read here; `cover` is taken to be present only for
//!   books with a cover.
//! - The server version: calibre's `Server` header is read if it names calibre.
//!
//! ## Left out
//!
//! Reading positions: calibre keeps its own viewer's positions
//! (`ajax/book-get-last-read-positions`), as CFIs inside calibre's own layout, and setting one
//! needs a per-device POST; they don't map onto our chapter-level CFI, so progress stays local.
//! Collections (calibre has no such thing; tags could stand in later). MOBI, AZW3 and CBR books
//! are listed but can't be opened: the reader does EPUB, PDF and CBZ.

mod digest;
pub mod models;

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use data_encoding::HEXLOWER;
use reqwest::blocking::{RequestBuilder, Response};
use reqwest::header::{AUTHORIZATION, RANGE, SERVER, WWW_AUTHENTICATE};
use reqwest::{Method, StatusCode, Url};
use serde::de::DeserializeOwned;

use crate::abs::client_user_agent;
use crate::api::http::{Http, error_chain, normalize_with_suffixes};
use crate::credential::{Credential, CredentialKind, SavedCredential, account_key};
use crate::download::CHUNK_TIMEOUT;
use crate::echobook::ClientInfo;
use crate::error::{Error, Result};
use crate::meta::Compatibility;
use crate::secret::Secret;
use crate::source::{
    AccountInfo, Browse, Challenge, Group, ItemDetail, ItemKind, ItemSummary, Library,
    LibrarySource, MediaFile, Page, SearchResults, ServerStatus, SignInStep, SourceKind,
};
use crate::store::SecretStore;
use models::*;

/// The secure-store prefix for calibre accounts ([`account_key`]).
pub const KEY_PREFIX: &str = "calibre";

/// The formats the reader opens, best first.
pub const SUPPORTED_FORMATS: &[&str] = &["epub", "pdf", "cbz"];

/// How many search results [`LibrarySource::search`] returns.
const SEARCH_LIMIT: usize = 50;
/// Authors and series are fetched this many at a time, up to [`MAX_GROUPS`].
const GROUP_PAGE: usize = 500;
const MAX_GROUPS: usize = 20_000;

/// Turn what the user typed into the content server's base URL. A trailing `/opds` or `/ajax`
/// is dropped; a `--url-prefix` such as `/calibre` is kept.
pub fn normalize_url(input: &str) -> Result<Url> {
    normalize_with_suffixes(input, &["/opds", "/ajax"])
}

#[derive(Debug, Default)]
struct DigestState {
    challenge: Option<digest::Challenge>,
    nc: u32,
}

#[derive(Debug)]
pub struct CalibreSource {
    http: Http,
    auth: SavedCredential,
    digest: Mutex<DigestState>,
}

impl CalibreSource {
    pub fn new(server_url: &str, client: ClientInfo, store: Arc<dyn SecretStore>) -> Result<Self> {
        let base = normalize_url(server_url)?;
        Ok(Self {
            http: Http::new(base, &client_user_agent(&client))?,
            auth: SavedCredential::new(store),
            digest: Mutex::new(DigestState::default()),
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

    fn digest_state(&self) -> MutexGuard<'_, DigestState> {
        self.digest.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `path` under the base URL with `query` added.
    fn target(&self, path: &str, query: &[(&str, String)]) -> Result<Url> {
        let mut url = self.http.url(path)?;
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        Ok(url)
    }

    /// Add the sign-in to a request: nothing, Digest once calibre has asked for it, else Basic.
    fn authorize(
        &self,
        req: RequestBuilder,
        cred: &Credential,
        method: &Method,
        url: &Url,
    ) -> RequestBuilder {
        if cred.kind == CredentialKind::Anonymous {
            return req;
        }
        let mut st = self.digest_state();
        if let Some(c) = st.challenge.clone() {
            st.nc = st.nc.wrapping_add(1);
            let uri = match url.query() {
                Some(q) => format!("{}?{q}", url.path()),
                None => url.path().to_string(),
            };
            let header = c.authorization(
                method.as_str(),
                &uri,
                &cred.username,
                cred.secret.expose(),
                st.nc,
            );
            req.header(AUTHORIZATION, header)
        } else {
            req.basic_auth(&cred.username, Some(cred.secret.expose()))
        }
    }

    /// Ask for the server's challenge with an unsigned request. `Some` for a Digest challenge
    /// this client can answer; an error for one it can't.
    fn learn_challenge(&self) -> Result<Option<digest::Challenge>> {
        let resp = self
            .http
            .request(Method::GET, "ajax/library-info")?
            .send()
            .map_err(|e| Error::Network(error_chain(&e)))?;
        if resp.status() != StatusCode::UNAUTHORIZED {
            return Ok(None);
        }
        for value in resp.headers().get_all(WWW_AUTHENTICATE) {
            let Some(c) = value.to_str().ok().and_then(digest::Challenge::parse) else {
                continue;
            };
            if !c.supported() {
                return Err(unsupported_auth());
            }
            return Ok(Some(c));
        }
        Ok(None)
    }

    /// Send a request with `cred`. A refusal is answered once by reading calibre's challenge
    /// (the first Digest request, or a stale nonce) and trying again; a second refusal is
    /// [`Error::SignInRequired`].
    fn send_with(
        &self,
        cred: &Credential,
        method: Method,
        url: &Url,
        extra: &dyn Fn(RequestBuilder) -> RequestBuilder,
    ) -> Result<Response> {
        let attempt = || -> Result<Response> {
            let req = extra(self.http.request(method.clone(), url.as_str())?);
            let req = self.authorize(req, cred, &method, url);
            self.http.send(req).map_err(not_found)
        };
        match attempt() {
            Err(Error::Unauthorized(_)) if cred.kind != CredentialKind::Anonymous => {
                let before = self
                    .digest_state()
                    .challenge
                    .as_ref()
                    .map(|c| c.nonce.clone());
                let Some(challenge) = self.learn_challenge()? else {
                    return Err(Error::SignInRequired);
                };
                if before.as_deref() == Some(challenge.nonce.as_str()) {
                    return Err(Error::SignInRequired);
                }
                *self.digest_state() = DigestState {
                    challenge: Some(challenge),
                    nc: 0,
                };
                attempt().map_err(|e| match e {
                    Error::Unauthorized(_) => Error::SignInRequired,
                    other => other,
                })
            }
            Err(Error::Unauthorized(_)) => Err(Error::SignInRequired),
            other => other,
        }
    }

    fn send_authed(
        &self,
        method: Method,
        url: &Url,
        extra: &dyn Fn(RequestBuilder) -> RequestBuilder,
    ) -> Result<Response> {
        let cred = self.auth.get()?;
        self.send_with(&cred, method, url, extra)
    }

    fn get_json<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T> {
        let url = self.target(path, query)?;
        decode(self.send_authed(Method::GET, &url, &|r| r)?)
    }

    fn library_info(&self) -> Result<LibraryInfo> {
        self.get_json("ajax/library-info", &[])
    }

    /// Books matching a calibre search `query` (empty for all), one page.
    fn search_page(
        &self,
        library_id: &str,
        query: &str,
        sort: &str,
        page: usize,
        per_page: usize,
    ) -> Result<Page<ItemSummary>> {
        let lib = lib_segment(library_id)?;
        let per_page = per_page.max(1);
        let result: SearchResult = self
            .get_json(
                &format!("ajax/search/{lib}"),
                &[
                    ("query", query.to_string()),
                    ("num", per_page.to_string()),
                    ("offset", page.saturating_mul(per_page).to_string()),
                    ("sort", sort.to_string()),
                    ("sort_order", "asc".to_string()),
                ],
            )
            .map_err(|e| match e {
                Error::Api { status: 400, .. } => Error::Api {
                    status: 400,
                    detail: "Calibre couldn't understand that search.".into(),
                },
                other => other,
            })?;
        let items = self.summaries(library_id, &result.book_ids)?;
        Ok(Page {
            items,
            total: result.total_num,
        })
    }

    /// The books with these ids, in this order. Books calibre won't show are skipped.
    fn summaries(&self, library_id: &str, ids: &[u64]) -> Result<Vec<ItemSummary>> {
        // No ids would mean every book in the library.
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let lib = lib_segment(library_id)?;
        let list = ids.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
        let books: std::collections::HashMap<String, Option<Book>> = self.get_json(
            &format!("ajax/books/{lib}"),
            &[("ids", list), ("category_urls", "false".into())],
        )?;
        Ok(ids
            .iter()
            .filter_map(|id| {
                let book = books.get(&id.to_string())?.as_ref()?;
                Some(summary(library_id, *id, book))
            })
            .collect())
    }

    /// Every name in a calibre category (`authors`, `series`) with its book count.
    fn category(&self, library_id: &str, name: &str) -> Result<Vec<Group>> {
        let lib = lib_segment(library_id)?;
        let encoded = HEXLOWER.encode(name.as_bytes());
        let mut groups = Vec::new();
        loop {
            let page: Category = self.get_json(
                &format!("ajax/category/{encoded}/{lib}"),
                &[
                    ("num", GROUP_PAGE.to_string()),
                    ("offset", groups.len().to_string()),
                    ("sort", "name".into()),
                    ("sort_order", "asc".into()),
                ],
            )?;
            let got = page.items.len();
            groups.extend(page.items.into_iter().map(|i| Group {
                id: i.name.clone(),
                name: i.name,
                description: None,
                book_count: i.count,
            }));
            let total = page.total_num.unwrap_or(groups.len());
            if got == 0 || groups.len() >= total || groups.len() >= MAX_GROUPS {
                break;
            }
        }
        Ok(groups)
    }
}

fn decode<T: DeserializeOwned>(resp: Response) -> Result<T> {
    let text = resp.text().map_err(|e| Error::Network(error_chain(&e)))?;
    serde_json::from_str(&text).map_err(|e| Error::Decode(e.to_string()))
}

fn unsupported_auth() -> Error {
    Error::Api {
        status: 401,
        detail: "This Calibre server asks for a kind of sign-in EchoBook can't do. In calibre, \
                 set the content server's authentication mode to basic, or use https."
            .into(),
    }
}

fn not_calibre() -> Error {
    Error::Api {
        status: 404,
        detail: "There's no Calibre content server at this address.".into(),
    }
}

fn not_found(e: Error) -> Error {
    match e {
        Error::Api { status: 404, .. } => Error::Api {
            status: 404,
            detail: "Calibre couldn't find that. It may have been removed.".into(),
        },
        Error::Api { status: 403, .. } => Error::Api {
            status: 403,
            detail: "Your Calibre account isn't allowed to do that.".into(),
        },
        other => other,
    }
}

fn bad_id() -> Error {
    Error::Api {
        status: 404,
        detail: "Not found.".into(),
    }
}

/// A library id as one percent-encoded path segment. Ids of only dots would be read as `.` or
/// `..` path steps even when encoded, so they are refused, as are control characters.
fn lib_segment(id: &str) -> Result<String> {
    if id.is_empty()
        || id.len() > 512
        || id.chars().all(|c| c == '.')
        || id.chars().any(char::is_control)
    {
        return Err(bad_id());
    }
    Ok(id
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect())
}

/// An item id for a book: `<book id>-<library id in hex>`.
pub fn item_id(library_id: &str, book_id: u64) -> String {
    format!("{book_id}-{}", HEXLOWER.encode(library_id.as_bytes()))
}

/// The library id and book id in an item id, checked.
pub fn parse_item_id(id: &str) -> Result<(String, u64)> {
    let (book, lib) = id.split_once('-').ok_or_else(bad_id)?;
    if book.is_empty() || book.len() > 19 || !book.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad_id());
    }
    let book: u64 = book.parse().map_err(|_| bad_id())?;
    let lib = HEXLOWER.decode(lib.as_bytes()).map_err(|_| bad_id())?;
    let lib = String::from_utf8(lib).map_err(|_| bad_id())?;
    lib_segment(&lib)?;
    Ok((lib, book))
}

fn non_empty(s: &Option<String>) -> Option<String> {
    s.as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The best format the reader opens, lower case.
fn best_format(book: &Book) -> Option<String> {
    let formats: Vec<String> = book
        .formats
        .iter()
        .flatten()
        .map(|f| f.to_ascii_lowercase())
        .collect();
    SUPPORTED_FORMATS
        .iter()
        .find(|f| formats.iter().any(|x| x == *f))
        .map(|f| f.to_string())
}

fn mime(format: &str) -> &'static str {
    match format {
        "epub" => "application/epub+zip",
        "pdf" => "application/pdf",
        _ => "application/vnd.comicbook+zip",
    }
}

fn series_label(book: &Book) -> Option<String> {
    let name = non_empty(&book.series)?;
    Some(match book.series_index {
        Some(i) if i.fract() == 0.0 && i.abs() < 1e15 => format!("{name} #{}", i as i64),
        Some(i) if i.is_finite() => format!("{name} #{i}"),
        _ => name,
    })
}

/// calibre's "no date" is the year 101.
fn published(book: &Book) -> Option<String> {
    let d = non_empty(&book.pubdate)?;
    if d.starts_with("0101") || d.starts_with("101-") {
        return None;
    }
    Some(d.get(..10).unwrap_or(&d).to_string())
}

fn summary(library_id: &str, book_id: u64, book: &Book) -> ItemSummary {
    ItemSummary {
        id: item_id(library_id, book_id),
        library_id: library_id.to_string(),
        title: non_empty(&book.title).unwrap_or_else(|| "Untitled".into()),
        subtitle: None,
        authors: book.authors.clone().unwrap_or_default().join(", "),
        narrators: String::new(),
        series: series_label(book),
        kind: ItemKind::Ebook,
        duration_secs: None,
        ebook_format: best_format(book),
        has_cover: non_empty(&book.cover).is_some(),
    }
}

/// A calibre search for an exact field value: `authors:"=Ann Leckie"`.
fn exact(field: &str, value: &str) -> String {
    let v = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("{field}:\"={v}\"")
}

impl LibrarySource for CalibreSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Calibre
    }

    fn server_url(&self) -> String {
        self.http.base().to_string()
    }

    fn check_server(&self) -> Result<ServerStatus> {
        let resp = self
            .http
            .request(Method::GET, "ajax/library-info")?
            .send()
            .map_err(|e| Error::Network(error_chain(&e)))?;
        let server_version = resp
            .headers()
            .get(SERVER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                let v = v.trim();
                v.get(..7)
                    .filter(|p| p.eq_ignore_ascii_case("calibre"))
                    .map(|_| v[7..].trim().trim_start_matches('/').to_string())
            })
            .unwrap_or_default();
        let status = resp.status();
        if status == StatusCode::UNAUTHORIZED {
            let calibre = resp.headers().get_all(WWW_AUTHENTICATE).iter().any(|v| {
                v.to_str()
                    .is_ok_and(|v| v.to_ascii_lowercase().contains("realm=\"calibre"))
            });
            if !calibre {
                return Err(not_calibre());
            }
        } else if status.is_server_error() {
            return Err(Error::Api {
                status: status.as_u16(),
                detail: format!("The server had a problem ({status}). Try again later."),
            });
        } else if !status.is_success() || decode::<LibraryInfo>(resp).is_err() {
            return Err(not_calibre());
        }
        Ok(ServerStatus {
            server_version,
            compatibility: Compatibility::Ok,
            needs_setup: false,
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

    fn allows_anonymous(&self) -> bool {
        true
    }

    fn sign_in(&self, username: &str, password: &Secret, _device: &str) -> Result<SignInStep> {
        let username = username.trim();
        let cred = if username.is_empty() && password.is_empty() {
            Credential::anonymous()
        } else if username.is_empty() {
            return Err(Error::Unauthorized("Enter your calibre username.".into()));
        } else {
            Credential::new(username, password.clone(), CredentialKind::Password)
        };
        let anonymous = cred.kind == CredentialKind::Anonymous;
        let url = self.target("ajax/library-info", &[])?;
        let info: LibraryInfo = self
            .send_with(&cred, Method::GET, &url, &|r| r)
            .and_then(decode)
            .map_err(|e| match e {
                Error::SignInRequired if anonymous => {
                    Error::Unauthorized("This Calibre server needs a username and password.".into())
                }
                Error::SignInRequired => Error::Unauthorized("Wrong username or password.".into()),
                Error::Api { status: 404, .. } | Error::Decode(_) => not_calibre(),
                other => other,
            })?;
        if info.library_map.is_empty() {
            return Err(Error::Api {
                status: 404,
                detail: "This Calibre server has no libraries to share.".into(),
            });
        }
        let key = account_key(KEY_PREFIX, self.http.base(), username);
        self.auth.accept(key, cred);
        Ok(SignInStep::SignedIn)
    }

    fn submit_second_factor(&self, _challenge: &Challenge, _code: &str) -> Result<()> {
        Err(Error::Unsupported("two-factor codes"))
    }

    fn sign_out(&self) -> Result<()> {
        self.auth.forget();
        *self.digest_state() = DigestState::default();
        Ok(())
    }

    fn account(&self) -> Result<AccountInfo> {
        let cred = self.auth.get()?;
        let anonymous = cred.kind == CredentialKind::Anonymous || cred.username.is_empty();
        Ok(AccountInfo {
            id: if anonymous {
                "anonymous".into()
            } else {
                cred.username.clone()
            },
            username: cred.username.clone(),
            display_name: if anonymous {
                "Guest".into()
            } else {
                cred.username
            },
            email: None,
            two_factor: false,
        })
    }

    fn libraries(&self) -> Result<Vec<Library>> {
        let info = self.library_info()?;
        let default = info.default_library.clone();
        let mut libs: Vec<Library> = info
            .library_map
            .into_iter()
            .map(|(id, name)| Library {
                name: if name.trim().is_empty() {
                    id.clone()
                } else {
                    name
                },
                id,
                description: String::new(),
                access: None,
                created: None,
            })
            .collect();
        libs.sort_by(|a, b| {
            let da = Some(&a.id) == default.as_ref();
            let db = Some(&b.id) == default.as_ref();
            db.cmp(&da)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(libs)
    }

    fn library(&self, id: &str) -> Result<Library> {
        self.libraries()?
            .into_iter()
            .find(|l| l.id == id)
            .ok_or_else(|| Error::Api {
                status: 404,
                detail: "Calibre doesn't have that library any more.".into(),
            })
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
        match browse {
            Browse::All => self.search_page(library_id, "", "title", page, per_page),
            Browse::Author(name) => {
                self.search_page(library_id, &exact("authors", name), "title", page, per_page)
            }
            Browse::Series(name) => {
                self.search_page(library_id, &exact("series", name), "series", page, per_page)
            }
            Browse::Collection(_) => Err(Error::Unsupported("collections")),
        }
    }

    fn authors(&self, library_id: &str) -> Result<Vec<Group>> {
        self.category(library_id, "authors")
    }

    fn series(&self, library_id: &str) -> Result<Vec<Group>> {
        self.category(library_id, "series")
    }

    fn search(&self, library_id: &str, query: &str) -> Result<SearchResults> {
        let page = self.search_page(library_id, query.trim(), "title", 0, SEARCH_LIMIT)?;
        Ok(SearchResults {
            items: page.items,
            ..SearchResults::default()
        })
    }

    fn item(&self, id: &str) -> Result<ItemDetail> {
        let (library_id, book_id) = parse_item_id(id)?;
        let lib = lib_segment(&library_id)?;
        let book: Book = self.get_json(
            &format!("ajax/book/{book_id}/{lib}"),
            &[("category_urls", "false".into())],
        )?;
        let ebook = best_format(&book).map(|format| {
            let upper = format.to_ascii_uppercase();
            let size = book
                .format_metadata
                .as_ref()
                .and_then(|m| {
                    m.iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(&format))
                        .map(|(_, v)| v)
                })
                .and_then(|m| m.size);
            MediaFile {
                id: format.clone(),
                name: format!("book.{format}"),
                url: format!("get/{upper}/{book_id}/{lib}"),
                mime: Some(mime(&format).to_string()),
                size,
                duration_secs: 0.0,
                start_secs: 0.0,
            }
        });
        Ok(ItemDetail {
            summary: summary(&library_id, book_id, &book),
            description: non_empty(&book.comments),
            publisher: non_empty(&book.publisher),
            published: published(&book),
            chapters: Vec::new(),
            tracks: Vec::new(),
            ebook,
            progress: None,
        })
    }

    fn cover(&self, item_id: &str) -> Result<Vec<u8>> {
        let (library_id, book_id) = parse_item_id(item_id)?;
        let lib = lib_segment(&library_id)?;
        let url = self.target(
            &format!("get/thumb/{book_id}/{lib}"),
            &[("sz", "400x600".into())],
        )?;
        let resp = self.send_authed(Method::GET, &url, &|r| r)?;
        let bytes = resp.bytes().map_err(|e| Error::Network(error_chain(&e)))?;
        Ok(bytes.to_vec())
    }

    fn download(
        &self,
        file: &MediaFile,
        dest: &Path,
        progress: &dyn Fn(u64, Option<u64>),
    ) -> Result<()> {
        let url = self.target(&file.url, &[])?;
        crate::download::ranged_download(dest, file.size, progress, &|from, to| {
            self.send_authed(Method::GET, &url, &|r| {
                r.header(RANGE, format!("bytes={from}-{to}"))
                    .timeout(CHUNK_TIMEOUT)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_ids_round_trip() {
        for lib in ["Calibre_Library", "Bücher: 2", "a/b?c#d", "..x"] {
            let id = item_id(lib, 42);
            assert!(id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
            assert_eq!(parse_item_id(&id).unwrap(), (lib.to_string(), 42));
        }
        for bad in [
            "", "42", "x-6162", "+4-6162", "4-zz", "4-2e2e", "4-", "-6162",
        ] {
            assert!(parse_item_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn library_segments() {
        assert_eq!(lib_segment("Calibre_Library").unwrap(), "Calibre_Library");
        assert_eq!(lib_segment("a/b c").unwrap(), "a%2Fb%20c");
        assert_eq!(lib_segment("x.y").unwrap(), "x%2Ey");
        assert!(lib_segment("..").is_err());
        assert!(lib_segment(".").is_err());
        assert!(lib_segment("").is_err());
        assert!(lib_segment("a\nb").is_err());
    }

    #[test]
    fn exact_searches_are_quoted() {
        assert_eq!(exact("authors", "Ann Leckie"), r#"authors:"=Ann Leckie""#);
        assert_eq!(exact("series", r#"A "B" \C"#), r#"series:"=A \"B\" \\C""#);
    }

    #[test]
    fn urls() {
        let n = |s: &str| normalize_url(s).unwrap().to_string();
        assert_eq!(n("nas.local:8080/opds"), "https://nas.local:8080/");
        assert_eq!(n("http://x.test/calibre/ajax/"), "http://x.test/calibre/");
    }
}
