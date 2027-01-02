//! The HTTP layer shared by every request to one server: TLS, timeouts, error bodies and
//! `429 Retry-After`.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::{Method, StatusCode, Url};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::models::ErrorBody;
use crate::error::{Error, Result};
use crate::secret::Secret;

/// When a 429 has no usable `Retry-After`, wait this long.
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(5);
/// Never stop talking to a server for longer than this, whatever it asks.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60 * 60);

/// Turn what the user typed into a server's base URL: `https://` is assumed when no scheme is
/// given, and a trailing `/api/v1` or `/` is dropped. The result always ends in `/`, so API paths
/// join onto it even when the server lives under a sub-path.
pub fn normalize_server_url(input: &str) -> Result<Url> {
    normalize_with_suffixes(input, &["/api/v1", "/api"])
}

/// [`normalize_server_url`], dropping the given API suffixes instead.
pub fn normalize_with_suffixes(input: &str, suffixes: &[&str]) -> Result<Url> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidUrl("enter the server's address".into()));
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
    url.set_query(None);
    url.set_fragment(None);
    let mut path = url.path().trim_end_matches('/').to_string();
    for suffix in suffixes {
        if let Some(p) = path.strip_suffix(suffix) {
            path = p.to_string();
        }
    }
    url.set_path(&format!("{path}/"));
    Ok(url)
}

/// HTTP for one server.
#[derive(Debug)]
pub struct Http {
    client: Client,
    base: Url,
    /// Set by a 429: nothing is sent before this instant.
    blocked_until: Mutex<Option<Instant>>,
}

impl Http {
    pub fn new(base: Url, user_agent: &str) -> Result<Self> {
        let client = Client::builder()
            .user_agent(user_agent)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .use_preconfigured_tls(tls_config().as_ref().clone())
            .build()
            .map_err(|e| Error::Network(error_chain(&e)))?;
        Ok(Self {
            client,
            base,
            blocked_until: Mutex::new(None),
        })
    }

    pub fn base(&self) -> &Url {
        &self.base
    }

    /// `path` is relative to the base URL, such as `api/v1/meta`.
    pub fn get<T: DeserializeOwned>(&self, path: &str, bearer: Option<&Secret>) -> Result<T> {
        self.execute(Method::GET, path, bearer, None::<&()>)
    }

