//! The OPDS client against mock catalogs (mockito): OPDS 1.2 Atom feeds with navigation,
//! paging, OpenSearch, Basic auth and OPDS-PSE, and an OPDS 2.0 JSON feed. No network.

use std::sync::Arc;

use echobook_core::echobook::ClientInfo;
use echobook_core::meta::Platform;
use echobook_core::opds::OpdsSource;
use echobook_core::source::{Browse, ItemKind, LibrarySource, SourceKind};
use echobook_core::store::{MemoryStore, SecretStore};
use echobook_core::{Error, Secret};
use mockito::{Matcher, Server, ServerGuard};

fn client() -> ClientInfo {
    ClientInfo {
        platform: Platform::Desktop,
        version: "0.1.0".into(),
    }
}

/// `ann:secret` in Basic auth.
const BASIC: &str = "Basic YW5uOnNlY3JldA==";

fn root_feed() -> String {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:opds="http://opds-spec.org/2010/catalog">
  <id>urn:root</id>
  <title>Home &amp; Away</title>
  <link rel="search" type="application/opensearchdescription+xml" href="/opds/search.xml"/>
  <entry>
    <title>New books</title>
    <id>urn:new</id>
    <content type="text">The latest additions</content>
    <link rel="subsection" type="application/atom+xml;profile=opds-catalog;kind=acquisition"
          href="/opds/new"/>
  </entry>
  <entry>
    <title>Comics</title>
    <id>urn:comics</id>
    <link rel="subsection" type="application/atom+xml;profile=opds-catalog;kind=navigation"
          href="/opds/comics"/>
  </entry>
</feed>"#
        .to_string()
}

fn book_entry(n: usize) -> String {
    format!(
        r#"<entry>
    <title>Book {n}</title>
    <id>urn:uuid:book-{n}</id>
    <author><name>Ann Leckie</name></author>
    <author><name>Becky Chambers</name></author>
    <summary>About book {n}.</summary>
    <dc:issued xmlns:dc="http://purl.org/dc/terms/">2020</dc:issued>
    <link rel="http://opds-spec.org/image/thumbnail" type="image/jpeg" href="/covers/{n}.jpg"/>
    <link rel="http://opds-spec.org/acquisition" type="application/x-mobipocket-ebook" href="/get/{n}.mobi"/>
    <link rel="http://opds-spec.org/acquisition" type="application/epub+zip" href="/get/{n}.epub" length="11"/>
  </entry>"#
    )
}

