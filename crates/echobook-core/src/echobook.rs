//! The EchoBook server as a [`LibrarySource`]: sign-in with two-factor codes, rotating refresh
//! tokens, the account and its devices, and repos (read only).
//!
//! ## Tokens
//!
//! Sign-in gives a short-lived access token (15 minutes) and a refresh token. **A refresh token
//! works once**: refreshing returns a new one, and using an old one again makes the server revoke
//! the whole session (it looks like a stolen token). So:
//!
//! - refreshes are serialised by one lock; whoever waits behind a refresh gets its result and
//!   doesn't refresh again;
//! - the new refresh token is written to the secure store *before* the new access token is used,
//!   so a crash can't leave the app holding only a spent token;
//! - a 401 from the refresh endpoint ends the session ([`Error::SignInRequired`]).
//!
//! Tokens are [`Secret`]s and never appear in `Debug` output, errors or logs.

mod library;

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use reqwest::Url;

use crate::api::http::{Http, normalize_server_url};
use crate::api::models::{
    LoginRequest, LoginResult, MfaRequest, RefreshRequest, RepoOut, SessionOut, SetupStatus,
    Tokens, UserOut,
};
use crate::error::{Error, Result};
use crate::meta::{Platform, ServerMeta};
use crate::secret::Secret;
use crate::source::{
    AccountInfo, Annotation, Bookmark, Browse, Challenge, Changes, ContinueItem, DeviceSession,
    Group, ItemDetail, ItemSummary, Library, LibrarySource, ListenSync, MediaFile, MediaProgress,
    Page, PlaySession, ProgressUpdate, SearchResults, ServerStatus, SignInStep, SourceKind,
};
use crate::store::SecretStore;

/// Refresh this long before the access token actually expires, to allow for clock skew and the
/// request's own travel time.
const EXPIRY_MARGIN: Duration = Duration::from_secs(30);

/// Who is calling: sent as the User-Agent and used for the `min_client` check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInfo {
    pub platform: Platform,
    pub version: String,
}

impl ClientInfo {
    /// This build.
    pub fn current(platform: Platform) -> Self {
        Self {
            platform,
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    fn user_agent(&self) -> String {
        let kind = match self.platform {
            Platform::Desktop => "desktop",
            Platform::Mobile => "mobile",
        };
        format!(
            "EchoBook-{kind}/{} ({})",
            self.version,
            std::env::consts::OS
        )
    }
}

/// A name for this device in the server's list of signed-in devices.
pub fn default_device_name() -> String {
    let os = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        "android" => "Android",
        "ios" => "iOS",
        other => other,
    };
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    let host = host.trim();
    if host.is_empty() {
        format!("EchoBook on {os}")
    } else {
        format!("EchoBook on {host} ({os})")
    }
}

/// The secure-store entry name for an account's refresh token.
pub fn account_key(server: &Url, username: &str) -> String {
    format!("echobook {} {}", server, username.trim().to_lowercase())
}

#[derive(Debug)]
struct Access {
    token: Secret,
    expires: Instant,
}

#[derive(Debug, Default)]
struct TokenState {
    /// Secure-store entry for this account's refresh token.
    key: Option<String>,
    refresh: Option<Secret>,
    access: Option<Access>,
    /// Whether the store has been read for `key` yet (it is read lazily, on first use).
    loaded: bool,
}

#[derive(Debug)]
pub struct EchoBookSource {
    http: Http,
    client: ClientInfo,
    store: Arc<dyn SecretStore>,
    auth: Mutex<TokenState>,
    /// A problem saving the refresh token, for the UI to show once.
    storage_warning: Mutex<Option<String>>,
    /// Progress and track lists seen lately (see [`library`]).
    seen: Mutex<library::Seen>,
}

impl EchoBookSource {
    /// A server that nobody has signed in to yet.
    pub fn new(server_url: &str, client: ClientInfo, store: Arc<dyn SecretStore>) -> Result<Self> {
        let base = normalize_server_url(server_url)?;
        let http = Http::new(base, &client.user_agent())?;
        Ok(Self {
            http,
            client,
            store,
            auth: Mutex::new(TokenState::default()),
            storage_warning: Mutex::new(None),
            seen: Mutex::new(library::Seen::default()),
        })
    }

