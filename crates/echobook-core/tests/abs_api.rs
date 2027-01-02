//! The Audiobookshelf client against a mock ABS (mockito). JSON shapes follow ABS 3.0.1's
//! `toOldJSON*` output; see `echobook_core::abs`.
//!
//! The last test runs against a real server and is ignored by default:
//! `ECHOBOOK_ABS_URL=… ECHOBOOK_ABS_USER=… ECHOBOOK_ABS_PASSWORD=… cargo test -p echobook-core
//! --test abs_api -- --ignored` (or `ECHOBOOK_ABS_API_KEY` instead of the user and password).

use std::sync::Arc;

use echobook_core::abs::{self, AudiobookshelfSource};
use echobook_core::echobook::ClientInfo;
use echobook_core::meta::{Compatibility, Platform};
use echobook_core::progress::{self, Sent};
use echobook_core::source::{
    Browse, ItemKind, LibrarySource, ListenSync, ProgressUpdate, SourceKind,
};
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

fn status(version: &str) -> String {
    json!({"app": "audiobookshelf", "serverVersion": version, "isInit": true,
           "language": "en-us", "authMethods": ["local"], "authFormData": {}})
    .to_string()
}

fn login_body(access: &str, refresh: &str) -> String {
    json!({
        "user": {"id": "usr_1", "username": "ann", "type": "user",
                 "accessToken": access, "refreshToken": refresh,
                 "mediaProgress": [], "bookmarks": []},
        "userDefaultLibraryId": "lib_books",
        "serverSettings": {}, "ereaderDevices": [], "Source": "docker"
    })
    .to_string()
}

fn signed_in(server: &ServerGuard) -> (AudiobookshelfSource, Arc<MemoryStore>) {
    let store = Arc::new(MemoryStore::default());
    let key = abs::account_key(&abs::normalize_url(&server.url()).unwrap(), "ann");
    store.set(&key, &Secret::new("refresh-1")).unwrap();
    let source =
        AudiobookshelfSource::restore(&server.url(), client(), store.clone(), &key).unwrap();
    (source, store)
}

/// A mock that answers the refresh with `access`, as the first authenticated call needs.
fn refresh_mock(server: &mut ServerGuard, access: &str) -> mockito::Mock {
    server
        .mock("POST", "/auth/refresh")
        .match_header("x-refresh-token", "refresh-1")
        .with_body(login_body(access, "refresh-2"))
        .create()
}

fn book_item(id: &str, title: &str) -> serde_json::Value {
    json!({
        "id": id, "libraryId": "lib_books", "mediaType": "book",
        "media": {"metadata": {"title": title, "authorName": "Ann Leckie",
                               "narratorName": "Adjoa Andoh", "seriesName": "Imperial Radch #1"},
                  "coverPath": "/metadata/items/x/cover.jpg", "duration": 3600.5,
                  "numTracks": 2, "ebookFormat": "epub"}
    })
}

