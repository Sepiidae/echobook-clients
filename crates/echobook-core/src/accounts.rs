//! The servers and accounts this device knows, saved in `accounts.json` in the app's data folder.
//! Nothing secret is in this file: refresh tokens are in the secure store ([`crate::store`]),
//! under each account's `store_key`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::abs::AudiobookshelfSource;
use crate::calibre::CalibreSource;
use crate::echobook::{ClientInfo, EchoBookSource};
use crate::error::{Error, Result};
use crate::jellyfin::JellyfinSource;
use crate::kavita::KavitaSource;
use crate::komga::KomgaSource;
use crate::opds::OpdsSource;
use crate::source::{LibrarySource, SourceKind};
use crate::store::SecretStore;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAccount {
    pub kind: SourceKind,
    pub server: String,
    pub username: String,
    /// Shown in the account switcher.
    #[serde(default)]
    pub display_name: String,
    /// The secure-store entry holding this account's refresh token.
    pub store_key: String,
}

impl SavedAccount {
    pub fn label(&self) -> String {
        let name = if self.display_name.trim().is_empty() {
            &self.username
        } else {
            &self.display_name
        };
        format!("{name} · {} ({})", self.server, self.kind.label())
    }

    /// Open this account's server. Nothing is sent over the network yet.
    pub fn open(
        &self,
        client: ClientInfo,
        store: Arc<dyn SecretStore>,
    ) -> Result<Arc<dyn LibrarySource>> {
        match self.kind {
            SourceKind::EchoBook => Ok(Arc::new(EchoBookSource::restore(
                &self.server,
                client,
                store,
                &self.store_key,
            )?)),
            SourceKind::Audiobookshelf => Ok(Arc::new(AudiobookshelfSource::restore(
                &self.server,
                client,
                store,
                &self.store_key,
            )?)),
            SourceKind::Opds => Ok(Arc::new(OpdsSource::restore(
                &self.server,
                client,
                store,
                &self.store_key,
            )?)),
            SourceKind::Kavita => Ok(Arc::new(KavitaSource::restore(
                &self.server,
                client,
                store,
                &self.store_key,
            )?)),
            SourceKind::Komga => Ok(Arc::new(KomgaSource::restore(
                &self.server,
                client,
                store,
                &self.store_key,
            )?)),
            SourceKind::Calibre => Ok(Arc::new(CalibreSource::restore(
                &self.server,
                client,
                store,
                &self.store_key,
            )?)),
            SourceKind::Jellyfin => Ok(Arc::new(JellyfinSource::restore(
                &self.server,
                client,
                store,
                &self.store_key,
            )?)),
        }
    }
}

