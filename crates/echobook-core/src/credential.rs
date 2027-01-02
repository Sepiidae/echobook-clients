//! A sign-in that is kept whole in the secure store and sent again on every request: a
//! password for HTTP Basic auth, an API key, or a server's long-lived access token. For the
//! servers without refresh tokens (OPDS catalogs, Kavita, Komga, Calibre, Jellyfin).
//!
//! The stored value is a small JSON document (username, secret, kind) inside a [`Secret`], so it
//! only ever exists in the OS keychain ([`crate::store`]) and in memory. It is never written to
//! a plain file, logged or printed: [`Credential`]'s `Debug` redacts the secret.

use std::sync::{Arc, Mutex, MutexGuard};

use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::secret::Secret;
use crate::store::SecretStore;

/// How the secret is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CredentialKind {
    /// HTTP Basic auth with the username and this password.
    #[default]
    Password,
    /// An API key made in the server's settings.
    ApiKey,
    /// An access token the server handed out at sign-in (Jellyfin), revoked at sign-out.
    Token,
    /// No sign-in at all: a public catalog.
    Anonymous,
}

/// What is kept in the secure store for one account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credential {
    pub username: String,
    pub secret: Secret,
    #[serde(default)]
    pub kind: CredentialKind,
    /// Anything else the server needs with the secret (Jellyfin's user id, say).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<String>,
}

impl Credential {
    pub fn new(username: &str, secret: Secret, kind: CredentialKind) -> Self {
        Self {
            username: username.to_string(),
            secret,
            kind,
            extra: None,
        }
    }

    pub fn anonymous() -> Self {
        Self::new("", Secret::default(), CredentialKind::Anonymous)
    }
}

/// The secure-store entry for an account: `<prefix> <server> <username>`. The server URL never
/// contains a space, so the key is unambiguous; the username keeps its case, since HTTP Basic
/// auth may care.
pub fn account_key(prefix: &str, server: &Url, username: &str) -> String {
    let user = username.trim();
    if user.is_empty() {
        format!("{prefix} {server} (anonymous)")
    } else {
        format!("{prefix} {server} {user}")
    }
}

#[derive(Debug, Default)]
struct State {
    key: Option<String>,
    credential: Option<Credential>,
    loaded: bool,
}

/// One account's saved sign-in, read from the secure store when first needed.
#[derive(Debug)]
pub struct SavedCredential {
    store: Arc<dyn SecretStore>,
    state: Mutex<State>,
    warning: Mutex<Option<String>>,
}

impl SavedCredential {
    /// Not signed in yet.
    pub fn new(store: Arc<dyn SecretStore>) -> Self {
        Self {
            store,
            state: Mutex::new(State::default()),
            warning: Mutex::new(None),
        }
    }

    /// A saved account: the credential is read from `store` under `key` when first needed.
    pub fn restore(store: Arc<dyn SecretStore>, key: &str) -> Self {
        let saved = Self::new(store);
        saved.lock().key = Some(key.to_string());
        saved
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn key(&self) -> Option<String> {
        self.lock().key.clone()
    }

    /// Signed in, or a saved sign-in that hasn't been read yet.
    pub fn has_session(&self) -> bool {
        let st = self.lock();
        st.credential.is_some() || (!st.loaded && st.key.is_some())
    }

    /// The credential, or [`Error::SignInRequired`] when there is none.
    pub fn get(&self) -> Result<Credential> {
        let mut st = self.lock();
        if !st.loaded {
            if let Some(key) = &st.key {
                st.credential = match self.store.get(key)? {
                    Some(raw) => serde_json::from_str(raw.expose()).ok(),
                    None => None,
                };
            }
            st.loaded = true;
        }
        st.credential.clone().ok_or(Error::SignInRequired)
    }

    /// Use `credential` from now on and save it under `key`. A store that fails leaves the
    /// account signed in for this run, with a warning ([`SavedCredential::take_warning`]).
    pub fn accept(&self, key: String, credential: Credential) {
        let json = serde_json::to_string(&credential).unwrap_or_default();
        if let Err(e) = self.store.set(&key, &Secret::new(json)) {
            *self.warning.lock().unwrap_or_else(|p| p.into_inner()) = Some(format!(
                "You're signed in, but the sign-in couldn't be saved, so you'll need to sign in \
                 again next time. {e}"
            ));
        }
        let mut st = self.lock();
        st.key = Some(key);
        st.credential = Some(credential);
        st.loaded = true;
    }

    /// Forget the sign-in here and in the secure store. Returns what was forgotten.
    pub fn forget(&self) -> Option<Credential> {
        let current = self.get().ok();
        let mut st = self.lock();
        st.credential = None;
        st.loaded = true;
        if let Some(key) = &st.key {
            let _ = self.store.delete(key);
        }
        current
    }

    pub fn take_warning(&self) -> Option<String> {
        self.warning
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryStore;

    #[test]
    fn saved_restored_and_forgotten() {
        let store = Arc::new(MemoryStore::default());
        let url = Url::parse("https://books.example.com/opds/").unwrap();
        let key = account_key("opds", &url, "Ann");
        assert_eq!(key, "opds https://books.example.com/opds/ Ann");

        let saved = SavedCredential::new(store.clone());
        assert!(!saved.has_session());
        assert_eq!(saved.get(), Err(Error::SignInRequired));
        saved.accept(
            key.clone(),
            Credential::new("Ann", Secret::new("pw"), CredentialKind::Password),
        );

        let again = SavedCredential::restore(store.clone(), &key);
        assert!(again.has_session());
        let c = again.get().unwrap();
        assert_eq!((c.username.as_str(), c.secret.expose()), ("Ann", "pw"));
        assert!(!format!("{c:?}").contains("pw"));

        again.forget();
        assert!(!again.has_session());
        assert!(store.get(&key).unwrap().is_none());
    }

    #[test]
    fn anonymous_keys() {
        let url = Url::parse("https://x.test/").unwrap();
        assert_eq!(
            account_key("opds", &url, " "),
            "opds https://x.test/ (anonymous)"
        );
    }
}
