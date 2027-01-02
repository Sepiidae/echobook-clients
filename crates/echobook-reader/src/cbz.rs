//! Comic book archives (CBZ): a zip of page images, read in natural name order.

use std::cmp::Ordering;
use std::path::Path;

use crate::archive::{ReadSeek, SafeZip};
use crate::dom;
use crate::error::{ReaderError, Result};

const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp"];

#[derive(Debug)]
pub struct Comic {
    zip: SafeZip,
    /// Page entry names in reading order.
    pub pages: Vec<String>,
    /// From `ComicInfo.xml`, if the archive has one.
    pub title: Option<String>,
    /// `ComicInfo.xml` says the book reads right to left (manga).
    pub right_to_left: bool,
}

impl Comic {
    pub fn open(path: &Path) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        Self::from_reader(std::io::BufReader::new(file))
    }

    pub fn from_reader(reader: impl ReadSeek + 'static) -> Result<Self> {
        Self::from_zip(SafeZip::open(reader)?)
    }

    pub fn from_zip(mut zip: SafeZip) -> Result<Self> {
        let mut pages: Vec<String> = zip.names().iter().filter(|n| is_page(n)).cloned().collect();
        if pages.is_empty() {
            return Err(ReaderError::Malformed("the comic has no pages".into()));
        }
        pages.sort_by(|a, b| natural_cmp(a, b));
        let (mut title, mut right_to_left) = (None, false);
        let info = zip
            .names()
            .iter()
            .find(|n| n.eq_ignore_ascii_case("ComicInfo.xml"))
            .cloned();
        if let Some(info) = info
            && let Ok(text) = zip.read_text(&info)
            && let Ok(root) = dom::parse(&text)
        {
            title = root
                .child("Title")
                .map(|t| t.text())
                .filter(|t| !t.is_empty());
            right_to_left = root
                .child("Manga")
                .is_some_and(|m| m.text() == "YesAndRightToLeft");
        }
        Ok(Self {
            zip,
            pages,
            title,
            right_to_left,
        })
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// The encoded image of page `index`.
    pub fn page(&mut self, index: usize) -> Result<Vec<u8>> {
        let name = self
            .pages
            .get(index)
            .ok_or_else(|| ReaderError::Missing(format!("page {}", index + 1)))?
            .clone();
        self.zip.read(&name)
    }
}

fn is_page(name: &str) -> bool {
    let file = name.rsplit('/').next().unwrap_or(name);
    if file.starts_with('.') || name.starts_with("__MACOSX/") {
        return false;
    }
    file.rsplit_once('.')
        .is_some_and(|(_, ext)| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Compare names so that `page2` comes before `page10`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let da = a.iter().take_while(|c| c.is_ascii_digit()).count();
                let db = b.iter().take_while(|c| c.is_ascii_digit()).count();
                let (na, nb) = (trim_zeros(&a[..da]), trim_zeros(&b[..db]));
                let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
                if ord != Ordering::Equal {
                    return ord;
                }
                a = &a[da..];
                b = &b[db..];
            }
            (Some(x), Some(y)) => {
                let ord = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                a = &a[1..];
                b = &b[1..];
            }
        }
    }
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let n = d.iter().take_while(|&&c| c == b'0').count();
    &d[n.min(d.len().saturating_sub(1))..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec!["p10.jpg", "p2.jpg", "P1.jpg", "p02b.jpg", "a/p3.jpg"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["a/p3.jpg", "P1.jpg", "p2.jpg", "p02b.jpg", "p10.jpg"]);
        assert!(is_page("x/01.PNG"));
        assert!(!is_page("__MACOSX/01.png"));
        assert!(!is_page("x/.hidden.png"));
        assert!(!is_page("ComicInfo.xml"));
    }
}

#[cfg(test)]
mod pse_tests {
    use super::*;

    /// The CBZ that OPDS page streaming writes (echobook-core's `opds::pse`) opens here.
    #[test]
    fn streamed_pages_open_as_a_comic() {
        let files = vec![
            ("0002.jpg".to_string(), vec![0xFF, 0xD8, 2]),
            ("0001.png".to_string(), vec![0x89, b'P', b'N', b'G', 1]),
        ];
        let mut bytes = Vec::new();
        echobook_core::opds::pse::write_stored_zip(&mut bytes, &files).unwrap();
        let mut comic = Comic::from_reader(std::io::Cursor::new(bytes)).unwrap();
        assert_eq!(comic.page_count(), 2);
        assert_eq!(comic.page(0).unwrap(), vec![0x89, b'P', b'N', b'G', 1]);
    }
}