    pub fn post<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        bearer: Option<&Secret>,
        body: &B,
    ) -> Result<T> {
        self.execute(Method::POST, path, bearer, Some(body))
    }

    pub fn put<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        bearer: Option<&Secret>,
        body: &B,
    ) -> Result<T> {
        self.execute(Method::PUT, path, bearer, Some(body))
    }

    pub fn delete(&self, path: &str, bearer: Option<&Secret>) -> Result<()> {
        self.execute(Method::DELETE, path, bearer, None::<&()>)
    }

    fn execute<B: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        bearer: Option<&Secret>,
        body: Option<&B>,
    ) -> Result<T> {
        let mut req = self.request(method, path)?;
        if let Some(token) = bearer {
            req = req.bearer_auth(token.expose());
        }
        if let Some(body) = body {
            req = req.json(body);
        }
        self.json(req)
    }

    /// The URL for `path` (relative to the base URL) or for an absolute URL on the same server.
    /// Anything pointing at another host is refused, so credentials never leave this server.
    pub fn url(&self, path: &str) -> Result<Url> {
        let url = if path.contains("://") {
            Url::parse(path).map_err(|e| Error::InvalidUrl(e.to_string()))?
        } else {
            self.base
                .join(path.trim_start_matches('/'))
                .map_err(|e| Error::InvalidUrl(e.to_string()))?
        };
        if url.origin() != self.base.origin() {
            return Err(Error::InvalidUrl(format!(
                "{} isn't on this server",
                url.host_str().unwrap_or("that address")
            )));
        }
        Ok(url)
    }

    /// A request to `path` (see [`Http::url`]), once any `429` wait is over. Send it with
    /// [`Http::json`], [`Http::text`] or [`Http::send`].
    pub fn request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        self.check_rate_limit()?;
        Ok(self.client.request(method, self.url(path)?))
    }

    /// Whether `url` (absolute, or relative to the base URL) is on this server, so sign-in
    /// details may be sent with it.
    pub fn is_same_origin(&self, url: &str) -> bool {
        self.url(url).is_ok()
    }

    /// A request to an absolute URL on any web server (an OPDS catalog's cover or book on a
    /// CDN, say), once any `429` wait is over. The caller must not add sign-in details to it.
    pub fn request_foreign(&self, method: Method, url: &str) -> Result<RequestBuilder> {
        self.check_rate_limit()?;
        let url = Url::parse(url).map_err(|e| Error::InvalidUrl(e.to_string()))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Error::InvalidUrl(format!("{url} isn't a web address")));
        }
        Ok(self.client.request(method, url))
    }

    /// Send `req` and decode a JSON answer. An empty body decodes as `null`.
    pub fn json<T: DeserializeOwned>(&self, req: RequestBuilder) -> Result<T> {
        let text = self.text(req)?;
        let text = if text.trim().is_empty() {
            "null"
        } else {
            &text
        };
        serde_json::from_str(text).map_err(|e| Error::Decode(e.to_string()))
    }

    /// Send `req` and return the body of a successful answer as text.
    pub fn text(&self, req: RequestBuilder) -> Result<String> {
        self.send(req)?
            .text()
            .map_err(|e| Error::Network(error_chain(&e)))
    }

    /// Send `req`. A successful response is returned unread (for downloads); anything else
    /// becomes an [`Error`].
    pub fn send(&self, req: RequestBuilder) -> Result<Response> {
        self.send_keeping(req, &[])
    }

    /// [`Http::send`], but an answer with one of the `keep` statuses (such as a 409 whose body
    /// says what the server has) is returned unread, like a success.
    pub fn send_keeping(&self, req: RequestBuilder, keep: &[u16]) -> Result<Response> {
        let resp = req.send().map_err(|e| Error::Network(error_chain(&e)))?;
        let status = resp.status();
        if status.is_success() || keep.contains(&status.as_u16()) {
            return Ok(resp);
        }
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(parse_retry_after);
        let text = resp.text().unwrap_or_default();
        let detail = serde_json::from_str::<ErrorBody>(&text)
            .ok()
            .and_then(|b| b.message())
            .or_else(|| plain_message(&text));
        Err(match status {
            StatusCode::TOO_MANY_REQUESTS => {
                let wait = retry_after
                    .flatten()
                    .unwrap_or(DEFAULT_RETRY_AFTER)
                    .min(MAX_RETRY_AFTER);
                *self.blocked_until.lock().unwrap_or_else(|p| p.into_inner()) =
                    Some(Instant::now() + wait);
                Error::RateLimited {
                    retry_after: wait,
                    detail,
                }
            }
            StatusCode::UNAUTHORIZED => {
                Error::Unauthorized(detail.unwrap_or_else(|| "Please sign in.".into()))
            }
            _ => Error::Api {
                status: status.as_u16(),
                detail: detail.unwrap_or_else(|| default_detail(status)),
            },
        })
    }

    fn check_rate_limit(&self) -> Result<()> {
        let mut blocked = self.blocked_until.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(until) = *blocked {
            let now = Instant::now();
            if now < until {
                return Err(Error::RateLimited {
                    retry_after: until - now,
                    detail: None,
                });
            }
            *blocked = None;
        }
        Ok(())
    }
}

/// How much of a file one download request asks for.
pub const DOWNLOAD_CHUNK: u64 = 8 * 1024 * 1024;
/// How long one chunk may take.
pub const CHUNK_TIMEOUT: Duration = Duration::from_secs(120);

