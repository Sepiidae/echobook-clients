//! Books from a server, once opened: getting an ebook or an audiobook's tracks into the offline
//! cache, the play session while a server audiobook plays, and turning positions into the
//! progress the server keeps.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use echobook_core::download::{TrackFetcher, cache_path};
use echobook_core::locator::{AudioPosition, Position, TextLocator};
use echobook_core::progress::{epub_cfi, page_location};
use echobook_core::source::{
    ItemDetail, LibrarySource, ListenSync, MediaFile, PlaySession, ProgressUpdate,
};
use echobook_core::task::Task;
use echobook_player::{AudioBook, Chapter, Opener, PcmSource, Track};

/// How often a playing session reports its position to the server (ABS's own apps use 15 s).
pub const SYNC_EVERY: Duration = Duration::from_secs(15);

/// Something being prepared from a server before it opens.
pub(crate) enum Fetching {
    /// An ebook opens once all of it is here (they're small).
    Ebook {
        detail: Box<ItemDetail>,
        path: PathBuf,
        fetcher: Arc<TrackFetcher>,
    },
    /// Starting a play session.
    Session {
        detail: Box<ItemDetail>,
        /// Where to start, if not where the server says.
        start: Option<f64>,
        task: Task<echobook_core::Result<PlaySession>>,
    },
    /// Waiting for the first bytes of the track to start at.
    Tracks {
        session: PlaySession,
        start_secs: f64,
        fetcher: Arc<TrackFetcher>,
        first: usize,
    },
}

impl Fetching {
    /// A line for the book's page.
    pub fn describe(&self) -> String {
        match self {
            Fetching::Ebook { fetcher, .. } => {
                if let Some(p) = fetcher.cache(0).and_then(|c| c.problem()) {
                    return format!("Connection problem, retrying: {p}");
                }
                let (done, total) = fetcher.totals();
                match total.filter(|t| *t > 0) {
                    Some(t) => format!("Downloading the ebook ({}%)", (done * 100 / t).min(100)),
                    None => "Downloading the ebook…".into(),
                }
            }
            Fetching::Session { .. } => "Starting a listening session…".into(),
            Fetching::Tracks { fetcher, .. } => fetcher
                .describe()
                .unwrap_or_else(|| "Preparing the audio…".into()),
        }
    }
}

/// The cached copy of a server file.
pub(crate) fn cached(
    cache_dir: &std::path::Path,
    account: &str,
    item_id: &str,
    name: &str,
    file: &MediaFile,
) -> PathBuf {
    cache_path(cache_dir, account, item_id, name, &file.extension())
}

/// The track holding `secs` on the book's timeline, and how far into it.
pub(crate) fn locate(tracks: &[MediaFile], secs: f64) -> AudioPosition {
    let secs = secs.max(0.0);
    let track = tracks
        .iter()
        .rposition(|t| t.start_secs <= secs)
        .unwrap_or(0);
    let start = tracks.get(track).map(|t| t.start_secs).unwrap_or(0.0);
    AudioPosition {
        track,
        ms: ((secs - start) * 1000.0) as u64,
    }
}

/// Seconds on the book's timeline for a position.
pub(crate) fn seconds(tracks: &[MediaFile], pos: AudioPosition) -> f64 {
    tracks.get(pos.track).map(|t| t.start_secs).unwrap_or(0.0) + pos.ms as f64 / 1000.0
}

/// The player's view of a play session: its tracks (cached files) and the server's chapters.
pub(crate) fn audio_book(session: &PlaySession, paths: &[PathBuf]) -> AudioBook {
    let mut book = AudioBook {
        title: session.title.clone(),
        author: session.author.clone(),
        tracks: session
            .tracks
            .iter()
            .zip(paths)
            .map(|(t, p)| Track {
                path: p.clone(),
                title: t.name.clone(),
                duration_ms: (t.duration_secs * 1000.0) as u64,
            })
            .collect(),
        chapters: Vec::new(),
    };
    if session.chapters.is_empty() {
        book.build_chapters(vec![Vec::new(); book.tracks.len()]);
    } else {
        book.chapters = session
            .chapters
            .iter()
            .map(|c| Chapter {
                title: c.title.clone(),
                start_ms: (c.start_secs * 1000.0) as u64,
            })
            .collect();
        book.chapters.sort_by_key(|c| c.start_ms);
    }
    book
}

