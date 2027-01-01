//! Where refresh tokens are kept between runs.
//!
//! | Platform | Store |
//! |---|---|
//! | macOS | Keychain (`apple-native-keyring-store`) |
//! | Windows | Credential Manager (`windows-native-keyring-store`) |
//! | Linux, BSD | Secret Service: GNOME Keyring, KWallet (`zbus-secret-service-keyring-store`) |
//! | Android | SharedPreferences encrypted with a key in the Android Keystore (`android-native-keyring-store`) |
//! | anywhere the above fails, and iOS for now | [`EncryptedFileStore`] in the app's data folder |
//!
//! All the native stores come from keyring-rs (MIT OR Apache-2.0). The encrypted file is a
//! fallback, not an equal: its key sits next to it in the same folder, so it protects against a
//! copied token file or a backup, not against someone who can read the app's data folder. On
//! Android that folder is private to the app.
//!
//! Only refresh tokens go here. Access tokens live in memory and die with the process.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use data_encoding::BASE64;
use keyring_core::{CredentialStore, Entry};

use crate::error::{Error, Result};
use crate::secret::Secret;

/// The service name entries are filed under in the OS store.
pub const SERVICE: &str = "com.sepiidae.echobook";

pub trait SecretStore: Send + Sync + fmt::Debug {
    fn get(&self, key: &str) -> Result<Option<Secret>>;
    fn set(&self, key: &str, value: &Secret) -> Result<()>;
    /// Deleting something that isn't there is fine.
    fn delete(&self, key: &str) -> Result<()>;
    /// For the settings screen: "macOS Keychain", "an encrypted file".
    fn describe(&self) -> &'static str;
    /// True for the OS keychain, false for the file fallback.
    fn is_os_store(&self) -> bool;
}

/// The best store this device has: the OS keychain if it works, otherwise an encrypted file in
/// `data_dir`.
pub fn open_secure_store(data_dir: &Path) -> Arc<dyn SecretStore> {
    match KeyringStore::native() {
        Ok(store) => Arc::new(store),
        Err(_) => Arc::new(EncryptedFileStore::new(data_dir)),
    }
}

/// An OS credential store through keyring-rs.
pub struct KeyringStore {
    inner: Arc<CredentialStore>,
    name: &'static str,
}

impl fmt::Debug for KeyringStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyringStore")
            .field("name", &self.name)
            .finish()
    }
}

impl KeyringStore {
    /// This platform's store, checked with one harmless read so a store that exists but can't
    /// be used (no Secret Service running, say) is reported now rather than at sign-in.
    pub fn native() -> Result<Self> {
        let (inner, name) = std::panic::catch_unwind(native_store)
            .map_err(|_| Error::Storage("the secure store crashed while opening".into()))??;
        let store = Self { inner, name };
        store.get("echobook-probe")?;
        Ok(store)
    }

    fn entry(&self, key: &str) -> Result<Entry> {
        Entry::new_in_store(&self.inner, SERVICE, key).map_err(storage_error)
    }
}

#[cfg(target_os = "macos")]
fn native_store() -> Result<(Arc<CredentialStore>, &'static str)> {
    let s = apple_native_keyring_store::keychain::Store::new().map_err(storage_error)?;
    Ok((s, "the macOS Keychain"))
}

#[cfg(target_os = "windows")]
fn native_store() -> Result<(Arc<CredentialStore>, &'static str)> {
    let s = windows_native_keyring_store::Store::new().map_err(storage_error)?;
    Ok((s, "Windows Credential Manager"))
}

#[cfg(target_os = "android")]
fn native_store() -> Result<(Arc<CredentialStore>, &'static str)> {
    let s = android_native_keyring_store::Store::new().map_err(storage_error)?;
    Ok((s, "the Android Keystore"))
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
fn native_store() -> Result<(Arc<CredentialStore>, &'static str)> {
    let s = zbus_secret_service_keyring_store::Store::new().map_err(storage_error)?;
    Ok((s, "the system keyring (Secret Service)"))
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "android",
    all(unix, not(target_os = "ios"))
)))]
fn native_store() -> Result<(Arc<CredentialStore>, &'static str)> {
    Err(Error::Storage(
        "no OS credential store on this platform yet".into(),
    ))
}

