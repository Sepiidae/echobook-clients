//! EPUB and CBZ parsing and locators, on books built in memory.

mod fixtures;

use std::io::Cursor;

use echobook_core::locator::TextLocator;
use echobook_reader::content::{BlockKind, Link};
use echobook_reader::{Comic, Epub, picture};

#[test]
fn epub3_metadata_spine_toc_and_chapters() {
    let mut book = Epub::from_reader(Cursor::new(fixtures::epub3())).unwrap();
    assert_eq!(book.metadata.title, "The Test Book");
    assert_eq!(book.metadata.authors, ["Ann Author"]);
    assert_eq!(book.metadata.language.as_deref(), Some("en"));
    assert_eq!(book.spine.len(), 2);
    assert_eq!(book.spine[0].href, "OEBPS/text/ch1.xhtml");
    assert_eq!(book.cover.as_deref(), Some("OEBPS/images/dot.png"));
    assert_eq!(
        book.manifest_item("c1").unwrap().media_overlay.as_deref(),
        Some("s1")
    );

    let titles: Vec<_> = book
        .toc
        .iter()
        .map(|t| (t.title.as_str(), t.depth, t.spine))
        .collect();
    assert_eq!(
        titles,
        [
            ("One", 0, Some(0)),
            ("One, part two", 1, Some(0)),
            ("Two", 0, Some(1))
        ]
    );
    let part_two = book.toc[1].clone();
    let loc = book.resolve_toc(&part_two).unwrap();
    let ch1 = book.chapter(0).unwrap();
    assert_eq!(loc, TextLocator::new(0, ch1.offset_of("s2").unwrap()));
    assert_eq!(ch1.slice(loc.offset, loc.offset + 6), "Second");
    assert!(!ch1.text.contains("alert"));

    // A link to another chapter's id.
    let link = ch1
        .blocks
        .iter()
        .flat_map(|b| &b.spans)
        .find_map(|s| s.link.clone())
        .unwrap();
    assert!(matches!(&link, Link::Internal { fragment: Some(f), .. } if f == "end"));
    let target = book.resolve_link(0, &link).unwrap();
    let ch2 = book.chapter(1).unwrap();
    assert_eq!(target.spine, 1);
    assert_eq!(ch2.slice(target.offset, target.offset + 8), "The end.");

    // The image can be read and decoded.
    let BlockKind::Image { src, alt } = &ch2.blocks[1].kind else {
        panic!("expected an image, got {:?}", ch2.blocks[1].kind)
    };
    assert_eq!(alt, "A dot");
    let pic = picture::decode(&book.resource(src).unwrap()).unwrap();
    assert_eq!((pic.width, pic.height, pic.rgba.len()), (3, 2, 24));
}

#[test]
fn epub2_ncx_table_of_contents() {
    let mut book = Epub::from_reader(Cursor::new(fixtures::epub2())).unwrap();
    assert_eq!(book.metadata.title, "Old Book");
    assert_eq!(book.toc.len(), 2);
    assert_eq!(book.toc[1].title, "Middle");
    assert_eq!(book.toc[1].depth, 1);
    let entry = book.toc[1].clone();
    let loc = book.resolve_toc(&entry).unwrap();
    let ch = book.chapter(0).unwrap();
    assert_eq!(ch.text, "Hello there.\n\nMiddle bit.");
    assert_eq!(loc, TextLocator::new(0, 14));
    assert_eq!(ch.block_at(loc.offset), Some(1));
}

#[test]
fn locators_survive_a_round_trip_through_text() {
    let mut book = Epub::from_reader(Cursor::new(fixtures::epub3())).unwrap();
    let ch = book.chapter(0).unwrap();
    for (i, block) in ch.blocks.iter().enumerate() {
        let loc = TextLocator::new(0, block.start);
        let back: TextLocator = loc.to_string().parse().unwrap();
        assert_eq!(ch.block_at(back.offset), Some(i));
    }
}

#[test]
fn comics_in_natural_order() {
    let mut comic = Comic::from_reader(Cursor::new(fixtures::cbz())).unwrap();
    assert_eq!(
        comic.pages,
        ["comic/page1.png", "comic/page2.png", "comic/page10.png"]
    );
    assert_eq!(comic.title.as_deref(), Some("Tiny"));
    assert!(comic.right_to_left);
    let pic = picture::decode(&comic.page(2).unwrap()).unwrap();
    assert_eq!(pic.width, 3);
    assert!(comic.page(3).is_err());
}

#[test]
fn not_an_epub() {
    let bytes = fixtures::zip(&[("hello.txt", b"hi")]);
    let err = Epub::from_reader(Cursor::new(bytes)).unwrap_err();
    assert!(err.to_string().contains("not an EPUB"), "{err}");
    assert!(Epub::from_reader(Cursor::new(b"not a zip".to_vec())).is_err());
    assert!(Comic::from_reader(Cursor::new(fixtures::zip(&[("a.txt", b"x")]))).is_err());
    assert!(picture::decode(b"\x89PNG garbage").is_err());
}
