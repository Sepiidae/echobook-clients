//! Any OPDS catalog as a [`LibrarySource`]: OPDS 1.2 (Atom) and OPDS 2.0 (JSON), with HTTP
//! Basic auth or none, and OPDS-PSE page streaming for comics.
//!
//! OPDS covers many servers at once (calibre-web, the Calibre content server, Kavita, Komga,
//! COPS, BookLore, public catalogs such as Project Gutenberg and Standard Ebooks).
//!
//! ## How a catalog maps onto libraries and books
//!
//! - The catalog's root feed is the entry point. Each navigation entry of the root ("New books",
//!   "By author", a Kavita library…) becomes a *library*; when the root lists books itself, it
//!   is a library too ("All books").
//! - A library's publications are its books, page after page through the feed's `next` links.
//!   Its navigation entries are shown as *collections*; opening one lists that feed's books.
//!   Deeper levels of navigation are not reachable yet.
//! - Search uses the catalog's OpenSearch description (OPDS 1) or search template (OPDS 2).
//! - A book is read from its best acquisition link: EPUB, then PDF, then CBZ; audio files are
//!   listened to. A comic that only has an OPDS-PSE stream is fetched page by page into a CBZ
//!   ([`pse`]).
//! - Progress: OPDS has no standard way to write progress. The last page read that OPDS-PSE
//!   servers (Komga, Kavita) put in their feeds is shown; nothing is written back.
//!
//! Book and library ids are short hashes of the catalog's own ids, with the feeds that were
//! read kept in memory, so a book opens from a list fetched in this run.
//!
//! Credentials (a password) are kept in the secure store ([`crate::credential`]) and sent only
//! to the catalog's own origin; covers and files on other hosts are fetched without them.

pub mod feed;
pub mod pse;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use reqwest::blocking::{RequestBuilder, Response};
use reqwest::header::{ACCEPT, CONTENT_TYPE, RANGE};
use reqwest::{Method, Url};

use crate::abs::client_user_agent;
use crate::api::http::{Http, error_chain};
use crate::credential::{Credential, CredentialKind, SavedCredential, account_key};
use crate::download::CHUNK_TIMEOUT;
use crate::echobook::ClientInfo;
use crate::error::{Error, Result};
use crate::meta::Compatibility;
use crate::progress::page_location;
use crate::secret::Secret;
use crate::source::{
    AccountInfo, Challenge, Group, ItemDetail, ItemKind, ItemSummary, Library, LibrarySource,
    ListenSync, MediaFile, MediaProgress, Page, PlaySession, ProgressUpdate, SearchResults,
    ServerStatus, SignInStep, SourceKind,
};
use crate::store::SecretStore;
use feed::{Entry, Feed, NavLink, Search};

const ACCEPT_FEEDS: &str = "application/opds+json, application/atom+xml;profile=opds-catalog;q=0.9, \
                            application/atom+xml;q=0.8, application/json;q=0.7, */*;q=0.5";
/// Don't follow `next` links forever.
const MAX_FEED_PAGES: usize = 200;
/// The width asked for when streaming comic pages.
const PAGE_WIDTH: u32 = 1600;

/// Turn what the user typed into a catalog URL. Unlike the other servers, the path is kept
/// exactly (`/opds`, `/catalog.xml`, `/opds/v1.2/catalog`): it's the feed itself.
pub fn normalize_url(input: &str) -> Result<Url> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidUrl("enter the catalog's address".into()));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let mut url = Url::parse(&with_scheme).map_err(|e| Error::InvalidUrl(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(Error::InvalidUrl(format!("{trimmed} isn't a web address")));
    }
    url.set_fragment(None);
    Ok(url)
}

