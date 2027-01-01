//! Sync maps from a generated Media Overlay and a generated alignment.json.

mod fixtures;

use std::io::Cursor;

use echobook_core::locator::{AudioPosition, TextLocator};
use echobook_reader::Epub;
use echobook_reader::sync::{Alignment, SyncMap, SyncSource, parse_smil};

#[test]
fn media_overlay_clips() {
    let mut book = Epub::from_reader(Cursor::new(fixtures::epub3())).unwrap();
    let smil = book.resource_text("OEBPS/smil/ch1.smil").unwrap();
    let clips = parse_smil(&smil, "OEBPS/smil/ch1.smil").unwrap();
    assert_eq!(clips.len(), 4);
    assert_eq!(clips[1].text, "OEBPS/text/ch1.xhtml");
    assert_eq!(clips[1].fragment.as_deref(), Some("s1"));
    assert_eq!(clips[1].audio, "OEBPS/audio/ch1.mp3");
    assert_eq!((clips[1].begin_ms, clips[1].end_ms), (1_500, 4_250));
    assert_eq!((clips[3].begin_ms, clips[3].end_ms), (7_500, 10_000));
}

#[test]
fn media_overlay_sync_map() {
    let mut book = Epub::from_reader(Cursor::new(fixtures::epub3())).unwrap();
    let map = SyncMap::from_media_overlays(&mut book).unwrap();
    assert_eq!(map.source, SyncSource::MediaOverlay);
    assert_eq!(map.tracks, ["OEBPS/audio/ch1.mp3"]);
    assert_eq!(map.anchors.len(), 4);
    let ch = book.chapter(0).unwrap();
    let text = |a: &echobook_reader::sync::Anchor| ch.slice(a.text_start, a.text_end);
    let said: Vec<String> = map.anchors.iter().map(text).collect();
    assert_eq!(
        said,
        [
            "Chapter One",
            "First sentence.",
            "Second sentence.",
            "Third one."
        ]
    );

    // Audio → text.
    let at = map
        .at_audio(AudioPosition {
            track: 0,
            ms: 5_000,
        })
        .unwrap();
    assert_eq!(text(at), "Second sentence.");
    // Text → audio: tapping inside "Third one." plays from 7.5 s.
    let third = ch.offset_of("s3").unwrap();
    let a = map.at_text(TextLocator::new(0, third + 3)).unwrap();
    assert_eq!(
        a.audio(),
        AudioPosition {
            track: 0,
            ms: 7_500
        }
    );
}

#[test]
fn a_book_without_overlays_says_so() {
    let mut book = Epub::from_reader(Cursor::new(fixtures::epub2())).unwrap();
    assert!(SyncMap::from_media_overlays(&mut book).is_err());
}

/// An alignment like the server writes, with offsets found in this app's chapter text.
fn alignment(book: &mut Epub, with_hrefs: bool) -> Vec<u8> {
    let ch1 = book.chapter(0).unwrap();
    let ch2 = book.chapter(1).unwrap();
    let seg = |text: &str, c: &echobook_reader::Chapter, start, end| {
        let s = c.text.find(text).unwrap();
        let s = c.text[..s].chars().count();
        serde_json::json!({"kind": "text", "char_start": s, "char_end": s + text.chars().count(),
            "start_ms": start, "end_ms": end})
    };
    let href = |h: &str| {
        if with_hrefs {
            serde_json::json!(h)
        } else {
            serde_json::Value::Null
        }
    };
    serde_json::json!({
        "version": 1, "generator": "echobook", "model": "m", "voice": "v", "speed": 1.0,
        "narrator": "N", "m4b": "book.m4b", "duration_ms": 9000,
        "chapters": [
            {"index": 0, "title": "One", "href": href("text/ch1.xhtml"), "text_sha256": "x",
             "text_length": ch1.chars, "mp3": "chapter-001.mp3", "m4b_start_ms": 0,
             "duration_ms": 5000, "segments": [
                {"kind": "title", "char_start": 0, "char_end": 3, "start_ms": 0, "end_ms": 800},
                seg("First sentence.", &ch1, 1000, 2500),
                seg("Second sentence.", &ch1, 2500, 4000)]},
            {"index": 1, "title": "Two", "href": href("text/ch2.xhtml"), "text_sha256": "y",
             "text_length": ch2.chars, "mp3": "chapter-002.mp3", "m4b_start_ms": 5000,
             "duration_ms": 4000, "segments": [seg("The end.", &ch2, 500, 1500)]}
        ]
    })
    .to_string()
    .into_bytes()
}

#[test]
fn generated_alignment_with_one_m4b_or_chapter_mp3s() {
    let mut book = Epub::from_reader(Cursor::new(fixtures::epub3())).unwrap();
    for with_hrefs in [true, false] {
        let a = Alignment::parse(&alignment(&mut book, with_hrefs)).unwrap();

        let m4b = SyncMap::from_alignment(&mut book, &a, &["book.m4b".into()]).unwrap();
        assert_eq!(m4b.source, SyncSource::Generated);
        assert_eq!(m4b.anchors.len(), 3, "title segments are skipped");
        let end = m4b
            .at_audio(AudioPosition {
                track: 0,
                ms: 5_700,
            })
            .unwrap();
        assert_eq!(end.spine, 1);
        let ch2 = book.chapter(1).unwrap();
        assert_eq!(ch2.slice(end.text_start, end.text_end), "The end.");

        // Per-chapter MP3s, picked in a different order: matched by name.
        let names = ["chapter-002.mp3".to_string(), "chapter-001.mp3".to_string()];
        let mp3s = SyncMap::from_alignment(&mut book, &a, &names).unwrap();
        let end = mp3s.at_audio(AudioPosition { track: 0, ms: 700 }).unwrap();
        assert_eq!(end.spine, 1);
        let first = mp3s.at_text(TextLocator::new(0, 0)).unwrap();
        assert_eq!(
            first.audio(),
            AudioPosition {
                track: 1,
                ms: 1_000
            }
        );
    }
}

#[test]
fn alignment_versions_and_garbage() {
    assert!(Alignment::parse(b"{}").is_err());
    assert!(Alignment::parse(br#"{"version": 2, "chapters": []}"#).is_err());
    let mut book = Epub::from_reader(Cursor::new(fixtures::epub3())).unwrap();
    let empty = Alignment::parse(br#"{"version": 1, "chapters": []}"#).unwrap();
    assert!(SyncMap::from_alignment(&mut book, &empty, &["a.m4b".into()]).is_err());
}
