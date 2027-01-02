//! Streaming while caching, against a small HTTP server that can honour Range or not, send slowly,
//! and serve an MP4 whose index is at the end.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use echobook_core::api::http::Http;
use echobook_core::download::{FetchPolicy, TrackFetcher, TrackState};
use echobook_core::source::*;
use echobook_core::{Result, Secret};

#[derive(Default)]
struct Config {
    ranges: bool,
    /// Pause after every 16 KB sent.
    drip: Option<Duration>,
    /// Answer 503 to everything.
    down: bool,
}

struct Server {
    url: String,
    config: Arc<Mutex<Config>>,
    /// The start of every request's range (0 without one).
    log: Arc<Mutex<Vec<u64>>>,
}

fn serve(files: Vec<(&'static str, Vec<u8>)>, ranges: bool) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let config = Arc::new(Mutex::new(Config {
        ranges,
        ..Default::default()
    }));
    let log = Arc::new(Mutex::new(Vec::new()));
    let files = Arc::new(files);
    let (c, l) = (config.clone(), log.clone());
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let (c, l, files) = (c.clone(), l.clone(), files.clone());
            std::thread::spawn(move || {
                let _ = handle(conn, &c, &l, &files);
            });
        }
    });
    Server { url, config, log }
}

fn handle(
    mut conn: TcpStream,
    config: &Mutex<Config>,
    log: &Mutex<Vec<u64>>,
    files: &[(&str, Vec<u8>)],
) -> std::io::Result<()> {
    let mut reader = BufReader::new(conn.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
    let mut range = None;
    loop {
        let mut h = String::new();
        reader.read_line(&mut h)?;
        if h.trim().is_empty() {
            break;
        }
        if let Some(v) = h.to_ascii_lowercase().strip_prefix("range: bytes=") {
            let (a, b) = v.trim().split_once('-').unwrap();
            range = Some((a.parse::<u64>().unwrap(), b.parse::<u64>().ok()));
        }
    }
    let (ranges, drip, down) = {
        let c = config.lock().unwrap();
        (c.ranges, c.drip, c.down)
    };
    if down {
        conn.write_all(
            b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return Ok(());
    }
    let body = &files
        .iter()
        .find(|(p, _)| *p == path)
        .expect("a known file")
        .1;
    let len = body.len() as u64;
    let (head, slice) = match range.filter(|_| ranges) {
        Some((a, _)) if a >= len => {
            log.lock().unwrap().push(a);
            conn.write_all(
                format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )?;
            return Ok(());
        }
        Some((a, b)) => {
            let b = b.unwrap_or(len - 1).min(len - 1);
            log.lock().unwrap().push(a);
            (
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {a}-{b}/{len}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    b - a + 1
                ),
                &body[a as usize..=b as usize],
            )
        }
        None => {
            log.lock().unwrap().push(0);
            (
                format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"),
                &body[..],
            )
        }
    };
    conn.write_all(head.as_bytes())?;
    for piece in slice.chunks(16 * 1024) {
        conn.write_all(piece)?;
        if let Some(d) = drip {
            conn.flush()?;
            std::thread::sleep(d);
        }
    }
    Ok(())
}

#[derive(Debug)]
struct TestSource {
    http: Http,
}

impl TestSource {
    fn shared() -> Arc<dyn LibrarySource> {
        let base = reqwest::Url::parse("http://127.0.0.1/").unwrap();
        Arc::new(Self {
            http: Http::new(base, "echobook-test").unwrap(),
        })
    }
}

impl LibrarySource for TestSource {
    fn kind(&self) -> SourceKind {
        SourceKind::EchoBook
    }
    fn server_url(&self) -> String {
        String::new()
    }
    fn check_server(&self) -> Result<ServerStatus> {
        unimplemented!()
    }
    fn has_session(&self) -> bool {
        true
    }
    fn store_key(&self) -> Option<String> {
        None
    }
    fn sign_in(&self, _: &str, _: &Secret, _: &str) -> Result<SignInStep> {
        unimplemented!()
    }
    fn submit_second_factor(&self, _: &Challenge, _: &str) -> Result<()> {
        unimplemented!()
    }
    fn sign_out(&self) -> Result<()> {
        Ok(())
    }
    fn account(&self) -> Result<AccountInfo> {
        unimplemented!()
    }
    fn libraries(&self) -> Result<Vec<Library>> {
        Ok(Vec::new())
    }
    fn library(&self, _: &str) -> Result<Library> {
        unimplemented!()
    }
    fn fetch_range(
        &self,
        file: &MediaFile,
        from: u64,
        to: u64,
    ) -> Result<reqwest::blocking::Response> {
        let req = self
            .http
            .request_foreign(reqwest::Method::GET, &file.url)?
            .header("Range", format!("bytes={from}-{to}"))
            .timeout(Duration::from_secs(60));
        self.http.send(req)
    }
}

fn data(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn file(server: &Server, path: &str, name: &str, size: usize) -> MediaFile {
    MediaFile {
        id: path.into(),
        name: name.into(),
        url: format!("{}{path}", server.url),
        mime: None,
        size: Some(size as u64),
        duration_secs: 1.0,
        start_secs: 0.0,
    }
}

fn wait_for(what: &str, secs: u64, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn no_abort() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

#[test]
fn playback_starts_before_the_download_finishes_then_goes_local() {
    let body = data(1024 * 1024, 1);
    let server = serve(vec![("/a.mp3", body.clone())], true);
    server.config.lock().unwrap().drip = Some(Duration::from_millis(20));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("001.mp3");
    let f = TrackFetcher::start(
        TestSource::shared(),
        vec![file(&server, "/a.mp3", "a.mp3", body.len())],
        vec![path.clone()],
        0,
        || {},
    );
    let mut r = f.reader(0, no_abort()).unwrap();
    let mut first = vec![0; 4096];
    r.read_exact(&mut first).unwrap();
    assert_eq!(first, body[..4096]);
    assert!(matches!(f.state(0), TrackState::Downloading { .. }));
    assert!(f.complete_path(0).is_none());

    // Stop dripping: the rest arrives, the track becomes a plain local file.
    server.config.lock().unwrap().drip = None;
    let mut rest = Vec::new();
    r.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, body[4096..]);
    f.wait(0, Duration::from_secs(10)).unwrap();
    assert_eq!(f.complete_path(0), Some(path.as_path()));
    assert_eq!(std::fs::read(&path).unwrap(), body);
    assert!(!echobook_core::stream::part_path(&path).exists());
    assert!(!echobook_core::stream::map_path(&path).exists());
}

#[test]
fn a_seek_ahead_fetches_that_range_first() {
    let body = data(16 * 1024 * 1024, 2);
    let server = serve(vec![("/b.mp3", body.clone())], true);
    server.config.lock().unwrap().drip = Some(Duration::from_millis(5));
    let dir = tempfile::tempdir().unwrap();
    let f = TrackFetcher::start(
        TestSource::shared(),
        vec![file(&server, "/b.mp3", "b.mp3", body.len())],
        vec![dir.path().join("001.mp3")],
        0,
        || {},
    );
    let mut r = f.reader(0, no_abort()).unwrap();
    let mut buf = vec![0; 1024];
    r.read_exact(&mut buf).unwrap();
    let at = 12 * 1024 * 1024;
    r.seek(SeekFrom::Start(at)).unwrap();
    let t = Instant::now();
    r.read_exact(&mut buf).unwrap();
    assert_eq!(buf, body[at as usize..at as usize + 1024]);
    // Dripping the 12 MB before it would take far longer.
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    assert!(server.log.lock().unwrap().contains(&at));
    f.cancel();
}

#[test]
fn a_download_resumes_after_a_restart() {
    let body = data(6 * 1024 * 1024, 3);
    let server = serve(vec![("/c.mp3", body.clone())], true);
    server.config.lock().unwrap().drip = Some(Duration::from_millis(2));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("001.mp3");
    let tracks = vec![file(&server, "/c.mp3", "c.mp3", body.len())];
    {
        let f = TrackFetcher::start(
            TestSource::shared(),
            tracks.clone(),
            vec![path.clone()],
            0,
            || {},
        );
        wait_for(
            "some bytes",
            20,
            || matches!(f.state(0), TrackState::Downloading { done, .. } if done > 2 * 1024 * 1024),
        );
        f.cancel();
        // The app is killed: the fetcher stops mid-piece.
        wait_for("the fetcher to stop", 20, || {
            !f.cache(0).unwrap().is_claimed()
        });
    }
    server.config.lock().unwrap().drip = None;
    server.log.lock().unwrap().clear();
    let f = TrackFetcher::start(TestSource::shared(), tracks, vec![path.clone()], 0, || {});
    f.wait(0, Duration::from_secs(20)).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), body);
    let log = server.log.lock().unwrap();
    assert!(log.iter().all(|&s| s >= 2 * 1024 * 1024), "{log:?}");
}

