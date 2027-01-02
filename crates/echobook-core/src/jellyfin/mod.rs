//! Jellyfin as a [`LibrarySource`]: sign-in, "books" libraries, ebooks and audiobooks, covers,
//! downloads and listening progress.
//!
//! Targets **Jellyfin 10.8.0 or newer** and was written against the `jellyfin/jellyfin` master
//! branch (`Jellyfin.Api/Controllers/{UserViews,UserLibrary,Items,Playstate}Controller.cs`,
//! `Emby.Server.Implementations/Session/SessionManager.cs`). Only routes that exist in 10.8 *and*
//! in current Jellyfin are used: `Users/{userId}/Views`, `Users/{userId}/Items/{itemId}` and
//! `Users/{userId}/PlayedItems/{itemId}` were moved in 10.9 (to `UserViews`, `Items/{itemId}`
//! and `UserPlayedItems/{itemId}`), but the old routes are kept "for backwards compatibility".
//! If a future Jellyfin drops them, switch to the new ones and raise [`MIN_VERSION`] to 10.9.0.
//!
//! ## Signing in
//!
//! Every request carries `Authorization: MediaBrowser Client="EchoBook", Device="…",
//! DeviceId="…", Version="…"` plus `, Token="…"` once signed in. The device id is derived from
//! the server address and user name, so it is stable across restarts (Jellyfin replaces the
//! earlier session for the same device instead of piling them up).
//!
//! - **Password**: `POST Users/AuthenticateByName` `{Username, Pw}` answers an access token and the
//!   user. The token (never the password) goes in the secure store as a
//!   [`CredentialKind::Token`] with the user id in [`Credential::extra`].
//! - **API keys are not supported.** Jellyfin's API keys (Dashboard → API Keys) are server-wide
//!   admin keys with no user behind them: `Users/Me` fails for them, and the per-user routes
//!   (views, progress, played state) would need us to pick a user, which a read-only client has
//!   no business doing. So [`LibrarySource::supports_api_key`] is `false`.
//! - **Sign-out**: `POST Sessions/Logout` revokes the token; the local copy is forgotten first,
//!   whatever the server says.
//!
//! ## Books
//!
//! Only libraries whose `CollectionType` is `books` are listed (Jellyfin keeps ebooks and
//! audiobooks there). `Book` items are ebooks (format from the file extension), `AudioBook`
//! items are audiobooks. An `AudioBook` is one audio file; its embedded chapters become the
//! book's chapters and the file (`Audio/{id}/stream?static=true`, the original bytes) its only
//! track. A `MusicAlbum` or `Folder` opened with [`LibrarySource::item`] is treated as a
//! multi-file audiobook: its `Audio`/`AudioBook` children, in disc and track order, are the
//! tracks, one chapter each. (Jellyfin itself lists each file of a multi-file audiobook in a
//! books library as its own `AudioBook`, so that is what browsing shows.) Ebooks are fetched
//! with `Items/{id}/Download`, which needs the user's "Allow media downloading" permission.
//!
//! ## Progress
//!
//! Read from the item's `UserData` (`PlaybackPositionTicks`, `Played`, `PlayedPercentage`,
//! `LastPlayedDate`; a tick is 100 ns). Jellyfin has no play sessions of the ABS kind, so
//! [`LibrarySource::start_playback`] is [`PlaySession::from_detail`] and the session id is the
//! item id. Positions are reported with `POST Sessions/Playing/Progress` `{ItemId,
//! PositionTicks}` and, when listening ends, `POST Sessions/Playing/Stopped`. Jellyfin applies
//! its own resume rules to those (below the library's minimum resume percentage it saves 0,
//! past the maximum it marks the book played). Finishing a book is `POST
//! Users/{userId}/PlayedItems/{id}`; un-finishing it is the `DELETE`.
//!
//! Jellyfin doesn't store reading positions in ebooks, so an update that only carries an ebook
//! location or percentage is refused with [`Error::Unsupported`] rather than silently dropped;
//! finishing an ebook still marks it played.
//!
//! ## Not verified against a live server
//!
//! The exact `PersonKind` Jellyfin gives book authors and narrators (we accept `Author`/`Writer`
//! and `Narrator`/`Reader`, then fall back to album artists), whether `Sessions/Playing/*` on a
//! folder item saves the position on the folder, and `Items/{id}/Download` for ebooks on 10.8.

mod models;

use std::sync::{Arc, Mutex};

