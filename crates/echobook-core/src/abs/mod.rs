//! Audiobookshelf (ABS) as a [`LibrarySource`]: sign-in, libraries, books, authors, series,
//! collections, search, covers, play sessions, downloads, progress and bookmarks.
//!
//! Targets **ABS 2.26.0 or newer** and was written against 3.0.1 (advplyr/audiobookshelf,
//! `server/Auth.js`, `server/routers/ApiRouter.js`, `server/managers/PlaybackSessionManager.js`,
//! `server/models/MediaProgress.js`). 2.26 is the first version with refresh tokens and API keys;
//! 3.0 removed the old never-expiring user tokens, so older servers are refused with a clear
//! message rather than half supported.
//!
//! ## Signing in
//!
//! - **Password**: `POST /login` with `x-return-tokens: true` returns a short-lived access token
//!   (a JWT, one hour by default) and a refresh token (30 days, rotated on every use). The refresh
//!   token is kept in the secure store ([`crate::store`]) and written there *before* the new
//!   access token is used, as for EchoBook. `POST /auth/refresh` with `x-refresh-token` rotates it.
//! - **API key** (made in ABS under Settings → API Keys): sent as the bearer token; it is what
//!   the secure store keeps. It can't be refreshed; when the server refuses it the user signs in
//!   again.
//!
//! Tokens are [`Secret`]s: never logged, never in `Debug` output or errors.
//!
//! ## What is left out
//!
//! Podcast libraries and podcast episodes are hidden for now. Nothing here changes library
//! content; the only writes are the user's progress, bookmarks and play sessions.

pub mod models;

use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use data_encoding::{BASE64, BASE64URL_NOPAD};
use reqwest::header::{CONTENT_RANGE, RANGE};
use reqwest::{Method, StatusCode, Url};
use serde::de::DeserializeOwned;

use crate::api::http::{Http, error_chain, normalize_with_suffixes};
use crate::echobook::ClientInfo;
use crate::error::{Error, Result};
use crate::meta::{Compatibility, version_at_least};
use crate::secret::Secret;
use crate::source::{
    AccountInfo, Bookmark, Browse, Challenge, ChapterInfo, Group, ItemDetail, ItemKind,
    ItemSummary, Library, LibrarySource, ListenSync, MediaFile, MediaProgress, Page, PlaySession,
    ProgressUpdate, SearchResults, ServerStatus, SignInStep, SourceKind,
};
use crate::store::SecretStore;
use models::*;

/// The oldest Audiobookshelf this client talks to: the first with refresh tokens and API keys.
pub const MIN_VERSION: &str = "2.26.0";

/// Refresh this long before the access token expires.
const EXPIRY_MARGIN: Duration = Duration::from_secs(60);
/// When an access token's expiry can't be read, assume ABS's default lifetime.
const DEFAULT_ACCESS_LIFETIME: Duration = Duration::from_secs(55 * 60);
/// Downloads go in pieces of this size, each its own Range request, so a stalled connection
/// times out instead of hanging and a broken download resumes where it stopped.
const DOWNLOAD_CHUNK: u64 = 8 * 1024 * 1024;
const CHUNK_TIMEOUT: Duration = Duration::from_secs(120);

/// What the player can decode; ABS plays these files directly instead of transcoding.
pub const SUPPORTED_MIME_TYPES: &[&str] = &[
    "audio/mpeg",
    "audio/mp3",
    "audio/mp4",
    "audio/x-m4b",
    "audio/x-m4a",
    "audio/aac",
    "audio/flac",
    "audio/x-flac",
    "audio/ogg",
    "audio/opus",
    "audio/wav",
    "audio/x-wav",
];

/// The secure-store entry for an account signed in with a password (holds a refresh token).
pub fn account_key(server: &Url, username: &str) -> String {
    format!(
        "audiobookshelf {} {}",
        server,
        username.trim().to_lowercase()
    )
}

/// The secure-store entry for an account signed in with an API key (holds the key).
pub fn api_key_account_key(server: &Url, username: &str) -> String {
    format!(
        "audiobookshelf-key {} {}",
        server,
        username.trim().to_lowercase()
    )
}

/// Turn what the user typed into an ABS base URL. A trailing `/api` is dropped; a sub-path such
/// as `/audiobookshelf` (ABS 3's default `ROUTER_BASE_PATH`) is kept.
pub fn normalize_url(input: &str) -> Result<Url> {
    normalize_with_suffixes(input, &["/api"])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Password,
    ApiKey,
}

#[derive(Debug)]
struct Access {
    token: Secret,
    /// `None` for tokens that don't expire (API keys without an expiry).
    expires: Option<Instant>,
}

#[derive(Debug)]
struct TokenState {
    key: Option<String>,
    mode: Mode,
    /// The refresh token (password sign-in) or the API key.
    saved: Option<Secret>,
    access: Option<Access>,
    loaded: bool,
}

