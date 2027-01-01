//! The player's state machine, with generated audio and no sound card.

use std::path::PathBuf;

use echobook_player::book::{AudioBook, Track};
use echobook_player::engine::{Engine, Opener, State};
use echobook_player::mp4::FileChapter;
use echobook_player::source::FileSource;
use echobook_player::{NullOutput, PcmSource, Player, Result};

/// A ramp whose value encodes the position, so tests can tell where playback is.
struct Tone {
    rate: u32,
    frames: u64,
    at: u64,
}

impl PcmSource for Tone {
    fn sample_rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> usize {
        1
    }
    fn duration_ms(&self) -> Option<u64> {
        Some(self.frames * 1000 / u64::from(self.rate))
    }
    fn read(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        if self.at >= self.frames {
            return Ok(false);
        }
        let n = (self.frames - self.at).min(441);
        for i in 0..n {
            let t = (self.at + i) as f32 / self.rate as f32;
            out.push((t * 440.0 * std::f32::consts::TAU).sin() * 0.5);
        }
        self.at += n;
        Ok(true)
    }
    fn seek(&mut self, ms: u64) -> Result<u64> {
        self.at = (ms * u64::from(self.rate) / 1000).min(self.frames);
        Ok(self.at * 1000 / u64::from(self.rate))
    }
}

struct Tones {
    rate: u32,
    secs: Vec<u64>,
}

impl Opener for Tones {
    fn open(&self, track: usize) -> Result<Box<dyn PcmSource>> {
        Ok(Box::new(Tone {
            rate: self.rate,
            frames: self.secs[track] * u64::from(self.rate),
            at: 0,
        }))
    }
}

fn book(secs: &[u64]) -> AudioBook {
    let mut b = AudioBook {
        title: "Test".into(),
        tracks: secs
            .iter()
            .enumerate()
            .map(|(i, s)| Track {
                path: PathBuf::from(format!("{i}.mp3")),
                title: format!("Track {}", i + 1),
                duration_ms: s * 1000,
            })
            .collect(),
        ..Default::default()
    };
    let mut marks: Vec<Vec<FileChapter>> = vec![Vec::new(); secs.len()];
    marks[0] = vec![
        FileChapter {
            title: "Opening".into(),
            start_ms: 0,
        },
        FileChapter {
            title: "Middle".into(),
            start_ms: 5_000,
        },
    ];
    b.build_chapters(marks);
    b
}

fn engine(secs: &[u64]) -> Engine {
    let opener = || {
        Box::new(Tones {
            rate: 22_050,
            secs: secs.to_vec(),
        })
    };
    let mut e = Engine::new(48_000, 2, opener());
    e.load(book(secs), opener(), 0);
    e
}

/// Render `ms` of output.
fn run(e: &mut Engine, ms: u64) {
    let (rate, channels) = e.output_format();
    let mut buf = vec![0.0f32; rate as usize / 100 * channels];
    for _ in 0..ms / 10 {
        e.render(&mut buf);
    }
}

fn near(a: u64, b: u64, tolerance: u64) -> bool {
    a.abs_diff(b) <= tolerance
}

#[test]
fn play_pause_and_position() {
    let mut e = engine(&[10, 20]);
    assert_eq!(e.state(), State::Paused);
    run(&mut e, 1000);
    assert_eq!(e.position_ms(), 0, "paused: nothing moves");
    e.play();
    run(&mut e, 2000);
    let p = e.position_ms();
    assert!(near(p, 2000, 60), "{p}");
    let mut buf = vec![0.0; 960];
    e.render(&mut buf);
    assert!(buf.iter().any(|s| s.abs() > 0.1), "sound comes out");
    e.pause();
    let p = e.position_ms();
    run(&mut e, 1000);
    assert_eq!(e.position_ms(), p);
    e.toggle();
    assert_eq!(e.state(), State::Playing);
}

#[test]
fn seeking_skipping_and_tracks() {
    let mut e = engine(&[10, 20]);
    assert_eq!(e.book().duration_ms(), 30_000);
    e.seek(12_500);
    let s = e.status();
    assert_eq!((s.track, s.track_position_ms), (1, 2_500));
    e.skip(true);
    assert_eq!(
        e.position_ms(),
        30_000,
        "skipping past the end stops at the end"
    );
    e.seek(5_000);
    e.skip(false);
    assert_eq!(
        e.position_ms(),
        0,
        "skipping back past the start stops at the start"
    );
    e.skip(true);
    assert_eq!(e.position_ms(), 30_000);
    // Crossing from track 1 into track 2 while playing.
    e.seek(9_500);
    e.play();
    run(&mut e, 1_000);
    let s = e.status();
    assert_eq!(s.track, 1);
    assert!(near(s.position_ms, 10_500, 80), "{}", s.position_ms);
}