/// Opens tracks from the streaming cache: a complete track as a local file, one still arriving
/// decoded on its own thread as its bytes come in (so playback starts at once, and a slow
/// network is a pause rather than a stuck player).
pub(crate) struct CachedOpener(pub Arc<TrackFetcher>);

impl Opener for CachedOpener {
    fn open(&self, track: usize) -> echobook_player::Result<Box<dyn PcmSource>> {
        let f = &self.0;
        f.set_current(track);
        if let Some(path) = f.complete_path(track) {
            return Ok(Box::new(echobook_player::source::FileSource::open(path)?));
        }
        let Some(path) = f.paths().get(track).cloned() else {
            return Err(echobook_player::PlayerError::Io(format!(
                "there's no track {}",
                track + 1
            )));
        };
        let fetcher = f.clone();
        let open = move |abort| -> echobook_player::Result<Box<dyn PcmSource>> {
            let io = |e: std::io::Error| echobook_player::PlayerError::Io(e.to_string());
            // Completed while we waited: read the local file.
            if let Some(p) = fetcher.complete_path(track) {
                return Ok(Box::new(echobook_player::source::FileSource::open(p)?));
            }
            let reader = fetcher
                .reader(track, abort)
                .ok_or_else(|| echobook_player::PlayerError::Io("no such track".into()))?;
            let len = reader.wait_len().map_err(io)?;
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_string();
            Ok(Box::new(echobook_player::source::FileSource::open_reader(
                reader,
                Some(len),
                &ext,
            )?))
        };
        Ok(Box::new(echobook_player::stream::Prefetch::spawn(
            Box::new(open),
            (44_100, 2),
        )))
    }
}

/// A server audiobook playing now, with its play session.
pub(crate) struct RemotePlayback {
    pub source: Arc<dyn LibrarySource>,
    pub account: String,
    pub session: PlaySession,
    pub fetcher: Arc<TrackFetcher>,
    /// The player's key: the first track's cached file.
    pub key: PathBuf,
    last_sync: Instant,
    last_secs: f64,
    listened: f64,
    syncing: Option<Task<echobook_core::Result<()>>>,
    /// Added to the recent items once every track is downloaded.
    pub saved: bool,
}

impl RemotePlayback {
    pub fn new(
        source: Arc<dyn LibrarySource>,
        account: String,
        session: PlaySession,
        fetcher: Arc<TrackFetcher>,
        start_secs: f64,
    ) -> Self {
        let key = fetcher.paths().first().cloned().unwrap_or_default();
        Self {
            source,
            account,
            session,
            fetcher,
            key,
            last_sync: Instant::now(),
            last_secs: start_secs,
            listened: 0.0,
            syncing: None,
            saved: false,
        }
    }

    /// The last position the player reported.
    pub fn last_position(&self) -> AudioPosition {
        locate(&self.session.tracks, self.last_secs)
    }

    fn sync_at(&mut self, secs: f64) -> ListenSync {
        // Time listened: how far the position moved forward, at most a minute per report so a
        // seek doesn't count as listening.
        let moved = secs - self.last_secs;
        if (0.0..=60.0).contains(&moved) {
            self.listened += moved;
        }
        self.last_secs = secs;
        ListenSync {
            current_secs: secs,
            listened_secs: std::mem::take(&mut self.listened),
            duration_secs: self.session.duration_secs,
        }
    }

    /// The player moved. Reports to the server every [`SYNC_EVERY`]; returns the progress to
    /// queue if the last report failed (offline), so it is sent later.
    pub fn moved(&mut self, ctx: &egui::Context, pos: AudioPosition) -> Option<ProgressUpdate> {
        let secs = seconds(&self.session.tracks, pos);
        let mut failed = None;
        if let Some(task) = &mut self.syncing
            && let Some(result) = task.poll()
        {
            self.syncing = None;
            if result.is_err() {
                failed = Some(audio_update(secs, self.session.duration_secs));
            }
        }
        if self.syncing.is_none() && self.last_sync.elapsed() >= SYNC_EVERY {
            self.last_sync = Instant::now();
            let sync = self.sync_at(secs);
            let (s, id) = (self.source.clone(), self.session.id.clone());
            let ctx = ctx.clone();
            self.syncing = Some(Task::spawn(
                move || ctx.request_repaint(),
                move || s.sync_playback(&id, &sync),
            ));
        } else {
            let moved = secs - self.last_secs;
            if (0.0..=60.0).contains(&moved) {
                self.listened += moved;
            }
            self.last_secs = secs;
        }
        failed
    }

