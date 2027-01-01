//! EPUB 2 and 3: container, package (OPF) metadata, manifest, spine and table of contents (EPUB 3
//! navigation document, or the EPUB 2 NCX).

use std::collections::HashMap;
use std::path::Path;

use echobook_core::locator::TextLocator;

use crate::archive::{Limits, ReadSeek, SafeZip, parent_dir, resolve_href};
use crate::content::{Block, BlockKind, Chapter, Link, chapter_from_xhtml};
use crate::dom::{self, Element};
use crate::error::{ReaderError, Result};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metadata {
    pub title: String,
    pub authors: Vec<String>,
    pub language: Option<String>,
    pub identifier: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ManifestItem {
    pub id: String,
    /// Entry name in the archive.
    pub href: String,
    pub media_type: String,
    pub properties: Vec<String>,
    /// The manifest id of this item's Media Overlay (SMIL), if it has one.
    pub media_overlay: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SpineItem {
    pub idref: String,
    pub href: String,
    pub media_type: String,
    pub linear: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TocEntry {
    pub title: String,
    /// 0 for top-level entries.
    pub depth: usize,
    pub href: String,
    pub fragment: Option<String>,
    /// The spine item it points into, if any.
    pub spine: Option<usize>,
}

/// An open EPUB.
#[derive(Debug)]
pub struct Epub {
    zip: SafeZip,
    pub metadata: Metadata,
    /// The package document's entry name.
    pub opf: String,
    pub manifest: Vec<ManifestItem>,
    pub spine: Vec<SpineItem>,
    pub toc: Vec<TocEntry>,
    /// The cover image's entry name, if the book names one.
    pub cover: Option<String>,
}

impl Epub {
    pub fn open(path: &Path) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        Self::from_reader(std::io::BufReader::new(file))
    }

    pub fn from_reader(reader: impl ReadSeek + 'static) -> Result<Self> {
        Self::from_zip(SafeZip::open_with(reader, Limits::default())?)
    }

    pub fn from_zip(mut zip: SafeZip) -> Result<Self> {
        let container = zip.read_text("META-INF/container.xml").map_err(|_| {
            ReaderError::Malformed("not an EPUB (no META-INF/container.xml)".into())
        })?;
        let container = dom::parse(&container)?;
        let opf = container
            .descendants()
            .into_iter()
            .filter(|e| e.is("rootfile"))
            .find(|e| {
                e.attr("media-type")
                    .is_none_or(|t| t == "application/oebps-package+xml")
            })
            .and_then(|e| e.attr("full-path"))
            .and_then(|p| resolve_href("", p))
            .map(|(p, _)| p)
            .ok_or_else(|| ReaderError::Malformed("the container names no package".into()))?;
        let package = dom::parse(&zip.read_text(&opf)?)?;
        let opf_dir = parent_dir(&opf).to_string();

        let metadata = read_metadata(&package);
        let mut manifest = Vec::new();
        if let Some(m) = package.child("manifest") {
            for item in m.elements().filter(|e| e.is("item")) {
                let (Some(id), Some(href)) = (item.attr("id"), item.attr("href")) else {
                    continue;
                };
                let Some((href, _)) = resolve_href(&opf_dir, href) else {
                    continue;
                };
                manifest.push(ManifestItem {
                    id: id.to_string(),
                    href,
                    media_type: item.attr("media-type").unwrap_or("").to_string(),
                    properties: item
                        .attr("properties")
                        .unwrap_or("")
                        .split_whitespace()
                        .map(str::to_string)
                        .collect(),
                    media_overlay: item.attr("media-overlay").map(str::to_string),
                });
            }
        }
        let by_id: HashMap<&str, &ManifestItem> =
            manifest.iter().map(|m| (m.id.as_str(), m)).collect();
        let spine_el = package.child("spine");
        let mut spine = Vec::new();
        if let Some(s) = spine_el {
            for r in s.elements().filter(|e| e.is("itemref")) {
                let Some(item) = r.attr("idref").and_then(|id| by_id.get(id)) else {
                    continue;
                };
                spine.push(SpineItem {
                    idref: item.id.clone(),
                    href: item.href.clone(),
                    media_type: item.media_type.clone(),
                    linear: r.attr("linear") != Some("no"),
                });
            }
        }
        if spine.is_empty() {
            return Err(ReaderError::Malformed(
                "the book has no reading order".into(),
            ));
        }

        let cover = manifest
            .iter()
            .find(|m| m.properties.iter().any(|p| p == "cover-image"))
            .map(|m| m.href.clone())
            .or_else(|| {
                let id = package
                    .find("metadata")?
                    .elements()
                    .find(|e| e.is("meta") && e.attr("name") == Some("cover"))?
                    .attr("content")?;
                by_id.get(id).map(|m| m.href.clone())
            });

        let mut book = Epub {
            zip,
            metadata,
            opf,
            manifest: manifest.clone(),
            spine,
            toc: Vec::new(),
            cover,
        };
        // A broken table of contents shouldn't stop the book opening.
        let nav = manifest
            .iter()
            .find(|m| m.properties.iter().any(|p| p == "nav"));
        let ncx = spine_el
            .and_then(|s| s.attr("toc"))
            .and_then(|id| manifest.iter().find(|m| m.id == id))
            .or_else(|| {
                manifest
                    .iter()
                    .find(|m| m.media_type == "application/x-dtbncx+xml")
            });
        let mut toc = match nav {
            Some(nav) => book.read_nav(&nav.href).unwrap_or_default(),
            None => Vec::new(),
        };
        if toc.is_empty()
            && let Some(ncx) = ncx
        {
            toc = book.read_ncx(&ncx.href).unwrap_or_default();
        }
        for entry in &mut toc {
            entry.spine = book.spine_index(&entry.href);
        }
        book.toc = toc;
        Ok(book)
    }

    /// The spine index of an entry name.
    pub fn spine_index(&self, href: &str) -> Option<usize> {
        self.spine.iter().position(|s| s.href == href).or_else(|| {
            let lower = href.to_lowercase();
            self.spine
                .iter()
                .position(|s| s.href.to_lowercase() == lower)
        })
    }

    pub fn manifest_item(&self, id: &str) -> Option<&ManifestItem> {
        self.manifest.iter().find(|m| m.id == id)
    }

    /// Load and lay out spine item `index`.
    pub fn chapter(&mut self, index: usize) -> Result<Chapter> {
        let item = self
            .spine
            .get(index)
            .ok_or_else(|| ReaderError::Missing(format!("chapter {}", index + 1)))?
            .clone();
        if item.media_type.starts_with("image/") && item.media_type != "image/svg+xml" {
            // A picture as a page, as in some illustrated books.
            return Ok(Chapter {
                href: item.href.clone(),
                title: None,
                blocks: vec![Block {
                    kind: BlockKind::Image {
                        src: item.href.clone(),
                        alt: String::new(),
                    },
                    spans: Vec::new(),
                    start: 0,
                    len: 0,
                }],
                ..Chapter::default()
            });
        }
        let text = self.zip.read_text(&item.href)?;
        let root = dom::parse(&text)?;
        Ok(chapter_from_xhtml(&root, &item.href))
    }

    /// Read any file in the book (an image, a SMIL file) by entry name.
    pub fn resource(&mut self, href: &str) -> Result<Vec<u8>> {
        self.zip.read(href)
    }

    pub fn resource_text(&mut self, href: &str) -> Result<String> {
        self.zip.read_text(href)
    }

    /// Where an internal link goes. `from` is the chapter the link is in (for `#id` links).
    /// Loads the target chapter to find an id's offset, so call it on a click, not every frame.
    pub fn resolve_link(&mut self, from: usize, link: &Link) -> Option<TextLocator> {
        let Link::Internal { href, fragment } = link else {
            return None;
        };
        let spine = if href.is_empty() {
            from
        } else {
            self.spine_index(href)?
        };
        let offset = match fragment {
            Some(id) => self
                .chapter(spine)
                .ok()
                .and_then(|c| c.offset_of(id))
                .unwrap_or(0),
            None => 0,
        };
        Some(TextLocator::new(spine, offset))
    }

    /// Where a table-of-contents entry goes.
    pub fn resolve_toc(&mut self, entry: &TocEntry) -> Option<TextLocator> {
        let spine = entry.spine?;
        self.resolve_link(
            spine,
            &Link::Internal {
                href: String::new(),
                fragment: entry.fragment.clone(),
            },
        )
    }

    fn read_nav(&mut self, href: &str) -> Result<Vec<TocEntry>> {
        let root = dom::parse(&self.zip.read_text(href)?)?;
        let base = parent_dir(href).to_string();
        let navs: Vec<&Element> = root
            .descendants()
            .into_iter()
            .filter(|e| e.is("nav"))
            .collect();
        let Some(nav) = navs
            .iter()
            .find(|n| {
                n.attr("epub:type")
                    .is_some_and(|t| t.split_whitespace().any(|w| w == "toc"))
            })
            .or(navs.first())
        else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        if let Some(ol) = nav.child("ol") {
            nav_list(ol, 0, &base, &mut out);
        }
        Ok(out)
    }

    fn read_ncx(&mut self, href: &str) -> Result<Vec<TocEntry>> {
        let root = dom::parse(&self.zip.read_text(href)?)?;
        let base = parent_dir(href).to_string();
        let mut out = Vec::new();
        if let Some(map) = root.find("navMap") {
            ncx_points(map, 0, &base, &mut out);
        }
        Ok(out)
    }
}

fn read_metadata(package: &Element) -> Metadata {
    let Some(m) = package.child("metadata") else {
        return Metadata::default();
    };
    let all = |name: &str| -> Vec<String> {
        m.descendants()
            .into_iter()
            .filter(|e| e.is(name))
            .map(|e| e.text())
            .filter(|t| !t.is_empty())
            .collect()
    };
    Metadata {
        title: all("title").into_iter().next().unwrap_or_default(),
        authors: all("creator"),
        language: all("language").into_iter().next(),
        identifier: all("identifier").into_iter().next(),
    }
}

fn nav_list(ol: &Element, depth: usize, base: &str, out: &mut Vec<TocEntry>) {
    if depth > 16 {
        return;
    }
    for li in ol.elements().filter(|e| e.is("li")) {
        let link = li.child("a").or_else(|| li.child("span"));
        if let Some(a) = link {
            let title = a.text();
            if let Some((href, fragment)) = a.attr("href").and_then(|h| resolve_href(base, h)) {
                out.push(TocEntry {
                    title,
                    depth,
                    href,
                    fragment,
                    spine: None,
                });
            }
        }
        if let Some(sub) = li.child("ol") {
            nav_list(sub, depth + 1, base, out);
        }
    }
}

fn ncx_points(parent: &Element, depth: usize, base: &str, out: &mut Vec<TocEntry>) {
    if depth > 16 {
        return;
    }
    for p in parent.elements().filter(|e| e.is("navPoint")) {
        let title = p.child("navLabel").map(|l| l.text()).unwrap_or_default();
        if let Some((href, fragment)) = p
            .child("content")
            .and_then(|c| c.attr("src"))
            .and_then(|s| resolve_href(base, s))
        {
            out.push(TocEntry {
                title,
                depth,
                href,
                fragment,
                spine: None,
            });
        }
        ncx_points(p, depth + 1, base, out);
    }
}