#[test]
fn status_check_and_version_gate() {
    let mut server = Server::new();
    let m = server
        .mock("GET", "/status")
        .with_body(status("3.0.1"))
        .create();
    let source =
        AudiobookshelfSource::new(&server.url(), client(), Arc::new(MemoryStore::default()))
            .unwrap();
    let st = source.check_server().unwrap();
    assert_eq!(st.server_version, "3.0.1");
    assert_eq!(st.compatibility, Compatibility::Ok);
    assert!(!st.needs_setup);
    m.assert();
    assert_eq!(
        abs::detect(&server.url(), &client()).unwrap(),
        SourceKind::Audiobookshelf
    );

    let mut old = Server::new();
    old.mock("GET", "/status")
        .with_body(status("2.17.0"))
        .create();
    let source =
        AudiobookshelfSource::new(&old.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    match source.check_server().unwrap().compatibility {
        Compatibility::ServerTooOld { found, minimum, .. } => {
            assert_eq!(found, "2.17.0");
            assert_eq!(minimum, abs::MIN_VERSION);
        }
        other => panic!("expected too old, got {other:?}"),
    }

    let mut other = Server::new();
    other.mock("GET", "/status").with_status(404).create();
    let source =
        AudiobookshelfSource::new(&other.url(), client(), Arc::new(MemoryStore::default()))
            .unwrap();
    let err = source.check_server().unwrap_err();
    assert!(
        err.to_string().contains("no Audiobookshelf server"),
        "{err}"
    );
    assert_eq!(
        abs::detect(&other.url(), &client()).unwrap(),
        SourceKind::EchoBook
    );
}

#[test]
fn password_sign_in_keeps_only_the_refresh_token() {
    let mut server = Server::new();
    let login = server
        .mock("POST", "/login")
        .match_header("x-return-tokens", "true")
        .match_body(Matcher::Json(json!({"username": "ann", "password": "pw"})))
        .with_body(login_body("access-1", "refresh-1"))
        .create();
    let me = server
        .mock("GET", "/api/me")
        .match_header("authorization", "Bearer access-1")
        .with_body(
            json!({"id": "usr_1", "username": "ann", "email": "ann@example.com"}).to_string(),
        )
        .create();
    let store = Arc::new(MemoryStore::default());
    let source = AudiobookshelfSource::new(&server.url(), client(), store.clone()).unwrap();
    source
        .sign_in(" ann ", &Secret::new("pw"), "Laptop")
        .unwrap();
    let key = source.store_key().unwrap();
    assert!(key.starts_with("audiobookshelf "));
    assert_eq!(store.get(&key).unwrap().unwrap().expose(), "refresh-1");
    let info = source.account().unwrap();
    assert_eq!(info.username, "ann");
    assert_eq!(info.email.as_deref(), Some("ann@example.com"));
    assert!(
        !format!("{source:?}").contains("access-1"),
        "tokens never in Debug"
    );
    login.assert();
    me.assert();
}

#[test]
fn wrong_password_is_explained() {
    let mut server = Server::new();
    server
        .mock("POST", "/login")
        .with_status(401)
        .with_body("Unauthorized")
        .create();
    let source =
        AudiobookshelfSource::new(&server.url(), client(), Arc::new(MemoryStore::default()))
            .unwrap();
    let err = source
        .sign_in("ann", &Secret::new("nope"), "x")
        .unwrap_err();
    assert_eq!(
        err,
        Error::Unauthorized("Wrong username or password.".into())
    );
    assert!(source.store_key().is_none());
}

#[test]
fn refresh_rotates_and_a_refused_refresh_ends_the_session() {
    let mut server = Server::new();
    let refresh = refresh_mock(&mut server, "access-2");
    let libs = server
        .mock("GET", "/api/libraries")
        .match_header("authorization", "Bearer access-2")
        .with_body(
            json!({"libraries": [
                {"id": "lib_books", "name": "Books", "mediaType": "book"},
                {"id": "lib_pods", "name": "Podcasts", "mediaType": "podcast"}
            ]})
            .to_string(),
        )
        .create();
    let (source, store) = signed_in(&server);
    let list = source.libraries().unwrap();
    assert_eq!(list.len(), 1, "podcast libraries are hidden");
    assert_eq!(list[0].name, "Books");
    let key = source.store_key().unwrap();
    assert_eq!(
        store.get(&key).unwrap().unwrap().expose(),
        "refresh-2",
        "rotated token saved"
    );
    refresh.assert();
    libs.assert();

    let mut gone = Server::new();
    gone.mock("POST", "/auth/refresh").with_status(401).create();
    let (source, store) = signed_in(&gone);
    assert_eq!(source.libraries().unwrap_err(), Error::SignInRequired);
    assert!(store.get(&source.store_key().unwrap()).unwrap().is_none());
    assert!(!source.has_session());
}

#[test]
fn api_key_sign_in() {
    let mut server = Server::new();
    server
        .mock("GET", "/api/me")
        .match_header("authorization", "Bearer key-123")
        .with_body(json!({"id": "usr_1", "username": "Ann"}).to_string())
        .expect(1)
        .create();
    let libs = server
        .mock("GET", "/api/libraries")
        .match_header("authorization", "Bearer key-123")
        .with_body(json!({"libraries": []}).to_string())
        .create();
    let store = Arc::new(MemoryStore::default());
    let source = AudiobookshelfSource::new(&server.url(), client(), store.clone()).unwrap();
    assert!(source.supports_api_key());
    assert_eq!(
        source.sign_in_with_key(&Secret::new(" key-123 ")).unwrap(),
        "Ann"
    );
    let key = source.store_key().unwrap();
    assert!(key.starts_with("audiobookshelf-key "));
    assert_eq!(store.get(&key).unwrap().unwrap().expose(), "key-123");

    // After a restart the key is read back from the store.
    let again =
        AudiobookshelfSource::restore(&server.url(), client(), store.clone(), &key).unwrap();
    assert!(again.libraries().unwrap().is_empty());
    libs.assert();

    let mut bad = Server::new();
    bad.mock("GET", "/api/me").with_status(401).create();
    let source =
        AudiobookshelfSource::new(&bad.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    let err = source.sign_in_with_key(&Secret::new("old")).unwrap_err();
    assert!(err.to_string().contains("API key"), "{err}");
}

#[test]
fn items_authors_series_collections_and_search() {
    let mut server = Server::new();
    refresh_mock(&mut server, "a");
    let items = server
        .mock("GET", "/api/libraries/lib_books/items")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("limit".into(), "20".into()),
            Matcher::UrlEncoded("page".into(), "1".into()),
            Matcher::UrlEncoded("minified".into(), "1".into()),
        ]))
        .with_body(
            json!({"results": [book_item("li_1", "Ancillary Justice"),
                                      {"id": "li_p", "mediaType": "podcast", "media": {}}],
                          "total": 41, "limit": 20, "page": 1})
            .to_string(),
        )
        .create();
    let by_series = server
        .mock("GET", "/api/libraries/lib_books/items")
        .match_query(Matcher::UrlEncoded(
            "filter".into(),
            "series.c2VyXzE=".into(),
        ))
        .with_body(
            json!({"results": [book_item("li_1", "Ancillary Justice")], "total": 1}).to_string(),
        )
        .create();
    let (source, _) = signed_in(&server);
    let page = source.items("lib_books", &Browse::All, 1, 20).unwrap();
    assert_eq!(page.total, 41);
    assert_eq!(page.items.len(), 1, "podcast episodes are hidden");
    let b = &page.items[0];
    assert_eq!(b.title, "Ancillary Justice");
    assert_eq!(b.authors, "Ann Leckie");
    assert_eq!(b.series.as_deref(), Some("Imperial Radch #1"));
    assert_eq!(b.kind, ItemKind::Both);
    assert!(b.has_cover);
    items.assert();
    source
        .items("lib_books", &Browse::Series("ser_1".into()), 0, 20)
        .unwrap();
    by_series.assert();

    server
        .mock("GET", "/api/libraries/lib_books/authors")
        .match_query(Matcher::Any)
        .with_body(
            json!({"authors": [{"id": "aut_1", "name": "Ann Leckie", "numBooks": 3}]}).to_string(),
        )
        .create();
    let authors = source.authors("lib_books").unwrap();
    assert_eq!(authors[0].book_count, Some(3));

    server
        .mock("GET", "/api/libraries/lib_books/series")
        .match_query(Matcher::Any)
        .with_body(json!({"results": [{"id": "ser_1", "name": "Imperial Radch", "books": [{}, {}]}], "total": 1}).to_string())
        .create();
    assert_eq!(source.series("lib_books").unwrap()[0].book_count, Some(2));

    server
        .mock("GET", "/api/libraries/lib_books/collections")
        .with_body(json!({"results": [{"id": "col_1", "name": "Favourites", "books": [book_item("li_1", "AJ")]}], "total": 1}).to_string())
        .create();
    server
        .mock("GET", "/api/collections/col_1")
        .with_body(json!({"id": "col_1", "name": "Favourites", "books": [book_item("li_1", "AJ"), book_item("li_2", "AS")]}).to_string())
        .create();
    assert_eq!(
        source.collections("lib_books").unwrap()[0].book_count,
        Some(1)
    );
    let col = source
        .items("lib_books", &Browse::Collection("col_1".into()), 0, 1)
        .unwrap();
    assert_eq!((col.total, col.items.len()), (2, 1));

    server
        .mock("GET", "/api/libraries/lib_books/search")
        .match_query(Matcher::UrlEncoded("q".into(), "radch".into()))
        .with_body(
            json!({
                "book": [{"libraryItem": book_item("li_1", "Ancillary Justice")}],
                "series": [{"series": {"id": "ser_1", "name": "Imperial Radch"}, "books": [{}]}],
                "authors": [], "narrators": [], "tags": []
            })
            .to_string(),
        )
        .create();
    let found = source.search("lib_books", " radch ").unwrap();
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.series[0].name, "Imperial Radch");
}