#[test]
fn chapters_next_and_previous() {
    let mut e = engine(&[10, 20]);
    let titles: Vec<_> = e.chapters().iter().map(|c| c.title.clone()).collect();
    assert_eq!(titles, ["Opening", "Middle", "Track 2"]);
    e.next_chapter();
    assert_eq!(e.position_ms(), 5_000);
    e.next_chapter();
    assert_eq!(e.position_ms(), 10_000);
    assert_eq!(e.status().chapter, Some(2));
    // Just after a chapter start, "previous" goes to the one before.
    e.previous_chapter();
    assert_eq!(e.position_ms(), 5_000);
    e.seek(8_000);
    e.previous_chapter();
    assert_eq!(
        e.position_ms(),
        5_000,
        "well into a chapter: back to its start"
    );
    e.go_to_chapter(0);
    assert_eq!(e.position_ms(), 0);
}

#[test]
fn speed_changes_how_fast_time_passes() {
    for speed in [0.5f32, 2.0, 3.0] {
        let mut e = engine(&[30]);
        e.set_speed(speed);
        e.play();
        run(&mut e, 2_000);
        let p = e.position_ms() as f32;
        let expected = 2_000.0 * speed;
        assert!(
            (p - expected).abs() < expected * 0.08 + 80.0,
            "speed {speed}: {p}"
        );
    }
    let mut e = engine(&[30]);
    e.set_speed(9.0);
    assert_eq!(e.speed(), 3.0);
    e.set_speed(0.1);
    assert_eq!(e.speed(), 0.5);
    e.set_speed(1.234);
    assert_eq!(e.speed(), 1.25);
}

#[test]
fn sleep_timer_pauses_after_playing_time() {
    let mut e = engine(&[30]);
    e.set_sleep_timer(Some(1_500));
    run(&mut e, 1_000);
    assert_eq!(
        e.status().sleep_left_ms,
        Some(1_500),
        "paused time doesn't count"
    );
    e.play();
    run(&mut e, 1_000);
    assert!(near(e.status().sleep_left_ms.unwrap(), 500, 20));
    run(&mut e, 600);
    assert_eq!(e.state(), State::Paused);
    assert!(e.slept);
    assert_eq!(e.status().sleep_left_ms, None);
    e.set_sleep_timer(Some(10));
    e.set_sleep_timer(None);
    assert_eq!(e.status().sleep_left_ms, None);
}

#[test]
fn the_end_and_playing_again() {
    let mut e = engine(&[1, 1]);
    e.play();
    run(&mut e, 2_500);
    assert_eq!(e.state(), State::Ended);
    assert_eq!(e.position_ms(), 2_000);
    e.play();
    assert_eq!(e.state(), State::Playing);
    assert_eq!(e.position_ms(), 0);
}

#[test]
fn an_empty_player_does_nothing() {
    let player = Player::new(Box::new(NullOutput {
        rate: 44_100,
        channels: 2,
    }))
    .unwrap();
    let mut e = player.engine();
    e.play();
    assert_eq!(e.state(), State::Empty);
    let mut buf = vec![1.0; 64];
    e.render(&mut buf);
    assert!(buf.iter().all(|&s| s == 0.0));
}

/// Write a mono 16-bit WAV file of a sine wave.
fn wav(path: &std::path::Path, rate: u32, secs: u32) {
    let n = rate * secs;
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + n * 2).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(n * 2).to_le_bytes());
    for i in 0..n {
        let v = ((i as f32 / rate as f32 * 330.0 * std::f32::consts::TAU).sin() * 12_000.0) as i16;
        b.extend_from_slice(&v.to_le_bytes());
    }
    std::fs::write(path, b).unwrap();
}

