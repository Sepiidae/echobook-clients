//! An EchoBook server's library and reading endpoints against a mock HTTP server (mockito). The
//! JSON shapes follow `echobook-server`'s `api/library.py` and `api/reading.py` (M3).

use std::sync::Arc;

use echobook_core::Error;
use echobook_core::echobook::{ClientInfo, EchoBookSource, account_key};
use echobook_core::meta::Platform;
use echobook_core::progress::{self, Sent};
use echobook_core::source::{Browse, ItemKind, LibrarySource, ProgressUpdate};
use echobook_core::store::{MemoryStore, SecretStore};
use echobook_core::{Secret, api::http::normalize_server_url};
use mockito::{Matcher, Server, ServerGuard};
use serde_json::json;

const REPO: &str = "5b0c3c38-0000-4000-8000-0000000000a1";
const BOOK: &str = "5b0c3c38-0000-4000-8000-0000000000b1";
const T1: &str = "5b0c3c38-0000-4000-8000-0000000000f1";
const T2: &str = "5b0c3c38-0000-4000-8000-0000000000f2";
const EPUB: &str = "5b0c3c38-0000-4000-8000-0000000000f3";
const AUTHOR: &str = "5b0c3c38-0000-4000-8000-0000000000c1";

/// A signed-in source: the refresh gives access token `a1`.
fn signed_in(server: &mut ServerGuard) -> EchoBookSource {
    server
        .mock("POST", "/api/v1/auth/refresh")
        .with_header("content-type", "application/json")
        .with_body(
            json!({"access_token": "a1", "refresh_token": "r2", "expires_in": 900,
                   "token_type": "bearer"})
            .to_string(),
        )
        .create();
    let store = Arc::new(MemoryStore::default());
    let key = account_key(&normalize_server_url(&server.url()).unwrap(), "ann");
    store.set(&key, &Secret::new("r1")).unwrap();
    let client = ClientInfo {
        platform: Platform::Desktop,
        version: "0.1.0".into(),
    };
    EchoBookSource::restore(&server.url(), client, store, &key).unwrap()
}

fn book_json(id: &str, title: &str, formats: &[&str]) -> serde_json::Value {
    json!({
        "id": id, "repo_id": REPO, "title": title, "subtitle": null, "sort_title": title,
        "contributors": [
            {"id": AUTHOR, "name": "Ann Leckie", "sort_name": "Leckie, Ann", "role": "author"},
            {"id": "5b0c3c38-0000-4000-8000-0000000000c2", "name": "Adjoa Andoh",
             "sort_name": "Andoh, Adjoa", "role": "narrator"}
        ],
        "series": {"id": "5b0c3c38-0000-4000-8000-0000000000d1", "name": "Imperial Radch",
                   "index": 1.0},
        "language": "en", "published": "2013", "formats": formats, "duration_ms": 30000,
        "has_cover": true, "created_at": "2027-01-01T00:00:00Z",
        "updated_at": "2027-01-01T00:00:00Z"
    })
}

fn detail_json() -> serde_json::Value {
    let mut b = book_json(BOOK, "Ancillary Justice", &["epub", "mp3"]);
    let file = |id: &str, name: &str, pos: i64, format: &str, ms: Option<u64>, chapters| {
        json!({"id": id, "name": name, "position": pos, "format": format,
               "media_type": if format == "epub" {"application/epub+zip"} else {"audio/mpeg"},
               "size": 11, "sha256": "x", "duration_ms": ms, "page_count": null,
               "chapters": chapters, "toc": [], "media_overlays": false})
    };
    let extra = json!({
        "status": "ready", "description": "<p>Breq</p>", "publisher": "Orbit",
        "identifiers": {}, "subjects": ["SF"], "folder": "Ann Leckie/Ancillary Justice",
        "files": [
            file(T2, "02.mp3", 2, "mp3", Some(20000), json!([{"title": "Two", "start": 0, "end": 20}])),
            file(EPUB, "book.epub", 0, "epub", None, json!([])),
            file(T1, "01.mp3", 1, "mp3", Some(10000), json!([{"title": "One", "start": 0, "end": 10}])),
        ],
        "covers": [{"kind": "thumbnail", "media_type": "image/jpeg", "width": 400, "height": 600}]
    });
    for (k, v) in extra.as_object().unwrap() {
        b[k] = v.clone();
    }
    b
}