/// Fetch a file to `dest` in [`DOWNLOAD_CHUNK`]-sized HTTP Range requests, resuming a
/// `<dest>.part` left by an earlier attempt. `fetch(start, end)` sends one request for the
/// inclusive byte range. A server that ignores Range sends the whole file in one answer, which
/// is fine too. `size` is the file's size if known; `progress` is told bytes done and the total.
pub fn download_resumable(
    dest: &std::path::Path,
    size: Option<u64>,
    progress: &dyn Fn(u64, Option<u64>),
    fetch: impl Fn(u64, u64) -> Result<Response>,
) -> Result<()> {
    use std::io::Write;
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
    let mut have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    let mut total = size;
    loop {
        if total.is_some_and(|t| have >= t) {
            break;
        }
        let resp = match fetch(have, have + DOWNLOAD_CHUNK - 1) {
            // Asked for bytes past the end: the file is complete.
            Err(Error::Api { status: 416, .. }) if have > 0 => break,
            other => other?,
        };
        let ranged = resp.status() == StatusCode::PARTIAL_CONTENT;
        if ranged {
            total = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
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

/// A short plain-text error body ("Library not found"), as some servers send. HTML pages and
/// long bodies are ignored.
fn plain_message(text: &str) -> Option<String> {
    let t = text.trim();
    let ok = !t.is_empty()
        && t.len() <= 200
        && !t.starts_with('<')
        && !t.starts_with('{')
        && !t.contains('\n');
    ok.then(|| t.to_string())
}

fn default_detail(status: StatusCode) -> String {
    match status.as_u16() {
        403 => "You don't have permission to do that.".into(),
        404 => "Not found. Is this an EchoBook server?".into(),
        500..=599 => format!("The server had a problem ({status}). Try again later."),
        _ => format!("The server answered {status}."),
    }
}

/// `Retry-After` is either seconds or an HTTP date.
fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let when = httpdate::parse_http_date(value).ok()?;
    Some(
        when.duration_since(SystemTime::now())
            .unwrap_or(Duration::ZERO),
    )
}

/// An error and its causes on one line ("error sending request: connection refused").
pub(crate) fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        let part = s.to_string();
        if !msg.contains(&part) {
            msg.push_str(": ");
            msg.push_str(&part);
        }
        source = s.source();
    }
    msg
}

/// rustls with the ring provider and the system's root certificates. Loading the roots is slow
/// on some systems, so it happens once.
fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            roots.add_parsable_certificates(system_roots());
            // ring rather than rustls' default aws-lc-rs: aws-lc-sys's licence expression
            // includes MIT-0, which deny.toml doesn't list, and its C build is heavier to
            // cross-compile for Android.
            // rustls deprecates ring's provider only for lacking post-quantum key exchange.
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("ring supports the default TLS versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
            Arc::new(config)
        })
        .clone()
}

#[cfg(not(target_os = "android"))]
fn system_roots() -> Vec<rustls::pki_types::CertificateDer<'static>> {
    rustls_native_certs::load_native_certs().certs
}

/// Android keeps its trusted roots as one PEM file per certificate. Since Android 14 they are
/// updatable and live in the Conscrypt APEX; older versions use /system.
#[cfg(target_os = "android")]
fn system_roots() -> Vec<rustls::pki_types::CertificateDer<'static>> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;

    for dir in [
        "/apex/com.android.conscrypt/cacerts",
        "/system/etc/security/cacerts",
    ] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let certs: Vec<_> = entries
            .flatten()
            .filter_map(|e| CertificateDer::from_pem_file(e.path()).ok())
            .collect();
        if !certs.is_empty() {
            return certs;
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_urls() {
        let n = |s: &str| normalize_server_url(s).map(|u| u.to_string());
        assert_eq!(
            n("echobook.example.com").unwrap(),
            "https://echobook.example.com/"
        );
        assert_eq!(n(" https://x.test/api/v1/ ").unwrap(), "https://x.test/");
        assert_eq!(
            n("http://nas.local:8000/echobook").unwrap(),
            "http://nas.local:8000/echobook/"
        );
        assert!(n("").is_err());
        assert!(n("ftp://x.test").is_err());
    }

    #[test]
    fn retry_after_forms() {
        assert_eq!(parse_retry_after("120"), Some(Duration::from_secs(120)));
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(Duration::ZERO)
        );
        assert_eq!(parse_retry_after("soon"), None);
    }
}