/// A short id for something the catalog names with a long one (a URL, a URN).
fn short_id(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// A library's feed, read as far as it has been paged.
#[derive(Debug, Default, Clone)]
struct Listing {
    entries: Vec<Entry>,
    navigation: Vec<NavLink>,
    next: Option<String>,
    total: Option<usize>,
    started: bool,
}

#[derive(Debug, Default)]
struct Cache {
    /// Library and collection ids → feed URLs.
    feeds: HashMap<String, (String, String)>,
    /// Book id → the entry and the library it was listed in.
    entries: HashMap<String, (Entry, String)>,
    /// Feed URL → what has been read of it.
    listings: HashMap<String, Listing>,
    search: Option<Option<String>>,
}

#[derive(Debug)]
pub struct OpdsSource {
    http: Http,
    root: Url,
    auth: SavedCredential,
    cache: Mutex<Cache>,
}

impl OpdsSource {
    pub fn new(server_url: &str, client: ClientInfo, store: Arc<dyn SecretStore>) -> Result<Self> {
        let root = normalize_url(server_url)?;
        Ok(Self {
            http: Http::new(root.clone(), &client_user_agent(&client))?,
            root,
            auth: SavedCredential::new(store),
            cache: Mutex::new(Cache::default()),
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

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `req` with the saved sign-in, when `url` is on the catalog's own server.
    fn with_auth(
        &self,
        req: RequestBuilder,
        url: &str,
        cred: Option<&Credential>,
    ) -> RequestBuilder {
        match cred {
            Some(c) if c.kind != CredentialKind::Anonymous && self.http.is_same_origin(url) => {
                req.basic_auth(&c.username, Some(c.secret.expose()))
            }
            _ => req,
        }
    }

    /// A GET to `url` (on this server or another), signed in when it's on this server.
    fn send(
        &self,
        url: &str,
        cred: Option<&Credential>,
        extra: impl Fn(RequestBuilder) -> RequestBuilder,
    ) -> Result<Response> {
        let req = if self.http.is_same_origin(url) {
            self.http.request(Method::GET, url)?
        } else {
            self.http.request_foreign(Method::GET, url)?
        };
        let req = extra(self.with_auth(req, url, cred));
        self.http.send(req).map_err(|e| match e {
            Error::Unauthorized(_) if cred.is_some_and(|c| c.kind != CredentialKind::Anonymous) => {
                self.auth.forget();
                Error::SignInRequired
            }
            Error::Unauthorized(_) => Error::SignInRequired,
            other => other,
        })
    }

    fn authed_send(
        &self,
        url: &str,
        extra: impl Fn(RequestBuilder) -> RequestBuilder,
    ) -> Result<Response> {
        let cred = self.auth.get()?;
        self.send(url, Some(&cred), extra)
    }

    fn fetch_feed_with(&self, url: &str, cred: Option<&Credential>) -> Result<Feed> {
        let resp = self.send(url, cred, |r| r.header(ACCEPT, ACCEPT_FEEDS))?;
        let final_url = resp.url().clone();
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = resp.text().map_err(|e| Error::Network(error_chain(&e)))?;
        feed::parse(&body, content_type.as_deref(), &final_url)
    }

    fn fetch_feed(&self, url: &str) -> Result<Feed> {
        let cred = self.auth.get()?;
        self.fetch_feed_with(url, Some(&cred))
    }

    fn feed_url(&self, id: &str) -> Result<String> {
        if id == "root" {
            return Ok(self.root.to_string());
        }
        self.cache()
            .feeds
            .get(id)
            .map(|(url, _)| url.clone())
            .ok_or_else(stale)
    }

    fn remember_feed(&self, url: &str, name: &str) -> String {
        let id = short_id(url);
        self.cache()
            .feeds
            .insert(id.clone(), (url.to_string(), name.to_string()));
        id
    }

    /// Read `url`'s feed until it has at least `want` publications or ends.
    fn listing(&self, url: &str, want: usize) -> Result<Listing> {
        let mut listing = self.cache().listings.get(url).cloned().unwrap_or_default();
        let mut pages = 0;
        while !listing.started || (listing.entries.len() < want && listing.next.is_some()) {
            let next = if listing.started {
                listing.next.clone().unwrap_or_default()
            } else {
                url.to_string()
            };
            let feed = self.fetch_feed(&next)?;
            if !listing.started {
                listing.navigation = feed.navigation;
                listing.total = feed.total;
            }
            listing.started = true;
            listing.next = feed.next.filter(|n| *n != next);
            listing.entries.extend(feed.entries);
            pages += 1;
            if pages >= MAX_FEED_PAGES {
                listing.next = None;
            }
        }
        self.cache()
            .listings
            .insert(url.to_string(), listing.clone());
        Ok(listing)
    }

    fn summaries(&self, entries: &[Entry], library_id: &str) -> Vec<ItemSummary> {
        let mut cache = self.cache();
        entries
            .iter()
            .map(|e| {
                let id = short_id(&e.id);
                cache
                    .entries
                    .insert(id.clone(), (e.clone(), library_id.to_string()));
                summary(e, &id, library_id)
            })
            .collect()
    }

    fn page_of(
        &self,
        library_id: &str,
        url: &str,
        page: usize,
        per_page: usize,
    ) -> Result<Page<ItemSummary>> {
        let per_page = per_page.clamp(1, 500);
        let listing = self.listing(url, (page + 1) * per_page)?;
        if listing.entries.is_empty() && !listing.navigation.is_empty() {
            return Err(Error::Api {
                status: 404,
                detail: "This part of the catalog lists sections, not books. Open the \
                         Collections tab to pick one."
                    .into(),
            });
        }
        let start = (page * per_page).min(listing.entries.len());
        let end = (start + per_page).min(listing.entries.len());
        let loaded = listing.entries.len();
        let total = match (listing.total, &listing.next) {
            (Some(t), _) => t.max(loaded),
            // More pages to come: say there is at least one more book.
            (None, Some(_)) => loaded + 1,
            (None, None) => loaded,
        };
        Ok(Page {
            items: self.summaries(&listing.entries[start..end], library_id),
            total,
        })
    }

    fn entry(&self, id: &str) -> Result<(Entry, String)> {
        self.cache().entries.get(id).cloned().ok_or_else(stale)
    }

    fn search_template(&self) -> Result<Option<String>> {
        if let Some(t) = self.cache().search.clone() {
            return Ok(t);
        }
        let root = self.fetch_feed(self.root.as_str())?;
        let template = match root.search {
            Some(Search::Template(t)) => Some(t),
            Some(Search::Description(url)) => {
                let resp = self.authed_send(&url, |r| r)?;
                let final_url = resp.url().clone();
                let body = resp.text().map_err(|e| Error::Network(error_chain(&e)))?;
                Some(feed::parse_opensearch(&body, &final_url)?)
            }
            None => None,
        };
        self.cache().search = Some(template.clone());
        Ok(template)
    }
}

/// A book or library id this run hasn't seen: it came from an earlier run.
fn stale() -> Error {
    Error::Api {
        status: 404,
        detail: "Open this from the catalog again: OPDS catalogs are read afresh each time.".into(),
    }
}

fn format_of(mime: &str) -> Option<&'static str> {
    let m = mime.split(';').next().unwrap_or_default().trim();
    match m {
        "application/epub+zip" => Some("epub"),
        "application/pdf" => Some("pdf"),
        "application/vnd.comicbook+zip" | "application/x-cbz" | "application/zip" => Some("cbz"),
        _ => None,
    }
}

fn is_audio(mime: &str) -> bool {
    mime.starts_with("audio/")
}

/// Acquisitions that give the file outright (not a purchase, a loan or a sample).
fn usable(a: &feed::Acquisition) -> bool {
    !["/buy", "/borrow", "/subscribe", "/sample", "/preview"]
        .iter()
        .any(|r| a.rel.ends_with(r))
}

/// The ebook to read: EPUB, then PDF, then CBZ.
fn best_ebook(e: &Entry) -> Option<(&feed::Acquisition, &'static str)> {
    ["epub", "pdf", "cbz"].iter().find_map(|want| {
        e.acquisitions
            .iter()
            .filter(|a| usable(a))
            .find(|a| format_of(&a.mime) == Some(want))
            .map(|a| (a, *want))
    })
}

fn audio_files(e: &Entry) -> Vec<&feed::Acquisition> {
    e.acquisitions
        .iter()
        .filter(|a| usable(a) && is_audio(&a.mime))
        .collect()
}

fn summary(e: &Entry, id: &str, library_id: &str) -> ItemSummary {
    let ebook_format = best_ebook(e)
        .map(|(_, f)| f)
        .or(e.stream.as_ref().map(|_| "cbz"));
    let has_audio = !audio_files(e).is_empty();
    let kind = match (has_audio, ebook_format.is_some()) {
        (true, true) => ItemKind::Both,
        (true, false) => ItemKind::Audiobook,
        _ => ItemKind::Ebook,
    };
    ItemSummary {
        id: id.to_string(),
        library_id: library_id.to_string(),
        title: e.title.clone(),
        subtitle: None,
        authors: e.authors.join(", "),
        narrators: String::new(),
        series: e.series.as_ref().map(|s| match &e.series_position {
            Some(n) => format!("{s} #{n}"),
            None => s.clone(),
        }),
        kind,
        duration_secs: has_audio.then_some(0.0),
        ebook_format: ebook_format.map(str::to_string),
        has_cover: e.thumbnail.is_some() || e.image.is_some(),
    }
}

fn file_name(href: &str, fallback: &str, ext: &str) -> String {
    Url::parse(href)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next_back().map(str::to_string))
        })
        .filter(|n| n.contains('.') && n.len() <= 120)
        .unwrap_or_else(|| format!("{fallback}.{ext}"))
}

