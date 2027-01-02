//! Checking for new versions of the desktop app, and downloading them safely.
//!
//! The feed is the GitHub Releases of `Sepiidae/echobook-clients`. Nothing here installs
//! anything: a check reads the latest release, a download fetches the archive for this platform
//! and **refuses it unless its SHA-256 matches the release's `SHA256SUMS` asset**. The release
//! workflow publishes both. Installers (MSI, dmg, AppImage) and the Velopack feed hook in after
//! [`download`]: they get a verified file.
//!
//! Policy (see [`UpdateSettings`]): automatic (check, then download in the background and ask to
//! install), notify only (check, then show "Update available"; the default), or off. Nothing is
//! installed without the user's say-so. Automatic checks wait for an unmetered network, a failed
//! check (offline) is retried later without counting as a check, and [`UpdateSettings::skipped`]
//! hides one version.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Method;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::api::http::Http;
use crate::error::{Error, Result};
use crate::meta::parse_version;

/// The GitHub API, and the repository whose releases are the update feed.
pub const API_BASE: &str = "https://api.github.com/";
pub const LATEST_PATH: &str = "repos/Sepiidae/echobook-clients/releases/latest";
/// How often an automatic check runs.
pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
/// The release asset with one `<sha256>  <file>` line per file.
pub const SUMS_ASSET: &str = "SHA256SUMS";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMode {
    /// Check, download the verified update in the background, and ask before installing.
    Automatic,
    /// Check and show "Update available"; the user decides.
    #[default]
    Notify,
    /// Never contact the update feed on its own.
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateSettings {
    #[serde(default)]
    pub mode: UpdateMode,
    /// Seconds since the Unix epoch of the last successful check.
    #[serde(default)]
    pub last_check: u64,
    /// A version the user chose to skip ("1.2.3").
    #[serde(default)]
    pub skipped: Option<String>,
}

impl UpdateSettings {
    const FILE: &'static str = "update.json";

    /// Read `update.json` from the data folder; defaults when missing or unreadable.
    pub fn load(dir: &Path) -> Self {
        std::fs::read_to_string(dir.join(Self::FILE))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Write it (a temporary file, then a rename).
    pub fn save(&self, dir: &Path) -> Result<()> {
        let io = |e: std::io::Error| Error::Storage(e.to_string());
        std::fs::create_dir_all(dir).map_err(io)?;
        let tmp = dir.join("update.json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(|e| Error::Decode(e.to_string()))?;
        std::fs::write(&tmp, text).map_err(io)?;
        std::fs::rename(&tmp, dir.join(Self::FILE)).map_err(io)
    }

    /// Whether an automatic check should run now. `metered` is true on mobile data and similar.
    /// A check the user asks for ignores this.
    pub fn check_due(&self, now: u64, metered: bool) -> bool {
        self.mode != UpdateMode::Off
            && !metered
            && now.saturating_sub(self.last_check) >= CHECK_INTERVAL_SECS
    }

    /// Whether `release` should be offered: newer than `current` and not skipped.
    pub fn offers(&self, release: &Release, current: &str) -> bool {
        is_newer(&release.version, current) && self.skipped.as_deref() != Some(&release.version)
    }
}

/// Whether `candidate` ("v1.2.3") is a later version than `current` ("1.2.0").
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let norm = |v: &str| parse_version(v.trim().trim_start_matches('v'));
    let (mut a, mut b) = (norm(candidate), norm(current));
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Without the leading `v`.
    pub version: String,
    pub name: String,
    /// The release body (the notes), as written.
    pub notes: String,
    pub page_url: String,
    pub assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// Read a GitHub "release" JSON. Drafts and prereleases are refused.
pub fn parse_release(json: &str) -> Result<Release> {
    let raw: RawRelease = serde_json::from_str(json).map_err(|e| Error::Decode(e.to_string()))?;
    if raw.draft || raw.prerelease {
        return Err(Error::Decode(
            "the latest release is not a final one".into(),
        ));
    }
    let version = raw.tag_name.trim().trim_start_matches('v').to_string();
    if version.is_empty() || !version.starts_with(|c: char| c.is_ascii_digit()) {
        return Err(Error::Decode(format!("unexpected tag {:?}", raw.tag_name)));
    }
    Ok(Release {
        name: raw
            .name
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| raw.tag_name.clone()),
        version,
        notes: raw.body.unwrap_or_default(),
        page_url: raw.html_url,
        assets: raw.assets,
    })
}

/// The platform part of asset names in the release workflow (`echobook-desktop-v1.2.3-<this>.zip`).
pub fn platform_tag() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux-x86_64",
        ("macos", "aarch64") => "macos-arm64",
        ("windows", "x86_64") => "windows-x86_64",
        _ => "unsupported",
    }
}