#[derive(Debug)]
pub struct AudiobookshelfSource {
    http: Http,
    client: ClientInfo,
    store: std::sync::Arc<dyn SecretStore>,
    auth: Mutex<TokenState>,
    warning: Mutex<Option<String>>,
}

impl AudiobookshelfSource {
    pub fn new(
        server_url: &str,
        client: ClientInfo,
        store: std::sync::Arc<dyn SecretStore>,
    ) -> Result<Self> {
        let base = normalize_url(server_url)?;
        let http = Http::new(base, &client_user_agent(&client))?;
        Ok(Self {
            http,
            client,
            store,
            auth: Mutex::new(TokenState {
                key: None,
                mode: Mode::Password,
                saved: None,
                access: None,
                loaded: false,
            }),
            warning: Mutex::new(None),
        })
    }

    /// A saved account. The kind of sign-in is told by the key's prefix ([`account_key`] or
    /// [`api_key_account_key`]); the secret itself is read from `store` when first needed.
    pub fn restore(
        server_url: &str,
        client: ClientInfo,
        store: std::sync::Arc<dyn SecretStore>,
        key: &str,
    ) -> Result<Self> {
        let source = Self::new(server_url, client, store)?;
        {
            let mut st = source.state();
            st.key = Some(key.to_string());
            st.mode = if key.starts_with("audiobookshelf-key ") {
                Mode::ApiKey
            } else {
                Mode::Password
            };
        }
        Ok(source)
    }

    /// `GET /status`: no sign-in needed.
    pub fn status(&self) -> Result<Status> {
        let req = self.http.request(Method::GET, "status")?;
        self.http.json(req)
    }

    fn state(&self) -> MutexGuard<'_, TokenState> {
        self.auth.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn warn(&self, message: String) {
        *self.warning.lock().unwrap_or_else(|p| p.into_inner()) = Some(message);
    }

    fn load_locked(&self, st: &mut TokenState) -> Result<()> {
        if !st.loaded {
            if let Some(key) = &st.key {
                st.saved = self.store.get(key)?;
            }
            st.loaded = true;
        }
        Ok(())
    }

    fn forget_locked(&self, st: &mut TokenState) {
        st.access = None;
        st.saved = None;
        st.loaded = true;
        if let Some(key) = &st.key {
            let _ = self.store.delete(key);
        }
    }

    /// Save the secret that outlives this run (refresh token or API key), then the access token.
    fn accept_locked(&self, st: &mut TokenState, saved: Secret, access: Secret) -> Secret {
        if let Some(key) = &st.key
            && let Err(e) = self.store.set(key, &saved)
        {
            self.warn(format!(
                "You're signed in, but the sign-in couldn't be saved, so you'll need to sign in \
                 again next time. {e}"
            ));
        }
        st.saved = Some(saved);
        let expires = jwt_expiry(&access).or_else(|| {
            (st.mode == Mode::Password).then(|| Instant::now() + DEFAULT_ACCESS_LIFETIME)
        });
        st.access = Some(Access {
            expires,
            token: access.clone(),
        });
        st.loaded = true;
        access
    }

    /// A current bearer token, refreshing first if it has expired. The lock is held across the
    /// refresh so concurrent callers share one refresh (a refresh token works once).
    fn access_token(&self) -> Result<Secret> {
        let mut st = self.state();
        if let Some(a) = &st.access
            && a.expires.is_none_or(|e| Instant::now() + EXPIRY_MARGIN < e)
        {
            return Ok(a.token.clone());
        }
        self.load_locked(&mut st)?;
        match st.mode {
            Mode::ApiKey => {
                let key = st.saved.clone().ok_or(Error::SignInRequired)?;
                st.access = Some(Access {
                    expires: jwt_expiry(&key),
                    token: key.clone(),
                });
                Ok(key)
            }
            Mode::Password => self.refresh_locked(&mut st),
        }
    }

    fn refresh_locked(&self, st: &mut TokenState) -> Result<Secret> {
        let Some(refresh) = st.saved.clone() else {
            return Err(Error::SignInRequired);
        };
        let req = self
            .http
            .request(Method::POST, "auth/refresh")?
            .header("x-refresh-token", refresh.expose());
        match self.http.json::<LoginResponse>(req) {
            Ok(resp) => {
                let access = resp
                    .user
                    .access_token
                    .ok_or_else(|| Error::Decode("a refresh without an access token".into()))?;
                // Without a new refresh token the old one stays valid (older 2.x behaviour).
                let saved = resp.user.refresh_token.unwrap_or(refresh);
                Ok(self.accept_locked(st, saved, access))
            }
            Err(Error::Unauthorized(_)) => {
                self.forget_locked(st);
                Err(Error::SignInRequired)
            }
            Err(e) => Err(e),
        }
    }