fn new_feed(from: usize, to: usize, next: Option<&str>) -> String {
    let entries: String = (from..=to).map(book_entry).collect();
    let next = next
        .map(|n| format!(r#"<link rel="next" type="application/atom+xml" href="{n}"/>"#))
        .unwrap_or_default();
    format!(
        r#"<feed xmlns="http://www.w3.org/2005/Atom"><id>urn:new</id><title>New</title>{next}{entries}</feed>"#
    )
}

fn signed_in(server: &mut ServerGuard) -> OpdsSource {
    server
        .mock("GET", "/opds")
        .match_header("authorization", BASIC)
        .with_header("content-type", "application/atom+xml;profile=opds-catalog")
        .with_body(root_feed())
        .create();
    let source = OpdsSource::new(
        &format!("{}/opds", server.url()),
        client(),
        Arc::new(MemoryStore::default()),
    )
    .unwrap();
    source
        .sign_in("ann", &Secret::new("secret"), "test")
        .unwrap();
    source
}

#[test]
fn protected_catalog_check_and_sign_in() {
    let mut server = Server::new();
    server
        .mock("GET", "/opds")
        .match_header("authorization", Matcher::Missing)
        .with_status(401)
        .with_header("www-authenticate", "Basic realm=\"books\"")
        .create();
    server
        .mock("GET", "/opds")
        .match_header("authorization", "Basic YW5uOndyb25n")
        .with_status(401)
        .create();
    server
        .mock("GET", "/opds")
        .match_header("authorization", BASIC)
        .with_body(root_feed())
        .create();
    let store = Arc::new(MemoryStore::default());
    let url = format!("{}/opds", server.url());
    let source = OpdsSource::new(&url, client(), store.clone()).unwrap();
    assert_eq!(source.kind(), SourceKind::Opds);
    let status = source.check_server().unwrap();
    assert!(!status.needs_setup);

    let wrong = source.sign_in("ann", &Secret::new("wrong"), "test");
    assert!(matches!(wrong, Err(Error::Unauthorized(m)) if m.contains("Wrong")));
    let anon = source.sign_in("", &Secret::default(), "test");
    assert!(matches!(anon, Err(Error::Unauthorized(m)) if m.contains("needs a username")));

    source
        .sign_in("ann", &Secret::new("secret"), "test")
        .unwrap();
    let key = source.store_key().unwrap();
    assert!(key.starts_with("opds ") && key.ends_with(" ann"));
    // The password is in the secure store, and only there.
    assert!(
        store
            .get(&key)
            .unwrap()
            .unwrap()
            .expose()
            .contains("secret")
    );
    let dbg = format!("{source:?}");
    assert!(!dbg.contains("\"secret\"") && dbg.contains("[redacted]"));

    // Restored after a restart, it signs in with the saved password.
    let again = OpdsSource::restore(&url, client(), store.clone(), &key).unwrap();
    let libs = again.libraries().unwrap();
    assert_eq!(libs.len(), 2);
    assert_eq!(libs[0].name, "New books");
    assert_eq!(libs[0].description, "The latest additions");

    again.sign_out().unwrap();
    assert!(store.get(&key).unwrap().is_none());
    assert!(!again.has_session());
}

#[test]
fn anonymous_catalog() {
    let mut server = Server::new();
    server
        .mock("GET", "/catalog.xml")
        .match_header("authorization", Matcher::Missing)
        .with_body(new_feed(1, 2, None))
        .create();
    let source = OpdsSource::new(
        &format!("{}/catalog.xml", server.url()),
        client(),
        Arc::new(MemoryStore::default()),
    )
    .unwrap();
    assert!(source.allows_anonymous());
    source.sign_in("", &Secret::default(), "test").unwrap();
    assert!(source.store_key().unwrap().ends_with("(anonymous)"));
    assert_eq!(source.account().unwrap().name(), "Guest");
    // A root that lists books is one library.
    let libs = source.libraries().unwrap();
    assert_eq!(libs.len(), 1);
    assert_eq!(libs[0].id, "root");
    let page = source.items("root", &Browse::All, 0, 10).unwrap();
    assert_eq!(page.items.len(), 2);
}

#[test]
fn paging_details_cover_and_download() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    server
        .mock("GET", "/opds/new")
        .match_header("authorization", BASIC)
        .with_body(new_feed(1, 3, Some("/opds/new?page=2")))
        .create();
    server
        .mock("GET", "/opds/new?page=2")
        .match_header("authorization", BASIC)
        .with_body(new_feed(4, 5, None))
        .create();
    let libs = source.libraries().unwrap();
    let lib = &libs[0].id;

    // The first page: more to come, so the total is at least one more.
    let first = source.items(lib, &Browse::All, 0, 3).unwrap();
    assert_eq!(first.items.len(), 3);
    assert_eq!(first.total, 4);
    let b1 = &first.items[0];
    assert_eq!(b1.title, "Book 1");
    assert_eq!(b1.authors, "Ann Leckie, Becky Chambers");
    assert_eq!(b1.kind, ItemKind::Ebook);
    assert_eq!(b1.ebook_format.as_deref(), Some("epub"));
    assert!(b1.has_cover);
    // The second page follows the `next` link.
    let second = source.items(lib, &Browse::All, 1, 3).unwrap();
    assert_eq!(second.items.len(), 2);
    assert_eq!(second.total, 5);

    let detail = source.item(&b1.id).unwrap();
    assert_eq!(detail.description.as_deref(), Some("About book 1."));
    assert_eq!(detail.published.as_deref(), Some("2020"));
    let file = detail.ebook.unwrap();
    assert!(file.url.ends_with("/get/1.epub"));
    assert_eq!(file.name, "1.epub");
    assert_eq!(file.size, Some(11));

    server
        .mock("GET", "/covers/1.jpg")
        .match_header("authorization", BASIC)
        .with_body([0xFF, 0xD8, 0xFF])
        .create();
    assert_eq!(source.cover(&b1.id).unwrap(), vec![0xFF, 0xD8, 0xFF]);

    server
        .mock("GET", "/get/1.epub")
        .match_header("authorization", BASIC)
        .match_header("range", "bytes=0-8388607")
        .with_status(206)
        .with_header("content-range", "bytes 0-10/11")
        .with_body("hello world")
        .create();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("book.epub");
    source.download(&file, &dest, &|_, _| {}).unwrap();
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "hello world");

    // OPDS has no progress to write: the queue drops it rather than retrying forever.
    assert!(matches!(
        source.progress(&b1.id),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn sections_are_collections() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    server
        .mock("GET", "/opds/comics")
        .with_body(
            r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>Comics</title>
            <entry><title>Saga</title><id>urn:saga</id>
              <link rel="subsection" type="application/atom+xml" href="/opds/comics/saga" thr:count="2" xmlns:thr="http://purl.org/syndication/thread/1.0"/>
            </entry></feed>"#,
        )
        .create();
    server
        .mock("GET", "/opds/comics/saga")
        .with_body(new_feed(7, 8, None))
        .create();
    let libs = source.libraries().unwrap();
    let comics = &libs[1].id;
    // A section that only lists sections says where to look.
    let err = source.items(comics, &Browse::All, 0, 10).unwrap_err();
    assert!(err.to_string().contains("Collections"));
    let groups = source.collections(comics).unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].name, "Saga");
    assert_eq!(groups[0].book_count, Some(2));
    let page = source
        .items(comics, &Browse::Collection(groups[0].id.clone()), 0, 10)
        .unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].title, "Book 7");
}