/// A new, signed-out source of `kind` for the server at `url`. Nothing is sent over the network.
pub fn new_source(
    kind: SourceKind,
    url: &str,
    client: ClientInfo,
    store: Arc<dyn SecretStore>,
) -> Result<Arc<dyn LibrarySource>> {
    Ok(match kind {
        SourceKind::EchoBook => Arc::new(EchoBookSource::new(url, client, store)?),
        SourceKind::Audiobookshelf => Arc::new(AudiobookshelfSource::new(url, client, store)?),
        SourceKind::Opds => Arc::new(OpdsSource::new(url, client, store)?),
        SourceKind::Kavita => Arc::new(KavitaSource::new(url, client, store)?),
        SourceKind::Komga => Arc::new(KomgaSource::new(url, client, store)?),
        SourceKind::Calibre => Arc::new(CalibreSource::new(url, client, store)?),
        SourceKind::Jellyfin => Arc::new(JellyfinSource::new(url, client, store)?),
    })
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AccountsData {
    #[serde(default)]
    accounts: Vec<SavedAccount>,
    #[serde(default)]
    active: Option<usize>,
}

#[derive(Debug)]
pub struct Accounts {
    path: Option<PathBuf>,
    data: AccountsData,
}

impl Accounts {
    /// Read `accounts.json` from `dir`. A missing or unreadable file means no accounts.
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("accounts.json");
        let data = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path: Some(path),
            data,
        }
    }

    /// Accounts that aren't saved anywhere (tests, previews).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            data: AccountsData::default(),
        }
    }

    pub fn list(&self) -> &[SavedAccount] {
        &self.data.accounts
    }

    pub fn active(&self) -> Option<&SavedAccount> {
        self.data.active.and_then(|i| self.data.accounts.get(i))
    }

    pub fn active_index(&self) -> Option<usize> {
        self.data.active.filter(|&i| i < self.data.accounts.len())
    }

    /// Add an account, or update the one with the same store key, and make it active.
    pub fn upsert(&mut self, account: SavedAccount) -> Result<usize> {
        let index = match self
            .data
            .accounts
            .iter()
            .position(|a| a.store_key == account.store_key)
        {
            Some(i) => {
                self.data.accounts[i] = account;
                i
            }
            None => {
                self.data.accounts.push(account);
                self.data.accounts.len() - 1
            }
        };
        self.data.active = Some(index);
        self.save()?;
        Ok(index)
    }

    pub fn set_active(&mut self, index: usize) -> Result<()> {
        if index < self.data.accounts.len() {
            self.data.active = Some(index);
            self.save()?;
        }
        Ok(())
    }

    pub fn remove(&mut self, index: usize) -> Result<()> {
        if index >= self.data.accounts.len() {
            return Ok(());
        }
        self.data.accounts.remove(index);
        self.data.active = match self.data.active {
            _ if self.data.accounts.is_empty() => None,
            Some(a) if a > index => Some(a - 1),
            Some(a) if a == index => Some(0),
            other => other,
        };
        self.save()
    }

    fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| Error::Storage(e.to_string()))?;
        }
        let json =
            serde_json::to_vec_pretty(&self.data).map_err(|e| Error::Storage(e.to_string()))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| Error::Storage(e.to_string()))?;
        std::fs::rename(&tmp, path).map_err(|e| Error::Storage(e.to_string()))
    }
}

/// The app's data folder on desktop: `~/Library/Application Support/EchoBook` on macOS,
/// `%APPDATA%\EchoBook` on Windows and `$XDG_DATA_HOME/echobook` (or `~/.local/share/echobook`)
/// elsewhere. Android passes its own (the activity's internal data path).
pub fn default_data_dir() -> Option<PathBuf> {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library/Application Support/EchoBook"))
    } else if cfg!(windows) {
        env("APPDATA").map(|a| a.join("EchoBook"))
    } else {
        env("XDG_DATA_HOME")
            .or_else(|| env("HOME").map(|h| h.join(".local/share")))
            .map(|d| d.join("echobook"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(user: &str) -> SavedAccount {
        SavedAccount {
            kind: SourceKind::EchoBook,
            server: "https://x.test/".into(),
            username: user.into(),
            display_name: String::new(),
            store_key: format!("k-{user}"),
        }
    }

    #[test]
    fn saved_and_reloaded() {
        let dir = tempfile::tempdir().unwrap();
        let mut accounts = Accounts::load(dir.path());
        assert!(accounts.active().is_none());
        accounts.upsert(account("ann")).unwrap();
        accounts.upsert(account("bob")).unwrap();
        accounts.upsert(account("ann")).unwrap();
        let again = Accounts::load(dir.path());
        assert_eq!(again.list().len(), 2);
        assert_eq!(again.active().unwrap().username, "ann");
        let raw = std::fs::read_to_string(dir.path().join("accounts.json")).unwrap();
        assert!(raw.contains("\"echobook\""));
    }

    #[test]
    fn removing_keeps_a_sensible_active_account() {
        let mut accounts = Accounts::in_memory();
        accounts.upsert(account("ann")).unwrap();
        accounts.upsert(account("bob")).unwrap();
        accounts.remove(1).unwrap();
        assert_eq!(accounts.active().unwrap().username, "ann");
        accounts.remove(0).unwrap();
        assert!(accounts.active().is_none());
    }
}
