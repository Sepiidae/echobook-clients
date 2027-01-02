//! The Jellyfin client against a mock Jellyfin (mockito). JSON shapes follow Jellyfin's
//! `BaseItemDto`, `AuthenticationResult` and `PublicSystemInfo`; see `echobook_core::jellyfin`.

use std::sync::Arc;

use echobook_core::credential::{Credential, CredentialKind};
use echobook_core::echobook::ClientInfo;
use echobook_core::jellyfin::{self, JellyfinSource};
use echobook_core::meta::{Compatibility, Platform};
use echobook_core::source::{Browse, ItemKind, LibrarySource, ListenSync, ProgressUpdate};
use echobook_core::store::{MemoryStore, SecretStore};
use echobook_core::{Error, Secret};
use mockito::{Matcher, Server, ServerGuard};
use serde_json::json;

const USER: &str = "5a1b2c3d4e5f60718293a4b5c6d7e8f9";
const LIB: &str = "aaaabbbbccccddddeeeeffff00001111";
const EBOOK: &str = "e0000000000000000000000000000001";
const AUDIO: &str = "a0000000000000000000000000000002";
const FOLDER: &str = "f0000000000000000000000000000003";

fn client() -> ClientInfo {
    ClientInfo {
        platform: Platform::Desktop,
        version: "0.1.0".into(),
    }
}

fn info(version: &str, wizard_done: bool) -> String {
    json!({"LocalAddress": "http://10.0.0.2:8096", "ServerName": "nas", "Version": version,
           "ProductName": "Jellyfin Server", "OperatingSystem": "", "Id": "abc",
           "StartupWizardCompleted": wizard_done})
    .to_string()
}

fn new_source(server: &ServerGuard) -> JellyfinSource {
    JellyfinSource::new(&server.url(), client(), Arc::new(MemoryStore::default())).unwrap()
}

fn signed_in(server: &ServerGuard) -> (JellyfinSource, Arc<MemoryStore>) {
    let store = Arc::new(MemoryStore::default());
    let key = jellyfin::account_key(&jellyfin::normalize_url(&server.url()).unwrap(), "ann");
    let mut cred = Credential::new("ann", Secret::new("tok-1"), CredentialKind::Token);
    cred.extra = Some(USER.into());
    store
        .set(&key, &Secret::new(serde_json::to_string(&cred).unwrap()))
        .unwrap();
    let source = JellyfinSource::restore(&server.url(), client(), store.clone(), &key).unwrap();
    (source, store)
}

/// Every signed-in request carries the token in the MediaBrowser header.
fn authed() -> Matcher {
    Matcher::Regex(
        r#"^MediaBrowser Client="EchoBook", Device="[^"]*", DeviceId="echobook-[0-9a-f]{16}", Version="0\.1\.0", Token="tok-1"$"#
            .into(),
    )
}

fn ebook_item() -> serde_json::Value {
    json!({
        "Id": EBOOK, "Name": "Ancillary Justice", "Type": "Book", "ParentId": LIB,
        "Path": "/books/Ann Leckie/Ancillary Justice.epub",
        "People": [{"Name": "Ann Leckie", "Type": "Author", "Id": "p1"}],
        "SeriesName": "Imperial Radch", "IndexNumber": 1,
        "ImageTags": {"Primary": "tag"},
        "Overview": "A ship in a body.", "ProductionYear": 2013,
        "MediaSources": [{"Container": "epub", "Size": 1234}],
        "UserData": {"PlaybackPositionTicks": 0, "PlayCount": 0, "Played": false}
    })
}

fn audio_item() -> serde_json::Value {
    json!({
        "Id": AUDIO, "Name": "Piranesi", "Type": "AudioBook", "ParentId": LIB,
        "Path": "/books/Susanna Clarke/Piranesi.m4b", "Container": "mov,mp4,m4a",
        "RunTimeTicks": 36_000_000_000i64,
        "AlbumArtist": "Susanna Clarke",
        "People": [{"Name": "Chiwetel Ejiofor", "Type": "Narrator"}],
        "Chapters": [
            {"StartPositionTicks": 0, "Name": "Part 1"},
            {"StartPositionTicks": 18_000_000_000i64, "Name": "Part 2"}
        ],
        "MediaSources": [{"Container": "m4b", "Size": 5_000_000}],
        "PremiereDate": "2020-09-15T00:00:00.0000000Z",
        "Studios": [{"Name": "Bloomsbury", "Id": "s1"}],
        "ImageTags": {},
        "UserData": {"PlaybackPositionTicks": 6_000_000_000i64, "Played": false,
                     "PlayedPercentage": 16.6, "LastPlayedDate": "2024-05-01T12:34:56.1234567Z"}
    })
}

