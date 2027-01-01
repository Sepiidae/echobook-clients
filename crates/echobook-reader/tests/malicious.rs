//! Archives built to hurt the reader are refused, not unpacked.

mod fixtures;

use std::io::{Cursor, Write};

use echobook_reader::archive::{Limits, SafeZip};
use echobook_reader::{Comic, Epub, ReaderError};
use zip::write::{SimpleFileOptions, ZipWriter};

#[test]
fn path_traversal_names_are_refused() {
    for name in [
        "../evil.xhtml",
        "OEBPS/../../evil",
        "/etc/passwd",
        "C:\\Windows\\x",
        "a\\..\\..\\b",
    ] {
        let bytes = fixtures::zip(&[("ok.png", b"x"), (name, b"x")]);
        let err = SafeZip::open(Cursor::new(bytes)).unwrap_err();
        assert!(matches!(err, ReaderError::Unsafe(_)), "{name}: {err}");
    }
}

#[test]
fn a_container_pointing_outside_the_book_is_refused() {
    let container =
        r#"<container><rootfiles><rootfile full-path="../../etc/passwd"/></rootfiles></container>"#;
    let bytes = fixtures::zip(&[("META-INF/container.xml", container.as_bytes())]);
    assert!(Epub::from_reader(Cursor::new(bytes)).is_err());
}

#[test]
fn zip_bombs_are_refused() {
    // 20 MiB of zeros deflates to a few kilobytes: far past the ratio limit.
    let zeros = vec![0u8; 20 * 1024 * 1024];
    let bytes = fixtures::zip(&[("bomb.png", &zeros)]);
    let mut zip = SafeZip::open(Cursor::new(bytes.clone())).unwrap();
    let err = zip.read("bomb.png").unwrap_err();
    assert!(err.to_string().contains("zip bomb"), "{err}");
    // And a comic made of it can't be read either.
    let mut comic = Comic::from_reader(Cursor::new(bytes)).unwrap();
    assert!(comic.page(0).is_err());
}

#[test]
fn entry_and_total_size_limits() {
    let small = Limits {
        max_entries: 3,
        max_entry_size: 1024,
        max_total_size: 1500,
        max_ratio: 250,
    };
    let big = vec![7u8; 2048];
    let bytes = fixtures::zip(&[("a", &big)]);
    let err = SafeZip::open_with(Cursor::new(bytes), small).unwrap_err();
    assert!(matches!(err, ReaderError::Unsafe(_)), "{err}");

    let kb = vec![1u8; 1000];
    let bytes = fixtures::zip(&[("a", &kb), ("b", &kb)]);
    assert!(SafeZip::open_with(Cursor::new(bytes), small).is_err());

    let bytes = fixtures::zip(&[("a", b"1"), ("b", b"2"), ("c", b"3"), ("d", b"4")]);
    let err = SafeZip::open_with(Cursor::new(bytes), small).unwrap_err();
    assert!(err.to_string().contains("entries"), "{err}");
}

#[test]
fn an_entry_that_lies_about_its_size_is_cut_off() {
    // Declare a small size in the headers, then write more: the reader must stop at its limit
    // based on the bytes it really gets, not trust the header.
    let limits = Limits {
        max_entry_size: 4096,
        ..Limits::default()
    };
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    w.start_file("x.png", opts).unwrap();
    w.write_all(&vec![3u8; 10_000]).unwrap();
    let mut bytes = w.finish().unwrap().into_inner();
    // Patch the central directory's uncompressed size (offset 24 in the entry) to 100 bytes.
    let cd = bytes
        .windows(4)
        .rposition(|w| w == [0x50, 0x4b, 0x01, 0x02])
        .unwrap();
    bytes[cd + 24..cd + 28].copy_from_slice(&100u32.to_le_bytes());
    match SafeZip::open_with(Cursor::new(bytes), limits) {
        Err(_) => {} // refused up front: fine
        Ok(mut zip) => assert!(zip.read("x.png").is_err()),
    }
}

#[test]
fn deeply_nested_xhtml_is_refused_not_overflowed() {
    let deep = format!("{}{}", "<div>".repeat(100_000), "</div>".repeat(100_000));
    let ch = fixtures::xhtml("x", &deep);
    let opf = r#"<package><metadata/><manifest><item id="a" href="a.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="a"/></spine></package>"#;
    let bytes = fixtures::zip(&[
        ("META-INF/container.xml", fixtures::CONTAINER.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/a.xhtml", ch.as_bytes()),
    ]);
    let mut book = Epub::from_reader(Cursor::new(bytes)).unwrap();
    assert!(matches!(book.chapter(0), Err(ReaderError::Unsafe(_))));
}

#[test]
fn entity_expansion_is_not_performed() {
    let laughs = r#"<?xml version="1.0"?><!DOCTYPE lolz [<!ENTITY lol "lol"><!ENTITY lol2 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">]><html><body><p>&lol2;</p></body></html>"#;
    let opf = r#"<package><metadata/><manifest><item id="a" href="a.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="a"/></spine></package>"#;
    let bytes = fixtures::zip(&[
        ("META-INF/container.xml", fixtures::CONTAINER.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/a.xhtml", laughs.as_bytes()),
    ]);
    let mut book = Epub::from_reader(Cursor::new(bytes)).unwrap();
    assert_eq!(book.chapter(0).unwrap().text, "&lol2;");
}