#[test]
fn item_detail_with_tracks_chapters_ebook_and_progress() {
    let mut server = Server::new();
    refresh_mock(&mut server, "a");
    server
        .mock("GET", "/api/items/li_1")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("expanded".into(), "1".into()),
            Matcher::UrlEncoded("include".into(), "progress".into()),
        ]))
        .with_body(json!({
            "id": "li_1", "libraryId": "lib_books", "mediaType": "book",
            "media": {
                "metadata": {"title": "AJ", "authors": [{"id": "aut_1", "name": "Ann Leckie"}],
                             "description": "Breq.", "publishedYear": "2013"},
                "duration": 30.0,
                "audioFiles": [
                    {"index": 2, "ino": "22", "duration": 20.0, "mimeType": "audio/mpeg", "metadata": {"filename": "02.mp3"}},
                    {"index": 1, "ino": "11", "duration": 10.0, "mimeType": "audio/mpeg", "metadata": {"filename": "01.mp3"}},
                    {"index": 3, "ino": "33", "duration": 5.0, "exclude": true, "metadata": {}}
                ],
                "chapters": [{"id": 0, "start": 0, "end": 12.5, "title": "One"},
                             {"id": 1, "start": 12.5, "end": 30, "title": ""}],
                "ebookFile": {"ino": "44", "ebookFormat": "epub", "metadata": {"filename": "aj.epub", "size": 2048}}
            },
            "userMediaProgress": {"libraryItemId": "li_1", "currentTime": 12.0, "progress": 0.4,
                                  "duration": 30.0, "isFinished": false,
                                  "ebookLocation": "epubcfi(/6/4!/4)", "ebookProgress": 0.2,
                                  "lastUpdate": 1767225600000i64}
        }).to_string())
        .create();
    let (source, _) = signed_in(&server);
    let d = source.item("li_1").unwrap();
    let names: Vec<_> = d.tracks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        ["01.mp3", "02.mp3"],
        "in index order, excluded files left out"
    );
    assert_eq!(d.tracks[1].start_secs, 10.0);
    assert_eq!(d.tracks[0].url, "api/items/li_1/file/11");
    assert_eq!(d.chapters[1].title, "Chapter 2");
    let ebook = d.ebook.unwrap();
    assert_eq!(ebook.extension(), "epub");
    assert_eq!(ebook.size, Some(2048));
    let p = d.progress.unwrap();
    assert_eq!(p.ebook_location.as_deref(), Some("epubcfi(/6/4!/4)"));
    assert_eq!(p.last_update_ms, 1_767_225_600_000);
    assert_eq!(d.published.as_deref(), Some("2013"));
}

