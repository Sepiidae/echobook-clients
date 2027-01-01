//! Plays a second of a real file on the default sound card. Ignored by default (CI has no sound
//! device): `cargo test -p echobook-player --test device -- --ignored`.

#[test]
#[ignore = "needs a sound card and ffmpeg"]
fn plays_through_the_sound_card() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.mp3");
    let ok = std::process::Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=330:duration=3",
        ])
        .arg(&path)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let (book, opener) = echobook_player::AudioBook::open(&[path]).unwrap();
    let player = echobook_player::Player::with_default_output().unwrap();
    player.load(book, Box::new(opener), 0);
    player.engine().set_speed(1.5);
    player.engine().play();
    std::thread::sleep(std::time::Duration::from_millis(1000));
    let s = player.status();
    assert_eq!(s.state, echobook_player::State::Playing);
    assert!(s.position_ms.abs_diff(1500) < 300, "{}", s.position_ms);
}
