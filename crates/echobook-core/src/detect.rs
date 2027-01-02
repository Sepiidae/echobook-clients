//! Which kind of server answers at an address, for "Detect automatically". Only anonymous
//! requests are made, to endpoints each server answers without signing in.

use reqwest::Method;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde_json::Value;

use crate::abs::client_user_agent;
use crate::api::http::{Http, normalize_with_suffixes};
use crate::echobook::ClientInfo;
use crate::error::{Error, Result};
use crate::source::SourceKind;

/// Ask the server at `url` what it is. Audiobookshelf, Jellyfin, Komga, Kavita, Calibre and
/// OPDS catalogs are recognised; anything else is taken to be EchoBook, whose own check then
/// says whether it is.
pub fn detect(url: &str, client: &ClientInfo) -> Result<SourceKind> {
    if crate::abs::detect(url, client)? == SourceKind::Audiobookshelf {
        return Ok(SourceKind::Audiobookshelf);
    }
    let base = normalize_with_suffixes(url, &["/api/v1", "/api"])?;
    let http = Http::new(base, &client_user_agent(client))?;
    let json = |path: &str| -> Option<Value> {
        let req = http.request(Method::GET, path).ok()?;
        http.json::<Value>(req).ok()
    };
    let product =
        json("System/Info/Public").and_then(|v| v.get("ProductName")?.as_str().map(str::to_string));
    if product.is_some_and(|p| p.contains("Jellyfin")) {
        return Ok(SourceKind::Jellyfin);
    }
    if json("api/v1/claim").is_some_and(|v| v.get("isClaimed").is_some_and(Value::is_boolean)) {
        return Ok(SourceKind::Komga);
    }
    if json("api/Admin/exists").is_some_and(|v| v.is_boolean()) {
        return Ok(SourceKind::Kavita);
    }
    if json("ajax/library-info").is_some_and(|v| v.get("library_map").is_some()) {
        return Ok(SourceKind::Calibre);
    }
    if is_opds(url, client)? {
        return Ok(SourceKind::Opds);
    }
    Ok(SourceKind::EchoBook)
}

/// The address itself serves an OPDS feed.
fn is_opds(url: &str, client: &ClientInfo) -> Result<bool> {
    let root = crate::opds::normalize_url(url)?;
    let http = Http::new(root.clone(), &client_user_agent(client))?;
    let req = http
        .request(Method::GET, root.as_str())?
        .header(ACCEPT, "application/opds+json, application/atom+xml;q=0.9");
    let resp = match http.send(req) {
        Ok(r) => r,
        Err(Error::Network(e)) => return Err(Error::Network(e)),
        Err(_) => return Ok(false),
    };
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    if content_type.contains("opds") || content_type.contains("atom") {
        return Ok(true);
    }
    let body = resp.text().unwrap_or_default();
    Ok(crate::opds::feed::parse(&body, Some(&content_type), &root).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::Platform;

    fn client() -> ClientInfo {
        ClientInfo {
            platform: Platform::Desktop,
            version: "0.1.0".into(),
        }
    }

    #[test]
    fn kinds_are_told_apart() {
        let mut server = mockito::Server::new();
        server
            .mock("GET", mockito::Matcher::Any)
            .with_status(404)
            .create();
        assert_eq!(
            detect(&server.url(), &client()).unwrap(),
            SourceKind::EchoBook
        );

        let mut komga = mockito::Server::new();
        komga
            .mock("GET", "/api/v1/claim")
            .with_body(r#"{"isClaimed":true}"#)
            .create();
        komga
            .mock("GET", mockito::Matcher::Any)
            .with_status(404)
            .create();
        assert_eq!(detect(&komga.url(), &client()).unwrap(), SourceKind::Komga);

        let mut opds = mockito::Server::new();
        opds.mock("GET", "/opds")
            .with_header("content-type", "application/atom+xml;profile=opds-catalog")
            .with_body(r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>x</title></feed>"#)
            .create();
        opds.mock("GET", mockito::Matcher::Any)
            .with_status(404)
            .create();
        assert_eq!(
            detect(&format!("{}/opds", opds.url()), &client()).unwrap(),
            SourceKind::Opds
        );
    }
}
