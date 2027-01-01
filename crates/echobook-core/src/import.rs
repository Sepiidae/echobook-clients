//! Copy a file the user picked into the app's own storage.
//!
//! On Android the system file picker hands out a stream (a content URI), not a path, and the
//! permission to read it can lapse. The readers and the player open files by path, and recent
//! items reopen them later, so a picked file is copied into the app's folder first. Picking the
//! same file again reuses the copy.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A safe file name from a display name the picker gave us: no folders, no control characters,
/// nothing hidden, never empty.
pub fn safe_file_name(display: &str) -> String {
    let last = display.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = last
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.').trim();
    if trimmed.is_empty() {
        "book".into()
    } else {
        trimmed.into()
    }
}

/// Copy `reader` into `dir` as `name` (made safe). If a file with that name and the same
/// contents is already there, that one is returned; if one with different contents is, the copy
/// gets a new name (`book (2).epub`).
pub fn import(mut reader: impl Read, name: &str, dir: &Path) -> io::Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(dir)?;
    let name = safe_file_name(name);
    let part = dir.join(format!(
        ".import-{}-{}.part",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let copied = (|| {
        let mut out = File::create(&part)?;
        io::copy(&mut reader, &mut out)?;
        out.flush()
    })();
    if let Err(e) = copied {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.clone(), String::new()),
    };
    for n in 1.. {
        let candidate = if n == 1 {
            dir.join(&name)
        } else {
            dir.join(format!("{stem} ({n}){ext}"))
        };
        if !candidate.exists() {
            fs::rename(&part, &candidate)?;
            return Ok(candidate);
        }
        if same_contents(&part, &candidate)? {
            fs::remove_file(&part)?;
            return Ok(candidate);
        }
    }
    unreachable!("the loop only ends by returning")
}

fn same_contents(a: &Path, b: &Path) -> io::Result<bool> {
    if fs::metadata(a)?.len() != fs::metadata(b)?.len() {
        return Ok(false);
    }
    let (mut a, mut b) = (
        BufReader::new(File::open(a)?),
        BufReader::new(File::open(b)?),
    );
    let (mut x, mut y) = ([0u8; 8192], [0u8; 8192]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe() {
        assert_eq!(safe_file_name("Moby Dick.epub"), "Moby Dick.epub");
        assert_eq!(safe_file_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_file_name("a\\b\\c.cbz"), "c.cbz");
        assert_eq!(safe_file_name(".hidden.m4b"), "hidden.m4b");
        assert_eq!(safe_file_name("what?.epub"), "what_.epub");
        assert_eq!(safe_file_name("tab\there.mp3"), "tab_here.mp3");
        assert_eq!(safe_file_name(""), "book");
        assert_eq!(safe_file_name(".."), "book");
        assert_eq!(safe_file_name("  "), "book");
    }

    #[test]
    fn copies_reuses_and_renames() {
        let dir = tempfile::tempdir().unwrap();
        let a = import(&b"first"[..], "book.epub", dir.path()).unwrap();
        assert_eq!(a, dir.path().join("book.epub"));
        assert_eq!(fs::read(&a).unwrap(), b"first");

        // The same file picked again: the same copy.
        let again = import(&b"first"[..], "book.epub", dir.path()).unwrap();
        assert_eq!(again, a);

        // A different file with the same name: kept apart.
        let b = import(&b"second"[..], "book.epub", dir.path()).unwrap();
        assert_eq!(b, dir.path().join("book (2).epub"));
        assert_eq!(fs::read(&a).unwrap(), b"first");
        assert_eq!(fs::read(&b).unwrap(), b"second");
        let b2 = import(&b"second"[..], "book.epub", dir.path()).unwrap();
        assert_eq!(b2, b);

        // No partial files left behind.
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(names.iter().all(|n| !n.ends_with(".part")), "{names:?}");
    }

    #[test]
    fn a_failed_copy_leaves_nothing() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("gone"))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(import(Broken, "x.epub", dir.path()).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
