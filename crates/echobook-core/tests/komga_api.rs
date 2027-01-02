//! The Komga client against a mock Komga (mockito). JSON shapes follow Komga 1.x's DTOs; see
//! `echobook_core::komga`.

use std::sync::Arc;

use echobook_core::credential::{Credential, CredentialKind, account_key};
use echobook_core::echobook::ClientInfo;
use echobook_core::komga::{KEY_PREFIX, KomgaSource};
use echobook_core::meta::Platform;
use echobook_core::source::{Browse, ItemKind, LibrarySource, ProgressUpdate};
use echobook_core::store::{MemoryStore, SecretStore};
use echobook_core::{Error, Secret};
use mockito::{Matcher, Server, ServerGuard};
use serde_json::json;

const BASIC: &str = "Basic YW5uQGV4YW1wbGUuY29tOnB3"; // ann@example.com:pw
const EMAIL: &str = "ann@example.com";

fn client() -> ClientInfo {
    ClientInfo {
        platform: Platform::Desktop,
        version: "0.1.0".into(),
    }
}

fn base(server: &ServerGuard) -> reqwest::Url {
    reqwest::Url::parse(&format!("{}/", server.url())).unwrap()
}

/// A source with a saved email and password.
fn signed_in(server: &ServerGuard) -> (KomgaSource, Arc<MemoryStore>, String) {
    let store = Arc::new(MemoryStore::default());
    let key = account_key(KEY_PREFIX, &base(server), EMAIL);
    let cred = Credential::new(EMAIL, Secret::new("pw"), CredentialKind::Password);
    store
        .set(&key, &Secret::new(serde_json::to_string(&cred).unwrap()))
        .unwrap();
    let source = KomgaSource::restore(&server.url(), client(), store.clone(), &key).unwrap();
    (source, store, key)
}

fn me() -> String {
    json!({"id": "U1", "email": EMAIL, "roles": ["USER", "FILE_DOWNLOAD"],
           "sharedAllLibraries": true, "sharedLibrariesIds": [],
           "labelsAllow": [], "labelsExclude": []})
    .to_string()
}

fn book(id: &str, title: &str, media_type: &str, profile: &str) -> serde_json::Value {
    json!({
        "id": id, "seriesId": "S1", "seriesTitle": "Saga", "libraryId": "L1",
        "name": "Saga 001", "url": "Saga 001.cbz", "number": 1,
        "created": "2024-01-01T00:00:00Z", "lastModified": "2024-01-01T00:00:00Z",
        "fileLastModified": "2024-01-01T00:00:00Z", "sizeBytes": 11, "size": "11 B",
        "media": {"status": "READY", "mediaType": media_type, "pagesCount": 40,
                  "comment": "", "epubDivinaCompatible": false, "epubIsKepub": false,
                  "mediaProfile": profile},
        "metadata": {"title": title, "summary": "A war story.", "number": "1",
                     "numberSort": 1.0, "releaseDate": "2012-03-14",
                     "authors": [{"name": "Fiona Staples", "role": "penciller"},
                                 {"name": "Brian K. Vaughan", "role": "writer"}],
                     "tags": [], "isbn": "", "links": []},
        "deleted": false, "fileHash": "", "oneshot": false
    })
}

fn page(content: Vec<serde_json::Value>, total: usize) -> String {
    json!({"content": content, "totalElements": total, "totalPages": 1, "number": 0,
           "size": 20, "first": true, "last": true, "empty": false})
    .to_string()
}

