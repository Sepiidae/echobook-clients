//! The calibre content server client against a mock server (mockito). JSON shapes follow
//! calibre's `src/calibre/srv/ajax.py`; see `echobook_core::calibre`.

use std::sync::Arc;

use echobook_core::calibre::{self, CalibreSource};
use echobook_core::credential::account_key;
use echobook_core::echobook::ClientInfo;
use echobook_core::meta::Platform;
use echobook_core::source::{Browse, ItemKind, LibrarySource};
use echobook_core::store::{MemoryStore, SecretStore};
use echobook_core::{Error, Secret};
use mockito::{Matcher, Server, ServerGuard};
use serde_json::json;

fn client() -> ClientInfo {
    ClientInfo {
        platform: Platform::Desktop,
        version: "0.1.0".into(),
    }
}

fn library_info() -> String {
    json!({"library_map": {"Calibre_Library": "Calibre Library", "Comics": "Comics"},
           "default_library": "Calibre_Library"})
    .to_string()
}

fn source(server: &ServerGuard) -> (CalibreSource, Arc<MemoryStore>) {
    let store = Arc::new(MemoryStore::default());
    let s = CalibreSource::new(&server.url(), client(), store.clone()).unwrap();
    (s, store)
}

/// Signed in anonymously against a server that needs no sign-in.
fn anonymous(server: &mut ServerGuard) -> (CalibreSource, Arc<MemoryStore>) {
    let m = server
        .mock("GET", "/ajax/library-info")
        .with_body(library_info())
        .create();
    let (s, store) = source(server);
    s.sign_in("", &Secret::default(), "desk").unwrap();
    m.remove();
    (s, store)
}

fn book(title: &str, formats: &[&str]) -> serde_json::Value {
    json!({
        "title": title, "authors": ["Ann Leckie", "Someone Else"],
        "series": "Imperial Radch", "series_index": 1.0,
        "formats": formats,
        "format_metadata": {"epub": {"size": 12345, "mtime": "2020-01-01T00:00:00+00:00"},
                            "mobi": {"size": 999}},
        "comments": "<p>A ship.</p>", "publisher": "Orbit",
        "pubdate": "2013-10-01T00:00:00+00:00",
        "cover": "/get/cover/7/Calibre_Library"
    })
}

#[test]
fn check_server_recognises_calibre() {
    let mut server = Server::new();
    let m = server
        .mock("GET", "/ajax/library-info")
        .with_body(library_info())
        .create();
    let url = format!("{}/calibre/opds", server.url());
    let s = CalibreSource::new(&url, client(), Arc::new(MemoryStore::default())).unwrap();
    assert_eq!(s.server_url(), format!("{}/calibre/", server.url()));
    m.remove();

    let (s, _) = source(&server);
    let m = server
        .mock("GET", "/ajax/library-info")
        .with_status(401)
        .with_header(
            "www-authenticate",
            r#"Digest realm="calibre", nonce="n1", algorithm="MD5", qop="auth""#,
        )
        .create();
    assert!(s.check_server().is_ok());
    m.remove();

    let m = server
        .mock("GET", "/ajax/library-info")
        .with_body(library_info())
        .create();
    assert!(s.check_server().is_ok());
    m.remove();

    let _m = server
        .mock("GET", "/ajax/library-info")
        .with_status(404)
        .with_body("<html>nope</html>")
        .create();
    let e = s.check_server().unwrap_err();
    assert!(e.to_string().contains("no Calibre"), "{e}");
}

#[test]
fn anonymous_sign_in_stores_nothing_secret() {
    let mut server = Server::new();
    let (s, store) = anonymous(&mut server);
    assert!(s.allows_anonymous());
    assert!(s.has_session());
    let key = s.store_key().unwrap();
    let base = calibre::normalize_url(&server.url()).unwrap();
    assert_eq!(key, account_key("calibre", &base, ""));
    let saved = store.get(&key).unwrap().unwrap();
    let v: serde_json::Value = serde_json::from_str(saved.expose()).unwrap();
    assert_eq!(v["secret"], "");
    assert_eq!(v["kind"], "anonymous");
    assert_eq!(s.account().unwrap().name(), "Guest");

    // Requests carry no Authorization header.
    let m = server
        .mock("GET", "/ajax/library-info")
        .match_header("authorization", Matcher::Missing)
        .with_body(library_info())
        .create();
    let libs = s.libraries().unwrap();
    m.assert();
    assert_eq!(libs[0].id, "Calibre_Library");
    assert_eq!(libs[0].name, "Calibre Library");
    assert_eq!(libs[1].id, "Comics");
    assert_eq!(s.library("Comics").unwrap().name, "Comics");
    assert!(s.library("Nope").is_err());
}

