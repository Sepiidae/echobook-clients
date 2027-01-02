//! OPDS Page Streaming (OPDS-PSE): a comic served one page image at a time. The app's comic
//! reader reads CBZ files from the offline cache, so the pages are fetched in order and written
//! into a CBZ (a ZIP with the images stored uncompressed). Pages already fetched are kept in a
//! folder next to the destination, so a broken download resumes.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Refuse page counts that no real comic has, so a broken feed can't fill the disk.
pub const MAX_PAGES: usize = 5000;

/// The URL of page `page` (0-based) from a PSE template.
pub fn page_url(template: &str, page: usize, max_width: u32) -> String {
    template
        .replace("{pageNumber}", &page.to_string())
        .replace("{maxWidth}", &max_width.to_string())
}

/// A picture's file extension from its media type or first bytes.
pub fn image_extension(mime: Option<&str>, bytes: &[u8]) -> &'static str {
    match mime.unwrap_or_default() {
        m if m.contains("png") => "png",
        m if m.contains("webp") => "webp",
        m if m.contains("gif") => "gif",
        m if m.contains("jpeg") || m.contains("jpg") => "jpg",
        _ if bytes.starts_with(&[0x89, b'P', b'N', b'G']) => "png",
        _ if bytes.len() > 12 && &bytes[8..12] == b"WEBP" => "webp",
        _ if bytes.starts_with(b"GIF8") => "gif",
        _ => "jpg",
    }
}

/// The folder where the pages of `dest` wait until the CBZ is written.
pub fn pages_dir(dest: &Path) -> PathBuf {
    dest.with_file_name(format!(
        "{}.pages",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("comic")
    ))
}

/// Fetch `count` pages with `fetch(page) -> (bytes, media type)` and write them to `dest` as a
/// CBZ. `progress` is told pages done and the count.
pub fn download_pages(
    dest: &Path,
    count: usize,
    progress: &dyn Fn(u64, Option<u64>),
    fetch: &dyn Fn(usize) -> Result<(Vec<u8>, Option<String>)>,
) -> Result<()> {
    let storage = |e: std::io::Error| Error::Storage(e.to_string());
    if count == 0 || count > MAX_PAGES {
        return Err(Error::Decode(format!(
            "the catalog says this comic has {count} pages"
        )));
    }
    let dir = pages_dir(dest);
    std::fs::create_dir_all(&dir).map_err(storage)?;
    let mut names = Vec::with_capacity(count);
    for page in 0..count {
        let stem = format!("{:04}", page + 1);
        let existing = std::fs::read_dir(&dir)
            .map_err(storage)?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.starts_with(&format!("{stem}.")) && !n.ends_with(".part"));
        let name = match existing {
            Some(n) => n,
            None => {
                let (bytes, mime) = fetch(page)?;
                let name = format!("{stem}.{}", image_extension(mime.as_deref(), &bytes));
                let part = dir.join(format!("{name}.part"));
                std::fs::write(&part, &bytes).map_err(storage)?;
                std::fs::rename(&part, dir.join(&name)).map_err(storage)?;
                name
            }
        };
        names.push(name);
        progress(page as u64 + 1, Some(count as u64));
    }
    let part = dest.with_extension("cbz.part");
    {
        let mut out = std::io::BufWriter::new(std::fs::File::create(&part).map_err(storage)?);
        let files: Vec<(String, Vec<u8>)> = names
            .iter()
            .map(|n| std::fs::read(dir.join(n)).map(|b| (n.clone(), b)))
            .collect::<std::io::Result<_>>()
            .map_err(storage)?;
        write_stored_zip(&mut out, &files).map_err(storage)?;
        out.flush().map_err(storage)?;
    }
    std::fs::rename(&part, dest).map_err(storage)?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// A ZIP with every file stored (not compressed): pictures are compressed already.
pub fn write_stored_zip(out: &mut impl Write, files: &[(String, Vec<u8>)]) -> std::io::Result<()> {
    let too_big = || std::io::Error::other("the comic is too large for a ZIP file");
    let mut central = Vec::new();
    let mut offset: u32 = 0;
    for (name, data) in files {
        let crc = crc32(data);
        let size = u32::try_from(data.len()).map_err(|_| too_big())?;
        let name_len = u16::try_from(name.len()).map_err(|_| too_big())?;
        let mut local = Vec::with_capacity(30 + name.len());
        local.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        local.extend_from_slice(&10u16.to_le_bytes()); // version needed
        local.extend_from_slice(&0u16.to_le_bytes()); // flags
        local.extend_from_slice(&0u16.to_le_bytes()); // stored
        local.extend_from_slice(&0u32.to_le_bytes()); // time, date
        local.extend_from_slice(&crc.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&size.to_le_bytes());
        local.extend_from_slice(&name_len.to_le_bytes());
        local.extend_from_slice(&0u16.to_le_bytes());
        local.extend_from_slice(name.as_bytes());
        out.write_all(&local)?;
        out.write_all(data)?;

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // made by
        central.extend_from_slice(&10u16.to_le_bytes()); // needed
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&[0; 8]); // extra, comment, disk, internal attributes
        central.extend_from_slice(&0u32.to_le_bytes()); // external attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());

        offset = offset
            .checked_add(u32::try_from(local.len() + data.len()).map_err(|_| too_big())?)
            .ok_or_else(too_big)?;
    }
    let count = u16::try_from(files.len()).map_err(|_| too_big())?;
    let central_len = u32::try_from(central.len()).map_err(|_| too_big())?;
    out.write_all(&central)?;
    let mut end = Vec::with_capacity(22);
    end.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    end.extend_from_slice(&[0; 4]); // disk numbers
    end.extend_from_slice(&count.to_le_bytes());
    end.extend_from_slice(&count.to_le_bytes());
    end.extend_from_slice(&central_len.to_le_bytes());
    end.extend_from_slice(&offset.to_le_bytes());
    end.extend_from_slice(&0u16.to_le_bytes());
    out.write_all(&end)
}

/// CRC-32 (IEEE), as ZIP uses.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_standard() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn page_urls() {
        assert_eq!(
            page_url("https://x.test/p/{pageNumber}?w={maxWidth}", 3, 1600),
            "https://x.test/p/3?w=1600"
        );
    }

    #[test]
    fn pages_become_a_cbz() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.cbz");
        let png = [0x89, b'P', b'N', b'G', 1, 2, 3];
        download_pages(&dest, 2, &|_, _| {}, &|p| {
            Ok((
                if p == 0 {
                    png.to_vec()
                } else {
                    vec![0xFF, 0xD8, 9]
                },
                None,
            ))
        })
        .unwrap();
        let bytes = std::fs::read(&dest).unwrap();
        assert!(bytes.starts_with(b"PK\x03\x04"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("0001.png") && text.contains("0002.jpg"));
        assert!(!pages_dir(&dest).exists());
    }
}