    /// A saved account: its refresh token is read from `store` under `key` when first needed.
    pub fn restore(
        server_url: &str,
        client: ClientInfo,
        store: Arc<dyn SecretStore>,
        key: &str,
    ) -> Result<Self> {
        let source = Self::new(server_url, client, store)?;
        source.state().key = Some(key.to_string());
        Ok(source)
    }

    pub fn meta(&self) -> Result<ServerMeta> {
        self.http.get("api/v1/meta", None)
    }

    pub fn setup_status(&self) -> Result<SetupStatus> {
        self.http.get("api/v1/setup", None)
    }

    pub fn me(&self) -> Result<UserOut> {
        self.authed(|t| self.http.get("api/v1/me", Some(t)))
    }

    pub fn repos(&self) -> Result<Vec<RepoOut>> {
        self.authed(|t| self.http.get("api/v1/repos", Some(t)))
    }

    pub fn repo(&self, id: &str) -> Result<RepoOut> {
        let id = path_id(id)?;
        self.authed(|t| self.http.get(&format!("api/v1/repos/{id}"), Some(t)))
    }

    pub fn session_list(&self) -> Result<Vec<SessionOut>> {
        self.authed(|t| self.http.get("api/v1/me/sessions", Some(t)))
    }

    fn state(&self) -> MutexGuard<'_, TokenState> {
        self.auth.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A current access token, refreshing first if it has expired. Holding the lock across the
    /// refresh is deliberate: concurrent callers queue here and reuse the one refresh's result.
    pub fn access_token(&self) -> Result<Secret> {
        let mut st = self.state();
        if let Some(a) = &st.access
            && Instant::now() + EXPIRY_MARGIN < a.expires
        {
            return Ok(a.token.clone());
        }
        self.refresh_locked(&mut st)
    }

    fn refresh_locked(&self, st: &mut TokenState) -> Result<Secret> {
        self.load_locked(st)?;
        let Some(refresh) = st.refresh.clone() else {
            return Err(Error::SignInRequired);
        };
        let answer: Result<Tokens> = self.http.post(
            "api/v1/auth/refresh",
            None,
            &RefreshRequest {
                refresh_token: &refresh,
            },
        );
        match answer {
            Ok(tokens) => Ok(self.accept_locked(st, tokens)),
            // Spent, revoked or expired: the session is over.
            Err(Error::Unauthorized(_)) => {
                self.forget_locked(st);
                Err(Error::SignInRequired)
            }
            // Offline, rate limited or a server error: the refresh token may still be good.
            Err(e) => Err(e),
        }
    }

    fn load_locked(&self, st: &mut TokenState) -> Result<()> {
        if !st.loaded {
            if let Some(key) = &st.key {
                st.refresh = self.store.get(key)?;
            }
            st.loaded = true;
        }
        Ok(())
    }

    /// Keep new tokens. The refresh token is persisted first: the one before it is already spent.
    fn accept_locked(&self, st: &mut TokenState, tokens: Tokens) -> Secret {
        if let Some(key) = &st.key
            && let Err(e) = self.store.set(key, &tokens.refresh_token)
        {
            *self
                .storage_warning
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(format!(
                "You're signed in, but the sign-in couldn't be saved, so you'll need to sign in \
                 again next time. {e}"
            ));
        }
        st.refresh = Some(tokens.refresh_token);
        st.access = Some(Access {
            token: tokens.access_token.clone(),
            expires: Instant::now() + Duration::from_secs(tokens.expires_in),
        });
        st.loaded = true;
        tokens.access_token
    }

    fn forget_locked(&self, st: &mut TokenState) {
        st.access = None;
        st.refresh = None;
        st.loaded = true;
        if let Some(key) = &st.key {
            let _ = self.store.delete(key);
        }
    }