#[test]
fn a_server_without_range_support_still_streams() {
    let body = data(3 * 1024 * 1024 + 17, 4);
    let server = serve(vec![("/d.mp3", body.clone())], false);
    server.config.lock().unwrap().drip = Some(Duration::from_millis(1));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("001.mp3");
    let f = TrackFetcher::start(
        TestSource::shared(),
        vec![file(&server, "/d.mp3", "d.mp3", body.len())],
        vec![path.clone()],
        0,
        || {},
    );
    let mut r = f.reader(0, no_abort()).unwrap();
    let mut all = Vec::new();
    r.read_to_end(&mut all).unwrap();
    assert_eq!(all, body);
    f.wait(0, Duration::from_secs(20)).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), body);
}

fn mp4_with_index_at_the_end(audio: usize) -> (Vec<u8>, u64) {
    let mut b = Vec::new();
    b.extend(16u32.to_be_bytes());
    b.extend(b"ftypM4B ");
    b.extend([0; 4]);
    b.extend(((audio + 8) as u32).to_be_bytes());
    b.extend(b"mdat");
    b.extend(data(audio, 5));
    let tail = b.len() as u64;
    b.extend(24u32.to_be_bytes());
    b.extend(b"moov");
    b.extend([7; 16]);
    (b, tail)
}