#[test]
fn server_check_version_gate_and_wizard() {
    let mut server = Server::new();
    let m = server
        .mock("GET", "/System/Info/Public")
        .match_header(
            "authorization",
            Matcher::Regex(r#"^MediaBrowser Client="EchoBook", .*Version="0\.1\.0"$"#.into()),
        )
        .with_body(info("10.10.3", true))
        .create();
    let st = new_source(&server).check_server().unwrap();
    assert_eq!(st.server_version, "10.10.3");
    assert_eq!(st.compatibility, Compatibility::Ok);
    assert!(!st.needs_setup);
    m.assert();

    let mut old = Server::new();
    old.mock("GET", "/System/Info/Public")
        .with_body(info("10.7.7", false))
        .create();
    let st = new_source(&old).check_server().unwrap();
    assert!(st.needs_setup);
    match st.compatibility {
        Compatibility::ServerTooOld { found, minimum, .. } => {
            assert_eq!(found, "10.7.7");
            assert_eq!(minimum, jellyfin::MIN_VERSION);
        }
        other => panic!("expected too old, got {other:?}"),
    }

    let mut other = Server::new();
    other
        .mock("GET", "/System/Info/Public")
        .with_status(404)
        .create();
    let err = new_source(&other).check_server().unwrap_err();
    assert!(err.to_string().contains("no Jellyfin server"), "{err}");

    let mut emby = Server::new();
    emby.mock("GET", "/System/Info/Public")
        .with_body(json!({"ProductName": "Emby Server", "Version": "4.8.0"}).to_string())
        .create();
    assert!(new_source(&emby).check_server().is_err());
}

#[test]
fn password_sign_in_keeps_the_token_and_user_id() {
    let mut server = Server::new();
    let login = server
        .mock("POST", "/Users/AuthenticateByName")
        .match_header(
            "authorization",
            Matcher::Regex(
                r#"^MediaBrowser Client="EchoBook", Device="Ann's Mac", DeviceId="echobook-[0-9a-f]{16}", Version="0\.1\.0"$"#
                    .into(),
            ),
        )
        .match_body(Matcher::Json(json!({"Username": "ann", "Pw": "pw"})))
        .with_body(
            json!({"User": {"Id": USER, "Name": "Ann"}, "AccessToken": "tok-1",
                   "ServerId": "srv", "SessionInfo": {}})
            .to_string(),
        )
        .create();
    let store = Arc::new(MemoryStore::default());
    let source = JellyfinSource::new(&server.url(), client(), store.clone()).unwrap();
    assert!(!source.has_session());
    source
        .sign_in(" ann ", &Secret::new("pw"), "Ann's Mac")
        .unwrap();
    login.assert();
    assert!(source.has_session());
    assert!(!source.supports_api_key());

    let key = source.store_key().unwrap();
    assert!(key.starts_with("jellyfin "), "{key}");
    let saved = store.get(&key).unwrap().unwrap();
    assert!(!saved.expose().contains("\"pw\""));
    let cred: Credential = serde_json::from_str(saved.expose()).unwrap();
    assert_eq!(cred.secret.expose(), "tok-1");
    assert_eq!(cred.kind, CredentialKind::Token);
    assert_eq!(cred.extra.as_deref(), Some(USER));
    assert!(!format!("{source:?}").contains("tok-1"));

    // The stored token goes out on the next request.
    let me = server
        .mock("GET", "/Users/Me")
        .match_header("authorization", Matcher::Regex(r#"Token="tok-1"$"#.into()))
        .with_body(json!({"Id": USER, "Name": "Ann"}).to_string())
        .create();
    assert_eq!(source.account().unwrap().username, "Ann");
    me.assert();
}

#[test]
fn wrong_password_is_explained() {
    let mut server = Server::new();
    server
        .mock("POST", "/Users/AuthenticateByName")
        .with_status(401)
        .with_body("Error processing request.")
        .create();
    let err = new_source(&server)
        .sign_in("ann", &Secret::new("nope"), "pc")
        .unwrap_err();
    assert_eq!(
        err,
        Error::Unauthorized("Wrong user name or password.".into())
    );
}

#[test]
fn libraries_are_only_book_libraries() {
    let mut server = Server::new();
    let views = server
        .mock("GET", format!("/Users/{USER}/Views").as_str())
        .match_header("authorization", authed())
        .with_body(
            json!({"Items": [
                {"Id": LIB, "Name": "Books", "CollectionType": "books"},
                {"Id": "bbbb0000000000000000000000000000", "Name": "Films", "CollectionType": "movies"},
                {"Id": "cccc0000000000000000000000000000", "Name": "Music", "CollectionType": "music"}
            ], "TotalRecordCount": 3})
            .to_string(),
        )
        .expect(2)
        .create();
    let (source, _) = signed_in(&server);
    let libs = source.libraries().unwrap();
    assert_eq!(libs.len(), 1);
    assert_eq!((libs[0].id.as_str(), libs[0].name.as_str()), (LIB, "Books"));
    assert_eq!(source.library(LIB).unwrap().name, "Books");
    views.assert();
}

#[test]
fn items_pages_and_kinds() {
    let mut server = Server::new();
    let m = server
        .mock("GET", "/Items")
        .match_header("authorization", authed())
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("userId".into(), USER.into()),
            Matcher::UrlEncoded("ParentId".into(), LIB.into()),
            Matcher::UrlEncoded("Recursive".into(), "true".into()),
            Matcher::UrlEncoded("IncludeItemTypes".into(), "Book,AudioBook".into()),
            Matcher::UrlEncoded("StartIndex".into(), "20".into()),
            Matcher::UrlEncoded("Limit".into(), "20".into()),
        ]))
        .with_body(
            json!({"Items": [ebook_item(), audio_item()], "TotalRecordCount": 42}).to_string(),
        )
        .create();
    let (source, _) = signed_in(&server);
    let page = source.items(LIB, &Browse::All, 1, 20).unwrap();
    m.assert();
    assert_eq!(page.total, 42);
    let e = &page.items[0];
    assert_eq!(e.kind, ItemKind::Ebook);
    assert_eq!(e.ebook_format.as_deref(), Some("epub"));
    assert_eq!(e.authors, "Ann Leckie");
    assert_eq!(e.series.as_deref(), Some("Imperial Radch #1"));
    assert!(e.has_cover);
    let a = &page.items[1];
    assert_eq!(a.kind, ItemKind::Audiobook);
    assert_eq!(a.duration_secs, Some(3600.0));
    assert_eq!(a.authors, "Susanna Clarke");
    assert_eq!(a.narrators, "Chiwetel Ejiofor");
    assert!(!a.has_cover);

    let s = server
        .mock("GET", "/Items")
        .match_query(Matcher::UrlEncoded("searchTerm".into(), "piranesi".into()))
        .with_body(json!({"Items": [audio_item()], "TotalRecordCount": 1}).to_string())
        .create();
    let found = source.search(LIB, " piranesi ").unwrap();
    s.assert();
    assert_eq!(found.items.len(), 1);

    assert!(matches!(
        source.items(LIB, &Browse::Series("x".into()), 0, 20),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn ebook_detail_and_download() {
    let mut server = Server::new();
    server
        .mock("GET", format!("/Users/{USER}/Items/{EBOOK}").as_str())
        .match_header("authorization", authed())
        .match_query(Matcher::Any)
        .with_body(ebook_item().to_string())
        .create();
    let (source, _) = signed_in(&server);
    let d = source.item(EBOOK).unwrap();
    assert_eq!(d.summary.title, "Ancillary Justice");
    assert_eq!(d.description.as_deref(), Some("A ship in a body."));
    assert_eq!(d.published.as_deref(), Some("2013"));
    assert!(d.tracks.is_empty());
    assert!(d.progress.is_none());
    let file = d.ebook.unwrap();
    assert_eq!(file.url, format!("Items/{EBOOK}/Download"));
    assert_eq!(file.extension(), "epub");
    assert_eq!(file.size, Some(1234));

    let dl = server
        .mock("GET", format!("/Items/{EBOOK}/Download").as_str())
        .match_header("authorization", authed())
        .match_header("range", "bytes=0-8388607")
        .with_body("EPUBDATA")
        .create();
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("book.epub");
    let small = echobook_core::source::MediaFile { size: None, ..file };
    source.download(&small, &dest, &|_, _| {}).unwrap();
    dl.assert();
    assert_eq!(std::fs::read(&dest).unwrap(), b"EPUBDATA");
}

#[test]
fn audiobook_detail_with_chapters_and_playback() {
    let mut server = Server::new();
    server
        .mock("GET", format!("/Users/{USER}/Items/{AUDIO}").as_str())
        .match_query(Matcher::Any)
        .with_body(audio_item().to_string())
        .expect_at_least(1)
        .create();
    let (source, _) = signed_in(&server);
    let d = source.item(AUDIO).unwrap();
    assert_eq!(d.summary.kind, ItemKind::Audiobook);
    assert_eq!(d.publisher.as_deref(), Some("Bloomsbury"));
    assert_eq!(d.published.as_deref(), Some("2020-09-15"));
    assert_eq!(d.chapters.len(), 2);
    assert_eq!(d.chapters[0].title, "Part 1");
    assert_eq!(d.chapters[0].end_secs, 1800.0);
    assert_eq!(d.chapters[1].end_secs, 3600.0);
    assert_eq!(d.tracks.len(), 1);
    let t = &d.tracks[0];
    assert_eq!(t.url, format!("Audio/{AUDIO}/stream?static=true"));
    assert_eq!(t.extension(), "m4b");
    assert_eq!(t.duration_secs, 3600.0);
    let p = d.progress.clone().unwrap();
    assert_eq!(p.current_secs, 600.0);
    assert!((p.progress - 0.166).abs() < 1e-9);
    assert!(!p.finished);
    assert_eq!(p.last_update_ms, 1_714_566_896_123);

    let session = source.start_playback(AUDIO, "pc").unwrap();
    assert_eq!(session.id, AUDIO);
    assert_eq!(session.start_secs, 600.0);
    assert_eq!(session.duration_secs, 3600.0);
    assert_eq!(session.tracks, d.tracks);

    assert_eq!(source.progress(AUDIO).unwrap(), Some(p));

    let sync = ListenSync {
        current_secs: 1234.5,
        listened_secs: 30.0,
        duration_secs: 3600.0,
    };
    let prog = server
        .mock("POST", "/Sessions/Playing/Progress")
        .match_header("authorization", authed())
        .match_body(Matcher::PartialJson(
            json!({"ItemId": AUDIO, "PositionTicks": 12_345_000_000i64}),
        ))
        .with_status(204)
        .create();
    source.sync_playback(&session.id, &sync).unwrap();
    prog.assert();

    let stop = server
        .mock("POST", "/Sessions/Playing/Stopped")
        .match_body(Matcher::PartialJson(
            json!({"ItemId": AUDIO, "PositionTicks": 12_345_000_000i64}),
        ))
        .with_status(204)
        .create();
    source.close_playback(&session.id, Some(&sync)).unwrap();
    stop.assert();
}

#[test]
fn multi_file_folder_lists_its_tracks() {
    let mut server = Server::new();
    server
        .mock("GET", format!("/Users/{USER}/Items/{FOLDER}").as_str())
        .match_query(Matcher::Any)
        .with_body(
            json!({"Id": FOLDER, "Name": "Dune", "Type": "MusicAlbum",
                          "AlbumArtist": "Frank Herbert"})
            .to_string(),
        )
        .create();
    server
        .mock("GET", "/Items")
        .match_query(Matcher::UrlEncoded("ParentId".into(), FOLDER.into()))
        .with_body(
            json!({"Items": [
                {"Id": "10000000000000000000000000000001", "Name": "Part 1", "Type": "Audio",
                 "Path": "/a/Dune/01.mp3", "RunTimeTicks": 600_000_000i64},
                {"Id": "10000000000000000000000000000002", "Name": "Part 2", "Type": "Audio",
                 "Path": "/a/Dune/02.mp3", "RunTimeTicks": 900_000_000i64}
            ], "TotalRecordCount": 2})
            .to_string(),
        )
        .create();
    let (source, _) = signed_in(&server);
    let d = source.item(FOLDER).unwrap();
    assert_eq!(d.tracks.len(), 2);
    assert_eq!(d.tracks[1].start_secs, 60.0);
    assert_eq!(d.tracks[1].name, "02.mp3");
    assert_eq!(d.chapters[1].title, "Part 2");
    assert_eq!(d.summary.duration_secs, Some(150.0));
}

#[test]
fn finishing_marks_played_and_ebook_positions_are_refused() {
    let mut server = Server::new();
    let played = server
        .mock(
            "POST",
            format!("/Users/{USER}/PlayedItems/{EBOOK}").as_str(),
        )
        .match_header("authorization", authed())
        .with_body(json!({"Played": true}).to_string())
        .create();
    let (source, _) = signed_in(&server);
    source
        .update_progress(
            EBOOK,
            &ProgressUpdate {
                finished: Some(true),
                ebook_progress: Some(1.0),
                ..ProgressUpdate::default()
            },
        )
        .unwrap();
    played.assert();

    let err = source
        .update_progress(
            EBOOK,
            &ProgressUpdate {
                ebook_location: Some("epubcfi(/6/4)".into()),
                ebook_progress: Some(0.4),
                ..ProgressUpdate::default()
            },
        )
        .unwrap_err();
    assert!(matches!(err, Error::Unsupported(_)));

    let unplayed = server
        .mock(
            "DELETE",
            format!("/Users/{USER}/PlayedItems/{AUDIO}").as_str(),
        )
        .with_body("{}")
        .create();
    let prog = server
        .mock("POST", "/Sessions/Playing/Progress")
        .match_body(Matcher::PartialJson(
            json!({"ItemId": AUDIO, "PositionTicks": 100_000_000}),
        ))
        .with_status(204)
        .create();
    source
        .update_progress(
            AUDIO,
            &ProgressUpdate {
                finished: Some(false),
                current_secs: Some(10.0),
                ..ProgressUpdate::default()
            },
        )
        .unwrap();
    unplayed.assert();
    prog.assert();
}

#[test]
fn sign_out_forgets_even_when_the_server_fails() {
    let mut server = Server::new();
    let logout = server
        .mock("POST", "/Sessions/Logout")
        .match_header("authorization", authed())
        .with_status(500)
        .create();
    let (source, store) = signed_in(&server);
    let key = source.store_key().unwrap();
    assert!(source.sign_out().is_err());
    logout.assert();
    assert!(!source.has_session());
    assert!(store.get(&key).unwrap().is_none());
    assert_eq!(source.libraries().unwrap_err(), Error::SignInRequired);
}

#[test]
fn refused_token_and_bad_ids() {
    let mut server = Server::new();
    server
        .mock("GET", format!("/Users/{USER}/Views").as_str())
        .with_status(401)
        .create();
    let (source, _) = signed_in(&server);
    assert_eq!(source.libraries().unwrap_err(), Error::SignInRequired);

    for bad in ["../System/Info", "abc/def", "", "zz"] {
        assert!(source.item(bad).is_err(), "{bad}");
        assert!(source.cover(bad).is_err(), "{bad}");
        assert!(source.items(bad, &Browse::All, 0, 10).is_err(), "{bad}");
        assert!(
            source
                .sync_playback(
                    bad,
                    &ListenSync {
                        current_secs: 1.0,
                        listened_secs: 1.0,
                        duration_secs: 2.0,
                    }
                )
                .is_err()
        );
    }
}

#[test]
fn cover_bytes() {
    let mut server = Server::new();
    let m = server
        .mock("GET", format!("/Items/{EBOOK}/Images/Primary").as_str())
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("maxWidth".into(), "400".into()),
            Matcher::UrlEncoded("format".into(), "Jpg".into()),
        ]))
        .with_body([0xff, 0xd8, 0xff])
        .create();
    let (source, _) = signed_in(&server);
    assert_eq!(source.cover(EBOOK).unwrap(), vec![0xff, 0xd8, 0xff]);
    m.assert();
}