#[test]
fn anonymous_refused_when_server_needs_a_password() {
    let mut server = Server::new();
    let _m = server
        .mock("GET", "/ajax/library-info")
        .with_status(401)
        .with_header(
            "www-authenticate",
            r#"Basic realm="calibre", charset="UTF-8""#,
        )
        .create();
    let (s, _) = source(&server);
    let e = s.sign_in("", &Secret::default(), "desk").unwrap_err();
    assert!(e.to_string().contains("needs a username"), "{e}");
    assert!(!s.has_session());
}

#[test]
fn basic_auth_sign_in_and_restore() {
    let mut server = Server::new();
    // "ann:pw" in base64.
    let ok = server
        .mock("GET", "/ajax/library-info")
        .match_header("authorization", "Basic YW5uOnB3")
        .with_body(library_info())
        .expect_at_least(1)
        .create();
    let _refused = server
        .mock("GET", "/ajax/library-info")
        .match_header("authorization", "Basic YW5uOndyb25n")
        .with_status(401)
        .create();
    let _challenge = server
        .mock("GET", "/ajax/library-info")
        .match_header("authorization", Matcher::Missing)
        .with_status(401)
        .with_header(
            "www-authenticate",
            r#"Basic realm="calibre", charset="UTF-8""#,
        )
        .create();
    let (s, store) = source(&server);

    let e = s.sign_in("ann", &Secret::new("wrong"), "desk").unwrap_err();
    assert_eq!(e, Error::Unauthorized("Wrong username or password.".into()));
    assert!(!s.has_session());

    s.sign_in(" ann ", &Secret::new("pw"), "desk").unwrap();
    let key = s.store_key().unwrap();
    assert!(key.ends_with(" ann"));
    assert!(!format!("{s:?}").contains("\"pw\""));

    let again = CalibreSource::restore(&server.url(), client(), store, &key).unwrap();
    assert_eq!(again.libraries().unwrap().len(), 2);
    assert_eq!(again.account().unwrap().username, "ann");
    ok.assert();

    again.sign_out().unwrap();
    assert!(!again.has_session());
}