fn progress_json(updated_at: &str, locator: serde_json::Value) -> serde_json::Value {
    json!({"book_id": BOOK, "file_id": null, "locator": locator, "percent": 0.25,
           "finished": false, "audio_file_id": T2, "audio_seconds": 12.0,
           "audio_total_seconds": 30.0, "device_name": "Phone", "updated_at": updated_at})
}

#[test]
fn books_authors_series_and_search() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    let books = server
        .mock("GET", format!("/api/v1/repos/{REPO}/books").as_str())
        .match_header("authorization", "Bearer a1")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("author_id".into(), AUTHOR.into()),
            Matcher::UrlEncoded("limit".into(), "20".into()),
            Matcher::UrlEncoded("offset".into(), "20".into()),
        ]))
        .with_header("content-type", "application/json")
        .with_body(
            json!({"items": [book_json(BOOK, "Ancillary Justice", &["m4b", "epub"])],
                   "total": 21})
            .to_string(),
        )
        .create();
    let page = source
        .items(REPO, &Browse::Author(AUTHOR.into()), 1, 20)
        .unwrap();
    books.assert();
    assert_eq!(page.total, 21);
    let b = &page.items[0];
    assert_eq!(b.title, "Ancillary Justice");
    assert_eq!(b.authors, "Ann Leckie");
    assert_eq!(b.narrators, "Adjoa Andoh");
    assert_eq!(b.series.as_deref(), Some("Imperial Radch #1"));
    assert_eq!(b.kind, ItemKind::Both);
    assert_eq!(b.ebook_format.as_deref(), Some("epub"));
    assert_eq!(b.duration_secs, Some(30.0));
    assert_eq!(b.library_id, REPO);

    server
        .mock("GET", format!("/api/v1/repos/{REPO}/authors").as_str())
        .match_query(Matcher::Any)
        .with_header("content-type", "application/json")
        .with_body(
            json!({"items": [{"id": AUTHOR, "name": "Ann Leckie", "sort_name": "Leckie, Ann",
                              "books": 3}], "total": 1})
            .to_string(),
        )
        .create();
    server
        .mock("GET", format!("/api/v1/repos/{REPO}/series").as_str())
        .match_query(Matcher::Any)
        .with_header("content-type", "application/json")
        .with_body(json!({"items": [], "total": 0}).to_string())
        .create();
    let authors = source.authors(REPO).unwrap();
    assert_eq!(authors[0].name, "Ann Leckie");
    assert_eq!(authors[0].book_count, Some(3));
    assert!(source.series(REPO).unwrap().is_empty());

    server
        .mock("GET", format!("/api/v1/repos/{REPO}/books").as_str())
        .match_query(Matcher::UrlEncoded("q".into(), "leckie".into()))
        .with_header("content-type", "application/json")
        .with_body(
            json!({"items": [book_json(BOOK, "Ancillary Justice", &["epub"])],
                          "total": 1})
            .to_string(),
        )
        .create();
    let found = source.search(REPO, " leckie ").unwrap();
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.authors.len(), 1);

    let recent = server
        .mock("GET", format!("/api/v1/repos/{REPO}/books").as_str())
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("sort".into(), "-added".into()),
            Matcher::UrlEncoded("limit".into(), "12".into()),
        ]))
        .with_header("content-type", "application/json")
        .with_body(json!({"items": [book_json(BOOK, "New", &["epub"])], "total": 9}).to_string())
        .create();
    assert_eq!(source.recent_items(REPO, 12).unwrap()[0].title, "New");
    recent.assert();

    // Ids that could change the path are refused before anything is sent.
    assert!(source.items("../x", &Browse::All, 0, 10).is_err());
}