#[test]
fn opensearch() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    server
        .mock("GET", "/opds/search.xml")
        .with_body(
            r#"<OpenSearchDescription xmlns="http://a9.com/-/spec/opensearch/1.1/">
              <Url type="text/html" template="/html?q={searchTerms}"/>
              <Url type="application/atom+xml" template="/opds/search?q={searchTerms}&amp;page={startPage?}"/>
            </OpenSearchDescription>"#,
        )
        .create();
    server
        .mock("GET", "/opds/search")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("q".into(), "ancillary justice".into()),
            Matcher::UrlEncoded("page".into(), "".into()),
        ]))
        .with_body(new_feed(3, 3, None))
        .create();
    let libs = source.libraries().unwrap();
    let results = source.search(&libs[0].id, "ancillary justice").unwrap();
    assert_eq!(results.items.len(), 1);
    assert_eq!(results.items[0].title, "Book 3");
}

#[test]
fn page_streaming_comics() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    let feed = r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:pse="http://vaemendis.net/opds-pse/ns">
      <title>New</title>
      <entry><title>Issue 1</title><id>urn:issue-1</id>
        <link rel="http://vaemendis.net/opds-pse/stream" type="image/jpeg"
              href="/api/pages/9/{pageNumber}?w={maxWidth}" pse:count="2" pse:lastRead="0"
              pse:lastReadDate="2024-05-01T12:00:00Z"/>
      </entry></feed>"#;
    server.mock("GET", "/opds/new").with_body(feed).create();
    for (page, body) in [("0", vec![0x89, b'P', b'N', b'G']), ("1", vec![0xFF, 0xD8])] {
        server
            .mock("GET", format!("/api/pages/9/{page}").as_str())
            .match_query(Matcher::UrlEncoded("w".into(), "1600".into()))
            .match_header("authorization", BASIC)
            .with_body(body)
            .create();
    }
    let libs = source.libraries().unwrap();
    let page = source.items(&libs[0].id, &Browse::All, 0, 10).unwrap();
    let issue = &page.items[0];
    assert_eq!(issue.ebook_format.as_deref(), Some("cbz"));
    let detail = source.item(&issue.id).unwrap();
    let p = detail.progress.unwrap();
    assert_eq!(p.ebook_location.as_deref(), Some("1"));
    assert_eq!(p.ebook_progress, Some(0.5));
    assert!(p.last_update_ms > 0);

    let file = detail.ebook.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("issue.cbz");
    source.download(&file, &dest, &|_, _| {}).unwrap();
    let bytes = std::fs::read(&dest).unwrap();
    assert!(bytes.starts_with(b"PK"));
}