#[test]
fn play_session_start_sync_and_close() {
    let mut server = Server::new();
    refresh_mock(&mut server, "a");
    let start = server
        .mock("POST", "/api/items/li_1/play")
        .match_body(Matcher::PartialJson(json!({
            "forceDirectPlay": true, "mediaPlayer": "echobook",
            "deviceInfo": {"clientName": "EchoBook", "model": "Laptop"}
        })))
        .with_body(json!({
            "id": "ses_1", "libraryItemId": "li_1", "displayTitle": "AJ", "displayAuthor": "Ann Leckie",
            "duration": 30.0, "playMethod": 0, "currentTime": 12.0,
            "chapters": [{"id": 0, "start": 0, "end": 30, "title": "All"}],
            "audioTracks": [
                {"index": 1, "startOffset": 0, "duration": 10, "title": "01.mp3", "contentUrl": "/api/items/li_1/file/11", "mimeType": "audio/mpeg", "metadata": {"filename": "01.mp3", "size": 5}},
                {"index": 2, "startOffset": 10, "duration": 20, "title": "02.mp3", "contentUrl": "/api/items/li_1/file/22", "mimeType": "audio/mpeg", "metadata": {"filename": "02.mp3"}}
            ]
        }).to_string())
        .create();
    let sync = server
        .mock("POST", "/api/session/ses_1/sync")
        .match_body(Matcher::Json(
            json!({"currentTime": 15.0, "timeListened": 3.0, "duration": 30.0}),
        ))
        .with_body("OK")
        .create();
    let close = server
        .mock("POST", "/api/session/ses_1/close")
        .match_body(Matcher::Json(
            json!({"currentTime": 16.0, "timeListened": 1.0, "duration": 30.0}),
        ))
        .with_body("OK")
        .create();
    let (source, _) = signed_in(&server);
    let s = source.start_playback("li_1", "Laptop").unwrap();
    assert_eq!(s.id, "ses_1");
    assert_eq!(s.start_secs, 12.0);
    assert_eq!(s.tracks.len(), 2);
    assert_eq!(s.tracks[1].start_secs, 10.0);
    assert_eq!(s.chapters[0].title, "All");
    let at = |c, l| ListenSync {
        current_secs: c,
        listened_secs: l,
        duration_secs: 30.0,
    };
    source.sync_playback("ses_1", &at(15.0, 3.0)).unwrap();
    source
        .close_playback("ses_1", Some(&at(16.0, 1.0)))
        .unwrap();
    start.assert();
    sync.assert();
    close.assert();

    // The track downloads from the session's contentUrl, resuming a partial file with Range.
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("01.mp3");
    std::fs::write(dir.path().join("01.mp3.part"), b"he").unwrap();
    let ranged = server
        .mock("GET", "/api/items/li_1/file/11")
        .match_header("range", "bytes=2-8388609")
        .with_status(206)
        .with_header("content-range", "bytes 2-4/5")
        .with_body("llo")
        .create();
    let seen = std::sync::Mutex::new(Vec::new());
    source
        .download(&s.tracks[0], &dest, &|done, total| {
            seen.lock().unwrap().push((done, total))
        })
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
    assert_eq!(seen.into_inner().unwrap(), [(5, Some(5))]);
    ranged.assert();
}