#[test]
fn a_book_its_files_cover_and_download() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    server
        .mock("GET", format!("/api/v1/books/{BOOK}").as_str())
        .with_header("content-type", "application/json")
        .with_body(detail_json().to_string())
        .create();
    server
        .mock("GET", format!("/api/v1/books/{BOOK}/progress").as_str())
        .with_header("content-type", "application/json")
        .with_body(progress_json("2027-01-01T10:00:00Z", json!(null)).to_string())
        .create();
    let d = source.item(BOOK).unwrap();
    assert_eq!(d.description.as_deref(), Some("<p>Breq</p>"));
    assert_eq!(d.publisher.as_deref(), Some("Orbit"));
    // Tracks in position order, on one timeline.
    let names: Vec<_> = d.tracks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["01.mp3", "02.mp3"]);
    assert_eq!(d.tracks[1].start_secs, 10.0);
    assert_eq!(d.chapters[1].title, "Two");
    assert_eq!(d.chapters[1].start_secs, 10.0);
    assert_eq!(d.chapters[1].end_secs, 30.0);
    let ebook = d.ebook.as_ref().unwrap();
    assert_eq!(ebook.url, format!("api/v1/books/{BOOK}/files/{EPUB}"));
    assert_eq!(ebook.extension(), "epub");
    let p = d.progress.as_ref().unwrap();
    assert_eq!(p.current_secs, 12.0);
    assert_eq!(p.progress, 0.25);
    assert_eq!(p.last_update_ms, 1_798_797_600_000);

    // Listening starts where the server says.
    let session = source.start_playback(BOOK, "Test").unwrap();
    assert_eq!(session.start_secs, 12.0);
    assert_eq!(session.duration_secs, 30.0);
    assert_eq!(session.tracks.len(), 2);

    server
        .mock("GET", format!("/api/v1/books/{BOOK}/cover").as_str())
        .with_header("content-type", "image/jpeg")
        .with_body(b"JPEGDATA")
        .create();
    assert_eq!(source.cover(BOOK).unwrap(), b"JPEGDATA");

    // A download picks up from a partial file with a Range request.
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("book.epub");
    std::fs::write(dir.path().join("book.epub.part"), b"hello ").unwrap();
    let ranged = server
        .mock("GET", format!("/api/v1/books/{BOOK}/files/{EPUB}").as_str())
        .match_header("range", "bytes=6-8388613")
        .match_header("authorization", "Bearer a1")
        .with_status(206)
        .with_header("content-range", "bytes 6-10/11")
        .with_body("world")
        .create();
    let seen = std::sync::Mutex::new(Vec::new());
    source
        .download(ebook, &dest, &|done, total| {
            seen.lock().unwrap().push((done, total))
        })
        .unwrap();
    ranged.assert();
    assert_eq!(std::fs::read(&dest).unwrap(), b"hello world");
    assert_eq!(seen.into_inner().unwrap(), [(11, Some(11))]);
}

#[test]
fn progress_sync_resolves_conflicts() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    let path = format!("/api/v1/books/{BOOK}/progress");
    server
        .mock("GET", path.as_str())
        .with_header("content-type", "application/json")
        .with_body(
            progress_json(
                "2027-01-01T10:00:00Z",
                json!({"type": "epub", "spine": 3, "total_progression": 0.25}),
            )
            .to_string(),
        )
        .create();
    let remote = source.progress(BOOK).unwrap().unwrap();
    assert_eq!(remote.ebook_location.as_deref(), Some("epubcfi(/6/8!/4)"));

    // Another device saved meanwhile (older than our change): ours goes on top of theirs.
    let theirs = "2027-01-01T10:05:00Z";
    let stale = server
        .mock("PUT", path.as_str())
        .match_body(Matcher::PartialJson(
            json!({"base_updated_at": "2027-01-01T10:00:00Z"}),
        ))
        .with_status(409)
        .with_header("content-type", "application/json")
        .with_body(
            json!({"detail": "a newer update is already saved",
                   "current": progress_json(theirs, json!({"type": "epub", "spine": 4}))})
            .to_string(),
        )
        .expect(1)
        .create();
    let saved = server
        .mock("PUT", path.as_str())
        .match_body(Matcher::PartialJson(json!({
            "base_updated_at": theirs,
            "locator": {"type": "epub", "spine": 5, "total_progression": 0.6},
            "percent": 0.6,
            // The listening place is kept.
            "audio_seconds": 12.0
        })))
        .with_header("content-type", "application/json")
        .with_body(
            progress_json("2027-01-01T10:06:00Z", json!({"type": "epub", "spine": 5})).to_string(),
        )
        .expect(1)
        .create();
    let update = ProgressUpdate {
        ebook_location: Some("epubcfi(/6/12!/4)".into()),
        ebook_progress: Some(0.6),
        changed_ms: 1_798_797_960_000, // 10:06
        ..Default::default()
    };
    source.update_progress(BOOK, &update).unwrap();
    stale.assert();
    saved.assert();

    // A change older than the server's is dropped, and the server's stays.
    let newer = server
        .mock("PUT", path.as_str())
        .with_status(409)
        .with_header("content-type", "application/json")
        .with_body(
            json!({"detail": "newer", "current": progress_json("2027-01-01T11:00:00Z", json!(null))})
                .to_string(),
        )
        .expect(1)
        .create();
    source.update_progress(BOOK, &update).unwrap();
    newer.assert();

    // The queue's send checks first, and keeps the server's later change.
    let sent = progress::send(
        &source,
        BOOK,
        &ProgressUpdate {
            changed_ms: 1,
            ..update
        },
    )
    .unwrap();
    assert!(matches!(sent, Sent::ServerNewer(_)));
}