#[test]
fn digest_auth_is_answered() {
    let mut server = Server::new();
    let _basic = server
        .mock("GET", "/ajax/library-info")
        .match_header("authorization", Matcher::Regex("^Basic ".into()))
        .with_status(401)
        .create();
    let _challenge = server
        .mock("GET", "/ajax/library-info")
        .match_header("authorization", Matcher::Missing)
        .with_status(401)
        .with_header(
            "www-authenticate",
            r#"Digest realm="calibre", nonce="abc123", algorithm="MD5", qop="auth""#,
        )
        .create();
    let digest = server
        .mock("GET", "/ajax/library-info")
        .match_header(
            "authorization",
            Matcher::AllOf(vec![
                Matcher::Regex(r#"^Digest username="ann", realm="calibre", nonce="abc123""#.into()),
                Matcher::Regex(r#"uri="/ajax/library-info""#.into()),
                Matcher::Regex(r#"qop=auth, nc=0000000\d, cnonce=""#.into()),
                Matcher::Regex(r#"response="[0-9a-f]{32}""#.into()),
            ]),
        )
        .with_body(library_info())
        .expect(2)
        .create();
    let (s, _) = source(&server);
    s.sign_in("ann", &Secret::new("pw"), "desk").unwrap();
    // Later requests go straight to Digest.
    assert_eq!(s.libraries().unwrap().len(), 2);
    digest.assert();
}

#[test]
fn unsupported_digest_is_explained() {
    let mut server = Server::new();
    let _basic = server
        .mock("GET", "/ajax/library-info")
        .match_header("authorization", Matcher::Regex("^Basic ".into()))
        .with_status(401)
        .create();
    let _challenge = server
        .mock("GET", "/ajax/library-info")
        .match_header("authorization", Matcher::Missing)
        .with_status(401)
        .with_header(
            "www-authenticate",
            r#"Digest realm="calibre", nonce="n", algorithm=SHA-256, qop="auth""#,
        )
        .create();
    let (s, _) = source(&server);
    let e = s.sign_in("ann", &Secret::new("pw"), "desk").unwrap_err();
    assert!(
        e.to_string().contains("authentication mode to basic"),
        "{e}"
    );
}

#[test]
fn books_are_paged_through_search() {
    let mut server = Server::new();
    let (s, _) = anonymous(&mut server);
    let search = server
        .mock("GET", "/ajax/search/Calibre_Library")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("query".into(), "".into()),
            Matcher::UrlEncoded("num".into(), "2".into()),
            Matcher::UrlEncoded("offset".into(), "2".into()),
            Matcher::UrlEncoded("sort".into(), "title".into()),
            Matcher::UrlEncoded("sort_order".into(), "asc".into()),
        ]))
        .with_body(json!({"total_num": 5, "book_ids": [9, 7], "offset": 2, "num": 2}).to_string())
        .create();
    let books = server
        .mock("GET", "/ajax/books/Calibre_Library")
        .match_query(Matcher::UrlEncoded("ids".into(), "9,7".into()))
        .with_body(
            json!({"7": book("Ancillary Justice", &["epub", "mobi"]),
                   "9": book("Ancillary Sword", &["mobi"]), "11": null})
            .to_string(),
        )
        .create();
    let page = s.items("Calibre_Library", &Browse::All, 1, 2).unwrap();
    search.assert();
    books.assert();
    assert_eq!(page.total, 5);
    let titles: Vec<_> = page.items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, ["Ancillary Sword", "Ancillary Justice"]);
    let aj = &page.items[1];
    assert_eq!(aj.id, calibre::item_id("Calibre_Library", 7));
    assert_eq!(aj.authors, "Ann Leckie, Someone Else");
    assert_eq!(aj.series.as_deref(), Some("Imperial Radch #1"));
    assert_eq!(aj.kind, ItemKind::Ebook);
    assert_eq!(aj.ebook_format.as_deref(), Some("epub"));
    assert!(aj.has_cover);
    assert_eq!(page.items[0].ebook_format, None);
}

#[test]
fn empty_results_fetch_no_books() {
    let mut server = Server::new();
    let (s, _) = anonymous(&mut server);
    let _search = server
        .mock("GET", "/ajax/search/Calibre_Library")
        .match_query(Matcher::UrlEncoded("query".into(), "zzz".into()))
        .with_body(json!({"total_num": 0, "book_ids": []}).to_string())
        .create();
    let books = server
        .mock("GET", "/ajax/books/Calibre_Library")
        .expect(0)
        .create();
    let r = s.search("Calibre_Library", "zzz").unwrap();
    assert!(r.items.is_empty());
    books.assert();
}

#[test]
fn authors_series_and_browsing_by_them() {
    let mut server = Server::new();
    let (s, _) = anonymous(&mut server);
    // "authors" in hex.
    let _authors = server
        .mock("GET", "/ajax/category/617574686f7273/Calibre_Library")
        .match_query(Matcher::UrlEncoded("offset".into(), "0".into()))
        .with_body(
            json!({"total_num": 2, "items": [
                {"name": "Ann Leckie", "count": 3, "url": "/x", "has_children": false},
                {"name": "Iain M. Banks", "count": 10, "url": "/y", "has_children": false}]})
            .to_string(),
        )
        .create();
    let authors = s.authors("Calibre_Library").unwrap();
    assert_eq!(authors.len(), 2);
    assert_eq!(authors[1].id, "Iain M. Banks");
    assert_eq!(authors[1].book_count, Some(10));

    let _series = server
        .mock("GET", "/ajax/category/736572696573/Calibre_Library")
        .match_query(Matcher::Any)
        .with_body(json!({"total_num": 1, "items": [{"name": "Culture", "count": 9}]}).to_string())
        .create();
    assert_eq!(s.series("Calibre_Library").unwrap()[0].name, "Culture");

    let search = server
        .mock("GET", "/ajax/search/Calibre_Library")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("query".into(), r#"series:"=Culture""#.into()),
            Matcher::UrlEncoded("sort".into(), "series".into()),
        ]))
        .with_body(json!({"total_num": 0, "book_ids": []}).to_string())
        .create();
    s.items("Calibre_Library", &Browse::Series("Culture".into()), 0, 20)
        .unwrap();
    search.assert();
}

