//! The Kavita client against a mock Kavita (mockito). JSON shapes follow Kavita's DTOs
//! (`UserDto`, `SeriesDto`, `VolumeDto`, `ChapterDto`, `ProgressDto`); see
//! `echobook_core::kavita`.

use std::sync::Arc;

use echobook_core::credential::{Credential, CredentialKind, account_key};
use echobook_core::echobook::ClientInfo;
use echobook_core::kavita::{KEY_PREFIX, KavitaSource};
use echobook_core::meta::{Compatibility, Platform};
use echobook_core::source::{Browse, ItemKind, LibrarySource, ProgressUpdate};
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

fn base(server: &ServerGuard) -> reqwest::Url {
    reqwest::Url::parse(&format!("{}/", server.url())).unwrap()
}

fn user(token: &str) -> String {
    json!({"id": 1, "username": "ann", "email": "ann@example.com", "roles": ["Login"],
           "token": token, "refreshToken": "refresh-x", "apiKey": "key-1",
           "kavitaVersion": "0.8.6.0"})
    .to_string()
}

/// A saved account whose API key is `key-1`, and a mock that trades it for `jwt-1`.
fn signed_in(server: &mut ServerGuard) -> (KavitaSource, Arc<MemoryStore>, mockito::Mock) {
    let store = Arc::new(MemoryStore::default());
    let key = account_key(KEY_PREFIX, &base(server), "ann");
    let cred = Credential::new("ann", Secret::new("key-1"), CredentialKind::ApiKey);
    store
        .set(&key, &Secret::new(serde_json::to_string(&cred).unwrap()))
        .unwrap();
    let auth = server
        .mock("POST", "/api/Plugin/authenticate")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("apiKey".into(), "key-1".into()),
            Matcher::UrlEncoded("pluginName".into(), "EchoBook".into()),
        ]))
        .with_body(user("jwt-1"))
        .create();
    let source = KavitaSource::restore(&server.url(), client(), store.clone(), &key).unwrap();
    (source, store, auth)
}

fn chapter(
    id: i64,
    volume: i64,
    pages: i64,
    read: i64,
    path: &str,
    format: i64,
) -> serde_json::Value {
    json!({"id": id, "range": "-100000", "number": "-100000", "isSpecial": false, "title": "",
           "titleName": "", "pages": pages, "pagesRead": read, "volumeId": volume,
           "files": [{"id": id * 10, "filePath": path, "pages": pages, "bytes": 11,
                      "format": format, "extension": ".cbz"}],
           "writers": [{"id": 1, "name": "Eiichiro Oda"}],
           "lastReadingProgressUtc": "2024-05-01T10:00:00Z"})
}

fn volumes() -> String {
    json!([
        {"id": 11, "name": "1", "minNumber": 1.0, "seriesId": 7,
         "chapters": [chapter(101, 11, 10, 10, "/manga/One Piece v01.cbz", 1)]},
        {"id": 12, "name": "2", "minNumber": 2.0, "seriesId": 7,
         "chapters": [chapter(102, 12, 20, 5, "/manga/One Piece v02.cbz", 1)]},
    ])
    .to_string()
}

fn series7() -> String {
    json!({"id": 7, "name": "One Piece", "pages": 30, "pagesRead": 15, "format": 1,
           "libraryId": 3, "libraryName": "Manga"})
    .to_string()
}

fn mock_series(server: &mut ServerGuard) -> Vec<mockito::Mock> {
    vec![
        server
            .mock("GET", "/api/Series/7")
            .match_header("authorization", "Bearer jwt-1")
            .with_body(series7())
            .create(),
        server
            .mock("GET", "/api/Series/volumes")
            .match_query(Matcher::UrlEncoded("seriesId".into(), "7".into()))
            .with_body(volumes())
            .create(),
    ]
}