#[test]
fn servers_without_progress_say_so() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    // FastAPI's answer for a route it doesn't have.
    for method in ["GET", "PUT"] {
        server
            .mock(method, format!("/api/v1/books/{BOOK}/progress").as_str())
            .with_status(404)
            .with_header("content-type", "application/json")
            .with_body(json!({"detail": "Not Found"}).to_string())
            .create();
    }
    server
        .mock("GET", "/api/v1/me/continue")
        .match_query(Matcher::Any)
        .with_status(404)
        .with_header("content-type", "application/json")
        .with_body(json!({"detail": "Not Found"}).to_string())
        .create();
    assert!(matches!(source.progress(BOOK), Err(Error::Unsupported(_))));
    assert!(matches!(
        source.update_progress(BOOK, &ProgressUpdate::default()),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        source.continue_items(10),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn no_progress_yet_is_none() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    server
        .mock("GET", format!("/api/v1/books/{BOOK}/progress").as_str())
        .with_status(404)
        .with_header("content-type", "application/json")
        .with_body(json!({"detail": "not found"}).to_string())
        .create();
    assert_eq!(source.progress(BOOK).unwrap(), None);
}

#[test]
fn continue_shelf_and_bookmarks() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    server
        .mock("GET", "/api/v1/me/continue")
        .match_query(Matcher::UrlEncoded("limit".into(), "20".into()))
        .with_header("content-type", "application/json")
        .with_body(
            json!([{
                "book": {"id": BOOK, "repo_id": REPO, "title": "Ancillary Justice",
                         "subtitle": null, "contributors": [], "formats": ["mp3"],
                         "duration_ms": 30000, "has_cover": false},
                "progress": progress_json("2027-01-01T10:00:00Z", json!({"type": "audio"}))
            }])
            .to_string(),
        )
        .create();
    let shelf = source.continue_items(20).unwrap();
    assert_eq!(shelf[0].item.title, "Ancillary Justice");
    assert_eq!(shelf[0].item.kind, ItemKind::Audiobook);
    assert_eq!(shelf[0].progress.current_secs, 12.0);

    server
        .mock("GET", format!("/api/v1/books/{BOOK}").as_str())
        .with_header("content-type", "application/json")
        .with_body(detail_json().to_string())
        .create();
    server
        .mock("GET", format!("/api/v1/books/{BOOK}/progress").as_str())
        .with_status(404)
        .with_body(json!({"detail": "not found"}).to_string())
        .create();
    let bm = "5b0c3c38-0000-4000-8000-0000000000e1";
    let add = server
        .mock("POST", format!("/api/v1/books/{BOOK}/bookmarks").as_str())
        .match_body(Matcher::PartialJson(json!({
            "kind": "bookmark", "file_id": T2, "note": "Here",
            "locator": {"type": "audio", "file_id": T2, "ms": 5000}
        })))
        .with_status(201)
        .with_header("content-type", "application/json")
        .with_body(
            json!({"id": bm, "book_id": BOOK, "kind": "bookmark", "file_id": T2,
                   "locator": {"type": "audio", "file_id": T2, "ms": 5000}, "end_locator": null,
                   "text": null, "note": "Here", "color": null,
                   "created_at": "2027-01-01T10:00:00Z", "updated_at": "2027-01-01T10:00:00Z",
                   "deleted": false, "deleted_at": null})
            .to_string(),
        )
        .create();
    let b = source.add_bookmark(BOOK, 15.0, "Here").unwrap();
    add.assert();
    assert_eq!(b.time_secs, 15.0);

    server
        .mock("GET", format!("/api/v1/books/{BOOK}/bookmarks").as_str())
        .with_header("content-type", "application/json")
        .with_body(
            json!([{"id": bm, "book_id": BOOK, "kind": "bookmark", "file_id": T2,
                    "locator": {"type": "audio", "file_id": T2, "ms": 5000},
                    "end_locator": null, "text": null, "note": "Here", "color": null,
                    "created_at": "2027-01-01T10:00:00Z", "updated_at": "2027-01-01T10:00:00Z",
                    "deleted": false, "deleted_at": null},
                   {"id": "5b0c3c38-0000-4000-8000-0000000000e2", "book_id": BOOK,
                    "kind": "highlight", "file_id": EPUB,
                    "locator": {"type": "epub", "spine": 1}, "end_locator": null,
                    "text": "words", "note": null, "color": null,
                    "created_at": "2027-01-01T10:00:00Z", "updated_at": "2027-01-01T10:00:00Z",
                    "deleted": false, "deleted_at": null}])
            .to_string(),
        )
        .create();
    let list = source.bookmarks(BOOK).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].time_secs, 15.0);
    assert_eq!(list[0].title, "Here");

    let delete = server
        .mock(
            "DELETE",
            format!("/api/v1/books/{BOOK}/bookmarks/{bm}").as_str(),
        )
        .with_status(204)
        .expect(1)
        .create();
    source.remove_bookmark(BOOK, 15.0).unwrap();
    delete.assert();
}