fn storage_error(e: keyring_core::Error) -> Error {
    // keyring's messages describe the platform failure, never the secret.
    Error::Storage(e.to_string())
}

impl SecretStore for KeyringStore {
    fn get(&self, key: &str) -> Result<Option<Secret>> {
        match self.entry(key)?.get_password() {
            Ok(v) => Ok(Some(Secret::new(v))),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(storage_error(e)),
        }
    }

    fn set(&self, key: &str, value: &Secret) -> Result<()> {
        self.entry(key)?
            .set_password(value.expose())
            .map_err(storage_error)
    }

    fn delete(&self, key: &str) -> Result<()> {
        match self.entry(key)?.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(e) => Err(storage_error(e)),
        }
    }

    fn describe(&self) -> &'static str {
        self.name
    }

    fn is_os_store(&self) -> bool {
        true
    }
}

/// Secrets in `secrets.json`, each sealed with ChaCha20-Poly1305 (the entry name is the
/// associated data, so sealed values can't be swapped between entries). The 256-bit key is in
/// `secrets.key` beside it, readable only by the user on Unix.
#[derive(Debug)]
pub struct EncryptedFileStore {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl EncryptedFileStore {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            lock: Mutex::new(()),
        }
    }

    fn key_path(&self) -> PathBuf {
        self.dir.join("secrets.key")
    }

    fn data_path(&self) -> PathBuf {
        self.dir.join("secrets.json")
    }

    fn cipher(&self, create: bool) -> Result<Option<ChaCha20Poly1305>> {
        let path = self.key_path();
        match std::fs::read(&path) {
            Ok(bytes) if bytes.len() == 32 => {
                Ok(Some(ChaCha20Poly1305::new(Key::from_slice(&bytes))))
            }
            Ok(_) => Err(Error::Storage("the secrets key file is damaged".into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
                let key = ChaCha20Poly1305::generate_key(&mut OsRng);
                write_private(&path, key.as_slice())?;
                Ok(Some(ChaCha20Poly1305::new(&key)))
            }
            Err(e) => Err(io_error(e)),
        }
    }

    fn read_map(&self) -> Result<BTreeMap<String, String>> {
        match std::fs::read(self.data_path()) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| Error::Storage("the secrets file is damaged".into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(io_error(e)),
        }
    }

    fn write_map(&self, map: &BTreeMap<String, String>) -> Result<()> {
        let json = serde_json::to_vec(map).map_err(|e| Error::Storage(e.to_string()))?;
        write_private(&self.data_path(), &json)
    }
}

impl SecretStore for EncryptedFileStore {
    fn get(&self, key: &str) -> Result<Option<Secret>> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let map = self.read_map()?;
        let Some(sealed) = map.get(key) else {
            return Ok(None);
        };
        let Some(cipher) = self.cipher(false)? else {
            return Ok(None);
        };
        let bytes = BASE64
            .decode(sealed.as_bytes())
            .map_err(|_| Error::Storage("the secrets file is damaged".into()))?;
        if bytes.len() < 12 {
            return Err(Error::Storage("the secrets file is damaged".into()));
        }
        let (nonce, ciphertext) = bytes.split_at(12);
        let plain = cipher
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad: key.as_bytes(),
                },
            )
            .map_err(|_| Error::Storage("a saved sign-in couldn't be decrypted".into()))?;
        String::from_utf8(plain)
            .map(|s| Some(Secret::new(s)))
            .map_err(|_| Error::Storage("the secrets file is damaged".into()))
    }

    fn set(&self, key: &str, value: &Secret) -> Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        std::fs::create_dir_all(&self.dir).map_err(io_error)?;
        let cipher = self.cipher(true)?.expect("created on demand");
        let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: value.expose().as_bytes(),
                    aad: key.as_bytes(),
                },
            )
            .map_err(|_| Error::Storage("encryption failed".into()))?;
        let mut sealed = nonce.to_vec();
        sealed.extend_from_slice(&ciphertext);
        let mut map = self.read_map()?;
        map.insert(key.to_string(), BASE64.encode(&sealed));
        self.write_map(&map)
    }

    fn delete(&self, key: &str) -> Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut map = self.read_map()?;
        if map.remove(key).is_some() {
            self.write_map(&map)?;
        }
        Ok(())
    }

    fn describe(&self) -> &'static str {
        "an encrypted file (no system keychain was available)"
    }

    fn is_os_store(&self) -> bool {
        false
    }
}