#[test]
fn item_picks_epub_over_mobi_and_downloads() {
    let mut server = Server::new();
    let (s, _) = anonymous(&mut server);
    let _book = server
        .mock("GET", "/ajax/book/7/Calibre_Library")
        .match_query(Matcher::Any)
        .with_body(book("Ancillary Justice", &["azw3", "epub", "mobi", "pdf"]).to_string())
        .create();
    let id = calibre::item_id("Calibre_Library", 7);
    let d = s.item(&id).unwrap();
    let ebook = d.ebook.clone().unwrap();
    assert_eq!(ebook.url, "get/EPUB/7/Calibre_Library");
    assert_eq!(ebook.size, Some(12345));
    assert_eq!(ebook.extension(), "epub");
    assert_eq!(d.description.as_deref(), Some("<p>A ship.</p>"));
    assert_eq!(d.publisher.as_deref(), Some("Orbit"));
    assert_eq!(d.published.as_deref(), Some("2013-10-01"));
    assert!(d.tracks.is_empty());

    let dl = server
        .mock("GET", "/get/EPUB/7/Calibre_Library")
        .match_header("range", Matcher::Regex("^bytes=0-".into()))
        .with_body("EPUBDATA")
        .create();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("book.epub");
    let mut file = ebook;
    file.size = None;
    s.download(&file, &dest, &|_, _| {}).unwrap();
    dl.assert();
    assert_eq!(std::fs::read(&dest).unwrap(), b"EPUBDATA");
}

#[test]
fn odd_library_ids_are_encoded() {
    let mut server = Server::new();
    let (s, _) = anonymous(&mut server);
    let _book = server
        .mock("GET", "/ajax/book/3/B%C3%BCcher%2F2")
        .match_query(Matcher::Any)
        .with_body(
            json!({"title": "T", "formats": ["cbz"], "pubdate": "0101-01-01T00:00:00+00:00"})
                .to_string(),
        )
        .create();
    let d = s.item(&calibre::item_id("Bücher/2", 3)).unwrap();
    assert_eq!(d.summary.library_id, "Bücher/2");
    assert_eq!(d.ebook.unwrap().url, "get/CBZ/3/B%C3%BCcher%2F2");
    assert_eq!(d.published, None);
}

#[test]
fn cover_uses_the_thumbnail() {
    let mut server = Server::new();
    let (s, _) = anonymous(&mut server);
    let m = server
        .mock("GET", "/get/thumb/7/Calibre_Library")
        .match_query(Matcher::UrlEncoded("sz".into(), "400x600".into()))
        .with_body(b"JPEG")
        .create();
    let bytes = s.cover(&calibre::item_id("Calibre_Library", 7)).unwrap();
    m.assert();
    assert_eq!(bytes, b"JPEG");
}

#[test]
fn bad_ids_are_refused_without_a_request() {
    let mut server = Server::new();
    let (s, _) = anonymous(&mut server);
    let any = server.mock("GET", Matcher::Any).expect(0).create();
    for bad in ["../7", "7", "7-zz", "x-616263", "7-2e2e", "7-2e"] {
        assert!(s.item(bad).is_err(), "{bad}");
        assert!(s.cover(bad).is_err(), "{bad}");
    }
    assert!(s.items("..", &Browse::All, 0, 10).is_err());
    assert!(s.authors("").is_err());
    // A file URL on another server is refused, so the sign-in never leaves this one.
    let f = echobook_core::source::MediaFile {
        id: "x".into(),
        name: "x.epub".into(),
        url: "https://elsewhere.test/get/EPUB/1/L".into(),
        mime: None,
        size: None,
        duration_secs: 0.0,
        start_secs: 0.0,
    };
    let dir = tempfile::tempdir().unwrap();
    assert!(
        s.download(&f, &dir.path().join("x.epub"), &|_, _| {})
            .is_err()
    );
    any.assert();
}