    /// Run a request with the bearer token. On a 401 the token is refreshed once and the
    /// request retried; a second 401 (or a refused API key) ends the session.
    fn authed<T>(&self, call: impl Fn(&Secret) -> Result<T>) -> Result<T> {
        let token = self.access_token()?;
        match call(&token) {
            Err(Error::Unauthorized(_)) => {
                let mode = {
                    let mut st = self.state();
                    if st.access.as_ref().is_some_and(|a| a.token == token) {
                        st.access = None;
                    }
                    st.mode
                };
                if mode == Mode::ApiKey {
                    self.forget_locked(&mut self.state());
                    return Err(Error::SignInRequired);
                }
                let token = self.access_token()?;
                match call(&token) {
                    Err(Error::Unauthorized(_)) => {
                        self.forget_locked(&mut self.state());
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
            self.http.json(req).map_err(not_found)
        })
    }

    fn post_json<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        self.authed(|t| {
            let req = self
                .http
                .request(Method::POST, path)?
                .json(body)
                .bearer_auth(t.expose());
            self.http.json(req).map_err(not_found)
        })
    }

    /// A request whose answer is ignored (ABS often answers `OK` as plain text).
    fn send_ignoring<B: serde::Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
    ) -> Result<()> {
        self.authed(|t| {
            let mut req = self
                .http
                .request(method.clone(), path)?
                .bearer_auth(t.expose());
            if let Some(body) = body {
                req = req.json(body);
            }
            self.http.text(req).map(|_| ()).map_err(not_found)
        })
    }

    fn me(&self) -> Result<User> {
        self.get("api/me", &[])
    }

    /// A stable id for this device, so ABS replaces our old play session instead of keeping two.
    fn device_id(&self, device_name: &str) -> String {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in device_name.bytes().chain(self.http.base().as_str().bytes()) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        format!("echobook-{h:016x}")
    }

    fn summary(&self, item: &LibraryItem) -> ItemSummary {
        summary(item)
    }

    fn media_file(&self, url: String, id: String, name: String, mime: Option<String>) -> MediaFile {
        MediaFile {
            id,
            name,
            url,
            mime,
            size: None,
            duration_secs: 0.0,
            start_secs: 0.0,
        }
    }

    /// An ABS `contentUrl` (`/api/items/…`) as a path under our base URL. ABS 3 serves the API
    /// both with and without its `ROUTER_BASE_PATH`, so either form works.
    fn content_path(&self, content_url: &str) -> String {
        if content_url.contains("://") {
            return content_url.to_string();
        }
        let base = self.http.base().path().trim_matches('/');
        let p = content_url.trim_start_matches('/');
        match p.strip_prefix(base).filter(|_| !base.is_empty()) {
            Some(rest) => rest.trim_start_matches('/').to_string(),
            None => p.to_string(),
        }
    }

    fn items_page(
        &self,
        library_id: &str,
        filter: Option<String>,
        page: usize,
        per_page: usize,
    ) -> Result<Page<ItemSummary>> {
        let lib = seg(library_id)?;
        let mut query = vec![
            ("limit", per_page.to_string()),
            ("page", page.to_string()),
            ("sort", "media.metadata.title".to_string()),
            ("minified", "1".to_string()),
        ];
        if let Some(f) = filter {
            query.push(("filter", f));
        }
        let data: Paged<LibraryItem> = self.get(&format!("api/libraries/{lib}/items"), &query)?;
        let total = data.total.unwrap_or(data.results.len());
        let items: Vec<_> = data
            .results
            .iter()
            .filter(|i| is_book(i))
            .map(|i| self.summary(i))
            .collect();
        Ok(Page { items, total })
    }
}

fn client_user_agent(client: &ClientInfo) -> String {
    let kind = match client.platform {
        crate::meta::Platform::Desktop => "desktop",
        crate::meta::Platform::Mobile => "mobile",
    };
    format!(
        "EchoBook-{kind}/{} ({})",
        client.version,
        std::env::consts::OS
    )
}

/// ABS answers 404 with a bare "Not Found"; say what wasn't found.
fn not_found(e: Error) -> Error {
    match e {
        Error::Api { status: 404, .. } => Error::Api {
            status: 404,
            detail: "Audiobookshelf couldn't find that. It may have been removed.".into(),
        },
        Error::Api { status: 403, .. } => Error::Api {
            status: 403,
            detail: "Your Audiobookshelf account isn't allowed to do that.".into(),
        },
        other => other,
    }
}

/// An id from the server as one safe path segment. ABS ids are UUIDs and inodes are numbers.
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

/// ABS library filters are `<group>.<base64 of the value>`.
fn filter(group: &str, id: &str) -> String {
    format!("{group}.{}", BASE64.encode(id.as_bytes()))
}

