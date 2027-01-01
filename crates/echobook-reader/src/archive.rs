//! Zip access for books from anywhere: EPUB and CBZ files are zips, and a zip can be built to
//! hurt the reader (zip bombs, huge entry counts, `../` names). Every entry name is normalised and
//! checked once when the archive is opened, and every read is capped by the real number of bytes
//! produced, not the sizes the archive claims.

use std::collections::HashMap;
use std::io::{Read, Seek};

use crate::error::{ReaderError, Result};

/// Anything a zip can be read from.
pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// Limits on what the reader will unpack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Entries in the archive.
    pub max_entries: usize,
    /// Unpacked size of one entry, in bytes.
    pub max_entry_size: u64,
    /// Unpacked size of all entries together, as declared, in bytes.
    pub max_total_size: u64,
    /// Unpacked size ÷ packed size, checked for entries over 1 MiB.
    pub max_ratio: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 20_000,
            max_entry_size: 256 * 1024 * 1024,
            max_total_size: 4 * 1024 * 1024 * 1024,
            max_ratio: 250,
        }
    }
}

/// A zip archive whose entries are known to have safe, normalised names.
pub struct SafeZip {
    zip: zip::ZipArchive<Box<dyn ReadSeek>>,
    /// Normalised name → entry index. Directories are left out.
    names: HashMap<String, usize>,
    /// Normalised names in archive order.
    order: Vec<String>,
    limits: Limits,
}

impl std::fmt::Debug for SafeZip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SafeZip")
            .field("entries", &self.order.len())
            .finish()
    }
}

impl SafeZip {
    pub fn open(reader: impl ReadSeek + 'static) -> Result<Self> {
        Self::open_with(reader, Limits::default())
    }

    pub fn open_with(reader: impl ReadSeek + 'static, limits: Limits) -> Result<Self> {
        let reader: Box<dyn ReadSeek> = Box::new(reader);
        let mut zip = zip::ZipArchive::new(reader).map_err(|e| ReaderError::Zip(e.to_string()))?;
        if zip.len() > limits.max_entries {
            return Err(ReaderError::Unsafe(format!(
                "the archive has {} entries (the limit is {})",
                zip.len(),
                limits.max_entries
            )));
        }
        let mut names = HashMap::new();
        let mut order = Vec::new();
        let mut total: u64 = 0;
        for i in 0..zip.len() {
            let entry = zip
                .by_index_raw(i)
                .map_err(|e| ReaderError::Zip(e.to_string()))?;
            let raw = String::from_utf8_lossy(entry.name_raw()).into_owned();
            if entry.is_dir() {
                continue;
            }
            let name = normalise_entry_name(&raw).ok_or_else(|| {
                ReaderError::Unsafe(format!("an entry has an unsafe name: {raw:?}"))
            })?;
            if entry.size() > limits.max_entry_size {
                return Err(ReaderError::Unsafe(format!("{name} is too large")));
            }
            total = total.saturating_add(entry.size());
            if total > limits.max_total_size {
                return Err(ReaderError::Unsafe("the archive unpacks too large".into()));
            }
            // Later duplicates lose: the first entry with a name wins, as in most readers.
            if names.insert(name.clone(), i).is_none() {
                order.push(name);
            }
        }
        Ok(Self {
            zip,
            names,
            order,
            limits,
        })
    }

    /// Normalised entry names, in archive order (no directories).
    pub fn names(&self) -> &[String] {
        &self.order
    }

    pub fn contains(&self, name: &str) -> bool {
        self.lookup(name).is_some()
    }

    fn lookup(&self, name: &str) -> Option<usize> {
        self.names.get(name).copied().or_else(|| {
            // Some books get the case of a file name wrong; fall back to a case-blind match.
            let lower = name.to_lowercase();
            self.names
                .iter()
                .find(|(k, _)| k.to_lowercase() == lower)
                .map(|(_, &i)| i)
        })
    }