#[test]
fn password_sign_in_keeps_only_the_api_key() {
    let mut server = Server::new();
    let login = server
        .mock("POST", "/api/Account/login")
        .match_body(Matcher::Json(
            json!({"username": "ann", "password": "hunter2"}),
        ))
        .with_body(user("jwt-1"))
        .create();
    let store = Arc::new(MemoryStore::default());
    let source =
        KavitaSource::new(&format!("{}/api", server.url()), client(), store.clone()).unwrap();
    assert_eq!(source.server_url(), base(&server).to_string());
    source
        .sign_in(" ann ", &Secret::new("hunter2"), "desk")
        .unwrap();
    login.assert();
    let key = source.store_key().unwrap();
    assert_eq!(key, account_key(KEY_PREFIX, &base(&server), "ann"));
    let saved = store.get(&key).unwrap().unwrap();
    assert!(saved.expose().contains("key-1"));
    assert!(saved.expose().contains("apikey"));
    assert!(!saved.expose().contains("hunter2"));
    assert!(!saved.expose().contains("jwt-1"));
    assert!(!saved.expose().contains("refresh-x"));
    assert!(!format!("{source:?}").contains("key-1"));
    assert!(!format!("{source:?}").contains("jwt-1"));

    // The JWT from the login is used without another authenticate.
    let libs = server
        .mock("GET", "/api/Library/libraries")
        .match_header("authorization", "Bearer jwt-1")
        .with_body("[]")
        .create();
    assert!(source.libraries().unwrap().is_empty());
    libs.assert();

    let wrong = server
        .mock("POST", "/api/Account/login")
        .with_status(401)
        .with_body("\"Your credentials are not correct\"")
        .create();
    let again =
        KavitaSource::new(&server.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    assert_eq!(
        again
            .sign_in("ann", &Secret::new("nope"), "desk")
            .unwrap_err(),
        Error::Unauthorized("Wrong username or password.".into())
    );
    wrong.assert();
}

#[test]
fn api_key_sign_in() {
    let mut server = Server::new();
    let auth = server
        .mock("POST", "/api/Plugin/authenticate")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("apiKey".into(), "key-1".into()),
            Matcher::UrlEncoded("pluginName".into(), "EchoBook".into()),
        ]))
        .with_body(user("jwt-1"))
        .create();
    let store = Arc::new(MemoryStore::default());
    let source = KavitaSource::new(&server.url(), client(), store.clone()).unwrap();
    assert!(source.supports_api_key());
    assert_eq!(
        source.sign_in_with_key(&Secret::new(" key-1 ")).unwrap(),
        "ann"
    );
    auth.assert();
    let saved = store.get(&source.store_key().unwrap()).unwrap().unwrap();
    assert!(saved.expose().contains("key-1"));
    assert!(!saved.expose().contains("jwt-1"));

    let refused = server
        .mock("POST", "/api/Plugin/authenticate")
        .match_query(Matcher::UrlEncoded("apiKey".into(), "bad".into()))
        .with_status(401)
        .create();
    let other =
        KavitaSource::new(&server.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    assert!(matches!(
        other.sign_in_with_key(&Secret::new("bad")),
        Err(Error::Unauthorized(_))
    ));
    refused.assert();

    source.sign_out().unwrap();
    assert!(!source.has_session());
    assert!(
        store
            .get(&account_key(KEY_PREFIX, &base(&server), "ann"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_401_gets_a_fresh_token_once() {
    let mut server = Server::new();
    let login = server
        .mock("POST", "/api/Account/login")
        .with_body(user("jwt-old"))
        .create();
    let store = Arc::new(MemoryStore::default());
    let source = KavitaSource::new(&server.url(), client(), store.clone()).unwrap();
    source.sign_in("ann", &Secret::new("pw"), "desk").unwrap();
    login.assert();

    let stale = server
        .mock("GET", "/api/Library/libraries")
        .match_header("authorization", "Bearer jwt-old")
        .with_status(401)
        .create();
    let auth = server
        .mock("POST", "/api/Plugin/authenticate")
        .match_query(Matcher::UrlEncoded("apiKey".into(), "key-1".into()))
        .with_body(user("jwt-new"))
        .expect_at_least(1)
        .create();
    let fresh = server
        .mock("GET", "/api/Library/libraries")
        .match_header("authorization", "Bearer jwt-new")
        .with_body(json!([{"id": 3, "name": "Manga", "type": 0}]).to_string())
        .create();
    let libs = source.libraries().unwrap();
    assert_eq!(libs[0].name, "Manga");
    stale.assert();
    auth.assert();
    fresh.assert();

    // A second 401 in a row ends the session and forgets the key.
    let refused = server
        .mock("GET", "/api/Collection")
        .with_status(401)
        .expect(2)
        .create();
    assert_eq!(source.collections("3").unwrap_err(), Error::SignInRequired);
    refused.assert();
    auth.assert();
    assert!(!source.has_session());
    assert!(store.get(&source.store_key().unwrap()).unwrap().is_none());
}

#[test]
fn server_check() {
    let mut server = Server::new();
    let m = server
        .mock("GET", "/api/Admin/exists")
        .with_body("false")
        .create();
    let source =
        KavitaSource::new(&server.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    let st = source.check_server().unwrap();
    assert!(st.needs_setup);
    assert_eq!(st.compatibility, Compatibility::Ok);
    m.assert();

    let mut other = Server::new();
    let html = other
        .mock("GET", "/api/Admin/exists")
        .with_body("<!doctype html><html></html>")
        .create();
    let source =
        KavitaSource::new(&other.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    assert_eq!(
        source.check_server().unwrap_err().to_string(),
        "There's no Kavita server at this address."
    );
    html.assert();
}

#[test]
fn libraries_and_a_library() {
    let mut server = Server::new();
    let (source, _, _auth) = signed_in(&mut server);
    let m = server
        .mock("GET", "/api/Library/libraries")
        .match_header("authorization", "Bearer jwt-1")
        .with_body(
            json!([{"id": 3, "name": "Manga", "type": 0}, {"id": 4, "name": "Books", "type": 2}])
                .to_string(),
        )
        .expect(2)
        .create();
    let libs = source.libraries().unwrap();
    assert_eq!(libs.len(), 2);
    assert_eq!((libs[1].id.as_str(), libs[1].name.as_str()), ("4", "Books"));
    assert_eq!(libs[1].description, "Books");
    assert_eq!(source.library("3").unwrap().name, "Manga");
    m.assert();
}

#[test]
fn series_pages_use_the_pagination_header() {
    let mut server = Server::new();
    let (source, _, _auth) = signed_in(&mut server);
    let m = server
        .mock("POST", "/api/Series/all-v2")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("PageNumber".into(), "2".into()),
            Matcher::UrlEncoded("PageSize".into(), "2".into()),
        ]))
        .match_body(Matcher::PartialJson(json!({
            "statements": [{"comparison": 0, "field": 19, "value": "3"}],
            "combination": 1
        })))
        .with_header(
            "Pagination",
            r#"{"currentPage":2,"itemsPerPage":2,"totalItems":5,"totalPages":3}"#,
        )
        .with_body(
            json!([
                {"id": 7, "name": "One Piece", "format": 1, "libraryId": 3},
                {"id": 8, "name": "A Novel", "format": 3, "libraryId": 3}
            ])
            .to_string(),
        )
        .create();
    let page = source.items("3", &Browse::All, 1, 2).unwrap();
    m.assert();
    assert_eq!(page.total, 5);
    assert_eq!(page.items[0].id, "s7");
    assert_eq!(page.items[0].library_id, "3");
    assert_eq!(page.items[0].ebook_format.as_deref(), Some("cbz"));
    assert_eq!(page.items[0].kind, ItemKind::Ebook);
    assert_eq!(page.items[1].ebook_format.as_deref(), Some("epub"));
}

#[test]
fn a_series_lists_its_chapters() {
    let mut server = Server::new();
    let (source, _, _auth) = signed_in(&mut server);
    let mocks = mock_series(&mut server);
    let page = source
        .items("3", &Browse::Series("s7".into()), 0, 10)
        .unwrap();
    assert_eq!(page.total, 2);
    let ids: Vec<_> = page.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["c101", "c102"]);
    assert_eq!(page.items[1].title, "Volume 2");
    assert_eq!(page.items[1].series.as_deref(), Some("One Piece"));
    assert_eq!(page.items[1].authors, "Eiichiro Oda");
    for m in mocks {
        m.assert();
    }
}

#[test]
fn a_series_opens_its_first_unread_chapter() {
    let mut server = Server::new();
    let (source, _, _auth) = signed_in(&mut server);
    let mocks = mock_series(&mut server);
    let meta = server
        .mock("GET", "/api/Series/metadata")
        .match_query(Matcher::UrlEncoded("seriesId".into(), "7".into()))
        .with_body(
            json!({"summary": "Pirates.", "writers": [{"name": "Eiichiro Oda"}],
                   "publishers": [{"name": "Shueisha"}], "releaseYear": 1997})
            .to_string(),
        )
        .create();
    let d = source.item("s7").unwrap();
    meta.assert();
    for m in mocks {
        m.assert();
    }
    assert_eq!(d.summary.id, "s7");
    assert_eq!(d.summary.title, "One Piece");
    assert_eq!(d.summary.authors, "Eiichiro Oda");
    assert_eq!(
        d.description.as_deref(),
        Some("Pirates.\n\nOpens Volume 2.")
    );
    assert_eq!(d.publisher.as_deref(), Some("Shueisha"));
    assert_eq!(d.published.as_deref(), Some("1997"));
    let ebook = d.ebook.unwrap();
    assert_eq!(ebook.url, "api/Download/chapter?chapterId=102");
    assert_eq!(ebook.name, "One Piece v02.cbz");
    assert_eq!(ebook.extension(), "cbz");
    assert_eq!(ebook.size, Some(11));
    let p = d.progress.unwrap();
    assert_eq!(p.item_id, "s7");
    assert_eq!(p.ebook_location.as_deref(), Some("6"));
    assert_eq!(p.ebook_progress, Some(0.25));
    assert!(!p.finished);
    assert!(p.last_update_ms > 0);
}

#[test]
fn progress_is_read_and_written_on_the_chapter() {
    let mut server = Server::new();
    let (source, _, _auth) = signed_in(&mut server);
    let for_chapter = server
        .mock("GET", "/api/Search/series-for-chapter")
        .match_query(Matcher::UrlEncoded("chapterId".into(), "102".into()))
        .with_body(series7())
        .expect(2)
        .create();
    let vols = server
        .mock("GET", "/api/Series/volumes")
        .match_query(Matcher::UrlEncoded("seriesId".into(), "7".into()))
        .with_body(volumes())
        .expect(2)
        .create();
    let get = server
        .mock("GET", "/api/Reader/get-progress")
        .match_query(Matcher::UrlEncoded("chapterId".into(), "102".into()))
        .with_body(
            json!({"volumeId": 12, "chapterId": 102, "pageNum": 9, "seriesId": 7,
                   "libraryId": 3, "lastModifiedUtc": "2024-05-01T10:00:00.250Z"})
            .to_string(),
        )
        .create();
    let p = source.progress("c102").unwrap().unwrap();
    get.assert();
    assert_eq!(p.item_id, "c102");
    assert_eq!(p.ebook_location.as_deref(), Some("10"));
    assert_eq!(p.ebook_progress, Some(0.45));
    assert_eq!(p.last_update_ms % 1000, 250);

    let post = server
        .mock("POST", "/api/Reader/progress")
        .match_header("authorization", "Bearer jwt-1")
        .match_body(Matcher::Json(json!({
            "volumeId": 12, "chapterId": 102, "pageNum": 14, "seriesId": 7,
            "libraryId": 3, "bookScrollId": null
        })))
        .with_body("")
        .create();
    source
        .update_progress(
            "c102",
            &ProgressUpdate {
                ebook_location: Some("15".into()),
                ebook_progress: Some(0.7),
                changed_ms: 1,
                ..Default::default()
            },
        )
        .unwrap();
    post.assert();
    for_chapter.assert();
    vols.assert();

    // A series id writes to the chapter its detail opens; finished means every page.
    let mocks = mock_series(&mut server);
    let done = server
        .mock("POST", "/api/Reader/progress")
        .match_body(Matcher::PartialJson(
            json!({"chapterId": 102, "pageNum": 20}),
        ))
        .with_body("")
        .create();
    source
        .update_progress(
            "s7",
            &ProgressUpdate {
                finished: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    done.assert();
    for m in mocks {
        m.assert();
    }
}

#[test]
fn covers_send_the_api_key() {
    let mut server = Server::new();
    let (source, _, _auth) = signed_in(&mut server);
    let m = server
        .mock("GET", "/api/Image/series-cover")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("seriesId".into(), "7".into()),
            Matcher::UrlEncoded("apiKey".into(), "key-1".into()),
        ]))
        .with_body([0xff, 0xd8, 0xff])
        .create();
    assert_eq!(source.cover("s7").unwrap(), vec![0xff, 0xd8, 0xff]);
    m.assert();
    let c = server
        .mock("GET", "/api/Image/chapter-cover")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("chapterId".into(), "102".into()),
            Matcher::UrlEncoded("apiKey".into(), "key-1".into()),
        ]))
        .with_body([1, 2])
        .create();
    assert_eq!(source.cover("c102").unwrap(), vec![1, 2]);
    c.assert();
}