#[test]
fn opds2_json() {
    let mut server = Server::new();
    let body = serde_json::json!({
        "metadata": {"title": "Catalog", "numberOfItems": 1},
        "links": [
            {"rel": "self", "href": "/opds2", "type": "application/opds+json"},
            {"rel": "search", "href": "/opds2/search{?query}", "type": "application/opds+json", "templated": true}
        ],
        "navigation": [{"href": "/opds2/new", "title": "New", "type": "application/opds+json"}],
        "publications": [{
            "metadata": {"title": "Moby-Dick", "identifier": "urn:isbn:1",
                         "author": {"name": "Herman Melville"},
                         "belongsTo": {"series": {"name": "Classics", "position": 2}},
                         "description": "A whale."},
            "links": [
                {"rel": "http://opds-spec.org/acquisition/open-access", "href": "/files/moby.epub",
                 "type": "application/epub+zip"},
                {"rel": "http://opds-spec.org/acquisition/open-access", "href": "/files/moby.mp3",
                 "type": "audio/mpeg"}
            ],
            "images": [{"href": "/img/moby.jpg", "type": "image/jpeg", "width": 300}]
        }]
    });
    server
        .mock("GET", "/opds2")
        .with_header("content-type", "application/opds+json")
        .with_body(body.to_string())
        .create();
    server
        .mock("GET", "/opds2/search")
        .match_query(Matcher::UrlEncoded("query".into(), "whale".into()))
        .with_header("content-type", "application/opds+json")
        .with_body(body.to_string())
        .create();
    let source = OpdsSource::new(
        &format!("{}/opds2", server.url()),
        client(),
        Arc::new(MemoryStore::default()),
    )
    .unwrap();
    assert_eq!(source.check_server().unwrap().server_version, "OPDS 2.0");
    source.sign_in("", &Secret::default(), "test").unwrap();
    let libs = source.libraries().unwrap();
    assert_eq!(libs.len(), 2);
    assert_eq!(libs[0].name, "Catalog");
    let page = source.items("root", &Browse::All, 0, 10).unwrap();
    assert_eq!(page.total, 1);
    let moby = &page.items[0];
    assert_eq!(moby.authors, "Herman Melville");
    assert_eq!(moby.series.as_deref(), Some("Classics #2"));
    assert_eq!(moby.kind, ItemKind::Both);
    let detail = source.item(&moby.id).unwrap();
    assert!(detail.ebook.unwrap().url.ends_with("/files/moby.epub"));
    assert_eq!(detail.tracks.len(), 1);
    let session = source.start_playback(&moby.id, "test").unwrap();
    assert_eq!(session.tracks.len(), 1);

    let found = source.search("root", "whale").unwrap();
    assert_eq!(found.items.len(), 1);
}

#[test]
fn not_a_catalog() {
    let mut server = Server::new();
    server
        .mock("GET", "/")
        .with_header("content-type", "text/html")
        .with_body("<html><body>Hello</body></html>")
        .create();
    let source =
        OpdsSource::new(&server.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    let err = source.check_server().unwrap_err();
    assert!(err.to_string().contains("no OPDS catalog"));
}

#[test]
fn credentials_stay_on_the_catalogs_server() {
    let mut server = Server::new();
    let mut other = Server::new();
    let source = signed_in(&mut server);
    let feed = format!(
        r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>New</title>
        <entry><title>Far</title><id>urn:far</id>
          <link rel="http://opds-spec.org/image" href="{0}/c.jpg"/>
          <link rel="http://opds-spec.org/acquisition" type="application/epub+zip" href="{0}/f.epub"/>
        </entry></feed>"#,
        other.url()
    );
    server.mock("GET", "/opds/new").with_body(feed).create();
    let cover = other
        .mock("GET", "/c.jpg")
        .match_header("authorization", Matcher::Missing)
        .with_body("img")
        .create();
    let libs = source.libraries().unwrap();
    let page = source.items(&libs[0].id, &Browse::All, 0, 10).unwrap();
    assert_eq!(source.cover(&page.items[0].id).unwrap(), b"img");
    cover.assert();
}
