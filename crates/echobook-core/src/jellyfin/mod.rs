//! Jellyfin as a [`LibrarySource`]. (Stub: being written.)

use std::sync::Arc;

use crate::abs::client_user_agent;
use crate::api::http::{Http, normalize_with_suffixes};
use crate::credential::SavedCredential;
use crate::echobook::ClientInfo;
use crate::error::{Error, Result};
use crate::meta::Compatibility;
use crate::secret::Secret;
use crate::source::{
    AccountInfo, Challenge, Library, LibrarySource, ServerStatus, SignInStep, SourceKind,
};
use crate::store::SecretStore;

#[derive(Debug)]
pub struct JellyfinSource {
    http: Http,
    auth: SavedCredential,
}

impl JellyfinSource {
    pub fn new(server_url: &str, client: ClientInfo, store: Arc<dyn SecretStore>) -> Result<Self> {
        let base = normalize_with_suffixes(server_url, &[])?;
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
}

impl LibrarySource for JellyfinSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Jellyfin
    }

    fn server_url(&self) -> String {
        self.http.base().to_string()
    }

    fn check_server(&self) -> Result<ServerStatus> {
        Ok(ServerStatus {
            server_version: String::new(),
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

    fn sign_in(&self, _username: &str, _password: &Secret, _device: &str) -> Result<SignInStep> {
        Err(Error::Unsupported("signing in yet"))
    }

    fn submit_second_factor(&self, _challenge: &Challenge, _code: &str) -> Result<()> {
        Err(Error::Unsupported("two-factor codes"))
    }

    fn sign_out(&self) -> Result<()> {
        self.auth.forget();
        Ok(())
    }

    fn account(&self) -> Result<AccountInfo> {
        Err(Error::Unsupported("accounts yet"))
    }

    fn libraries(&self) -> Result<Vec<Library>> {
        Err(Error::Unsupported("libraries yet"))
    }

    fn library(&self, _id: &str) -> Result<Library> {
        Err(Error::Unsupported("libraries yet"))
    }

    fn supports_device_list(&self) -> bool {
        false
    }
}