#[test]
fn transcoding_sessions_are_refused() {
    let mut server = Server::new();
    refresh_mock(&mut server, "a");
    server
        .mock("POST", "/api/items/li_1/play")
        .with_body(json!({"id": "ses_2", "libraryItemId": "li_1", "playMethod": 2,
                          "audioTracks": [{"contentUrl": "/hls/ses_2/output.m3u8", "mimeType": "application/vnd.apple.mpegurl"}]}).to_string())
        .create();
    let close = server
        .mock("POST", "/api/session/ses_2/close")
        .with_body("OK")
        .create();
    let (source, _) = signed_in(&server);
    let err = source.start_playback("li_1", "x").unwrap_err();
    assert!(matches!(err, Error::Unsupported(_)), "{err:?}");
    close.assert();
}

#[test]
fn progress_update_and_latest_update_wins() {
    let mut server = Server::new();
    refresh_mock(&mut server, "a");
    server
        .mock("GET", "/api/me/progress/li_1")
        .with_body(
            json!({"libraryItemId": "li_1", "currentTime": 50.0, "lastUpdate": 1000}).to_string(),
        )
        .create();
    let patch = server
        .mock("PATCH", "/api/me/progress/li_1")
        .match_body(Matcher::Json(
            json!({"ebookLocation": "epubcfi(/6/4!/4)", "ebookProgress": 0.25, "lastUpdate": 2000}),
        ))
        .with_body("OK")
        .expect(1)
        .create();
    let (source, _) = signed_in(&server);
    let mine = ProgressUpdate {
        ebook_location: Some("epubcfi(/6/4!/4)".into()),
        ebook_progress: Some(0.25),
        changed_ms: 2000,
        ..Default::default()
    };
    assert_eq!(progress::send(&source, "li_1", &mine).unwrap(), Sent::Saved);
    // A change older than the server's copy is dropped.
    let stale = ProgressUpdate {
        current_secs: Some(1.0),
        changed_ms: 500,
        ..Default::default()
    };
    match progress::send(&source, "li_1", &stale).unwrap() {
        Sent::ServerNewer(p) => assert_eq!(p.current_secs, 50.0),
        other => panic!("{other:?}"),
    }
    patch.assert();

    server
        .mock("GET", "/api/me/progress/li_new")
        .with_status(404)
        .with_body("Not Found")
        .create();
    assert!(source.progress("li_new").unwrap().is_none());
}

