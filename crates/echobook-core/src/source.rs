//! [`LibrarySource`]: one account on one library server, whatever kind of server it is.
//!
//! EchoBook is the only kind so far. OPDS catalogs and the native APIs of other open-source
//! library servers (Audiobookshelf, Kavita, Komga, Calibre, Jellyfin) come later (#9) as more
//! implementations of the same trait, so the screens, offline cache and progress queue work the
//! same for all of them. Everything here is read-only for library content.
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
}

impl SourceKind {
    pub fn label(self) -> &'static str {
        match self {
            SourceKind::EchoBook => "EchoBook",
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

/// A device signed in to the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSession {
    pub id: String,
    pub device_name: String,
    pub last_active: String,
    pub expires: String,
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

    fn submit_second_factor(&self, challenge: &Challenge, code: &str) -> Result<()>;

    /// Sign this device out and forget the saved sign-in. The local sign-in is forgotten even
    /// when the server can't be reached; the error says so.
    fn sign_out(&self) -> Result<()>;

    fn account(&self) -> Result<AccountInfo>;

    fn libraries(&self) -> Result<Vec<Library>>;

    fn library(&self, id: &str) -> Result<Library>;

    fn sessions(&self) -> Result<Vec<DeviceSession>> {
        Err(Error::Unsupported("listing signed-in devices"))
    }

    fn revoke_session(&self, _id: &str) -> Result<()> {
        Err(Error::Unsupported("signing other devices out"))
    }
}