use reqwest::blocking::{RequestBuilder, Response};
use reqwest::header::{AUTHORIZATION, HeaderValue, RANGE};
use reqwest::{Method, Url};
use serde::de::DeserializeOwned;
use serde_json::json;

use self::models::{AuthenticationResult, BaseItem, ItemsResult, PublicSystemInfo, UserDto};
use crate::abs::client_user_agent;
use crate::api::http::{Http, error_chain, normalize_with_suffixes};
use crate::credential::{self, Credential, CredentialKind, SavedCredential};
use crate::download::CHUNK_TIMEOUT;
use crate::echobook::{ClientInfo, default_device_name};
use crate::error::{Error, Result};
use crate::meta::{Compatibility, version_at_least};
use crate::secret::Secret;
use crate::source::{
    AccountInfo, Browse, Challenge, ChapterInfo, ItemDetail, ItemKind, ItemSummary, Library,
    LibrarySource, ListenSync, MediaFile, MediaProgress, Page, PlaySession, ProgressUpdate,
    SearchResults, ServerStatus, SignInStep, SourceKind,
};
use crate::store::SecretStore;

/// The oldest Jellyfin this client talks to.
pub const MIN_VERSION: &str = "10.8.0";

/// Jellyfin times are in ticks of 100 ns.
const TICKS_PER_SEC: f64 = 10_000_000.0;

/// What a list asks Jellyfin to include.
const LIST_FIELDS: &str = "Path,People,MediaSources";
/// What one book asks Jellyfin to include.
const DETAIL_FIELDS: &str = "Path,People,Overview,Chapters,MediaSources,Studios";
/// The item types shown as books.
const BOOK_TYPES: &str = "Book,AudioBook";

/// The server's base URL from what the user typed.
pub fn normalize_url(input: &str) -> Result<Url> {
    normalize_with_suffixes(input, &[])
}

/// The secure-store entry for a Jellyfin account.
pub fn account_key(server: &Url, username: &str) -> String {
    credential::account_key("jellyfin", server, username)
}

#[derive(Debug)]
pub struct JellyfinSource {
    http: Http,
    client: ClientInfo,
    auth: SavedCredential,
    /// Shown in Jellyfin's list of devices; the one given at sign-in, else this computer's name.
    device_name: Mutex<String>,
}