fn bookmark_json(
    id: &str,
    kind: &str,
    locator: serde_json::Value,
    updated: &str,
) -> serde_json::Value {
    json!({"id": id, "book_id": BOOK, "kind": kind, "file_id": EPUB, "locator": locator,
           "end_locator": null, "text": if kind == "highlight" { json!("Breq waited") } else { json!(null) },
           "note": "mine", "color": "yellow", "created_at": "2027-01-01T10:00:00Z",
           "updated_at": updated, "deleted": false, "deleted_at": null})
}

#[test]
fn highlights_and_ebook_bookmarks_from_the_web() {
    use echobook_core::source::Place;
    let mut server = Server::new();
    let source = signed_in(&mut server);
    server
        .mock("GET", format!("/api/v1/books/{BOOK}/bookmarks").as_str())
        .with_header("content-type", "application/json")
        .with_body(
            json!([
                bookmark_json(
                    "5b0c3c38-0000-4000-8000-0000000000e1",
                    "highlight",
                    json!({"type": "epub", "href": "OEBPS/ch2.xhtml", "progression": 0.5}),
                    "2027-01-01T10:00:00Z"
                ),
                bookmark_json(
                    "5b0c3c38-0000-4000-8000-0000000000e2",
                    "bookmark",
                    json!({"type": "epub", "spine": 3, "char": 120}),
                    "2027-01-01T10:00:00Z"
                ),
                bookmark_json(
                    "5b0c3c38-0000-4000-8000-0000000000e3",
                    "bookmark",
                    json!({"type": "comic", "page": 7}),
                    "2027-01-01T10:00:00Z"
                ),
            ])
            .to_string(),
        )
        .create();
    let list = source.annotations(BOOK).unwrap();
    assert_eq!(list.len(), 3);
    assert!(list[0].highlight);
    assert_eq!(list[0].text.as_deref(), Some("Breq waited"));
    assert_eq!(
        list[0].place,
        Some(Place::Epub {
            spine: None,
            href: Some("OEBPS/ch2.xhtml".into()),
            offset: None,
            progression: Some(0.5)
        })
    );
    assert_eq!(
        list[1].place,
        Some(Place::Epub {
            spine: Some(3),
            href: None,
            offset: Some(120),
            progression: None
        })
    );
    assert_eq!(list[2].place, Some(Place::Page(6)));
}

