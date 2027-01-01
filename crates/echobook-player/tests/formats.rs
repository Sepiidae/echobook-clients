//! Real MP3, M4B (with chapters), FLAC, Ogg Vorbis and Ogg Opus files, made with ffmpeg.
//! Ignored by default (CI has no ffmpeg): `cargo test -p echobook-player --test formats -- --ignored`.

use std::process::Command;

use echobook_player::mp4;
use echobook_player::source::FileSource;
use echobook_player::{AudioBook, PcmSource};

fn ffmpeg(args: &[&str]) {
    let ok = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .status()
        .expect("ffmpeg")
        .success();
    assert!(ok, "ffmpeg {args:?}");
}

#[test]
#[ignore = "needs ffmpeg"]
fn every_format_decodes_seeks_and_has_chapters() {
    let dir = tempfile::tempdir().unwrap();
    let d = |n: &str| dir.path().join(n);
    let tone = "sine=frequency=440:duration=6";
    let meta = d("chapters.txt");
    std::fs::write(
        &meta,
        ";FFMETADATA1\ntitle=Book\nartist=Narrator\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2500\ntitle=First\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=2500\nEND=6000\ntitle=Second\n",
    )
    .unwrap();
    let out = |n: &str| d(n).to_string_lossy().into_owned();
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        tone,
        "-metadata",
        "title=Tone",
        &out("a.mp3"),
    ]);
    ffmpeg(&["-f", "lavfi", "-i", tone, &out("a.flac")]);
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        tone,
        "-c:a",
        "vorbis",
        "-strict",
        "-2",
        "-ac",
        "2",
        &out("a.ogg"),
    ]);
    ffmpeg(&["-f", "lavfi", "-i", tone, "-c:a", "libopus", &out("a.opus")]);
    let m = meta.to_string_lossy().into_owned();
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        tone,
        "-i",
        &m,
        "-map",
        "0:a",
        "-map_metadata",
        "1",
        "-map_chapters",
        "1",
        "-c:a",
        "aac",
        "-f",
        "ipod",
        &out("a.m4b"),
    ]);

    for name in ["a.mp3", "a.flac", "a.ogg", "a.opus", "a.m4b"] {
        let mut src = FileSource::open(&d(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let dur = src.duration_ms().unwrap_or(0);
        assert!(dur.abs_diff(6_000) < 100, "{name}: {dur} ms");
        let landed = src.seek(3_000).unwrap();
        assert!(
            landed.abs_diff(3_000) < 100,
            "{name}: seek landed at {landed}"
        );
        let mut pcm = Vec::new();
        while src.read(&mut pcm).unwrap() {}
        let secs = pcm.len() as f64 / src.channels() as f64 / f64::from(src.sample_rate());
        assert!((secs - 3.0).abs() < 0.1, "{name}: {secs} s after the seek");
        assert!(pcm.iter().any(|s| s.abs() > 0.05), "{name}: silent");
    }

    let chapters = mp4::chapters(&mut std::fs::File::open(d("a.m4b")).unwrap());
    let titles: Vec<_> = chapters
        .iter()
        .map(|c| (c.title.as_str(), c.start_ms))
        .collect();
    assert_eq!(titles, [("First", 0), ("Second", 2_500)]);
    let (book, _) = AudioBook::open(&[d("a.m4b")]).unwrap();
    assert_eq!(book.title, "Book");
    assert_eq!(book.author.as_deref(), Some("Narrator"));
    assert_eq!(book.chapters.len(), 2);
}