#[test]
fn check_server_reads_the_claim() {
    let mut server = Server::new();
    server
        .mock("GET", "/api/v1/claim")
        .with_body(r#"{"isClaimed": false}"#)
        .create();
    let source = KomgaSource::new(
        &format!("{}/api/v1", server.url()),
        client(),
        Arc::new(MemoryStore::default()),
    )
    .unwrap();
    assert_eq!(source.server_url(), format!("{}/", server.url()));
    let st = source.check_server().unwrap();
    assert!(st.needs_setup);
    assert_eq!(st.server_version, "");

    let mut other = Server::new();
    other
        .mock("GET", "/api/v1/claim")
        .with_body("<html>hello</html>")
        .create();
    let source =
        KomgaSource::new(&other.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    let err = source.check_server().unwrap_err();
    assert!(err.to_string().contains("no Komga server"), "{err}");
}

#[test]
fn version_comes_from_actuator_for_admins() {
    let mut server = Server::new();
    server
        .mock("GET", "/api/v1/claim")
        .with_body(r#"{"isClaimed": true}"#)
        .create();
    server
        .mock("GET", "/actuator/info")
        .match_header("authorization", BASIC)
        .with_body(r#"{"build": {"version": "1.21.2"}}"#)
        .create();
    let (source, _, _) = signed_in(&server);
    let st = source.check_server().unwrap();
    assert!(!st.needs_setup);
    assert_eq!(st.server_version, "1.21.2");
}

#[test]
fn password_sign_in_uses_basic_auth_and_is_saved() {
    let mut server = Server::new();
    let ok = server
        .mock("GET", "/api/v2/users/me")
        .match_header("authorization", BASIC)
        .with_body(me())
        .create();
    server
        .mock("GET", "/api/v2/users/me")
        .match_header("authorization", "Basic YW5uQGV4YW1wbGUuY29tOmJhZA==")
        .with_status(401)
        .create();
    let store = Arc::new(MemoryStore::default());
    let source = KomgaSource::new(&server.url(), client(), store.clone()).unwrap();

    let err = source
        .sign_in(EMAIL, &Secret::new("bad"), "Desk")
        .unwrap_err();
    assert_eq!(err, Error::Unauthorized("Wrong email or password.".into()));
    assert!(!source.has_session());

    source.sign_in(EMAIL, &Secret::new("pw"), "Desk").unwrap();
    ok.assert();
    let key = source.store_key().unwrap();
    assert_eq!(key, account_key(KEY_PREFIX, &base(&server), EMAIL));
    let saved = store.get(&key).unwrap().unwrap();
    let cred: Credential = serde_json::from_str(saved.expose()).unwrap();
    assert_eq!(cred.kind, CredentialKind::Password);
    assert_eq!(cred.secret.expose(), "pw");
    assert!(!format!("{source:?}").contains("\"pw\""));

    let account = source.account().unwrap();
    assert_eq!(account.email.as_deref(), Some(EMAIL));
}

#[test]
fn api_key_goes_in_its_header() {
    let mut server = Server::new();
    server
        .mock("GET", "/api/v2/users/me")
        .match_header("x-api-key", "k-123")
        .match_header("authorization", Matcher::Missing)
        .with_body(me())
        .expect(1)
        .create();
    let libs = server
        .mock("GET", "/api/v1/libraries")
        .match_header("x-api-key", "k-123")
        .with_body(r#"[{"id": "L1", "name": "Comics", "unavailable": false}]"#)
        .create();
    let source =
        KomgaSource::new(&server.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    assert!(source.supports_api_key());
    assert_eq!(
        source.sign_in_with_key(&Secret::new(" k-123 ")).unwrap(),
        EMAIL
    );
    assert_eq!(source.libraries().unwrap()[0].name, "Comics");
    libs.assert();
}

#[test]
fn a_later_401_forgets_the_sign_in() {
    let mut server = Server::new();
    server
        .mock("GET", "/api/v1/libraries")
        .with_status(401)
        .create();
    let (source, store, key) = signed_in(&server);
    assert!(source.has_session());
    assert_eq!(source.libraries().unwrap_err(), Error::SignInRequired);
    assert!(!source.has_session());
    assert!(store.get(&key).unwrap().is_none());
}

#[test]
fn libraries_and_book_pages() {
    let mut server = Server::new();
    server
        .mock("GET", "/api/v1/libraries")
        .match_header("authorization", BASIC)
        .with_body(r#"[{"id": "L1", "name": "Comics", "root": "", "unavailable": false}]"#)
        .create();
    server
        .mock("GET", "/api/v1/libraries/L1")
        .with_body(r#"{"id": "L1", "name": "Comics"}"#)
        .create();
    let books = server
        .mock("GET", "/api/v1/books")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("library_id".into(), "L1".into()),
            Matcher::UrlEncoded("page".into(), "2".into()),
            Matcher::UrlEncoded("size".into(), "10".into()),
            Matcher::UrlEncoded("sort".into(), "metadata.title,asc".into()),
        ]))
        .with_body(page(
            vec![
                book("B1", "Chapter One", "application/zip", "DIVINA"),
                book(
                    "B2",
                    "Old",
                    "application/x-rar-compressed; version=4",
                    "DIVINA",
                ),
            ],
            42,
        ))
        .create();
    let (source, _, _) = signed_in(&server);
    let libs = source.libraries().unwrap();
    assert_eq!(
        (libs[0].id.as_str(), libs[0].name.as_str()),
        ("L1", "Comics")
    );
    assert_eq!(source.library("L1").unwrap().name, "Comics");

    let p = source.items("L1", &Browse::All, 2, 10).unwrap();
    books.assert();
    assert_eq!(p.total, 42);
    let b = &p.items[0];
    assert_eq!(b.id, "B1");
    assert_eq!(b.title, "Chapter One");
    assert_eq!(b.authors, "Brian K. Vaughan");
    assert_eq!(b.series.as_deref(), Some("Saga #1"));
    assert_eq!(b.kind, ItemKind::Ebook);
    assert_eq!(b.ebook_format.as_deref(), Some("cbz"));
    assert!(b.has_cover);
    assert_eq!(p.items[1].ebook_format, None, "CBR can't be read");
}

#[test]
fn series_read_lists_and_authors() {
    let mut server = Server::new();
    let sb = server
        .mock("GET", "/api/v1/series/S1/books")
        .match_query(Matcher::UrlEncoded("page".into(), "0".into()))
        .with_body(page(
            vec![book("B1", "One", "application/zip", "DIVINA")],
            1,
        ))
        .create();
    server
        .mock("GET", "/api/v1/series")
        .match_query(Matcher::UrlEncoded("library_id".into(), "L1".into()))
        .with_body(page(
            vec![json!({"id": "S1", "name": "saga", "booksCount": 54,
                        "metadata": {"title": "Saga", "summary": ""}})],
            1,
        ))
        .create();
    server
        .mock("GET", "/api/v1/readlists")
        .match_query(Matcher::UrlEncoded("library_id".into(), "L1".into()))
        .with_body(page(
            vec![json!({"id": "R1", "name": "Best of", "summary": "Picks",
                        "ordered": true, "bookIds": ["B1", "B2"], "filtered": false})],
            1,
        ))
        .create();
    let rl = server
        .mock("GET", "/api/v1/readlists/R1/books")
        .match_query(Matcher::Any)
        .with_body(page(
            vec![book("B1", "One", "application/zip", "DIVINA")],
            1,
        ))
        .create();
    server
        .mock("GET", "/api/v2/authors")
        .match_query(Matcher::UrlEncoded("role".into(), "writer".into()))
        .with_body(page(
            vec![json!({"name": "Brian K. Vaughan", "role": "writer"})],
            1,
        ))
        .create();
    let by_author = server
        .mock("POST", "/api/v1/books/list")
        .match_query(Matcher::Any)
        .match_body(Matcher::Json(json!({"condition": {"allOf": [
            {"libraryId": {"operator": "is", "value": "L1"}},
            {"author": {"operator": "is", "value": {"name": "Brian K. Vaughan"}}}
        ]}})))
        .with_body(page(
            vec![book("B1", "One", "application/zip", "DIVINA")],
            1,
        ))
        .create();
    let (source, _, _) = signed_in(&server);

    let p = source
        .items("L1", &Browse::Series("S1".into()), 0, 20)
        .unwrap();
    sb.assert();
    assert_eq!(p.total, 1);

    let series = source.series("L1").unwrap();
    assert_eq!(series[0].name, "Saga");
    assert_eq!(series[0].book_count, Some(54));

    let lists = source.collections("L1").unwrap();
    assert_eq!(lists[0].name, "Best of");
    assert_eq!(lists[0].book_count, Some(2));
    source
        .items("L1", &Browse::Collection("R1".into()), 0, 20)
        .unwrap();
    rl.assert();

    let authors = source.authors("L1").unwrap();
    assert_eq!(authors[0].id, "Brian K. Vaughan");
    let p = source
        .items("L1", &Browse::Author("Brian K. Vaughan".into()), 0, 20)
        .unwrap();
    by_author.assert();
    assert_eq!(p.items.len(), 1);
}

#[test]
fn search_books_and_series() {
    let mut server = Server::new();
    server
        .mock("GET", "/api/v1/books")
        .match_query(Matcher::UrlEncoded("search".into(), "saga".into()))
        .with_body(page(
            vec![book("B1", "One", "application/zip", "DIVINA")],
            1,
        ))
        .create();
    server
        .mock("GET", "/api/v1/series")
        .match_query(Matcher::UrlEncoded("search".into(), "saga".into()))
        .with_body(page(
            vec![json!({"id": "S1", "metadata": {"title": "Saga"}})],
            1,
        ))
        .create();
    server
        .mock("GET", "/api/v2/authors")
        .match_query(Matcher::Any)
        .with_status(404)
        .create();
    let (source, _, _) = signed_in(&server);
    let r = source.search("L1", " saga ").unwrap();
    assert_eq!(r.items.len(), 1);
    assert_eq!(r.series[0].name, "Saga");
    assert!(r.authors.is_empty());
}

#[test]
fn item_detail_and_progress() {
    let mut server = Server::new();
    let mut b = book("B1", "One", "application/zip", "DIVINA");
    b["readProgress"] = json!({"page": 10, "completed": false,
        "readDate": "2024-03-05T10:20:30Z", "created": "2024-03-05T10:20:30Z",
        "lastModified": "2024-03-05T10:20:30Z", "deviceId": "", "deviceName": ""});
    server
        .mock("GET", "/api/v1/books/B1")
        .with_body(b.to_string())
        .create();
    let mut e = book("B2", "Novel", "application/epub+zip", "EPUB");
    e["readProgress"] = json!({"page": 20, "completed": true,
        "lastModified": "2024-03-05T10:20:30Z"});
    server
        .mock("GET", "/api/v1/books/B2")
        .with_body(e.to_string())
        .create();
    server
        .mock("GET", "/api/v1/books/B3")
        .with_body(
            book(
                "B3",
                "Rar",
                "application/x-rar-compressed; version=5",
                "DIVINA",
            )
            .to_string(),
        )
        .create();
    let (source, _, _) = signed_in(&server);

    let d = source.item("B1").unwrap();
    assert_eq!(d.description.as_deref(), Some("A war story."));
    assert_eq!(d.published.as_deref(), Some("2012-03-14"));
    let f = d.ebook.unwrap();
    assert_eq!(f.url, "api/v1/books/B1/file");
    assert_eq!(f.name, "Saga 001.cbz");
    assert_eq!(f.size, Some(11));
    let p = d.progress.unwrap();
    assert_eq!(p.ebook_location.as_deref(), Some("10"));
    assert_eq!(p.ebook_progress, Some(0.25));
    assert!(!p.finished);
    assert_eq!(p.last_update_ms, 1_709_634_030_000);

    let p = source.progress("B2").unwrap().unwrap();
    assert!(p.finished);
    assert_eq!(p.ebook_location, None, "EPUB positions aren't shared");
    assert_eq!(p.ebook_progress, Some(1.0));

    let d = source.item("B3").unwrap();
    assert!(d.ebook.is_none());
    assert!(d.description.unwrap().contains("CBR"));
    assert_eq!(source.progress("B3").unwrap(), None);
}

#[test]
fn update_progress_sends_pages() {
    let mut server = Server::new();
    server
        .mock("GET", "/api/v1/books/B1")
        .with_body(book("B1", "One", "application/zip", "DIVINA").to_string())
        .create();
    server
        .mock("GET", "/api/v1/books/B2")
        .with_body(book("B2", "Novel", "application/epub+zip", "EPUB").to_string())
        .create();
    let page_patch = server
        .mock("PATCH", "/api/v1/books/B1/read-progress")
        .match_header("authorization", BASIC)
        .match_body(Matcher::Json(json!({"page": 7})))
        .with_status(204)
        .create();
    let done_patch = server
        .mock("PATCH", "/api/v1/books/B1/read-progress")
        .match_body(Matcher::Json(json!({"completed": true})))
        .with_status(204)
        .create();
    let epub_patch = server
        .mock("PATCH", "/api/v1/books/B2/read-progress")
        .match_body(Matcher::Json(json!({"page": 20, "completed": false})))
        .with_status(204)
        .create();
    let (source, _, _) = signed_in(&server);
    source
        .update_progress(
            "B1",
            &ProgressUpdate {
                ebook_location: Some("7".into()),
                ebook_progress: Some(0.9),
                changed_ms: 1,
                ..Default::default()
            },
        )
        .unwrap();
    page_patch.assert();
    source
        .update_progress(
            "B1",
            &ProgressUpdate {
                finished: Some(true),
                changed_ms: 2,
                ..Default::default()
            },
        )
        .unwrap();
    done_patch.assert();
    source
        .update_progress(
            "B2",
            &ProgressUpdate {
                ebook_location: Some("epubcfi(/6/4!/4)".into()),
                ebook_progress: Some(0.5),
                finished: Some(false),
                changed_ms: 3,
                ..Default::default()
            },
        )
        .unwrap();
    epub_patch.assert();
}

#[test]
fn cover_and_download() {
    let mut server = Server::new();
    server
        .mock("GET", "/api/v1/books/B1/thumbnail")
        .match_header("authorization", BASIC)
        .with_body(b"\xff\xd8jpeg")
        .create();
    server
        .mock("GET", "/api/v1/books/B1")
        .with_body(book("B1", "One", "application/zip", "DIVINA").to_string())
        .create();
    let file = server
        .mock("GET", "/api/v1/books/B1/file")
        .match_header("authorization", BASIC)
        .match_header("range", "bytes=0-8388607")
        .with_status(206)
        .with_header("content-range", "bytes 0-10/11")
        .with_body("hello world")
        .create();
    let (source, _, _) = signed_in(&server);
    assert_eq!(source.cover("B1").unwrap(), b"\xff\xd8jpeg");

    let f = source.item("B1").unwrap().ebook.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("b.cbz");
    source.download(&f, &dest, &|_, _| {}).unwrap();
    file.assert();
    assert_eq!(std::fs::read(&dest).unwrap(), b"hello world");
}

#[test]
fn bad_ids_are_refused_without_a_request() {
    let server = Server::new();
    let (source, _, _) = signed_in(&server);
    for id in ["../x", "", "a/b", "a?b"] {
        assert!(matches!(
            source.item(id),
            Err(Error::Api { status: 404, .. })
        ));
        assert!(source.cover(id).is_err());
        assert!(
            source
                .update_progress(id, &ProgressUpdate::default())
                .is_err()
        );
        assert!(source.items(id, &Browse::All, 0, 10).is_err());
        assert!(
            source
                .items("L1", &Browse::Series(id.into()), 0, 10)
                .is_err()
        );
    }
}