#[test]
fn real_files_through_symphonia() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("01 Start.wav");
    let b = dir.path().join("02 End.wav");
    wav(&a, 16_000, 2);
    wav(&b, 16_000, 3);
    let mut src = FileSource::open(&a).unwrap();
    assert_eq!(src.duration_ms(), Some(2_000));
    assert_eq!(src.seek(1_500).unwrap(), 1_500);
    let mut out = Vec::new();
    let mut total = 0;
    while src.read(&mut out).unwrap() {
        total = out.len();
    }
    assert!(near(total as u64, 8_000, 1_200), "{total}");

    let (book, opener) = AudioBook::open(&[a, b]).unwrap();
    assert_eq!(book.duration_ms(), 5_000);
    assert_eq!(book.chapters.len(), 2);
    assert_eq!(book.chapters[1].title, "02 End");
    assert_eq!(book.chapters[1].start_ms, 2_000);
    let mut e = Engine::new(44_100, 2, Box::new(opener.clone()));
    e.load(book, Box::new(opener), 1_000);
    e.set_speed(1.5);
    e.play();
    run(&mut e, 2_000);
    let s = e.status();
    assert_eq!(s.track, 1);
    assert!(near(s.position_ms, 4_000, 60), "{}", s.position_ms);
    assert!(s.error.is_none());

    assert!(FileSource::open(&dir.path().join("missing.mp3")).is_err());
    let junk = dir.path().join("junk.mp3");
    std::fs::write(&junk, b"definitely not audio").unwrap();
    assert!(FileSource::open(&junk).is_err());
}

/// Peak level of the next 100 ms.
fn peak(e: &mut Engine) -> f32 {
    let (rate, channels) = e.output_format();
    let mut buf = vec![0.0f32; rate as usize / 10 * channels];
    e.render(&mut buf);
    buf.iter().fold(0.0, |m, s| m.max(s.abs()))
}

#[test]
fn ducking_lowers_the_volume_and_focus_brings_it_back() {
    use echobook_player::remote::{Command, DUCK_VOLUME, Remote};
    let mut e = engine(&[10]);
    let mut r = Remote::default();
    r.apply(&mut e, Command::Play);
    run(&mut e, 200);
    let full = peak(&mut e);
    assert!(full > 0.4, "{full}");
    r.apply(&mut e, Command::Duck);
    assert_eq!(e.state(), State::Playing, "ducking doesn't pause");
    let ducked = peak(&mut e);
    assert!(
        (ducked - full * DUCK_VOLUME).abs() < 0.02,
        "{ducked} vs {full}"
    );
    r.apply(&mut e, Command::FocusGained);
    assert!((peak(&mut e) - full).abs() < 0.02);
}

#[test]
fn a_call_pauses_and_resumes_but_a_user_pause_stays() {
    use echobook_player::remote::{Command, Remote};
    let mut e = engine(&[10]);
    let mut r = Remote::default();
    r.apply(&mut e, Command::Play);
    r.apply(&mut e, Command::PauseTransient);
    assert_eq!(e.state(), State::Paused);
    r.apply(&mut e, Command::FocusGained);
    assert_eq!(e.state(), State::Playing, "resumes after the call");

    // Paused by the user before the call: the call ending doesn't start it.
    r.apply(&mut e, Command::Pause);
    r.apply(&mut e, Command::PauseTransient);
    r.apply(&mut e, Command::FocusGained);
    assert_eq!(e.state(), State::Paused);

    // Paused by a call, then the user pressed pause: stays paused.
    r.apply(&mut e, Command::Play);
    r.apply(&mut e, Command::PauseTransient);
    r.apply(&mut e, Command::Pause);
    r.apply(&mut e, Command::FocusGained);
    assert_eq!(e.state(), State::Paused);
}

#[test]
fn remote_transport() {
    use echobook_player::remote::{Command, Remote};
    let mut e = engine(&[60]);
    let mut r = Remote::default();
    r.apply(&mut e, Command::Toggle);
    assert_eq!(e.state(), State::Playing);
    r.apply(&mut e, Command::Forward);
    assert!(near(e.position_ms(), 30_000, 100), "{}", e.position_ms());
    r.apply(&mut e, Command::Back);
    assert!(near(e.position_ms(), 0, 100));
    r.apply(&mut e, Command::SeekTo(45_000));
    assert!(near(e.position_ms(), 45_000, 100));
    r.apply(&mut e, Command::PreviousChapter);
    assert!(
        near(e.position_ms(), 5_000, 100),
        "back to the chapter start"
    );
    r.apply(&mut e, Command::NextChapter);
    r.apply(&mut e, Command::Pause);
    assert_eq!(e.state(), State::Paused);
}