#[test]
fn changes_since_follow_the_cursor_page_by_page() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    let many: Vec<_> = (0..500)
        .map(|i| {
            let mut p = progress_json("2027-01-01T10:00:00Z", json!(null));
            p["book_id"] = json!(format!("5b0c3c38-0000-4000-8000-{i:012}"));
            p
        })
        .collect();
    let first = server
        .mock("GET", "/api/v1/me/progress")
        .match_query(Matcher::Exact("limit=500".into()))
        .with_header("content-type", "application/json")
        .with_header("EchoBook-Cursor", "p1")
        .with_body(json!(many).to_string())
        .expect(1)
        .create();
    let second = server
        .mock("GET", "/api/v1/me/progress")
        .match_query(Matcher::AllOf(vec![
            Matcher::UrlEncoded("since".into(), "p1".into()),
            Matcher::UrlEncoded("limit".into(), "500".into()),
        ]))
        .with_header("content-type", "application/json")
        .with_header("EchoBook-Cursor", "p2")
        .with_body(json!([progress_json("2027-01-01T10:00:05Z", json!(null))]).to_string())
        .expect(1)
        .create();
    server
        .mock("GET", "/api/v1/me/bookmarks")
        .match_query(Matcher::Exact("limit=500".into()))
        .with_header("content-type", "application/json")
        .with_header("EchoBook-Cursor", "b1")
        .with_body(
            json!([bookmark_json(
                "5b0c3c38-0000-4000-8000-0000000000e1",
                "highlight",
                json!({"type": "epub", "spine": 1}),
                "2027-01-01T10:00:09Z"
            )])
            .to_string(),
        )
        .create();
    let changes = source.changes_since(None).unwrap();
    first.assert();
    second.assert();
    assert_eq!(changes.progress.len(), 501);
    assert_eq!(changes.annotations.len(), 1);
    assert_eq!(changes.annotations[0].updated_ms, 1_798_797_609_000);

    // The next sync sends both cursors back; the lagging one repeats a change, which the
    // sync store passes on only once.
    let cursor = changes.cursor.clone().unwrap();
    let mut store = echobook_core::sync::SyncStore::in_memory();
    let applied = store.apply("acc", changes).unwrap();
    assert_eq!(applied.progress.len(), 501);
    server
        .mock("GET", "/api/v1/me/progress")
        .match_query(Matcher::UrlEncoded("since".into(), "p2".into()))
        .with_header("content-type", "application/json")
        .with_header("EchoBook-Cursor", "p3")
        .with_body(json!([progress_json("2027-01-01T10:00:05Z", json!(null))]).to_string())
        .create();
    server
        .mock("GET", "/api/v1/me/bookmarks")
        .match_query(Matcher::UrlEncoded("since".into(), "b1".into()))
        .with_header("content-type", "application/json")
        .with_header("EchoBook-Cursor", "b2")
        .with_body("[]")
        .create();
    let again = source.changes_since(Some(&cursor)).unwrap();
    assert_eq!(again.progress.len(), 1);
    assert!(store.apply("acc", again).unwrap().is_empty());
    assert!(store.cursor("acc").unwrap().contains("p3"));
}

#[test]
fn hiding_from_continue_and_hides_from_other_devices() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    let hide = server
        .mock("DELETE", format!("/api/v1/me/continue/{BOOK}").as_str())
        .match_header("authorization", "Bearer a1")
        .with_status(204)
        .expect(1)
        .create();
    source.hide_from_continue(BOOK).unwrap();
    hide.assert();

    // Hidden on another device: the change feed carries `hidden_at`, and the fractions.
    let mut p = progress_json("2027-01-01T10:00:05Z", json!(null));
    p["hidden_at"] = json!("2027-01-01T10:00:05Z");
    p["read_fraction"] = json!(0.17);
    p["listen_fraction"] = json!(0.42);
    server
        .mock("GET", "/api/v1/me/progress")
        .match_query(Matcher::Any)
        .with_header("content-type", "application/json")
        .with_body(json!([p]).to_string())
        .create();
    server
        .mock("GET", "/api/v1/me/bookmarks")
        .match_query(Matcher::Any)
        .with_header("content-type", "application/json")
        .with_body("[]")
        .create();
    let changes = source.changes_since(None).unwrap();
    assert_eq!(changes.hidden, vec![(BOOK.to_string(), 1_798_797_605_000)]);
    assert_eq!(changes.progress[0].ebook_progress, Some(0.17));
    assert_eq!(changes.progress[0].progress, 0.42);
}

#[test]
fn servers_without_hiding_say_so() {
    let mut server = Server::new();
    let source = signed_in(&mut server);
    server
        .mock("DELETE", format!("/api/v1/me/continue/{BOOK}").as_str())
        .with_status(404)
        .with_header("content-type", "application/json")
        .with_body(json!({"detail": "Not Found"}).to_string())
        .create();
    assert!(matches!(
        source.hide_from_continue(BOOK),
        Err(Error::Unsupported(_))
    ));
}