#[test]
fn ebook_download() {
    let mut server = Server::new();
    refresh_mock(&mut server, "a");
    let book = server
        .mock("GET", "/api/items/li_1/ebook")
        .match_header("authorization", "Bearer a")
        .with_status(206)
        .with_header("content-range", "bytes 0-6/7")
        .with_body("PK\x03\x04epb")
        .create();
    let (source, _) = signed_in(&server);
    let file = echobook_core::source::MediaFile {
        id: "44".into(),
        name: "aj.epub".into(),
        url: "api/items/li_1/ebook".into(),
        mime: None,
        size: Some(7),
        duration_secs: 0.0,
        start_secs: 0.0,
    };
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("cache/li_1.epub");
    source.download(&file, &dest, &|_, _| {}).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap().len(), 7);
    assert!(!dir.path().join("cache/li_1.epub.part").exists());
    book.assert();

    // Files on other hosts are never fetched with our token.
    let elsewhere = echobook_core::source::MediaFile {
        url: "https://evil.example/steal".into(),
        ..file
    };
    let err = source.download(&elsewhere, &dest, &|_, _| {}).unwrap_err();
    assert!(matches!(err, Error::InvalidUrl(_)), "{err:?}");
}

#[test]
fn bookmarks_read_create_delete() {
    let mut server = Server::new();
    refresh_mock(&mut server, "a");
    server
        .mock("GET", "/api/me")
        .with_body(
            json!({"id": "usr_1", "username": "ann", "bookmarks": [
                {"libraryItemId": "li_1", "title": "Later", "time": 90, "createdAt": 5},
                {"libraryItemId": "li_1", "title": "Earlier", "time": 30.5, "createdAt": 4},
                {"libraryItemId": "li_2", "title": "Other", "time": 1, "createdAt": 3}
            ]})
            .to_string(),
        )
        .create();
    let add = server
        .mock("POST", "/api/me/item/li_1/bookmark")
        .match_body(Matcher::Json(json!({"time": 61.0, "title": "Here"})))
        .with_body(
            json!({"libraryItemId": "li_1", "title": "Here", "time": 61, "createdAt": 9})
                .to_string(),
        )
        .create();
    let del = server
        .mock("DELETE", "/api/me/item/li_1/bookmark/30.5")
        .with_body("OK")
        .create();
    let (source, _) = signed_in(&server);
    let list = source.bookmarks("li_1").unwrap();
    let titles: Vec<_> = list.iter().map(|b| b.title.as_str()).collect();
    assert_eq!(titles, ["Earlier", "Later"]);
    let b = source.add_bookmark("li_1", 61.7, "Here").unwrap();
    assert_eq!(b.time_secs, 61.0);
    source.remove_bookmark("li_1", 30.5).unwrap();
    add.assert();
    del.assert();
}

#[test]
fn server_errors_are_readable() {
    let mut server = Server::new();
    refresh_mock(&mut server, "a");
    server
        .mock("GET", "/api/items/li_gone")
        .match_query(Matcher::Any)
        .with_status(404)
        .with_body("Not Found")
        .create();
    server
        .mock("GET", "/api/libraries")
        .with_status(500)
        .with_body("<html>oops</html>")
        .create();
    server
        .mock("POST", "/api/items/li_1/play")
        .with_status(403)
        .with_body("Forbidden")
        .create();
    let (source, _) = signed_in(&server);
    let err = source.item("li_gone").unwrap_err();
    assert!(err.to_string().contains("couldn't find"), "{err}");
    let err = source.libraries().unwrap_err();
    assert!(err.to_string().contains("had a problem"), "{err}");
    let err = source.start_playback("li_1", "x").unwrap_err();
    assert!(err.to_string().contains("isn't allowed"), "{err}");
    let err = source.item("../../etc").unwrap_err();
    assert!(matches!(err, Error::Api { status: 404, .. }));
}

