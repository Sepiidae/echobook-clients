//! Chapter markers in MP4 audiobooks (M4B/M4A). symphonia doesn't read them, so this small
//! parser does: the Nero `chpl` list in `moov/udta`, or a QuickTime chapter text track (what
//! ffmpeg writes for `-f ipod`, as the EchoBook server does). Everything read from the file is
//! bounds-checked and capped.

use std::io::{Read, Seek, SeekFrom};

/// A chapter start inside one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChapter {
    pub title: String,
    pub start_ms: u64,
}

const MAX_MOOV: u64 = 64 * 1024 * 1024;
const MAX_CHAPTERS: usize = 10_000;

/// Read the chapters of an MP4 file. An empty list if it has none or can't be read.
pub fn chapters<R: Read + Seek>(file: &mut R) -> Vec<FileChapter> {
    let Some(moov) = read_moov(file) else {
        return Vec::new();
    };
    let mut out = chpl(&moov).unwrap_or_default();
    if out.is_empty() {
        out = text_track(&moov, file).unwrap_or_default();
    }
    out.sort_by_key(|c| c.start_ms);
    out
}

/// Find the top-level `moov` box and read its body.
fn read_moov<R: Read + Seek>(file: &mut R) -> Option<Vec<u8>> {
    let end = file.seek(SeekFrom::End(0)).ok()?;
    let mut pos = 0u64;
    for _ in 0..1024 {
        if pos + 8 > end {
            return None;
        }
        file.seek(SeekFrom::Start(pos)).ok()?;
        let mut head = [0u8; 16];
        file.read_exact(&mut head[..8]).ok()?;
        let mut size = u64::from(u32::from_be_bytes(head[..4].try_into().ok()?));
        let kind: [u8; 4] = [head[4], head[5], head[6], head[7]];
        let mut header = 8;
        if size == 1 {
            file.read_exact(&mut head[8..16]).ok()?;
            size = u64::from_be_bytes(head[8..16].try_into().ok()?);
            header = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < header {
            return None;
        }
        if &kind == b"moov" {
            let body = size - header;
            if body > MAX_MOOV {
                return None;
            }
            let mut buf = vec![0u8; body as usize];
            file.read_exact(&mut buf).ok()?;
            return Some(buf);
        }
        pos = pos.checked_add(size)?;
    }
    None
}

/// The boxes directly inside `data`: (type, body).
fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 8 <= data.len() && out.len() < 4096 {
        let size = u32::from_be_bytes(data[p..p + 4].try_into().unwrap_or_default()) as usize;
        let kind: [u8; 4] = data[p + 4..p + 8].try_into().unwrap_or_default();
        let (header, size) = if size == 1 {
            if p + 16 > data.len() {
                break;
            }
            let big = u64::from_be_bytes(data[p + 8..p + 16].try_into().unwrap_or_default());
            (16, usize::try_from(big).unwrap_or(usize::MAX))
        } else if size == 0 {
            (8, data.len() - p)
        } else {
            (8, size)
        };
        if size < header || p.saturating_add(size) > data.len() {
            break;
        }
        out.push((kind, &data[p + header..p + size]));
        p += size;
    }
    out
}

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data)
        .into_iter()
        .find(|(k, _)| k == kind)
        .map(|(_, b)| b)
}

fn path<'a>(data: &'a [u8], kinds: &[&[u8; 4]]) -> Option<&'a [u8]> {
    kinds.iter().try_fold(data, |d, k| child(d, k))
}

struct Cur<'a>(&'a [u8], usize);

impl Cur<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.0.get(self.1..self.1.checked_add(n)?)?;
        self.1 += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }
}

/// Nero chapters: version/flags, (version 1: 4 reserved bytes), count, then per chapter a start in
/// 100 ns units and a length-prefixed UTF-8 title.
fn chpl(moov: &[u8]) -> Option<Vec<FileChapter>> {
    let body = path(moov, &[b"udta", b"chpl"])?;
    let mut c = Cur(body, 0);
    let version = c.u8()?;
    c.take(3)?;
    if version != 0 {
        c.take(4)?;
    }
    let count = c.u8()? as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let start = c.u64()?;
        let len = c.u8()? as usize;
        let title = String::from_utf8_lossy(c.take(len)?).into_owned();
        out.push(FileChapter {
            title,
            start_ms: start / 10_000,
        });
    }
    Some(out)
}