    /// Read an entry by its normalised name.
    pub fn read(&mut self, name: &str) -> Result<Vec<u8>> {
        let index = self
            .lookup(name)
            .ok_or_else(|| ReaderError::Missing(name.to_string()))?;
        let limits = self.limits;
        let entry = self
            .zip
            .by_index(index)
            .map_err(|e| ReaderError::Zip(e.to_string()))?;
        if entry.encrypted() {
            return Err(ReaderError::Unsupported("encrypted (DRM) files".into()));
        }
        let packed = entry.compressed_size();
        let mut out = Vec::with_capacity(entry.size().min(8 * 1024 * 1024) as usize);
        // Read one byte past the limit so an entry that lies about its size is caught.
        entry
            .take(limits.max_entry_size + 1)
            .read_to_end(&mut out)
            .map_err(|e| ReaderError::Zip(e.to_string()))?;
        let size = out.len() as u64;
        if size > limits.max_entry_size {
            return Err(ReaderError::Unsafe(format!("{name} unpacks too large")));
        }
        if size > 1024 * 1024 && size / packed.max(1) > limits.max_ratio {
            return Err(ReaderError::Unsafe(format!(
                "{name} is compressed suspiciously well (a zip bomb?)"
            )));
        }
        Ok(out)
    }

    /// Read an entry as UTF-8 text (a UTF-8 byte order mark is dropped, bad bytes replaced).
    pub fn read_text(&mut self, name: &str) -> Result<String> {
        let bytes = self.read(name)?;
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Make an entry name safe to use as a key, or refuse it: no absolute paths, drive letters, NUL
/// bytes or `..` components. Backslashes (zips made on Windows) count as separators.
pub fn normalise_entry_name(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let s = raw.replace('\\', "/");
    if s.starts_with('/') || s.as_bytes().get(1) == Some(&b':') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in s.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Resolve `href` (as found in a book: relative, maybe percent-encoded, maybe with a `#fragment`)
/// against the folder `base_dir` of the file it appears in. Returns the entry name and the
/// fragment. Links that leave the archive (`http:`, `mailto:`, too many `..`) give `None`.
pub fn resolve_href(base_dir: &str, href: &str) -> Option<(String, Option<String>)> {
    let href = href.trim();
    let (path, fragment) = match href.split_once('#') {
        Some((p, f)) => (p, Some(percent_decode(f))),
        None => (href, None),
    };
    let path = path.split('?').next().unwrap_or("");
    if let Some(colon) = path.find(':') {
        // A scheme (http:, data:, javascript: …) before any slash: not part of the book.
        if !path[..colon].contains('/') {
            return None;
        }
    }
    if path.is_empty() {
        // "#id" alone: the same file. The caller knows which file that is.
        return Some((String::new(), fragment));
    }
    let path = percent_decode(path);
    let mut parts: Vec<String> = if path.starts_with('/') {
        Vec::new()
    } else {
        base_dir
            .split('/')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    };
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p.to_string()),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some((parts.join("/"), fragment))
}

/// The folder part of an entry name (`"OEBPS/text/a.xhtml"` → `"OEBPS/text"`).
pub fn parent_dir(name: &str) -> &str {
    name.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_names_are_normalised_or_refused() {
        assert_eq!(
            normalise_entry_name("a/./b//c.xhtml").unwrap(),
            "a/b/c.xhtml"
        );
        assert_eq!(normalise_entry_name("a\\b.png").unwrap(), "a/b.png");
        for bad in [
            "../evil",
            "a/../../evil",
            "/etc/passwd",
            "C:/x",
            "c:\\x",
            "a\0b",
            "",
        ] {
            assert_eq!(normalise_entry_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn hrefs_resolve_inside_the_book_only() {
        assert_eq!(
            resolve_href("OEBPS/text", "../images/a%20b.png"),
            Some(("OEBPS/images/a b.png".into(), None))
        );
        assert_eq!(
            resolve_href("OEBPS", "ch2.xhtml#sec-1"),
            Some(("OEBPS/ch2.xhtml".into(), Some("sec-1".into())))
        );
        assert_eq!(
            resolve_href("OEBPS", "#note"),
            Some((String::new(), Some("note".into())))
        );
        assert_eq!(resolve_href("OEBPS", "../../x.xhtml"), None);
        assert_eq!(resolve_href("OEBPS", "https://example.com/x"), None);
        assert_eq!(resolve_href("OEBPS", "javascript:alert(1)"), None);
        assert_eq!(resolve_href("", "a:b/c"), None);
        assert_eq!(parent_dir("OEBPS/text/a.xhtml"), "OEBPS/text");
        assert_eq!(parent_dir("a.opf"), "");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%41%zz"), "A%zz");
    }
}