impl Release {
    /// The desktop archive for `platform` (see [`platform_tag`]).
    pub fn asset_for(&self, platform: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| {
            a.name.starts_with("echobook-desktop-") && a.name.contains(&format!("-{platform}."))
        })
    }

    fn sums_asset(&self) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == SUMS_ASSET)
    }
}

/// The SHA-256 (lower-case hex) listed for `file` in a `sha256sum` style file.
pub fn checksum_for(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, name) = line.split_once(char::is_whitespace)?;
        let name = name.trim_start().trim_start_matches('*');
        (name == file && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

/// SHA-256 of a file, as lower-case hex.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path).map_err(|e| Error::Storage(e.to_string()))?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h).map_err(|e| Error::Storage(e.to_string()))?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Where releases are read from; tests point it at a mock server.
pub struct Feed {
    http: Http,
}

impl Feed {
    /// The real feed: GitHub Releases.
    pub fn github() -> Result<Self> {
        Self::at(API_BASE)
    }

    pub fn at(base: &str) -> Result<Self> {
        let url = Url::parse(base).map_err(|e| Error::InvalidUrl(e.to_string()))?;
        let agent = format!("EchoBook/{} update-check", env!("CARGO_PKG_VERSION"));
        Ok(Self {
            http: Http::new(url, &agent)?,
        })
    }

    /// The latest final release.
    pub fn latest(&self) -> Result<Release> {
        let req = self
            .http
            .request(Method::GET, LATEST_PATH)?
            .header("Accept", "application/vnd.github+json");
        parse_release(&self.http.text(req)?)
    }

    /// Download `release`'s archive for `platform` into `dir` and verify it against the release's
    /// `SHA256SUMS`. On any mismatch or missing checksum the file is deleted and
    /// [`Error::Verify`] returned. Returns the path of the verified file.
    pub fn download(&self, release: &Release, platform: &str, dir: &Path) -> Result<PathBuf> {
        let asset = release
            .asset_for(platform)
            .ok_or_else(|| Error::Verify(format!("this release has no build for {platform}")))?;
        let sums_asset = release
            .sums_asset()
            .ok_or_else(|| Error::Verify("the release has no SHA256SUMS".into()))?;
        // The file name comes from the feed: keep only its last component.
        let file_name = Path::new(&asset.name)
            .file_name()
            .ok_or_else(|| Error::Verify("bad file name".into()))?;
        let sums = self.http.text(
            self.http
                .request_foreign(Method::GET, &sums_asset.browser_download_url)?,
        )?;
        let expected = checksum_for(&sums, &asset.name)
            .ok_or_else(|| Error::Verify(format!("SHA256SUMS doesn't list {}", asset.name)))?;

        std::fs::create_dir_all(dir).map_err(|e| Error::Storage(e.to_string()))?;
        let dest = dir.join(file_name);
        let part = dir.join(format!("{}.part", file_name.to_string_lossy()));
        let req = self
            .http
            .request_foreign(Method::GET, &asset.browser_download_url)?
            .timeout(Duration::from_secs(30 * 60));
        let mut resp = self.http.send(req)?;
        let written = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create(&part)?;
            resp.copy_to(&mut f).map_err(std::io::Error::other)?;
            f.flush()
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&part);
            return Err(Error::Network(e.to_string()));
        }
        let actual = sha256_file(&part)?;
        if actual != expected {
            let _ = std::fs::remove_file(&part);
            return Err(Error::Verify(format!(
                "{} doesn't match SHA256SUMS",
                asset.name
            )));
        }
        std::fs::rename(&part, &dest).map_err(|e| Error::Storage(e.to_string()))?;
        Ok(dest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO_SHA: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    fn release_json(tag: &str, url: &str) -> String {
        serde_json::json!({
            "tag_name": tag, "name": format!("EchoBook {tag}"), "body": "## Features\n- New thing",
            "html_url": "https://example.test/release", "draft": false, "prerelease": false,
            "assets": [
                {"name": format!("echobook-desktop-{tag}-linux-x86_64.zip"),
                 "browser_download_url": format!("{url}/dl/app.zip"), "size": 5},
                {"name": format!("echobook-desktop-{tag}-windows-x86_64.zip"),
                 "browser_download_url": format!("{url}/dl/win.zip"), "size": 5},
                {"name": "SHA256SUMS", "browser_download_url": format!("{url}/dl/SHA256SUMS")},
            ]
        })
        .to_string()
    }

    #[test]
    fn versions_compare() {
        assert!(is_newer("v1.2.0", "1.1.9"));
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(is_newer("1.0.1", "1.0"));
        assert!(!is_newer("1.0.0", "1.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
    }

    #[test]
    fn schedule_respects_mode_metered_and_interval() {
        let mut s = UpdateSettings::default();
        assert!(s.check_due(CHECK_INTERVAL_SECS, false));
        assert!(!s.check_due(CHECK_INTERVAL_SECS, true), "metered");
        s.last_check = 1_000;
        assert!(!s.check_due(1_000 + CHECK_INTERVAL_SECS - 1, false));
        assert!(s.check_due(1_000 + CHECK_INTERVAL_SECS, false));
        s.mode = UpdateMode::Off;
        assert!(!s.check_due(u64::MAX / 2, false));
    }

    #[test]
    fn skipped_and_older_releases_are_not_offered() {
        let r = parse_release(&release_json("v0.2.0", "http://x")).unwrap();
        let mut s = UpdateSettings::default();
        assert!(s.offers(&r, "0.1.0"));
        assert!(!s.offers(&r, "0.2.0"));
        s.skipped = Some("0.2.0".into());
        assert!(!s.offers(&r, "0.1.0"));
    }

    #[test]
    fn parses_release_and_rejects_drafts() {
        let r = parse_release(&release_json("v0.2.0", "http://x")).unwrap();
        assert_eq!(r.version, "0.2.0");
        assert_eq!(r.notes, "## Features\n- New thing");
        assert!(r.asset_for("linux-x86_64").is_some());
        assert!(r.asset_for("macos-arm64").is_none());
        let draft = r#"{"tag_name":"v9.0.0","draft":true}"#;
        assert!(parse_release(draft).is_err());
        assert!(parse_release(r#"{"tag_name":"nightly"}"#).is_err());
        assert!(parse_release("not json").is_err());
    }

    #[test]
    fn checksum_lines() {
        let sums = format!("{HELLO_SHA}  a.zip\n{HELLO_SHA} *b.zip\nbad  c.zip\n");
        assert_eq!(checksum_for(&sums, "a.zip").as_deref(), Some(HELLO_SHA));
        assert_eq!(checksum_for(&sums, "b.zip").as_deref(), Some(HELLO_SHA));
        assert_eq!(checksum_for(&sums, "c.zip"), None);
        assert_eq!(checksum_for(&sums, "d.zip"), None);
    }

    #[test]
    fn settings_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(UpdateSettings::load(dir.path()), UpdateSettings::default());
        let s = UpdateSettings {
            mode: UpdateMode::Automatic,
            last_check: 5,
            skipped: Some("1.0.0".into()),
        };
        s.save(dir.path()).unwrap();
        assert_eq!(UpdateSettings::load(dir.path()), s);
    }

    #[test]
    fn latest_from_mock_feed() {
        let mut server = mockito::Server::new();
        let _m = server
            .mock("GET", format!("/{LATEST_PATH}").as_str())
            .with_body(release_json("v0.3.0", &server.url()))
            .create();
        let feed = Feed::at(&format!("{}/", server.url())).unwrap();
        assert_eq!(feed.latest().unwrap().version, "0.3.0");
    }

    #[test]
    fn offline_feed_is_an_error_not_a_panic() {
        let feed = Feed::at("http://127.0.0.1:1/").unwrap();
        assert!(matches!(feed.latest(), Err(Error::Network(_))));
    }

    fn feed_with(server: &mut mockito::ServerGuard, sums: &str) -> (Feed, Release) {
        server
            .mock("GET", "/dl/app.zip")
            .with_body("hello")
            .create();
        server
            .mock("GET", "/dl/SHA256SUMS")
            .with_body(sums)
            .create();
        let release = parse_release(&release_json("v0.3.0", &server.url())).unwrap();
        (Feed::at(&format!("{}/", server.url())).unwrap(), release)
    }

    #[test]
    fn download_verifies_checksum() {
        let mut server = mockito::Server::new();
        let name = "echobook-desktop-v0.3.0-linux-x86_64.zip";
        let (feed, release) = feed_with(&mut server, &format!("{HELLO_SHA}  {name}\n"));
        let dir = tempfile::tempdir().unwrap();
        let path = feed.download(&release, "linux-x86_64", dir.path()).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"hello");
    }

    #[test]
    fn download_with_wrong_checksum_is_deleted() {
        let mut server = mockito::Server::new();
        let name = "echobook-desktop-v0.3.0-linux-x86_64.zip";
        let wrong = "0".repeat(64);
        let (feed, release) = feed_with(&mut server, &format!("{wrong}  {name}\n"));
        let dir = tempfile::tempdir().unwrap();
        let err = feed
            .download(&release, "linux-x86_64", dir.path())
            .unwrap_err();
        assert!(matches!(err, Error::Verify(_)), "{err:?}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn download_without_a_listed_checksum_is_refused() {
        let mut server = mockito::Server::new();
        let (feed, release) = feed_with(&mut server, &format!("{HELLO_SHA}  other.zip\n"));
        let dir = tempfile::tempdir().unwrap();
        let err = feed
            .download(&release, "linux-x86_64", dir.path())
            .unwrap_err();
        assert!(matches!(err, Error::Verify(_)));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