impl JellyfinSource {
    pub fn new(server_url: &str, client: ClientInfo, store: Arc<dyn SecretStore>) -> Result<Self> {
        let base = normalize_url(server_url)?;
        Ok(Self {
            http: Http::new(base, &client_user_agent(&client))?,
            client,
            auth: SavedCredential::new(store),
            device_name: Mutex::new(default_device_name()),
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

    /// A stable id for this app on this server for this user.
    fn device_id(&self, username: &str) -> String {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self
            .http
            .base()
            .as_str()
            .bytes()
            .chain([0])
            .chain(username.trim().to_lowercase().bytes())
        {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        format!("echobook-{h:016x}")
    }

    /// The `Authorization` header Jellyfin wants on every request. Marked sensitive, so it never
    /// shows in reqwest's `Debug` output.
    fn auth_header(&self, username: &str, token: Option<&Secret>) -> Result<HeaderValue> {
        let device = self
            .device_name
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let mut value = format!(
            "MediaBrowser Client=\"EchoBook\", Device=\"{}\", DeviceId=\"{}\", Version=\"{}\"",
            header_text(&device),
            self.device_id(username),
            header_text(&self.client.version),
        );
        if let Some(t) = token {
            value.push_str(&format!(", Token=\"{}\"", header_text(t.expose())));
        }
        let mut header = HeaderValue::from_str(&value)
            .map_err(|_| Error::Decode("an unusable sign-in header".into()))?;
        header.set_sensitive(true);
        Ok(header)
    }

    /// The saved sign-in and the user id that goes with it.
    fn session(&self) -> Result<(Credential, String)> {
        let cred = self.auth.get()?;
        let user = cred
            .extra
            .clone()
            .filter(|u| seg(u).is_ok())
            .ok_or(Error::SignInRequired)?;
        Ok((cred, user))
    }

    /// A signed-in request to `path`.
    fn authed(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        let (cred, _) = self.session()?;
        Ok(self.http.request(method, path)?.header(
            AUTHORIZATION,
            self.auth_header(&cred.username, Some(&cred.secret))?,
        ))
    }

    fn user_id(&self) -> Result<String> {
        Ok(self.session()?.1)
    }

    fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T> {
        let req = self.authed(Method::GET, path)?.query(query);
        self.http.json(req).map_err(explain)
    }

    fn send(&self, req: RequestBuilder) -> Result<Response> {
        self.http.send(req).map_err(explain)
    }

    /// A write whose answer (usually `204 No Content`) is ignored.
    fn write(&self, method: Method, path: &str, body: Option<serde_json::Value>) -> Result<()> {
        let mut req = self.authed(method, path)?;
        if let Some(b) = body {
            req = req.json(&b);
        }
        self.http.text(req).map(|_| ()).map_err(explain)
    }

    fn raw_item(&self, id: &str) -> Result<BaseItem> {
        let id = seg(id)?;
        let user = self.user_id()?;
        self.get(
            &format!("Users/{user}/Items/{id}"),
            &[("Fields", DETAIL_FIELDS.into())],
        )
    }

    fn items_query(&self, extra: &[(&str, String)]) -> Result<ItemsResult> {
        let user = self.user_id()?;
        let mut query = vec![
            ("userId", user),
            ("Recursive", "true".into()),
            ("IncludeItemTypes", BOOK_TYPES.into()),
            ("SortBy", "SortName".into()),
            ("SortOrder", "Ascending".into()),
            ("Fields", LIST_FIELDS.into()),
            ("EnableUserData", "false".into()),
        ];
        query.extend(extra.iter().cloned());
        self.get("Items", &query)
    }

    fn views(&self) -> Result<Vec<BaseItem>> {
        let user = self.user_id()?;
        let data: ItemsResult = self.get(&format!("Users/{user}/Views"), &[])?;
        Ok(data
            .items
            .into_iter()
            .filter(|v| v.collection_type.as_deref() == Some("books") && seg(&v.id).is_ok())
            .collect())
    }

    fn audio_file(&self, item: &BaseItem, start_secs: f64) -> Option<MediaFile> {
        let id = seg(&item.id).ok()?;
        Some(MediaFile {
            id: item.id.clone(),
            name: file_name(item, "mp3"),
            url: format!("Audio/{id}/stream?static=true"),
            mime: None,
            size: item.media_sources.first().and_then(|m| m.size),
            duration_secs: secs(item.run_time_ticks.unwrap_or(0)),
            start_secs,
        })
    }

    /// Report a listening position (`stopped`: listening has ended).
    fn report_position(&self, item_id: &str, secs: f64, stopped: bool) -> Result<()> {
        let id = seg(item_id)?;
        let ticks = (secs.max(0.0) * TICKS_PER_SEC).round() as i64;
        let path = if stopped {
            "Sessions/Playing/Stopped"
        } else {
            "Sessions/Playing/Progress"
        };
        let mut body = json!({"ItemId": id, "PositionTicks": ticks});
        if !stopped {
            body["IsPaused"] = json!(false);
            body["CanSeek"] = json!(true);
            body["PlayMethod"] = json!("DirectPlay");
        }
        self.write(Method::POST, path, Some(body))
    }

    fn set_played(&self, item_id: &str, played: bool) -> Result<()> {
        let id = seg(item_id)?;
        let user = self.user_id()?;
        let method = if played { Method::POST } else { Method::DELETE };
        self.write(method, &format!("Users/{user}/PlayedItems/{id}"), None)
    }
}

/// Keep a header parameter inside its quotes: anything that isn't plain printable ASCII, and the
/// quote, comma and percent sign, is percent-encoded (Jellyfin URL-decodes the values).
fn header_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if (0x20..0x7f).contains(&b) && !matches!(b, b'"' | b',' | b'%' | b'=') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Jellyfin ids are GUIDs (32 hex digits, sometimes with dashes). Anything else is refused before
/// it reaches a URL.
fn seg(id: &str) -> Result<&str> {
    if !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        Ok(id)
    } else {
        Err(Error::Api {
            status: 404,
            detail: "Not found.".into(),
        })
    }
}

/// Jellyfin's errors, in words. A refused token means the session has ended.
fn explain(e: Error) -> Error {
    match e {
        Error::Unauthorized(_) => Error::SignInRequired,
        Error::Api { status: 404, .. } => Error::Api {
            status: 404,
            detail: "Jellyfin couldn't find that. It may have been removed.".into(),
        },
        Error::Api { status: 403, .. } => Error::Api {
            status: 403,
            detail: "Your Jellyfin account isn't allowed to do that. Downloads need the \
                     \"Allow media downloading\" permission."
                .into(),
        },
        other => other,
    }
}

fn secs(ticks: i64) -> f64 {
    ticks.max(0) as f64 / TICKS_PER_SEC
}

fn non_empty(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The lower-case extension of the item's file, from its path or container.
fn extension(item: &BaseItem) -> Option<String> {
    let path = item
        .path
        .as_deref()
        .or_else(|| item.media_sources.first().and_then(|m| m.path.as_deref()));
    let from_path = path
        .and_then(|p| p.rsplit(['/', '\\']).next())
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, ext)| ext.to_ascii_lowercase());
    let from_container = || {
        item.container
            .as_deref()
            .or_else(|| {
                item.media_sources
                    .first()
                    .and_then(|m| m.container.as_deref())
            })
            .and_then(|c| c.split(',').next())
            .map(|c| c.trim().to_ascii_lowercase())
    };
    from_path
        .or_else(from_container)
        .filter(|e| !e.is_empty() && e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// A file name for the cached copy: the file's own name, else the title with its extension.
fn file_name(item: &BaseItem, default_ext: &str) -> String {
    let own = item
        .path
        .as_deref()
        .and_then(|p| p.rsplit(['/', '\\']).next())
        .filter(|n| n.contains('.'));
    match own {
        Some(n) => n.to_string(),
        None => format!(
            "{}.{}",
            non_empty(&item.name).unwrap_or_else(|| "book".into()),
            extension(item).unwrap_or_else(|| default_ext.into())
        ),
    }
}

fn is_audio_type(kind: &str) -> bool {
    matches!(kind, "AudioBook" | "Audio" | "MusicAlbum" | "Folder")
}

fn people(item: &BaseItem, kinds: &[&str]) -> Vec<String> {
    item.people
        .iter()
        .filter(|p| p.kind.as_deref().is_some_and(|k| kinds.contains(&k)))
        .map(|p| p.name.trim().to_string())
        .filter(|n| !n.is_empty())
        .collect()
}

fn summary(item: &BaseItem, library_id: &str) -> ItemSummary {
    let kind_name = item.kind.as_deref().unwrap_or("Book");
    let audio = is_audio_type(kind_name);
    let mut authors = people(item, &["Author", "Writer"]);
    if authors.is_empty() {
        authors = non_empty(&item.album_artist)
            .map(|a| vec![a])
            .unwrap_or_else(|| item.artists.clone());
    }
    let narrators = people(item, &["Narrator", "Reader"]);
    let series = non_empty(&item.series_name).map(|s| match item.index_number {
        Some(n) => format!("{s} #{n}"),
        None => s,
    });
    ItemSummary {
        id: item.id.clone(),
        library_id: library_id.to_string(),
        title: non_empty(&item.name).unwrap_or_else(|| "Untitled".into()),
        subtitle: None,
        authors: authors.join(", "),
        narrators: narrators.join(", "),
        series,
        kind: if audio {
            ItemKind::Audiobook
        } else {
            ItemKind::Ebook
        },
        duration_secs: if audio {
            item.run_time_ticks.map(secs)
        } else {
            None
        },
        ebook_format: if audio { None } else { extension(item) },
        has_cover: item.image_tags.contains_key("Primary")
            || item.album_primary_image_tag.is_some(),
    }
}

fn progress_from(item: &BaseItem, kind: ItemKind, duration_secs: f64) -> Option<MediaProgress> {
    let d = item.user_data.as_ref()?;
    let last_update_ms = d.last_played_date.as_deref().and_then(parse_iso_ms);
    if d.playback_position_ticks <= 0 && !d.played && last_update_ms.is_none() {
        return None;
    }
    let current_secs = secs(d.playback_position_ticks);
    let progress = if d.played {
        1.0
    } else if let Some(pct) = d.played_percentage {
        (pct / 100.0).clamp(0.0, 1.0)
    } else if duration_secs > 0.0 {
        (current_secs / duration_secs).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ebook = kind.has_ebook();
    Some(MediaProgress {
        item_id: item.id.clone(),
        current_secs: if ebook { 0.0 } else { current_secs },
        duration_secs,
        progress: if ebook { 0.0 } else { progress },
        finished: d.played,
        ebook_location: None,
        ebook_progress: (ebook && d.played).then_some(1.0),
        last_update_ms: last_update_ms.unwrap_or(0),
    })
}

/// An ISO 8601 UTC time (`2024-05-01T12:34:56.1234567Z`) in milliseconds since the epoch.
fn parse_iso_ms(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date, time) = text.split_once('T')?;
    let days = crate::date::parse_ymd(date)?;
    let time = time.trim_end_matches('Z');
    // An offset other than Z (`+00:00`) is dropped; Jellyfin writes UTC.
    let time = time.split(['+']).next()?;
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut parts = hms.splitn(3, ':');
    let h: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let s: i64 = parts.next().unwrap_or("0").parse().ok()?;
    let ms: i64 = format!("{:0<3}", frac.chars().take(3).collect::<String>())
        .parse()
        .unwrap_or(0);
    Some(((i64::from(days) * 86_400 + h * 3600 + m * 60 + s) * 1000) + ms)
}

impl LibrarySource for JellyfinSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Jellyfin
    }

    fn server_url(&self) -> String {
        self.http.base().to_string()
    }

    fn check_server(&self) -> Result<ServerStatus> {
        let not_jellyfin = || Error::Api {
            status: 404,
            detail: "There's no Jellyfin server at this address.".into(),
        };
        let req = self
            .http
            .request(Method::GET, "System/Info/Public")?
            .header(AUTHORIZATION, self.auth_header("", None)?);
        let info: PublicSystemInfo = self.http.json(req).map_err(|e| match e {
            Error::Api { status: 404, .. } | Error::Decode(_) => not_jellyfin(),
            other => other,
        })?;
        let is_jellyfin = info
            .product_name
            .as_deref()
            .is_some_and(|p| p.to_ascii_lowercase().contains("jellyfin"));
        if !is_jellyfin {
            return Err(not_jellyfin());
        }
        let version = info.version.unwrap_or_default();
        let compatibility = if version_at_least(&version, MIN_VERSION) {
            Compatibility::Ok
        } else {
            Compatibility::ServerTooOld {
                server: "Jellyfin",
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
            needs_setup: info.startup_wizard_completed == Some(false),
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

    fn sign_in(&self, username: &str, password: &Secret, device_name: &str) -> Result<SignInStep> {
        let username = username.trim();
        if username.is_empty() {
            return Err(Error::Unauthorized("Enter your Jellyfin user name.".into()));
        }
        if !device_name.trim().is_empty() {
            *self.device_name.lock().unwrap_or_else(|p| p.into_inner()) =
                device_name.trim().to_string();
        }
        let req = self
            .http
            .request(Method::POST, "Users/AuthenticateByName")?
            .header(AUTHORIZATION, self.auth_header(username, None)?)
            .json(&json!({"Username": username, "Pw": password.expose()}));
        let resp: AuthenticationResult = self.http.json(req).map_err(|e| match e {
            Error::Unauthorized(_) => Error::Unauthorized("Wrong user name or password.".into()),
            other => other,
        })?;
        let token = resp
            .access_token
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::Decode("sign-in without an access token".into()))?;
        let user = resp
            .user
            .filter(|u| seg(&u.id).is_ok())
            .ok_or_else(|| Error::Decode("sign-in without a user".into()))?;
        // The device id is derived from the name used at sign-in, so keep that spelling.
        let mut cred = Credential::new(username, token, CredentialKind::Token);
        cred.extra = Some(user.id);
        let name = if user.name.trim().is_empty() {
            username
        } else {
            user.name.trim()
        };
        self.auth.accept(account_key(self.http.base(), name), cred);
        Ok(SignInStep::SignedIn)
    }

    fn submit_second_factor(&self, _challenge: &Challenge, _code: &str) -> Result<()> {
        Err(Error::Unsupported("two-factor codes"))
    }

    fn sign_out(&self) -> Result<()> {
        let Some(cred) = self.auth.forget() else {
            return Ok(());
        };
        let req = self.http.request(Method::POST, "Sessions/Logout")?.header(
            AUTHORIZATION,
            self.auth_header(&cred.username, Some(&cred.secret))?,
        );
        self.http.text(req).map(|_| ())
    }

    fn account(&self) -> Result<AccountInfo> {
        let me: UserDto = self.get("Users/Me", &[])?;
        Ok(AccountInfo {
            id: me.id,
            display_name: me.name.clone(),
            username: me.name,
            email: None,
            two_factor: false,
        })
    }

    fn libraries(&self) -> Result<Vec<Library>> {
        Ok(self
            .views()?
            .into_iter()
            .map(|v| Library {
                name: non_empty(&v.name).unwrap_or_else(|| "Books".into()),
                id: v.id,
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
                explain(Error::Api {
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
        let lib = seg(library_id)?;
        if *browse != Browse::All {
            return Err(Error::Unsupported(
                "browsing Jellyfin by author, series or collection",
            ));
        }
        let per_page = per_page.clamp(1, 200);
        let data = self.items_query(&[
            ("ParentId", lib.to_string()),
            ("StartIndex", (page * per_page).to_string()),
            ("Limit", per_page.to_string()),
        ])?;
        let items: Vec<_> = data
            .items
            .iter()
            .filter(|i| seg(&i.id).is_ok())
            .map(|i| summary(i, lib))
            .collect();
        Ok(Page {
            total: data.total_record_count.unwrap_or(items.len()),
            items,
        })
    }

    fn search(&self, library_id: &str, query: &str) -> Result<SearchResults> {
        let lib = seg(library_id)?;
        let query = query.trim();
        if query.is_empty() {
            return Ok(SearchResults::default());
        }
        let data = self.items_query(&[
            ("ParentId", lib.to_string()),
            ("searchTerm", query.to_string()),
            ("Limit", "25".into()),
        ])?;
        Ok(SearchResults {
            items: data
                .items
                .iter()
                .filter(|i| seg(&i.id).is_ok())
                .map(|i| summary(i, lib))
                .collect(),
            ..SearchResults::default()
        })
    }

    fn item(&self, id: &str) -> Result<ItemDetail> {
        let item = self.raw_item(id)?;
        let id = seg(&item.id)?.to_string();
        let kind_name = item.kind.clone().unwrap_or_default();
        let library_id = item.parent_id.clone().unwrap_or_default();
        let mut summary = summary(&item, &library_id);
        let mut chapters = Vec::new();
        let mut tracks = Vec::new();
        let mut ebook = None;
        match kind_name.as_str() {
            "AudioBook" | "Audio" => {
                let total = secs(item.run_time_ticks.unwrap_or(0));
                let mut list: Vec<_> = item.chapters.iter().collect();
                list.sort_by_key(|c| c.start_position_ticks);
                for (i, c) in list.iter().enumerate() {
                    let start = secs(c.start_position_ticks);
                    let end = list
                        .get(i + 1)
                        .map(|n| secs(n.start_position_ticks))
                        .unwrap_or(total)
                        .max(start);
                    chapters.push(ChapterInfo {
                        title: non_empty(&c.name).unwrap_or_else(|| format!("Chapter {}", i + 1)),
                        start_secs: start,
                        end_secs: end,
                    });
                }
                tracks.extend(self.audio_file(&item, 0.0));
            }
            "MusicAlbum" | "Folder" => {
                let user = self.user_id()?;
                let children: ItemsResult = self.get(
                    "Items",
                    &[
                        ("userId", user),
                        ("ParentId", id.clone()),
                        ("Recursive", "true".into()),
                        ("IncludeItemTypes", "Audio,AudioBook".into()),
                        ("SortBy", "ParentIndexNumber,IndexNumber,SortName".into()),
                        ("Fields", "Path,MediaSources".into()),
                        ("EnableUserData", "false".into()),
                    ],
                )?;
                let mut start = 0.0;
                for (i, child) in children.items.iter().enumerate() {
                    if let Some(t) = self.audio_file(child, start) {
                        chapters.push(ChapterInfo {
                            title: non_empty(&child.name)
                                .unwrap_or_else(|| format!("Track {}", i + 1)),
                            start_secs: start,
                            end_secs: start + t.duration_secs,
                        });
                        start += t.duration_secs;
                        tracks.push(t);
                    }
                }
                if tracks.is_empty() {
                    return Err(Error::Api {
                        status: 404,
                        detail: "This folder has no audio to play.".into(),
                    });
                }
                summary.duration_secs = Some(start);
            }
            "Book" | "" => {
                ebook = Some(MediaFile {
                    id: id.clone(),
                    name: file_name(&item, "epub"),
                    url: format!("Items/{id}/Download"),
                    mime: None,
                    size: item.media_sources.first().and_then(|m| m.size),
                    duration_secs: 0.0,
                    start_secs: 0.0,
                });
            }
            _ => return Err(Error::Unsupported("that kind of Jellyfin item")),
        }
        let duration = summary.duration_secs.unwrap_or(0.0);
        let progress = progress_from(&item, summary.kind, duration);
        Ok(ItemDetail {
            description: non_empty(&item.overview),
            publisher: item.studios.first().map(|s| s.name.clone()),
            published: non_empty(&item.premiere_date)
                .map(|d| d.chars().take(10).collect())
                .or_else(|| item.production_year.map(|y| y.to_string())),
            summary,
            chapters,
            tracks,
            ebook,
            progress,
        })
    }

    fn cover(&self, item_id: &str) -> Result<Vec<u8>> {
        let id = seg(item_id)?;
        let req = self
            .authed(Method::GET, &format!("Items/{id}/Images/Primary"))?
            .query(&[("maxWidth", "400"), ("format", "Jpg")]);
        let resp = self.send(req)?;
        let bytes = resp.bytes().map_err(|e| Error::Network(error_chain(&e)))?;
        Ok(bytes.to_vec())
    }

    fn download(
        &self,
        file: &MediaFile,
        dest: &std::path::Path,
        progress: &dyn Fn(u64, Option<u64>),
    ) -> Result<()> {
        crate::download::ranged_download(dest, file.size, progress, &|from, to| {
            let req = self
                .authed(Method::GET, &file.url)?
                .header(RANGE, format!("bytes={from}-{to}"))
                .timeout(CHUNK_TIMEOUT);
            self.send(req)
        })
    }

    fn start_playback(&self, item_id: &str, _device_name: &str) -> Result<PlaySession> {
        PlaySession::from_detail(&self.item(item_id)?)
    }

    fn sync_playback(&self, session_id: &str, sync: &ListenSync) -> Result<()> {
        self.report_position(session_id, sync.current_secs, false)
    }

    fn close_playback(&self, session_id: &str, sync: Option<&ListenSync>) -> Result<()> {
        match sync {
            Some(s) => self.report_position(session_id, s.current_secs, true),
            None => {
                seg(session_id)?;
                Ok(())
            }
        }
    }

    fn progress(&self, item_id: &str) -> Result<Option<MediaProgress>> {
        let item = self.raw_item(item_id)?;
        let kind_name = item.kind.as_deref().unwrap_or("Book");
        let kind = if is_audio_type(kind_name) {
            ItemKind::Audiobook
        } else {
            ItemKind::Ebook
        };
        let duration = secs(item.run_time_ticks.unwrap_or(0));
        Ok(progress_from(&item, kind, duration))
    }

    fn update_progress(&self, item_id: &str, update: &ProgressUpdate) -> Result<()> {
        seg(item_id)?;
        match (update.finished, update.current_secs) {
            (Some(true), _) => self.set_played(item_id, true),
            (Some(false), current) => {
                self.set_played(item_id, false)?;
                match current {
                    Some(s) => self.report_position(item_id, s, false),
                    None => Ok(()),
                }
            }
            (None, Some(s)) => self.report_position(item_id, s, false),
            (None, None) => Err(Error::Unsupported("saving reading positions in ebooks")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_checked() {
        assert!(seg("0123456789abcdef0123456789ABCDEF").is_ok());
        assert!(seg("0f8fad5b-d9cb-469f-a165-70867728950e").is_ok());
        for bad in ["", "../x", "abc/def", "g123", "a b", "1?x=1"] {
            assert!(seg(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn header_text_stays_in_quotes() {
        assert_eq!(header_text("Ann's \"Mac\", é"), "Ann's %22Mac%22%2C %C3%A9");
    }

    #[test]
    fn iso_times() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(
            parse_iso_ms("2024-05-01T12:34:56.1234567Z"),
            Some(1_714_566_896_123)
        );
        assert_eq!(parse_iso_ms("nope"), None);
    }

    #[test]
    fn extensions() {
        let item = BaseItem {
            path: Some("/books/Ann/Ancillary Justice.EPUB".into()),
            ..BaseItem::default()
        };
        assert_eq!(extension(&item).as_deref(), Some("epub"));
        let item = BaseItem {
            container: Some("mov,mp4,m4a".into()),
            ..BaseItem::default()
        };
        assert_eq!(extension(&item).as_deref(), Some("mov"));
    }

    #[test]
    fn progress_is_not_always_there() {
        assert!(progress_from(&BaseItem::default(), ItemKind::Audiobook, 10.0).is_none());
    }
}