    fn start_session(&self, username: &str, tokens: Tokens) {
        let mut st = self.state();
        st.key = Some(account_key(self.http.base(), username));
        self.accept_locked(&mut st, tokens);
    }

    /// Run an authenticated request. On a 401 the access token is refreshed once and the
    /// request retried; a second 401 ends the session.
    fn authed<T>(&self, call: impl Fn(&Secret) -> Result<T>) -> Result<T> {
        let token = self.access_token()?;
        match call(&token) {
            Err(Error::Unauthorized(_)) => {
                {
                    let mut st = self.state();
                    // Another caller may have refreshed already; only drop the token we used.
                    if st.access.as_ref().is_some_and(|a| a.token == token) {
                        st.access = None;
                    }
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
}

/// Server ids are UUIDs; refuse anything that could change the request path.
fn path_id(id: &str) -> Result<&str> {
    if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        Ok(id)
    } else {
        Err(Error::Api {
            status: 404,
            detail: "Not found.".into(),
        })
    }
}

impl From<RepoOut> for Library {
    fn from(r: RepoOut) -> Self {
        Library {
            id: r.id,
            name: r.name,
            description: r.description,
            access: Some(r.my_permission.label().to_string()),
            created: Some(r.created_at),
        }
    }
}

impl From<UserOut> for AccountInfo {
    fn from(u: UserOut) -> Self {
        AccountInfo {
            id: u.id,
            username: u.username,
            display_name: u.display_name,
            email: u.email,
            two_factor: u.mfa_enabled,
        }
    }
}

impl From<SessionOut> for DeviceSession {
    fn from(s: SessionOut) -> Self {
        DeviceSession {
            id: s.id,
            device_name: s.device_name,
            last_active: s.last_refreshed_at,
            expires: s.expires_at,
        }
    }
}

impl LibrarySource for EchoBookSource {
    fn kind(&self) -> SourceKind {
        SourceKind::EchoBook
    }

    fn server_url(&self) -> String {
        self.http.base().to_string()
    }

    fn check_server(&self) -> Result<ServerStatus> {
        let meta = self.meta().map_err(|e| match e {
            Error::Api { status: 404, .. } | Error::Decode(_) => Error::Api {
                status: 404,
                detail: "There's no EchoBook server at this address.".into(),
            },
            other => other,
        })?;
        let compatibility = meta.compatibility(self.client.platform, &self.client.version);
        let needs_setup = self.setup_status()?.needs_setup;
        Ok(ServerStatus {
            server_version: meta.version,
            compatibility,
            needs_setup,
        })
    }

    fn has_session(&self) -> bool {
        let st = self.state();
        st.access.is_some() || st.refresh.is_some() || (!st.loaded && st.key.is_some())
    }

    fn store_key(&self) -> Option<String> {
        self.state().key.clone()
    }

    fn take_warning(&self) -> Option<String> {
        self.storage_warning
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    fn sign_in(&self, username: &str, password: &Secret, device_name: &str) -> Result<SignInStep> {
        let username = username.trim();
        let result: LoginResult = self.http.post(
            "api/v1/auth/login",
            None,
            &LoginRequest {
                username,
                password,
                device_name,
            },
        )?;
        if result.mfa_required {
            let ticket = result
                .mfa_token
                .ok_or_else(|| Error::Decode("two-factor sign-in without a ticket".into()))?;
            return Ok(SignInStep::SecondFactor(Challenge {
                ticket,
                username: username.to_string(),
                device_name: device_name.to_string(),
            }));
        }
        let tokens = result
            .tokens
            .ok_or_else(|| Error::Decode("sign-in without tokens".into()))?;
        self.start_session(username, tokens);
        Ok(SignInStep::SignedIn)
    }

    fn submit_second_factor(&self, challenge: &Challenge, code: &str) -> Result<()> {
        let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        let tokens: Tokens = self.http.post(
            "api/v1/auth/login/mfa",
            None,
            &MfaRequest {
                mfa_token: &challenge.ticket,
                code: &code,
                device_name: &challenge.device_name,
            },
        )?;
        self.start_session(&challenge.username, tokens);
        Ok(())
    }

    fn sign_out(&self) -> Result<()> {
        let refresh = {
            let mut st = self.state();
            let loaded = self.load_locked(&mut st);
            let refresh = st.refresh.take();
            self.forget_locked(&mut st);
            loaded?;
            refresh
        };
        match refresh {
            Some(token) => self.http.post(
                "api/v1/auth/logout",
                None,
                &RefreshRequest {
                    refresh_token: &token,
                },
            ),
            None => Ok(()),
        }
    }

    fn account(&self) -> Result<AccountInfo> {
        self.me().map(Into::into)
    }

    fn libraries(&self) -> Result<Vec<Library>> {
        Ok(self.repos()?.into_iter().map(Into::into).collect())
    }

    fn library(&self, id: &str) -> Result<Library> {
        self.repo(id).map(Into::into)
    }

    fn sessions(&self) -> Result<Vec<DeviceSession>> {
        Ok(self.session_list()?.into_iter().map(Into::into).collect())
    }

    fn revoke_session(&self, id: &str) -> Result<()> {
        let id = path_id(id)?;
        self.authed(|t| {
            self.http
                .delete(&format!("api/v1/me/sessions/{id}"), Some(t))
        })
    }

    fn items(
        &self,
        library_id: &str,
        browse: &Browse,
        page: usize,
        per_page: usize,
    ) -> Result<Page<ItemSummary>> {
        self.book_list(library_id, browse, page, per_page)
    }

    fn authors(&self, library_id: &str) -> Result<Vec<Group>> {
        self.author_list(library_id)
    }

    fn series(&self, library_id: &str) -> Result<Vec<Group>> {
        self.series_list(library_id)
    }

    fn continue_items(&self, limit: usize) -> Result<Vec<ContinueItem>> {
        self.continue_list(limit)
    }

    fn hide_from_continue(&self, item_id: &str) -> Result<()> {
        self.hide_continue(item_id)
    }

    fn recent_items(&self, library_id: &str, limit: usize) -> Result<Vec<ItemSummary>> {
        self.recent_books(library_id, limit)
    }

    fn search(&self, library_id: &str, query: &str) -> Result<SearchResults> {
        self.find(library_id, query)
    }

    fn item(&self, id: &str) -> Result<ItemDetail> {
        self.book(id)
    }

    fn cover(&self, item_id: &str) -> Result<Vec<u8>> {
        self.cover_bytes(item_id)
    }

    fn fetch_range(
        &self,
        file: &MediaFile,
        from: u64,
        to: u64,
    ) -> Result<reqwest::blocking::Response> {
        self.ranged_get(file, from, to)
    }

    fn start_playback(&self, item_id: &str, _device_name: &str) -> Result<PlaySession> {
        self.listen(item_id)
    }

    fn sync_playback(&self, session_id: &str, sync: &ListenSync) -> Result<()> {
        self.listened(session_id, sync)
    }

    fn close_playback(&self, session_id: &str, sync: Option<&ListenSync>) -> Result<()> {
        match sync {
            Some(sync) => self.listened(session_id, sync),
            None => Ok(()),
        }
    }

    fn progress(&self, item_id: &str) -> Result<Option<MediaProgress>> {
        self.book_progress(item_id)
    }

    fn update_progress(&self, item_id: &str, update: &ProgressUpdate) -> Result<()> {
        self.save_progress(item_id, update)
    }

    fn bookmarks(&self, item_id: &str) -> Result<Vec<Bookmark>> {
        self.audio_bookmarks(item_id)
    }

    fn annotations(&self, item_id: &str) -> Result<Vec<Annotation>> {
        self.all_annotations(item_id)
    }

    fn changes_since(&self, cursor: Option<&str>) -> Result<Changes> {
        self.changes(cursor)
    }

    fn add_bookmark(&self, item_id: &str, time_secs: f64, title: &str) -> Result<Bookmark> {
        self.bookmark(item_id, time_secs, title)
    }

    fn remove_bookmark(&self, item_id: &str, time_secs: f64) -> Result<()> {
        self.unbookmark(item_id, time_secs)
    }
}