/// Against a real Audiobookshelf: read-only apart from progress on the first book, which is
/// written back unchanged.
#[test]
#[ignore = "needs ECHOBOOK_ABS_URL and credentials"]
fn live_server() {
    let url = std::env::var("ECHOBOOK_ABS_URL").expect("set ECHOBOOK_ABS_URL");
    let store = Arc::new(MemoryStore::default());
    let source = AudiobookshelfSource::new(&url, client(), store).unwrap();
    let status = source.check_server().unwrap();
    assert_eq!(
        status.compatibility,
        Compatibility::Ok,
        "server {}",
        status.server_version
    );
    match std::env::var("ECHOBOOK_ABS_API_KEY") {
        Ok(key) => {
            source.sign_in_with_key(&Secret::new(key)).unwrap();
        }
        Err(_) => {
            let user = std::env::var("ECHOBOOK_ABS_USER").expect("set ECHOBOOK_ABS_USER");
            let pass = std::env::var("ECHOBOOK_ABS_PASSWORD").expect("set ECHOBOOK_ABS_PASSWORD");
            source
                .sign_in(&user, &Secret::new(pass), "EchoBook live test")
                .unwrap();
        }
    }
    let account = source.account().unwrap();
    assert!(!account.username.is_empty());
    let libs = source.libraries().unwrap();
    let Some(lib) = libs.first() else { return };
    source.authors(&lib.id).unwrap();
    source.series(&lib.id).unwrap();
    source.collections(&lib.id).unwrap();
    let page = source.items(&lib.id, &Browse::All, 0, 5).unwrap();
    let Some(first) = page.items.first() else {
        return;
    };
    let detail = source.item(&first.id).unwrap();
    let _ = source.cover(&first.id);
    source.bookmarks(&first.id).unwrap();
    if detail.summary.kind.has_audio() {
        let s = source
            .start_playback(&first.id, "EchoBook live test")
            .unwrap();
        source.close_playback(&s.id, None).unwrap();
    }
}

#[test]
fn continue_shelf_and_hiding_from_it() {
    let mut server = Server::new();
    let _refresh = refresh_mock(&mut server, "acc-1");
    let progress = |id: &str, t: f64, update: i64, hidden: bool, finished: bool| {
        json!({"libraryItemId": id, "duration": 100.0, "progress": t / 100.0,
               "currentTime": t, "isFinished": finished, "ebookProgress": null,
               "lastUpdate": update, "hideFromContinueListening": hidden})
    };
    server
        .mock("GET", "/api/me")
        .with_body(
            json!({"id": "usr_1", "username": "ann", "bookmarks": [], "mediaProgress": [
                progress("li_old", 10.0, 1_000, false, false),
                progress("li_new", 42.0, 3_000, false, false),
                progress("li_hidden", 5.0, 2_000, true, false),
                progress("li_done", 100.0, 2_500, false, true),
            ]})
            .to_string(),
        )
        .create();
    server
        .mock("GET", "/api/me/items-in-progress")
        .match_query(Matcher::Any)
        .with_body(
            json!({"libraryItems": [book_item("li_old", "Old"), book_item("li_new", "New"),
                                    book_item("li_hidden", "Hidden")]})
            .to_string(),
        )
        .create();
    let hide = server
        .mock(
            "GET",
            "/api/me/progress/li_new/remove-from-continue-listening",
        )
        .with_body(json!({"id": "usr_1"}).to_string())
        .expect(1)
        .create();
    let (source, _) = signed_in(&server);
    let items = source.continue_items(20).unwrap();
    let ids: Vec<_> = items.iter().map(|c| c.item.id.as_str()).collect();
    assert_eq!(ids, ["li_new", "li_old"]);
    assert_eq!(items[0].progress.current_secs, 42.0);
    assert_eq!(items[0].item.title, "New");
    source.hide_from_continue("li_new").unwrap();
    hide.assert();
}
