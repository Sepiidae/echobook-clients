//! Books built in memory for tests.
#![allow(dead_code)]

use std::io::{Cursor, Write};

use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

pub fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    for (i, (name, data)) in entries.iter().enumerate() {
        // The EPUB `mimetype` entry is stored; everything else is deflated.
        let method = if i == 0 && *name == "mimetype" {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        w.start_file(
            *name,
            SimpleFileOptions::default().compression_method(method),
        )
        .unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

pub const CONTAINER: &str = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

pub fn xhtml(title: &str, body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<head><title>{title}</title><script>alert(1)</script></head><body>{body}</body></html>"#
    )
}

/// An EPUB 3 with a navigation document, two chapters, an image and a Media Overlay for
/// chapter 1.
pub fn epub3() -> Vec<u8> {
    epub3_with(&[])
}

/// [`epub3`] with extra entries (the narration audio, say).
pub fn epub3_with(extra: &[(&str, &[u8])]) -> Vec<u8> {
    let opf = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="id">urn:uuid:1</dc:identifier>
    <dc:title>The Test Book</dc:title>
    <dc:creator>Ann Author</dc:creator>
    <dc:language>en</dc:language>
    <meta property="media:duration">0:00:20</meta>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="c1" href="text/ch1.xhtml" media-type="application/xhtml+xml" media-overlay="s1"/>
    <item id="c2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="img" href="images/dot.png" media-type="image/png" properties="cover-image"/>
    <item id="s1" href="smil/ch1.smil" media-type="application/smil+xml"/>
    <item id="a1" href="audio/ch1.mp3" media-type="audio/mpeg"/>
  </manifest>
  <spine><itemref idref="c1"/><itemref idref="c2"/></spine>
</package>"#;
    let nav = xhtml(
        "Contents",
        r#"<nav epub:type="toc"><ol>
          <li><a href="text/ch1.xhtml">One</a>
            <ol><li><a href="text/ch1.xhtml#s2">One, part two</a></li></ol></li>
          <li><a href="text/ch2.xhtml">Two</a></li></ol></nav>"#,
    );
    let ch1 = xhtml(
        "One",
        r#"<h1 id="h">Chapter One</h1>
           <p><span id="s1">First sentence.</span> <span id="s2">Second <em>sentence</em>.</span></p>
           <p id="p2"><span id="s3">Third one.</span></p>
           <p><a href="ch2.xhtml#end">Go to two</a></p>"#,
    );
    let ch2 = xhtml(
        "Two",
        r#"<h2>Chapter Two</h2><img src="../images/dot.png" alt="A dot"/>
           <p id="end">The end.</p>"#,
    );
    let smil = r#"<?xml version="1.0"?>
<smil xmlns="http://www.w3.org/ns/SMIL" xmlns:epub="http://www.idpf.org/2007/ops" version="3.0">
  <body><seq epub:textref="../text/ch1.xhtml">
    <par id="p1"><text src="../text/ch1.xhtml#h"/><audio src="../audio/ch1.mp3" clipBegin="0s" clipEnd="1.5s"/></par>
    <par id="p2"><text src="../text/ch1.xhtml#s1"/><audio src="../audio/ch1.mp3" clipBegin="1.5s" clipEnd="00:00:04.250"/></par>
    <par id="p3"><text src="../text/ch1.xhtml#s2"/><audio src="../audio/ch1.mp3" clipBegin="4.25s" clipEnd="7500ms"/></par>
    <seq><par id="p4"><text src="../text/ch1.xhtml#s3"/><audio src="../audio/ch1.mp3" clipBegin="0:00:07.5" clipEnd="0:00:10"/></par></seq>
  </seq></body>
</smil>"#;
    let png = png_1x1();
    let mut entries: Vec<(&str, &[u8])> = vec![
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", CONTAINER.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/nav.xhtml", nav.as_bytes()),
        ("OEBPS/text/ch1.xhtml", ch1.as_bytes()),
        ("OEBPS/text/ch2.xhtml", ch2.as_bytes()),
        ("OEBPS/images/dot.png", &png),
        ("OEBPS/smil/ch1.smil", smil.as_bytes()),
    ];
    entries.extend_from_slice(extra);
    zip(&entries)
}

/// An EPUB 2 with only an NCX table of contents.
pub fn epub2() -> Vec<u8> {
    let opf = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Old Book</dc:title></metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="a" href="a.html" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx"><itemref idref="a"/></spine>
</package>"#;
    let ncx = r#"<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><navMap>
  <navPoint id="n1"><navLabel><text>Start</text></navLabel><content src="a.html"/>
    <navPoint id="n2"><navLabel><text>Middle</text></navLabel><content src="a.html#m"/></navPoint>
  </navPoint></navMap></ncx>"#;
    let a = xhtml("A", r#"<p>Hello&nbsp;there.</p><p id="m">Middle bit.</p>"#);
    zip(&[
        ("mimetype", b"application/epub+zip"),
        ("META-INF/container.xml", CONTAINER.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/toc.ncx", ncx.as_bytes()),
        ("OEBPS/a.html", a.as_bytes()),
    ])
}

/// A small valid PNG (3×2), made with the same `image` crate the reader decodes with.
pub fn png_1x1() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(3, 2, image::Rgba([200, 10, 10, 255]));
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

pub fn cbz() -> Vec<u8> {
    let png = png_1x1();
    zip(&[
        ("comic/page10.png", &png),
        ("comic/page2.png", &png),
        ("comic/page1.png", &png),
        ("__MACOSX/comic/._page1.png", b"junk"),
        (
            "ComicInfo.xml",
            b"<ComicInfo><Title>Tiny</Title><Manga>YesAndRightToLeft</Manga></ComicInfo>",
        ),
        ("notes.txt", b"not a page"),
    ])
}