impl LibrarySource for OpdsSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Opds
    }

    fn server_url(&self) -> String {
        self.root.to_string()
    }

    fn check_server(&self) -> Result<ServerStatus> {
        let not_opds = || Error::Api {
            status: 404,
            detail: "There's no OPDS catalog at this address. Check the address: it is often \
                     the server's address followed by /opds."
                .into(),
        };
        let version = match self.fetch_feed_with(self.root.as_str(), None) {
            Ok(f) => match f.version {
                feed::Version::V1 => "OPDS 1.2",
                feed::Version::V2 => "OPDS 2.0",
            },
            // Protected: it answers, so sign in to see what it is.
            Err(Error::SignInRequired) => "OPDS",
            Err(Error::Decode(_) | Error::Api { status: 404, .. }) => return Err(not_opds()),
            Err(e) => return Err(e),
        };
        Ok(ServerStatus {
            server_version: version.into(),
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
        } else {
            Credential::new(username, password.clone(), CredentialKind::Password)
        };
        let anonymous = cred.kind == CredentialKind::Anonymous;
        match self.fetch_feed_with(self.root.as_str(), Some(&cred)) {
            Ok(_) => {}
            Err(Error::SignInRequired) if anonymous => {
                return Err(Error::Unauthorized(
                    "This catalog needs a username and password.".into(),
                ));
            }
            Err(Error::SignInRequired) => {
                return Err(Error::Unauthorized("Wrong username or password.".into()));
            }
            Err(e) => return Err(e),
        }
        self.auth
            .accept(account_key("opds", &self.root, username), cred);
        *self.cache() = Cache::default();
        Ok(SignInStep::SignedIn)
    }

    fn submit_second_factor(&self, _challenge: &Challenge, _code: &str) -> Result<()> {
        Err(Error::Unsupported("two-factor codes"))
    }

    fn sign_out(&self) -> Result<()> {
        self.auth.forget();
        *self.cache() = Cache::default();
        Ok(())
    }

    fn account(&self) -> Result<AccountInfo> {
        let c = self.auth.get()?;
        let name = if c.username.is_empty() {
            "Guest".to_string()
        } else {
            c.username.clone()
        };
        Ok(AccountInfo {
            id: c.username,
            username: name.clone(),
            display_name: name,
            email: None,
            two_factor: false,
        })
    }

    fn libraries(&self) -> Result<Vec<Library>> {
        let root = self.fetch_feed(self.root.as_str())?;
        let mut out = Vec::new();
        if !root.entries.is_empty() || root.navigation.is_empty() {
            let name = if root.title.is_empty() {
                "All books".to_string()
            } else {
                root.title.clone()
            };
            self.cache()
                .feeds
                .insert("root".into(), (self.root.to_string(), name.clone()));
            out.push(Library {
                id: "root".into(),
                name,
                description: String::new(),
                access: None,
                created: None,
            });
        }
        for n in &root.navigation {
            let id = self.remember_feed(&n.href, &n.title);
            out.push(Library {
                id,
                name: n.title.clone(),
                description: n.description.clone().unwrap_or_default(),
                access: None,
                created: None,
            });
        }
        Ok(out)
    }

    fn library(&self, id: &str) -> Result<Library> {
        if !self.cache().feeds.contains_key(id) {
            self.libraries()?;
        }
        let (_, name) = self.cache().feeds.get(id).cloned().ok_or_else(stale)?;
        Ok(Library {
            id: id.to_string(),
            name,
            description: String::new(),
            access: None,
            created: None,
        })
    }

    fn supports_device_list(&self) -> bool {
        false
    }

    fn items(
        &self,
        library_id: &str,
        browse: &crate::source::Browse,
        page: usize,
        per_page: usize,
    ) -> Result<Page<ItemSummary>> {
        use crate::source::Browse;
        let url = match browse {
            Browse::All => self.feed_url(library_id)?,
            Browse::Collection(id) => self.feed_url(id)?,
            Browse::Author(_) | Browse::Series(_) => {
                return Err(Error::Unsupported("browsing by author or series"));
            }
        };
        self.page_of(library_id, &url, page, per_page)
    }

    fn authors(&self, _library_id: &str) -> Result<Vec<Group>> {
        Err(Error::Unsupported(
            "browsing by author here; look in the catalog's sections under Collections",
        ))
    }

    fn series(&self, _library_id: &str) -> Result<Vec<Group>> {
        Err(Error::Unsupported(
            "browsing by series here; look in the catalog's sections under Collections",
        ))
    }

    /// The library feed's own sections.
    fn collections(&self, library_id: &str) -> Result<Vec<Group>> {
        let url = self.feed_url(library_id)?;
        let listing = self.listing(&url, 0)?;
        Ok(listing
            .navigation
            .iter()
            .map(|n| Group {
                id: self.remember_feed(&n.href, &n.title),
                name: n.title.clone(),
                description: n.description.clone(),
                book_count: n.count,
            })
            .collect())
    }

    fn search(&self, library_id: &str, query: &str) -> Result<SearchResults> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(SearchResults::default());
        }
        let Some(template) = self.search_template()? else {
            return Err(Error::Unsupported("searching (this catalog has no search)"));
        };
        let url = feed::fill_search_template(&template, query);
        let feed = self.fetch_feed(&url)?;
        Ok(SearchResults {
            items: self.summaries(&feed.entries, library_id),
            authors: Vec::new(),
            series: Vec::new(),
        })
    }

    fn item(&self, id: &str) -> Result<ItemDetail> {
        let (mut entry, library_id) = self.entry(id)?;
        // A partial entry links to the full one, with the description.
        if entry.summary.is_none()
            && let Some(url) = entry.full_entry.clone()
            && let Ok(full) = self.fetch_full_entry(&url)
        {
            entry = Entry {
                stream: entry.stream.or(full.stream.clone()),
                ..full
            };
        }
        let summary = summary(&entry, id, &library_id);
        let ebook = best_ebook(&entry)
            .map(|(a, fmt)| MediaFile {
                id: "file".into(),
                name: file_name(&a.href, "book", fmt),
                url: a.href.clone(),
                mime: Some(a.mime.clone()),
                size: a.size,
                duration_secs: 0.0,
                start_secs: 0.0,
            })
            .or_else(|| {
                entry.stream.as_ref().map(|s| MediaFile {
                    id: format!("pse:{}", s.count),
                    name: "pages.cbz".into(),
                    url: s.template.clone(),
                    mime: Some("application/vnd.comicbook+zip".into()),
                    size: None,
                    duration_secs: 0.0,
                    start_secs: 0.0,
                })
            });
        let tracks = audio_files(&entry)
            .into_iter()
            .enumerate()
            .map(|(i, a)| MediaFile {
                id: format!("track{i}"),
                name: file_name(&a.href, &format!("track{}", i + 1), "mp3"),
                url: a.href.clone(),
                mime: Some(a.mime.clone()),
                size: a.size,
                duration_secs: 0.0,
                start_secs: 0.0,
            })
            .collect();
        let progress = entry.stream.as_ref().and_then(|s| {
            let page = s.last_read?;
            let count = s.count.max(1);
            Some(MediaProgress {
                item_id: id.to_string(),
                ebook_location: Some(page_location(page)),
                ebook_progress: Some(((page + 1) as f64 / count as f64).min(1.0)),
                finished: page + 1 >= count,
                last_update_ms: s
                    .last_read_date
                    .as_deref()
                    .and_then(crate::date::parse_rfc3339_ms)
                    .unwrap_or(0),
                ..MediaProgress::default()
            })
        });
        Ok(ItemDetail {
            summary,
            description: entry.summary.clone(),
            publisher: entry.publisher.clone(),
            published: entry.published.clone(),
            chapters: Vec::new(),
            tracks,
            ebook,
            progress,
        })
    }

    fn cover(&self, item_id: &str) -> Result<Vec<u8>> {
        let (entry, _) = self.entry(item_id)?;
        let url = entry
            .thumbnail
            .or(entry.image)
            .ok_or(Error::Unsupported("covers for this book"))?;
        let resp = self.authed_send(&url, |r| r)?;
        let bytes = resp.bytes().map_err(|e| Error::Network(error_chain(&e)))?;
        Ok(bytes.to_vec())
    }

    fn download(
        &self,
        file: &MediaFile,
        dest: &Path,
        progress: &dyn Fn(u64, Option<u64>),
    ) -> Result<()> {
        if let Some(count) = file.id.strip_prefix("pse:") {
            let count: usize = count.parse().unwrap_or(0);
            return pse::download_pages(dest, count, progress, &|page| {
                let url = pse::page_url(&file.url, page, PAGE_WIDTH);
                let resp = self.authed_send(&url, |r| r.timeout(CHUNK_TIMEOUT))?;
                let mime = resp
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let bytes = resp.bytes().map_err(|e| Error::Network(error_chain(&e)))?;
                Ok((bytes.to_vec(), mime))
            });
        }
        crate::download::ranged_download(dest, file.size, progress, &|from, to| {
            self.fetch_range(file, from, to)
        })
    }

    fn fetch_range(&self, file: &MediaFile, from: u64, to: u64) -> Result<Response> {
        self.authed_send(&file.url, |r| {
            r.header(RANGE, format!("bytes={from}-{to}"))
                .timeout(CHUNK_TIMEOUT)
        })
    }

    fn start_playback(&self, item_id: &str, _device_name: &str) -> Result<PlaySession> {
        PlaySession::from_detail(&self.item(item_id)?)
    }

    /// Nothing to report: OPDS has no listening progress. The position stays on this device.
    fn sync_playback(&self, _session_id: &str, _sync: &ListenSync) -> Result<()> {
        Ok(())
    }

    fn close_playback(&self, _session_id: &str, _sync: Option<&ListenSync>) -> Result<()> {
        Ok(())
    }

    fn progress(&self, _item_id: &str) -> Result<Option<MediaProgress>> {
        Err(Error::Unsupported("progress sync for OPDS catalogs"))
    }

    fn update_progress(&self, _item_id: &str, _update: &ProgressUpdate) -> Result<()> {
        Err(Error::Unsupported("progress sync for OPDS catalogs"))
    }
}