    /// Close the session on the server with the last position (in the background). Returns the
    /// same position as a progress update for the queue, in case the server can't be reached.
    pub fn close(mut self, pos: AudioPosition) -> ProgressUpdate {
        self.fetcher.cancel();
        let secs = seconds(&self.session.tracks, pos);
        let sync = self.sync_at(secs);
        let (s, id) = (self.source.clone(), self.session.id.clone());
        std::thread::spawn(move || {
            let _ = s.close_playback(&id, Some(&sync));
        });
        audio_update(secs, self.session.duration_secs)
    }
}

/// Progress for a place in the audio.
pub(crate) fn audio_update(secs: f64, duration: f64) -> ProgressUpdate {
    ProgressUpdate {
        current_secs: Some(secs),
        duration_secs: (duration > 0.0).then_some(duration),
        progress: (duration > 0.0).then(|| (secs / duration).clamp(0.0, 1.0)),
        changed_ms: echobook_core::progress::now_ms(),
        ..Default::default()
    }
}

/// Progress for a place in an EPUB: the chapter as a CFI, and how far through the book.
pub(crate) fn epub_update(
    loc: TextLocator,
    chapter_chars: usize,
    spine_len: usize,
) -> ProgressUpdate {
    let through = if spine_len == 0 {
        0.0
    } else {
        (loc.spine as f64 + f64::from(loc.progression(chapter_chars))) / spine_len as f64
    };
    ProgressUpdate {
        ebook_location: Some(epub_cfi(loc.spine)),
        ebook_progress: Some(through.clamp(0.0, 1.0)),
        changed_ms: echobook_core::progress::now_ms(),
        ..Default::default()
    }
}

/// Progress for a page of a comic.
pub(crate) fn page_update(page: usize, pages: usize) -> ProgressUpdate {
    ProgressUpdate {
        ebook_location: Some(page_location(page)),
        ebook_progress: Some(if pages == 0 {
            0.0
        } else {
            ((page + 1) as f64 / pages as f64).min(1.0)
        }),
        changed_ms: echobook_core::progress::now_ms(),
        ..Default::default()
    }
}

/// Where a reader should open, from the server's location, if it's usable.
pub(crate) fn remote_position(location: &str, epub: bool) -> Option<Position> {
    if epub {
        echobook_core::progress::spine_from_cfi(location)
            .map(|spine| Position::Text(TextLocator::new(spine, 0)))
    } else {
        echobook_core::progress::page_from_location(location).map(|page| Position::Page { page })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(start: f64, dur: f64) -> MediaFile {
        MediaFile {
            id: String::new(),
            name: String::new(),
            url: String::new(),
            mime: None,
            size: None,
            duration_secs: dur,
            start_secs: start,
        }
    }

    #[test]
    fn timeline_positions() {
        let tracks = [track(0.0, 10.0), track(10.0, 20.0)];
        let p = locate(&tracks, 12.5);
        assert_eq!(p, AudioPosition { track: 1, ms: 2500 });
        assert_eq!(seconds(&tracks, p), 12.5);
        assert_eq!(locate(&tracks, -3.0), AudioPosition { track: 0, ms: 0 });
    }

    #[test]
    fn progress_shapes() {
        let u = epub_update(TextLocator::new(1, 50), 100, 4);
        assert_eq!(u.ebook_location.as_deref(), Some("epubcfi(/6/4!/4)"));
        assert_eq!(u.ebook_progress, Some(0.375));
        assert_eq!(page_update(4, 10).ebook_location.as_deref(), Some("5"));
        assert_eq!(
            remote_position("epubcfi(/6/4!/4)", true),
            Some(Position::Text(TextLocator::new(1, 0)))
        );
        assert_eq!(
            remote_position("3", false),
            Some(Position::Page { page: 2 })
        );
    }
}