#[test]
fn an_mp4_with_its_index_at_the_end_fetches_the_tail_first() {
    let (body, tail) = mp4_with_index_at_the_end(8 * 1024 * 1024);
    let server = serve(vec![("/e.m4b", body.clone())], true);
    let dir = tempfile::tempdir().unwrap();
    let f = TrackFetcher::start(
        TestSource::shared(),
        vec![file(&server, "/e.m4b", "e.m4b", body.len())],
        vec![dir.path().join("001.m4b")],
        0,
        || {},
    );
    f.wait(0, Duration::from_secs(20)).unwrap();
    let log = server.log.lock().unwrap();
    assert_eq!(log[0], 0);
    assert_eq!(log[1], tail, "{log:?}");
}

#[test]
fn tracks_fill_in_order_and_network_failures_are_retried() {
    let a = data(300 * 1024, 6);
    let b = data(200 * 1024, 7);
    let server = serve(vec![("/1.mp3", a.clone()), ("/2.mp3", b.clone())], true);
    server.config.lock().unwrap().down = true;
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = ["001.mp3", "002.mp3"]
        .iter()
        .map(|n| dir.path().join(n))
        .collect();
    let f = TrackFetcher::start(
        TestSource::shared(),
        vec![
            file(&server, "/1.mp3", "1.mp3", a.len()),
            file(&server, "/2.mp3", "2.mp3", b.len()),
        ],
        paths.clone(),
        1,
        || {},
    );
    wait_for("a retry message", 10, || {
        f.describe().is_some_and(|d| d.contains("retrying"))
    });
    server.config.lock().unwrap().down = false;
    f.wait(1, Duration::from_secs(20)).unwrap();
    f.wait(0, Duration::from_secs(20)).unwrap();
    assert!(f.all_done());
    assert_eq!(std::fs::read(&paths[0]).unwrap(), a);
    assert_eq!(std::fs::read(&paths[1]).unwrap(), b);
}

#[test]
fn on_a_metered_network_only_the_listening_position_is_fetched() {
    let a = data(12 * 1024 * 1024, 8);
    let b = data(100 * 1024, 9);
    let server = serve(vec![("/1.mp3", a.clone()), ("/2.mp3", b.clone())], true);
    let dir = tempfile::tempdir().unwrap();
    let wifi = Arc::new(AtomicBool::new(false));
    let w = wifi.clone();
    let f = TrackFetcher::start_with(
        TestSource::shared(),
        vec![
            file(&server, "/1.mp3", "1.mp3", a.len()),
            file(&server, "/2.mp3", "2.mp3", b.len()),
        ],
        vec![dir.path().join("001.mp3"), dir.path().join("002.mp3")],
        0,
        FetchPolicy {
            background: Arc::new(move || w.load(Ordering::Relaxed)),
        },
        || {},
    );
    let mut r = f.reader(0, no_abort()).unwrap();
    let mut buf = vec![0; 1024];
    r.read_exact(&mut buf).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let (done, _) = f.cache(0).unwrap().progress();
    assert!(done <= 6 * 1024 * 1024, "{done}");
    assert_eq!(f.state(1), TrackState::Waiting);
    assert!(f.held_back());
    wifi.store(true, Ordering::Relaxed);
    f.wait(1, Duration::from_secs(20)).unwrap();
    f.wait(0, Duration::from_secs(20)).unwrap();
}