#[test]
fn downloads_write_the_file() {
    let mut server = Server::new();
    let (source, _, auth) = signed_in(&mut server);
    let m = server
        .mock("GET", "/api/Download/chapter")
        .match_query(Matcher::UrlEncoded("chapterId".into(), "102".into()))
        .match_header("authorization", "Bearer jwt-1")
        .with_body("hello world")
        .create();
    let file = echobook_core::source::MediaFile {
        id: "c102".into(),
        name: "One Piece v02.cbz".into(),
        url: "api/Download/chapter?chapterId=102".into(),
        mime: None,
        size: Some(11),
        duration_secs: 0.0,
        start_secs: 0.0,
    };
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("book.cbz");
    source.download(&file, &dest, &|_, _| {}).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"hello world");
    m.assert();
    auth.assert();

    let denied = server
        .mock("GET", "/api/Download/chapter")
        .match_query(Matcher::UrlEncoded("chapterId".into(), "5".into()))
        .with_status(403)
        .create();
    let mut no = file.clone();
    no.url = "api/Download/chapter?chapterId=5".into();
    let err = source
        .download(&no, &dir.path().join("no.cbz"), &|_, _| {})
        .unwrap_err();
    assert!(err.to_string().contains("allowed to download"), "{err}");
    denied.assert();
}

#[test]
fn unsafe_ids_are_refused() {
    let mut server = Server::new();
    let (source, _, auth) = signed_in(&mut server);
    for id in ["s../1", "c1/../2", "../s1", "s1?x=1", "", "7"] {
        assert!(source.item(id).is_err(), "{id}");
        assert!(source.cover(id).is_err(), "{id}");
        assert!(source.progress(id).is_err(), "{id}");
    }
    assert!(source.items("../3", &Browse::All, 0, 10).is_err());
    assert!(
        source
            .items("3", &Browse::Series("s../7".into()), 0, 10)
            .is_err()
    );
    assert!(source.library("3/../4").is_err());
    assert!(!auth.matched());
}