fn io_error(e: std::io::Error) -> Error {
    Error::Storage(e.to_string())
}

/// Write a file only the user can read, replacing it atomically.
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp).map_err(io_error)?;
    file.write_all(bytes).map_err(io_error)?;
    file.sync_all().map_err(io_error)?;
    drop(file);
    std::fs::rename(&tmp, path).map_err(io_error)
}

/// Keeps secrets in memory only: for tests, and for a device where nothing can be saved.
#[derive(Debug, Default)]
pub struct MemoryStore(Mutex<BTreeMap<String, Secret>>);

impl SecretStore for MemoryStore {
    fn get(&self, key: &str) -> Result<Option<Secret>> {
        Ok(self.0.lock().unwrap().get(key).cloned())
    }

    fn set(&self, key: &str, value: &Secret) -> Result<()> {
        self.0.lock().unwrap().insert(key.into(), value.clone());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<()> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }

    fn describe(&self) -> &'static str {
        "memory only (you'll sign in again next time)"
    }

    fn is_os_store(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_file_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = EncryptedFileStore::new(dir.path());
        assert_eq!(store.get("a").unwrap(), None);
        store.set("a", &Secret::new("token-one")).unwrap();
        store.set("b", &Secret::new("token-two")).unwrap();
        assert_eq!(store.get("a").unwrap(), Some(Secret::new("token-one")));

        // Nothing readable on disk, and a fresh instance (next run) reads it back.
        let raw = std::fs::read_to_string(dir.path().join("secrets.json")).unwrap();
        assert!(!raw.contains("token-one"));
        let again = EncryptedFileStore::new(dir.path());
        assert_eq!(again.get("b").unwrap(), Some(Secret::new("token-two")));

        again.delete("a").unwrap();
        again.delete("a").unwrap();
        assert_eq!(store.get("a").unwrap(), None);
    }

    #[test]
    fn sealed_values_are_bound_to_their_name() {
        let dir = tempfile::tempdir().unwrap();
        let store = EncryptedFileStore::new(dir.path());
        store.set("a", &Secret::new("x")).unwrap();
        let mut map = store.read_map().unwrap();
        let sealed = map.remove("a").unwrap();
        map.insert("b".into(), sealed);
        store.write_map(&map).unwrap();
        assert!(store.get("b").is_err());
    }

    /// Writes, reads and deletes one entry in this machine's real keychain.
    #[test]
    #[ignore = "touches the OS keychain; run by hand with --ignored"]
    fn os_keychain_round_trip() {
        let store = KeyringStore::native().expect("an OS credential store");
        let key = "echobook-test-entry";
        store.set(key, &Secret::new("round-trip")).unwrap();
        assert_eq!(store.get(key).unwrap(), Some(Secret::new("round-trip")));
        store.delete(key).unwrap();
        assert_eq!(store.get(key).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = EncryptedFileStore::new(dir.path());
        store.set("a", &Secret::new("x")).unwrap();
        for f in ["secrets.key", "secrets.json"] {
            let mode = std::fs::metadata(dir.path().join(f))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{f}");
        }
    }
}