/// A QuickTime chapter track: the text track another track points to with `tref/chap`.
fn text_track<R: Read + Seek>(moov: &[u8], file: &mut R) -> Option<Vec<FileChapter>> {
    let traks: Vec<&[u8]> = boxes(moov)
        .into_iter()
        .filter(|(k, _)| k == b"trak")
        .map(|(_, b)| b)
        .collect();
    let chapter_id = traks.iter().find_map(|t| {
        let chap = path(t, &[b"tref", b"chap"])?;
        Cur(chap, 0).u32()
    })?;
    let trak = traks.iter().find(|t| {
        path(t, &[b"tkhd"]).and_then(|tkhd| {
            let mut c = Cur(tkhd, 0);
            let version = c.u8()?;
            c.take(3)?;
            c.take(if version == 1 { 16 } else { 8 })?;
            c.u32()
        }) == Some(chapter_id)
    })?;
    let mdia = child(trak, b"mdia")?;
    let timescale = {
        let mut c = Cur(child(mdia, b"mdhd")?, 0);
        let version = c.u8()?;
        c.take(3)?;
        c.take(if version == 1 { 16 } else { 8 })?;
        c.u32()?
    };
    if timescale == 0 {
        return None;
    }
    let stbl = path(mdia, &[b"minf", b"stbl"])?;

    // Sample durations.
    let mut starts = Vec::new();
    {
        let mut c = Cur(child(stbl, b"stts")?, 4);
        let entries = c.u32()? as usize;
        let mut t = 0u64;
        for _ in 0..entries.min(MAX_CHAPTERS) {
            let (count, delta) = (c.u32()? as usize, u64::from(c.u32()?));
            for _ in 0..count.min(MAX_CHAPTERS) {
                if starts.len() >= MAX_CHAPTERS {
                    break;
                }
                starts.push(t);
                t = t.saturating_add(delta);
            }
        }
    }
    // Sample sizes.
    let sizes: Vec<u32> = {
        let mut c = Cur(child(stbl, b"stsz")?, 4);
        let fixed = c.u32()?;
        let count = (c.u32()? as usize).min(MAX_CHAPTERS);
        if fixed != 0 {
            vec![fixed; count]
        } else {
            (0..count).map(|_| c.u32()).collect::<Option<_>>()?
        }
    };
    // Chunk offsets.
    let offsets: Vec<u64> = if let Some(stco) = child(stbl, b"stco") {
        let mut c = Cur(stco, 4);
        let n = (c.u32()? as usize).min(MAX_CHAPTERS);
        (0..n)
            .map(|_| c.u32().map(u64::from))
            .collect::<Option<_>>()?
    } else {
        let mut c = Cur(child(stbl, b"co64")?, 4);
        let n = (c.u32()? as usize).min(MAX_CHAPTERS);
        (0..n).map(|_| c.u64()).collect::<Option<_>>()?
    };
    // Samples per chunk.
    let stsc: Vec<(u32, u32)> = {
        let mut c = Cur(child(stbl, b"stsc")?, 4);
        let n = (c.u32()? as usize).min(MAX_CHAPTERS);
        (0..n)
            .map(|_| {
                let first = c.u32()?;
                let per = c.u32()?;
                c.u32()?;
                Some((first, per))
            })
            .collect::<Option<_>>()?
    };
    // Each sample's file offset.
    let mut sample_offsets = Vec::with_capacity(sizes.len());
    let mut sample = 0usize;
    for (chunk, &offset) in offsets.iter().enumerate() {
        let chunk_no = chunk as u32 + 1;
        let per = stsc
            .iter()
            .rev()
            .find(|(first, _)| *first <= chunk_no)
            .map(|(_, p)| *p)
            .unwrap_or(1) as usize;
        let mut o = offset;
        for _ in 0..per.min(MAX_CHAPTERS) {
            if sample >= sizes.len() {
                break;
            }
            sample_offsets.push(o);
            o = o.saturating_add(u64::from(sizes[sample]));
            sample += 1;
        }
    }

    let mut out = Vec::new();
    for (i, &offset) in sample_offsets.iter().enumerate() {
        let size = sizes[i].min(4096) as usize;
        if size < 2 {
            continue;
        }
        let mut buf = vec![0u8; size];
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut buf).ok()?;
        let len = (u16::from_be_bytes([buf[0], buf[1]]) as usize).min(size - 2);
        let text = &buf[2..2 + len];
        let title = if let Some(utf16) = text.strip_prefix(&[0xFE, 0xFF]) {
            let units: Vec<u16> = utf16
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_be_bytes(*p))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            String::from_utf8_lossy(text).into_owned()
        };
        let start = starts.get(i).copied().unwrap_or(0);
        out.push(FileChapter {
            title,
            start_ms: start.saturating_mul(1000) / u64::from(timescale),
        });
    }
    Some(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    pub fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    /// A file with an `ftyp`, a `moov` holding a Nero chapter list, and nothing playable.
    pub fn nero_file(chapters: &[(&str, u64)]) -> Vec<u8> {
        let mut chpl = vec![1, 0, 0, 0, 0, 0, 0, 0, chapters.len() as u8];
        for (title, ms) in chapters {
            chpl.extend_from_slice(&(ms * 10_000).to_be_bytes());
            chpl.push(title.len() as u8);
            chpl.extend_from_slice(title.as_bytes());
        }
        let moov = mp4_box(b"moov", &mp4_box(b"udta", &mp4_box(b"chpl", &chpl)));
        let mut f = mp4_box(b"ftyp", b"M4B \0\0\0\0");
        f.extend(mp4_box(b"mdat", &[0; 32]));
        f.extend(moov);
        f
    }

    #[test]
    fn nero_chapters() {
        let f = nero_file(&[("Two", 60_000), ("One", 0)]);
        let ch = chapters(&mut Cursor::new(f));
        assert_eq!(
            ch,
            [
                FileChapter {
                    title: "One".into(),
                    start_ms: 0
                },
                FileChapter {
                    title: "Two".into(),
                    start_ms: 60_000
                }
            ]
        );
    }

    #[test]
    fn quicktime_chapter_track() {
        // Two text samples in mdat, described by a chapter trak that the audio trak points to.
        let mut file = mp4_box(b"ftyp", b"M4B \0\0\0\0");
        let s1 = [&[0u8, 5][..], b"Intro"].concat();
        let s2 = [&[0u8, 4][..], b"Main"].concat();
        let mdat_at = file.len() as u32 + 8;
        file.extend(mp4_box(b"mdat", &[s1.clone(), s2.clone()].concat()));

        let full = |v: &[u8]| [&[0u8, 0, 0, 0][..], v].concat();
        let tkhd = |id: u32| full(&[[0u8; 8].to_vec(), id.to_be_bytes().to_vec()].concat());
        let mdhd = full(&[[0u8; 8].to_vec(), 1000u32.to_be_bytes().to_vec()].concat());
        let stts = full(
            &[1u32, 2, 90_000]
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect::<Vec<_>>(),
        );
        let stsz = full(
            &[0u32, 2, s1.len() as u32, s2.len() as u32]
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect::<Vec<_>>(),
        );
        let stsc = full(
            &[1u32, 1, 2, 1]
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect::<Vec<_>>(),
        );
        let stco = full(
            &[1u32, mdat_at]
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect::<Vec<_>>(),
        );
        let stbl = [
            mp4_box(b"stts", &stts),
            mp4_box(b"stsz", &stsz),
            mp4_box(b"stsc", &stsc),
            mp4_box(b"stco", &stco),
        ]
        .concat();
        let mdia = [
            mp4_box(b"mdhd", &mdhd),
            mp4_box(b"minf", &mp4_box(b"stbl", &stbl)),
        ]
        .concat();
        let text_trak = mp4_box(
            b"trak",
            &[mp4_box(b"tkhd", &tkhd(2)), mp4_box(b"mdia", &mdia)].concat(),
        );
        let audio_trak = mp4_box(
            b"trak",
            &[
                mp4_box(b"tkhd", &tkhd(1)),
                mp4_box(b"tref", &mp4_box(b"chap", &2u32.to_be_bytes())),
            ]
            .concat(),
        );
        file.extend(mp4_box(b"moov", &[audio_trak, text_trak].concat()));
        let ch = chapters(&mut Cursor::new(file));
        assert_eq!(ch.len(), 2);
        assert_eq!(ch[0].title, "Intro");
        assert_eq!(ch[1].title, "Main");
        assert_eq!(ch[1].start_ms, 90_000);
    }

    #[test]
    fn garbage_gives_no_chapters() {
        assert!(chapters(&mut Cursor::new(b"not an mp4 at all".to_vec())).is_empty());
        let mut huge = 1u32.to_be_bytes().to_vec();
        huge.extend_from_slice(b"moov");
        huge.extend_from_slice(&u64::MAX.to_be_bytes());
        assert!(chapters(&mut Cursor::new(huge)).is_empty());
        let truncated = nero_file(&[("One", 0)]);
        assert!(chapters(&mut Cursor::new(truncated[..truncated.len() - 3].to_vec())).is_empty());
    }
}