/// The `exp` claim of a JWT, as an instant. `None` if the token isn't a JWT or has no expiry.
fn jwt_expiry(token: &Secret) -> Option<Instant> {
    let payload = token.expose().split('.').nth(1)?;
    let bytes = BASE64URL_NOPAD
        .decode(payload.trim_end_matches('=').as_bytes())
        .ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let exp = claims.get("exp")?.as_u64()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(Instant::now() + Duration::from_secs(exp.saturating_sub(now)))
}

fn is_book(item: &LibraryItem) -> bool {
    item.media_type.as_deref().is_none_or(|t| t == "book")
}

fn non_empty(s: &Option<String>) -> Option<String> {
    s.as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn summary(item: &LibraryItem) -> ItemSummary {
    let m = &item.media;
    let meta = &m.metadata;
    let authors = non_empty(&meta.author_name).unwrap_or_else(|| {
        meta.authors
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    });
    let narrators = non_empty(&meta.narrator_name).unwrap_or_else(|| meta.narrators.join(", "));
    let series = non_empty(&meta.series_name).or_else(|| {
        meta.series.first().map(|s| match &s.sequence {
            Some(n) if !n.is_empty() => format!("{} #{n}", s.name),
            _ => s.name.clone(),
        })
    });
    let has_audio = m.duration.unwrap_or(0.0) > 0.0
        || m.num_tracks.unwrap_or(0) > 0
        || m.num_audio_files.unwrap_or(0) > 0
        || m.audio_files.iter().any(|a| !a.exclude);
    let ebook_format = m
        .ebook_file
        .as_ref()
        .and_then(|e| e.ebook_format.clone())
        .or_else(|| m.ebook_format.clone())
        .map(|f| f.to_ascii_lowercase());
    let kind = match (has_audio, ebook_format.is_some()) {
        (true, true) => ItemKind::Both,
        (false, true) => ItemKind::Ebook,
        _ => ItemKind::Audiobook,
    };
    ItemSummary {
        id: item.id.clone(),
        library_id: item.library_id.clone(),
        title: non_empty(&meta.title).unwrap_or_else(|| "Untitled".into()),
        subtitle: non_empty(&meta.subtitle),
        authors,
        narrators,
        series,
        kind,
        duration_secs: has_audio.then(|| m.duration.unwrap_or(0.0)),
        ebook_format,
        has_cover: m.cover_path.as_deref().is_some_and(|p| !p.is_empty()),
    }
}

fn progress_from(p: &Progress) -> MediaProgress {
    MediaProgress {
        item_id: p.library_item_id.clone(),
        current_secs: p.current_time,
        duration_secs: p.duration,
        progress: p.progress,
        finished: p.is_finished,
        ebook_location: non_empty(&p.ebook_location),
        ebook_progress: p.ebook_progress,
        last_update_ms: p.last_update,
    }
}

fn chapters(list: &[Chapter]) -> Vec<ChapterInfo> {
    list.iter()
        .enumerate()
        .map(|(i, c)| ChapterInfo {
            title: if c.title.trim().is_empty() {
                format!("Chapter {}", i + 1)
            } else {
                c.title.clone()
            },
            start_secs: c.start,
            end_secs: c.end,
        })
        .collect()
}

fn group_from_author(a: &Author) -> Group {
    Group {
        id: a.id.clone(),
        name: a.name.clone(),
        description: non_empty(&a.description),
        book_count: a.num_books,
    }
}

fn group_from_series(s: &Series) -> Group {
    Group {
        id: s.id.clone(),
        name: s.name.clone(),
        description: non_empty(&s.description),
        book_count: (!s.books.is_empty()).then_some(s.books.len()),
    }
}

/// A number as ABS expects it in a path (`12.5`, `30`).
fn number_segment(secs: f64) -> String {
    if secs.fract() == 0.0 && secs.abs() < 1e15 {
        format!("{}", secs as i64)
    } else {
        format!("{secs}")
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl LibrarySource for AudiobookshelfSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Audiobookshelf
    }

    fn server_url(&self) -> String {
        self.http.base().to_string()
    }

    fn check_server(&self) -> Result<ServerStatus> {
        let not_abs = || Error::Api {
            status: 404,
            detail: "There's no Audiobookshelf server at this address.".into(),
        };
        let status = self.status().map_err(|e| match e {
            Error::Api { status: 404, .. } | Error::Decode(_) => not_abs(),
            other => other,
        })?;
        if status.app.as_deref() != Some("audiobookshelf") {
            return Err(not_abs());
        }
        let version = status.server_version.unwrap_or_default();
        let compatibility = if version_at_least(&version, MIN_VERSION) {
            Compatibility::Ok
        } else {
            Compatibility::ServerTooOld {
                server: "Audiobookshelf",
                found: if version.is_empty() {
                    "unknown".into()
                } else {
                    version.clone()
                },
                minimum: MIN_VERSION.into(),
            }
        };
        Ok(ServerStatus {
            server_version: version,
            compatibility,
            needs_setup: status.is_init == Some(false),
        })
    }

    fn has_session(&self) -> bool {
        let st = self.state();
        st.access.is_some() || st.saved.is_some() || (!st.loaded && st.key.is_some())
    }

    fn store_key(&self) -> Option<String> {
        self.state().key.clone()
    }

    fn take_warning(&self) -> Option<String> {
        self.warning
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    fn sign_in(&self, username: &str, password: &Secret, _device_name: &str) -> Result<SignInStep> {
        let username = username.trim();
        let req = self
            .http
            .request(Method::POST, "login")?
            .header("x-return-tokens", "true")
            .json(&LoginRequest { username, password });
        let resp: LoginResponse = self.http.json(req).map_err(|e| match e {
            Error::Unauthorized(_) => Error::Unauthorized("Wrong username or password.".into()),
            other => other,
        })?;
        let access = resp
            .user
            .access_token
            .ok_or_else(|| Error::Decode("sign-in without an access token".into()))?;
        let Some(refresh) = resp.user.refresh_token else {
            return Err(Error::Api {
                status: 400,
                detail: format!(
                    "This Audiobookshelf server didn't return a refresh token. EchoBook needs \
                     Audiobookshelf {MIN_VERSION} or newer."
                ),
            });
        };
        let name = if resp.user.username.is_empty() {
            username.to_string()
        } else {
            resp.user.username.clone()
        };
        let mut st = self.state();
        st.mode = Mode::Password;
        st.key = Some(account_key(self.http.base(), &name));
        self.accept_locked(&mut st, refresh, access);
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
        let req = self
            .http
            .request(Method::GET, "api/me")?
            .bearer_auth(key.expose());
        let me: User = self.http.json(req).map_err(|e| match e {
            Error::Unauthorized(_) => Error::Unauthorized(
                "Audiobookshelf didn't accept that API key. Check that it is active and hasn't \
                 expired."
                    .into(),
            ),
            other => other,
        })?;
        let mut st = self.state();
        st.mode = Mode::ApiKey;
        st.key = Some(api_key_account_key(self.http.base(), &me.username));
        self.accept_locked(&mut st, key.clone(), key);
        Ok(me.username)
    }

    fn sign_out(&self) -> Result<()> {
        let (mode, saved) = {
            let mut st = self.state();
            let loaded = self.load_locked(&mut st);
            let saved = st.saved.take();
            let mode = st.mode;
            self.forget_locked(&mut st);
            loaded?;
            (mode, saved)
        };
        match (mode, saved) {
            (Mode::Password, Some(refresh)) => {
                let req = self
                    .http
                    .request(Method::POST, "logout")?
                    .header("x-refresh-token", refresh.expose());
                self.http.text(req).map(|_| ())
            }
            // An API key stays valid on the server; only the user or an admin can revoke it there.
            _ => Ok(()),
        }
    }

    fn account(&self) -> Result<AccountInfo> {
        let me = self.me()?;
        Ok(AccountInfo {
            id: me.id,
            display_name: me.username.clone(),
            username: me.username,
            email: me.email.filter(|e| !e.is_empty()),
            two_factor: false,
        })
    }

    fn libraries(&self) -> Result<Vec<Library>> {
        let data: Libraries = self.get("api/libraries", &[])?;
        Ok(data
            .libraries
            .into_iter()
            // Podcasts are hidden for now.
            .filter(|l| l.media_type.as_deref() != Some("podcast"))
            .map(|l| Library {
                id: l.id,
                name: l.name,
                description: String::new(),
                access: None,
                created: None,
            })
            .collect())
    }

    fn library(&self, id: &str) -> Result<Library> {
        self.libraries()?
            .into_iter()
            .find(|l| l.id == id)
            .ok_or_else(|| {
                not_found(Error::Api {
                    status: 404,
                    detail: String::new(),
                })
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
        let per_page = per_page.clamp(1, 200);
        match browse {
            Browse::All => self.items_page(library_id, None, page, per_page),
            Browse::Author(id) => {
                self.items_page(library_id, Some(filter("authors", id)), page, per_page)
            }
            Browse::Series(id) => {
                self.items_page(library_id, Some(filter("series", id)), page, per_page)
            }
            Browse::Collection(id) => {
                let c: Collection = self.get(&format!("api/collections/{}", seg(id)?), &[])?;
                let books: Vec<_> = c.books.iter().filter(|b| is_book(b)).collect();
                let total = books.len();
                let items = books
                    .into_iter()
                    .skip(page * per_page)
                    .take(per_page)
                    .map(|b| self.summary(b))
                    .collect();
                Ok(Page { items, total })
            }
        }
    }

    fn authors(&self, library_id: &str) -> Result<Vec<Group>> {
        let lib = seg(library_id)?;
        let data: Paged<Author> = self.get(
            &format!("api/libraries/{lib}/authors"),
            &[("sort", "name".into())],
        )?;
        Ok(data.results.iter().map(group_from_author).collect())
    }

    fn series(&self, library_id: &str) -> Result<Vec<Group>> {
        let lib = seg(library_id)?;
        let mut out = Vec::new();
        for page in 0..50 {
            let data: Paged<Series> = self.get(
                &format!("api/libraries/{lib}/series"),
                &[
                    ("limit", "200".into()),
                    ("page", page.to_string()),
                    ("sort", "name".into()),
                    ("minified", "1".into()),
                ],
            )?;
            let n = data.results.len();
            out.extend(data.results.iter().map(group_from_series));
            if n < 200 || data.total.is_some_and(|t| out.len() >= t) {
                break;
            }
        }
        Ok(out)
    }

    fn collections(&self, library_id: &str) -> Result<Vec<Group>> {
        let lib = seg(library_id)?;
        let data: Paged<Collection> = self.get(&format!("api/libraries/{lib}/collections"), &[])?;
        Ok(data
            .results
            .iter()
            .map(|c| Group {
                id: c.id.clone(),
                name: c.name.clone(),
                description: non_empty(&c.description),
                book_count: Some(c.books.iter().filter(|b| is_book(b)).count()),
            })
            .collect())
    }

    fn search(&self, library_id: &str, query: &str) -> Result<SearchResults> {
        let lib = seg(library_id)?;
        let query = query.trim();
        if query.is_empty() {
            return Ok(SearchResults::default());
        }
        let data: Search = self.get(
            &format!("api/libraries/{lib}/search"),
            &[("q", query.to_string()), ("limit", "25".into())],
        )?;
        Ok(SearchResults {
            items: data
                .book
                .iter()
                .filter(|b| is_book(&b.library_item))
                .map(|b| self.summary(&b.library_item))
                .collect(),
            authors: data.authors.iter().map(group_from_author).collect(),
            series: data
                .series
                .iter()
                .map(|s| {
                    let mut g = group_from_series(&s.series);
                    if !s.books.is_empty() {
                        g.book_count = Some(s.books.len());
                    }
                    g
                })
                .collect(),
        })
    }

    fn item(&self, id: &str) -> Result<ItemDetail> {
        let id = seg(id)?;
        let item: LibraryItem = self.get(
            &format!("api/items/{id}"),
            &[("expanded", "1".into()), ("include", "progress".into())],
        )?;
        if !is_book(&item) {
            return Err(Error::Unsupported("podcasts yet"));
        }
        let m = &item.media;
        let mut audio: Vec<&AudioFile> = m.audio_files.iter().filter(|a| !a.exclude).collect();
        audio.sort_by_key(|a| a.index.unwrap_or(i64::MAX));
        let mut start = 0.0;
        let tracks = audio
            .iter()
            .filter_map(|a| {
                let ino = seg(&a.ino).ok()?;
                let mut f = self.media_file(
                    format!("api/items/{id}/file/{ino}"),
                    a.ino.clone(),
                    a.metadata.filename.clone().unwrap_or_else(|| a.ino.clone()),
                    a.mime_type.clone(),
                );
                f.size = a.metadata.size;
                f.duration_secs = a.duration.unwrap_or(0.0);
                f.start_secs = start;
                start += f.duration_secs;
                Some(f)
            })
            .collect();
        let ebook = m.ebook_file.as_ref().map(|e| {
            let format = e
                .ebook_format
                .clone()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let name = e
                .metadata
                .filename
                .clone()
                .unwrap_or_else(|| format!("book.{format}"));
            let mut f = self.media_file(format!("api/items/{id}/ebook"), e.ino.clone(), name, None);
            f.size = e.metadata.size;
            f
        });
        let meta = &m.metadata;
        Ok(ItemDetail {
            summary: self.summary(&item),
            description: non_empty(&meta.description),
            publisher: non_empty(&meta.publisher),
            published: non_empty(&meta.published_date).or_else(|| non_empty(&meta.published_year)),
            chapters: chapters(&m.chapters),
            tracks,
            ebook,
            progress: item
                .user_media_progress
                .as_ref()
                .filter(|p| p.episode_id.is_none())
                .map(progress_from),
        })
    }

    fn cover(&self, item_id: &str) -> Result<Vec<u8>> {
        let id = seg(item_id)?;
        self.authed(|t| {
            let req = self
                .http
                .request(Method::GET, &format!("api/items/{id}/cover"))?
                .query(&[("width", "400"), ("format", "jpeg")])
                .bearer_auth(t.expose());
            let resp = self.http.send(req).map_err(not_found)?;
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
        let storage = |e: std::io::Error| Error::Storage(e.to_string());
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).map_err(storage)?;
        }
        let part = dest.with_file_name(format!(
            "{}.part",
            dest.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("download")
        ));
        let path = self.content_path(&file.url);
        let mut have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        let mut total = file.size;
        loop {
            if total.is_some_and(|t| have >= t) {
                break;
            }
            let end = have + DOWNLOAD_CHUNK - 1;
            let result = self.authed(|t| {
                let req = self
                    .http
                    .request(Method::GET, &path)?
                    .header(RANGE, format!("bytes={have}-{end}"))
                    .timeout(CHUNK_TIMEOUT)
                    .bearer_auth(t.expose());
                self.http.send(req).map_err(not_found)
            });
            let resp = match result {
                // Asked for bytes past the end: the file is complete.
                Err(Error::Api { status: 416, .. }) if have > 0 => break,
                other => other?,
            };
            let ranged = resp.status() == StatusCode::PARTIAL_CONTENT;
            if ranged {
                total = resp
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.rsplit('/').next())
                    .and_then(|n| n.parse().ok())
                    .or(total);
            } else {
                // The server ignored the Range: this is the whole file, from the start.
                have = 0;
                total = resp.content_length().or(total);
            }
            let mut out = std::fs::OpenOptions::new()
                .create(true)
                .append(ranged)
                .write(true)
                .truncate(!ranged)
                .open(&part)
                .map_err(storage)?;
            let bytes = resp.bytes().map_err(|e| Error::Network(error_chain(&e)))?;
            out.write_all(&bytes).map_err(storage)?;
            out.flush().map_err(storage)?;
            have += bytes.len() as u64;
            progress(have, total);
            if !ranged || bytes.is_empty() || total.is_none() {
                break;
            }
        }
        std::fs::rename(&part, dest).map_err(storage)
    }

    fn start_playback(&self, item_id: &str, device_name: &str) -> Result<PlaySession> {
        let id = seg(item_id)?;
        let device_id = self.device_id(device_name);
        let body = PlayRequest {
            device_info: DeviceInfo {
                device_id: &device_id,
                client_name: "EchoBook",
                client_version: &self.client.version,
                manufacturer: std::env::consts::OS,
                model: device_name,
            },
            force_direct_play: true,
            force_transcode: false,
            supported_mime_types: SUPPORTED_MIME_TYPES,
            media_player: "echobook",
        };
        let s: PlaybackSession = self.post_json(&format!("api/items/{id}/play"), &body)?;
        if s.play_method.unwrap_or(0) == 2
            || s.audio_tracks
                .iter()
                .any(|t| t.mime_type.as_deref() == Some("application/vnd.apple.mpegurl"))
        {
            let _ = self.close_playback(&s.id, None);
            return Err(Error::Unsupported(
                "playing this book's audio format directly (it would need transcoding)",
            ));
        }
        if s.audio_tracks.is_empty() {
            let _ = self.close_playback(&s.id, None);
            return Err(Error::Api {
                status: 404,
                detail: "This book has no audio to play.".into(),
            });
        }
        let mut tracks: Vec<_> = s.audio_tracks.clone();
        tracks.sort_by_key(|t| t.index.unwrap_or(i64::MAX));
        let tracks = tracks
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let mut f = self.media_file(
                    t.content_url.clone(),
                    t.index.unwrap_or(i as i64).to_string(),
                    t.metadata
                        .filename
                        .clone()
                        .or(t.title.clone())
                        .unwrap_or_else(|| format!("track {}", i + 1)),
                    t.mime_type.clone(),
                );
                f.size = t.metadata.size;
                f.duration_secs = t.duration;
                f.start_secs = t.start_offset;
                f
            })
            .collect();
        Ok(PlaySession {
            id: s.id,
            item_id: s.library_item_id,
            title: s.display_title.unwrap_or_default(),
            author: s.display_author.filter(|a| !a.is_empty()),
            tracks,
            chapters: chapters(&s.chapters),
            start_secs: s.current_time,
            duration_secs: s.duration,
        })
    }

    fn sync_playback(&self, session_id: &str, sync: &ListenSync) -> Result<()> {
        let id = seg(session_id)?;
        self.send_ignoring(
            Method::POST,
            &format!("api/session/{id}/sync"),
            Some(&SyncRequest {
                current_time: sync.current_secs,
                time_listened: sync.listened_secs.max(0.0),
                duration: sync.duration_secs,
            }),
        )
    }

    fn close_playback(&self, session_id: &str, sync: Option<&ListenSync>) -> Result<()> {
        let id = seg(session_id)?;
        let body = sync.map(|s| SyncRequest {
            current_time: s.current_secs,
            time_listened: s.listened_secs.max(0.0),
            duration: s.duration_secs,
        });
        match body {
            Some(b) => {
                self.send_ignoring(Method::POST, &format!("api/session/{id}/close"), Some(&b))
            }
            None => self.send_ignoring(
                Method::POST,
                &format!("api/session/{id}/close"),
                Some(&serde_json::json!({})),
            ),
        }
    }

    fn progress(&self, item_id: &str) -> Result<Option<MediaProgress>> {
        let id = seg(item_id)?;
        match self.get::<Progress>(&format!("api/me/progress/{id}"), &[]) {
            Ok(p) => Ok(Some(progress_from(&p))),
            Err(Error::Api { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn update_progress(&self, item_id: &str, update: &ProgressUpdate) -> Result<()> {
        let id = seg(item_id)?;
        let body = ProgressPatch {
            current_time: update.current_secs,
            duration: update.duration_secs,
            progress: update.progress.map(|p| p.clamp(0.0, 1.0)),
            is_finished: update.finished,
            ebook_location: update.ebook_location.clone(),
            ebook_progress: update.ebook_progress.map(|p| p.clamp(0.0, 1.0)),
            last_update: if update.changed_ms > 0 {
                update.changed_ms
            } else {
                now_ms()
            },
        };
        self.send_ignoring(Method::PATCH, &format!("api/me/progress/{id}"), Some(&body))
    }

    fn bookmarks(&self, item_id: &str) -> Result<Vec<Bookmark>> {
        let mut list: Vec<Bookmark> = self
            .me()?
            .bookmarks
            .into_iter()
            .filter(|b| b.library_item_id == item_id)
            .map(|b| Bookmark {
                item_id: b.library_item_id,
                time_secs: b.time,
                title: b.title,
                created_ms: b.created_at,
            })
            .collect();
        list.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
        Ok(list)
    }

    fn add_bookmark(&self, item_id: &str, time_secs: f64, title: &str) -> Result<Bookmark> {
        let id = seg(item_id)?;
        let time = time_secs.max(0.0).floor();
        let b: models::Bookmark = self.post_json(
            &format!("api/me/item/{id}/bookmark"),
            &BookmarkRequest { time, title },
        )?;
        Ok(Bookmark {
            item_id: item_id.to_string(),
            time_secs: if b.time > 0.0 { b.time } else { time },
            title: if b.title.is_empty() {
                title.to_string()
            } else {
                b.title
            },
            created_ms: b.created_at,
        })
    }

    fn remove_bookmark(&self, item_id: &str, time_secs: f64) -> Result<()> {
        let id = seg(item_id)?;
        self.send_ignoring::<()>(
            Method::DELETE,
            &format!("api/me/item/{id}/bookmark/{}", number_segment(time_secs)),
            None,
        )
    }
}

/// Which kind of server answers at `url`: Audiobookshelf if its `/status` says so, otherwise
/// EchoBook. Only unauthenticated requests are made.
pub fn detect(url: &str, client: &ClientInfo) -> Result<SourceKind> {
    let probe = AudiobookshelfSource::new(
        url,
        client.clone(),
        std::sync::Arc::new(crate::store::MemoryStore::default()),
    )?;
    match probe.status() {
        Ok(s) if s.app.as_deref() == Some("audiobookshelf") => Ok(SourceKind::Audiobookshelf),
        Err(Error::Network(e)) => Err(Error::Network(e)),
        _ => Ok(SourceKind::EchoBook),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_keep_the_router_base_path() {
        assert_eq!(
            normalize_url("abs.example.com/audiobookshelf/api/")
                .unwrap()
                .as_str(),
            "https://abs.example.com/audiobookshelf/"
        );
    }

    #[test]
    fn filters_are_base64() {
        assert_eq!(filter("series", "abc"), "series.YWJj");
    }

    #[test]
    fn bookmark_times_in_paths() {
        assert_eq!(number_segment(30.0), "30");
        assert_eq!(number_segment(12.5), "12.5");
    }

    #[test]
    fn jwt_expiry_is_read() {
        let exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let payload = BASE64URL_NOPAD.encode(format!("{{\"exp\":{exp}}}").as_bytes());
        let token = Secret::new(format!("e30.{payload}.sig"));
        let left = jwt_expiry(&token).unwrap() - Instant::now();
        assert!(left > Duration::from_secs(3500));
        assert!(jwt_expiry(&Secret::new("not-a-jwt")).is_none());
    }

    #[test]
    fn segments_are_checked() {
        assert!(seg("li_8a1b-2c").is_ok());
        assert!(seg("../x").is_err());
        assert!(seg("").is_err());
    }
}