impl OpdsSource {
    /// An OPDS 1 entry document (`<entry>` at the root), read through the feed parser.
    fn fetch_full_entry(&self, url: &str) -> Result<Entry> {
        let resp = self.authed_send(url, |r| r.header(ACCEPT, ACCEPT_FEEDS))?;
        let final_url = resp.url().clone();
        let body = resp.text().map_err(|e| Error::Network(error_chain(&e)))?;
        let wrapped = match body.find("<entry") {
            Some(i) if !body.contains("<feed") => {
                format!(
                    "<feed xmlns=\"http://www.w3.org/2005/Atom\">{}</feed>",
                    &body[i..]
                )
            }
            _ => body,
        };
        feed::parse(&wrapped, None, &final_url)?
            .entries
            .into_iter()
            .next()
            .ok_or_else(stale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_paths_are_kept() {
        assert_eq!(
            normalize_url("books.example.com/opds/catalog.xml")
                .unwrap()
                .as_str(),
            "https://books.example.com/opds/catalog.xml"
        );
        assert!(normalize_url("ftp://x.test").is_err());
    }

    #[test]
    fn best_format_first() {
        let acq = |mime: &str, rel: &str| feed::Acquisition {
            href: format!("https://x.test/{mime}"),
            mime: mime.into(),
            rel: rel.into(),
            size: None,
        };
        let e = Entry {
            acquisitions: vec![
                acq("application/x-mobipocket-ebook", feed::REL_ACQUISITION),
                acq("application/pdf", feed::REL_ACQUISITION),
                acq(
                    "application/epub+zip",
                    "http://opds-spec.org/acquisition/buy",
                ),
            ],
            ..Entry::default()
        };
        assert_eq!(best_ebook(&e).unwrap().1, "pdf");
    }
}
