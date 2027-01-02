//! EchoBook's screens, shared by the desktop and mobile apps (egui).
//!
//! The apps are thin shells: they create an [`EchoBookUi`], call [`EchoBookUi::setup`] once with
//! the egui context, and [`EchoBookUi::show`] with the root `Ui` every frame. All behaviour that isn't drawing lives
//! in `echobook-core`.

pub mod account;
mod browse;
pub mod comic;
mod continue_shelf;
pub mod library;
pub mod player;
pub mod readalong;
pub mod reader;
mod remote;
pub mod shelf;
pub mod theme;
mod updates;

pub use account::{FilePicker, Services};

use account::{Connected, Flow, FlowEvent};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use browse::BrowseAction;
use echobook_core::meta::Compatibility;
use echobook_core::progress::Flushed;
use echobook_core::recents::RemoteLink;
use echobook_core::source::{Bookmark, ItemDetail, LibrarySource, ProgressUpdate};
use remote::{Fetching, RemotePlayback};

use echobook_core::accounts::SavedAccount;
use echobook_core::features::{Entitlements, Feature, Locked, SPONSOR_URL};
use echobook_core::locator::Position;
use echobook_core::recents::{AppTheme, ItemKind, ReaderPrefs, RecentItem};
use echobook_core::source::Place;
use echobook_core::task::Task;
use egui::{Align, Button, Color32, Layout, RichText, Sense, Ui};

/// Below this width the navigation moves from a side rail to a bottom bar (Material's compact
/// window class).
const COMPACT_WIDTH: f32 = 600.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Library,
    Continue,
    Downloads,
    Settings,
}

impl Section {
    pub const ALL: [Section; 4] = [
        Section::Library,
        Section::Continue,
        Section::Downloads,
        Section::Settings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Section::Library => "Library",
            Section::Continue => "Continue",
            Section::Downloads => "Downloads",
            Section::Settings => "Settings",
        }
    }

    /// A symbol from egui's built-in font, so no icon font is needed.
    fn icon(self) -> &'static str {
        match self {
            Section::Library => "📚",
            Section::Continue => "▶",
            Section::Downloads => "⬇",
            Section::Settings => "⚙",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Desktop,
    Mobile,
}

/// What a reader, comic viewer or player asks of the app.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewerEvent {
    Close,
    /// The reader moved: save the position.
    Moved(Position),
    /// The user tapped a place in the text (read-along seeks the audio there).
    Tapped(Position),
    /// Play the book's own narration along with the text.
    ListenAlong,
}

/// A book open full screen.
pub enum Viewer {
    Epub(Box<reader::EpubView>),
    Comic(Box<comic::ComicView>),
    /// The audiobook player; the session itself is [`EchoBookUi::audio`].
    Audio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsPage {
    Main,
    Sessions,
}

pub struct EchoBookUi {
    pub section: Section,
    pub entitlements: Entitlements,
    /// Why a licence key didn't unlock anything, if it didn't.
    pub license_problem: Option<String>,
    pub platform: Platform,
    notice: Option<String>,
    services: Services,
    /// The active account, once one is saved or signed in.
    connected: Option<Connected>,
    /// Adding a server or signing in; shown in the Library section while it lasts.
    flow: Option<Flow>,
    settings_page: SettingsPage,
    /// Desktop only: checks for new versions (see [`updates`]).
    updates: Option<updates::Updater>,
    /// A sign-out still telling the server.
    signing_out: Option<Task<echobook_core::Result<()>>>,
    /// Whether the saved active account has been opened.
    started: bool,
    /// The book open full screen, if any.
    pub viewer: Option<Viewer>,
    /// Reader settings (font size, page colours, comic fit), saved with the recent items.
    pub prefs: ReaderPrefs,
    /// The audiobook loaded into the player, if any.
    pub audio: Option<player::AudioSession>,
    /// Text sync for the open EPUB and the audio, if there is any.
    pub read_along: Option<readalong::ReadAlong>,
    /// A server book being downloaded or started: its server, account key and progress.
    fetching: Option<(Arc<dyn LibrarySource>, String, Fetching)>,
    /// The server audiobook playing now, with its play session.
    remote: Option<RemotePlayback>,
    /// Queued progress being sent.
    flushing: Option<Task<Vec<Flushed>>>,
    last_flush: Option<Instant>,
    bookmarking: Option<Task<echobook_core::Result<Bookmark>>>,
    /// A background file picker that is open.
    picking: Option<Task<Vec<PathBuf>>>,
    /// Books being downloaded for offline use.
    offline_jobs: Vec<OfflineJob>,
    /// Where to go once the ebook being opened is open (a highlight or bookmark).
    pending_place: Option<Place>,
    /// Fetching what changed on the server since the last sync.
    syncing: Option<Task<echobook_core::Result<echobook_core::source::Changes>>>,
    last_sync: Option<Instant>,
    /// The active account's server can't list changes; don't ask again this session.
    sync_unsupported: bool,
    /// Last use and pins of the books in the offline cache.
    cache_index: Option<echobook_core::storage::CacheIndex>,
    last_evict: Option<Instant>,
    /// Bytes in the cache, and when they were counted.
    storage_used: Option<(Instant, u64)>,
    /// The "Wi-Fi only" setting, shared with the downloaders.
    wifi_only: Arc<std::sync::atomic::AtomicBool>,
    /// Covers of books on the device (an EPUB's cover, a comic's first page).
    file_covers: shelf::CoverCache,
    /// A book just taken off the Continue shelf, while it can still be undone.
    removal: Option<Removal>,
}

/// How long "Undo" stays up after a book is taken off the Continue shelf. Its files are deleted,
/// and the server told, once this has passed.
const UNDO_FOR: std::time::Duration = std::time::Duration::from_secs(6);

/// A book taken off the Continue shelf, not yet final.
struct Removal {
    title: String,
    /// The server book, if it is one: hidden from Continue there too.
    link: Option<RemoteLink>,
    /// Its recent items, as they were (to put back on undo; their files are deleted after).
    items: Vec<RecentItem>,
    until: Instant,
}

/// A whole book being downloaded to keep on the device.
struct OfflineJob {
    account: String,
    detail: Box<ItemDetail>,
    fetcher: Arc<echobook_core::download::TrackFetcher>,
}

impl EchoBookUi {
    pub fn new(
        platform: Platform,
        entitlements: Entitlements,
        license_problem: Option<String>,
        services: Services,
    ) -> Self {
        let prefs = services.recents.prefs();
        let updates = match (platform, &services.data_dir) {
            (Platform::Desktop, Some(dir)) => Some(updates::Updater::new(dir.clone())),
            _ => None,
        };
        Self {
            section: Section::Library,
            entitlements,
            license_problem,
            platform,
            notice: None,
            services,
            connected: None,
            flow: None,
            settings_page: SettingsPage::Main,
            updates,
            signing_out: None,
            started: false,
            viewer: None,
            prefs,
            audio: None,
            read_along: None,
            fetching: None,
            remote: None,
            flushing: None,
            last_flush: None,
            bookmarking: None,
            picking: None,
            offline_jobs: Vec::new(),
            pending_place: None,
            syncing: None,
            last_sync: None,
            sync_unsupported: false,
            cache_index: None,
            last_evict: None,
            storage_used: None,
            wifi_only: Arc::new(std::sync::atomic::AtomicBool::new(prefs.wifi_only)),
            file_covers: shelf::CoverCache::default(),
            removal: None,
        }
    }

    /// Open local files: an EPUB, a comic, or audio. Problems are shown as a notice.
    pub fn open_files(&mut self, paths: Vec<PathBuf>) {
        self.end_remote();
        // An EPUB picked together with audio (and maybe an alignment.json) opens for read-along.
        let epub = paths
            .iter()
            .find(|p| ItemKind::from_path(p) == Some(ItemKind::Epub))
            .cloned();
        if let Some(epub) = epub
            && paths.len() > 1
        {
            let mut audio: Vec<PathBuf> = paths
                .iter()
                .filter(|p| ItemKind::from_path(p) == Some(ItemKind::Audio))
                .cloned()
                .collect();
            sort_tracks(&mut audio);
            let alignment = paths
                .iter()
                .find(|p| {
                    p.extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                })
                .cloned();
            self.open_files(vec![epub.clone()]);
            if matches!(self.viewer, Some(Viewer::Epub(_))) && !audio.is_empty() {
                let _ = self.services.recents.update(&epub, |i| {
                    i.audio = audio;
                    i.alignment = alignment;
                });
                self.attach_saved_audio();
            }
            return;
        }
        let Some(first) = paths.first().cloned() else {
            return;
        };
        let saved = self.services.recents.get(&first).cloned();
        let name = first
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let result: Result<(Viewer, RecentItem), String> = match ItemKind::from_path(&first) {
            Some(ItemKind::Epub) => echobook_reader::Epub::open(&first)
                .map(|book| {
                    let start = match saved.as_ref().and_then(|s| s.position) {
                        Some(Position::Text(l)) => Some(l),
                        _ => None,
                    };
                    let mut item = RecentItem::new(ItemKind::Epub, first.clone(), name.clone());
                    if !book.metadata.title.is_empty() {
                        item.title = book.metadata.title.clone();
                    }
                    item.author = (!book.metadata.authors.is_empty())
                        .then(|| book.metadata.authors.join(", "));
                    let view = reader::EpubView::new(first.clone(), book, start);
                    (Viewer::Epub(Box::new(view)), item)
                })
                .map_err(|e| e.to_string()),
            Some(ItemKind::Comic) => echobook_reader::Comic::open(&first)
                .map(|c| {
                    let start = match saved.as_ref().and_then(|s| s.position) {
                        Some(Position::Page { page }) => Some(page),
                        _ => None,
                    };
                    let view = comic::ComicView::new(first.clone(), c, start);
                    let item = RecentItem::new(ItemKind::Comic, first.clone(), view.title());
                    (Viewer::Comic(Box::new(view)), item)
                })
                .map_err(|e| e.to_string()),
            Some(ItemKind::Pdf) => Err("PDF files can't be opened yet: PDF support is \
                 coming in a later version. EPUBs and comics (CBZ) work now."
                .into()),
            Some(ItemKind::Audio) => {
                // A saved audiobook reopens with all its files.
                let paths = match &saved {
                    Some(s) if paths.len() == 1 && s.audio.len() > 1 => s.audio.clone(),
                    _ => {
                        let mut p = paths.clone();
                        sort_tracks(&mut p);
                        p
                    }
                };
                let start = match saved.as_ref().and_then(|s| s.position) {
                    Some(Position::Audio(a)) => Some(a),
                    _ => None,
                };
                self.open_audio(first.clone(), &paths, start).map(|book| {
                    let mut item = RecentItem::new(ItemKind::Audio, first.clone(), book.title);
                    item.author = book.author;
                    item.audio = paths;
                    (Viewer::Audio, item)
                })
            }
            None => Err(format!(
                "EchoBook can't open {}: it opens EPUB books, CBZ comics and audiobooks.",
                first.display()
            )),
        };
        match result {
            Ok((viewer, item)) => {
                if !matches!(viewer, Viewer::Audio) {
                    self.audio = None;
                }
                self.read_along = None;
                if let Err(e) = self.services.recents.opened(item) {
                    self.notice = Some(format!("Couldn't save the recent items: {e}"));
                }
                let epub = matches!(viewer, Viewer::Epub(_));
                self.viewer = Some(viewer);
                if epub {
                    self.attach_saved_audio();
                }
            }
            Err(e) => self.notice = Some(e),
        }
    }

    /// Load the audio saved with the open EPUB (and its alignment) for read-along.
    fn attach_saved_audio(&mut self) {
        let Some(Viewer::Epub(view)) = &self.viewer else {
            return;
        };
        let key = view.path.clone();
        let Some(item) = self.services.recents.get(&key).cloned() else {
            return;
        };
        if item.audio.is_empty() {
            return;
        }
        let map = match (&item.alignment, &mut self.viewer) {
            (Some(a), Some(Viewer::Epub(view))) => {
                match readalong::ReadAlong::from_alignment(view.book(), a, &item.audio) {
                    Ok(r) => Some(r),
                    Err(e) => {
                        self.notice = Some(format!("Playing without text sync: {e}"));
                        None
                    }
                }
            }
            _ => None,
        };
        self.start_listening(key, &item.audio, item.audio_position, map);
    }

    /// Start the narration of the open EPUB from its Media Overlays.
    fn listen_along(&mut self) {
        let Some(Viewer::Epub(view)) = &mut self.viewer else {
            return;
        };
        let key = view.path.clone();
        let built = echobook_reader::sync::SyncMap::from_media_overlays(view.book())
            .map_err(|e| e.to_string())
            .and_then(|map| {
                let files = readalong::extract_tracks(view.book(), &key, &map.tracks)?;
                Ok((map, files))
            });
        match built {
            Ok((map, files)) => {
                let saved = self
                    .services
                    .recents
                    .get(&key)
                    .and_then(|i| i.audio_position);
                self.start_listening(key, &files, saved, Some(readalong::ReadAlong::new(map)));
            }
            Err(e) => self.notice = Some(format!("Couldn't start the narration: {e}")),
        }
    }

    fn start_listening(
        &mut self,
        key: PathBuf,
        audio: &[PathBuf],
        start: Option<echobook_core::locator::AudioPosition>,
        read_along: Option<readalong::ReadAlong>,
    ) {
        match self.open_audio(key, audio, start) {
            Ok(_) => {
                self.read_along = read_along;
                if let Some(Viewer::Epub(v)) = &mut self.viewer {
                    v.listening = true;
                }
            }
            Err(e) => self.notice = Some(format!("Couldn't open the narration: {e}")),
        }
    }

    /// Load audio files into a new player session.
    fn open_audio(
        &mut self,
        key: PathBuf,
        paths: &[PathBuf],
        start: Option<echobook_core::locator::AudioPosition>,
    ) -> Result<echobook_player::AudioBook, String> {
        let (book, opener) = echobook_player::AudioBook::open(paths).map_err(|e| e.to_string())?;
        let output = (self.services.audio_output)().map_err(|e| e.to_string())?;
        let session = player::AudioSession::new(key, output, book.clone(), Box::new(opener), start)
            .map_err(|e| e.to_string())?;
        self.audio = Some(session);
        Ok(book)
    }

    /// Draw the open book.
    fn show_viewer(&mut self, ui: &mut Ui) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        let (path, events) = match viewer {
            Viewer::Epub(v) => {
                let mut events = Vec::new();
                if let Some(audio) = &mut self.audio {
                    if let Some(r) = &mut self.read_along {
                        r.sync(v, audio);
                    }
                    let s = theme::scheme(ui.visuals().dark_mode);
                    egui::Panel::bottom("read_along_bar")
                        .frame(
                            egui::Frame::new()
                                .fill(s.surface_container_high)
                                .inner_margin(egui::Margin::symmetric(8, 4)),
                        )
                        .show(ui, |ui| {
                            readalong::ReadAlong::bar(ui, audio, self.read_along.as_mut());
                        });
                    if !ui.ctx().egui_wants_keyboard_input()
                        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::P))
                    {
                        audio.player.engine().toggle();
                    }
                    events.extend(audio.tick(ui.ctx(), false));
                }
                events.extend(v.show(ui, &mut self.prefs));
                (v.path.clone(), events)
            }
            Viewer::Comic(v) => (v.path.clone(), v.show(ui, &mut self.prefs)),
            Viewer::Audio => match &mut self.audio {
                Some(a) => {
                    if let Some(r) = &self.remote
                        && r.key == a.key
                    {
                        let s = theme::scheme(ui.visuals().dark_mode);
                        egui::Panel::top("remote_bar")
                            .frame(
                                egui::Frame::new()
                                    .fill(s.surface_container_high)
                                    .inner_margin(egui::Margin::symmetric(12, 6)),
                            )
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "Streaming from {}",
                                            r.source.kind().label()
                                        ))
                                        .weak(),
                                    );
                                    if let Some(line) = r.fetcher.describe() {
                                        ui.label(RichText::new(line).weak());
                                    }
                                    let busy = self.bookmarking.is_some();
                                    if ui
                                        .add_enabled(!busy, Button::new("🔖 Add bookmark"))
                                        .clicked()
                                    {
                                        let secs = remote::seconds(&r.session.tracks, a.position());
                                        let (src, id) =
                                            (r.source.clone(), r.session.item_id.clone());
                                        let title = format!(
                                            "Bookmark at {}",
                                            library::clock((secs * 1000.0) as u64)
                                        );
                                        let ctx = ui.ctx().clone();
                                        self.bookmarking = Some(Task::spawn(
                                            move || ctx.request_repaint(),
                                            move || src.add_bookmark(&id, secs, &title),
                                        ));
                                    }
                                });
                            });
                    }
                    (a.key.clone(), a.show(ui, &self.entitlements))
                }
                None => (PathBuf::new(), vec![ViewerEvent::Close]),
            },
        };
        for event in events {
            match event {
                ViewerEvent::Close => self.close_viewer(&path),
                // Narration under an EPUB is saved apart from the reading position.
                ViewerEvent::Moved(Position::Audio(a))
                    if matches!(self.viewer, Some(Viewer::Epub(_))) =>
                {
                    let listened = self.audio.as_ref().and_then(|s| {
                        let total = s.book.duration_ms();
                        (total > 0)
                            .then(|| (s.book.track_start_ms(a.track) + a.ms) as f32 / total as f32)
                    });
                    let _ = self.services.recents.update(&path, |i| {
                        i.audio_position = Some(a);
                        i.listen_progress =
                            listened.map(|f| f.clamp(0.0, 1.0)).or(i.listen_progress);
                    });
                }
                ViewerEvent::Moved(position) => {
                    let _ = self
                        .services
                        .recents
                        .update(&path, |i| i.position = Some(position));
                    self.moved(&path, position, ui.ctx());
                }
                ViewerEvent::Tapped(Position::Text(loc)) => {
                    if let (Some(r), Some(a)) = (&mut self.read_along, &self.audio) {
                        r.seek_to_text(loc, a);
                    }
                }
                ViewerEvent::Tapped(_) => {}
                ViewerEvent::ListenAlong => self.listen_along(),
            }
        }
        if let Err(e) = self.services.recents.set_prefs(self.prefs) {
            self.notice = Some(format!("Couldn't save the reader settings: {e}"));
        }
    }

    /// Open the background file picker; the files open when it returns (see `poll`).
    fn start_pick(&mut self, ctx: &egui::Context) {
        if let Some(FilePicker::Background(pick)) = self.services.pick_files.clone() {
            let ctx = ctx.clone();
            self.picking = Some(Task::spawn(move || ctx.request_repaint(), move || pick()));
        }
    }

    fn close_viewer(&mut self, path: &std::path::Path) {
        // A server audiobook: end its play session with the last position.
        self.end_remote();
        // Save where the narration was, then stop it with the book.
        if let Some(a) = &self.audio
            && matches!(self.viewer, Some(Viewer::Epub(_)))
        {
            let pos = a.position();
            let _ = self
                .services
                .recents
                .update(path, |i| i.audio_position = Some(pos));
        }
        self.audio = None;
        self.read_along = None;
        self.viewer = None;
        self.section = Section::Continue;
    }

    /// The system Back button (Android): close what is on top. False on the top screen, where
    /// the app should go to the background instead.
    pub fn back(&mut self) -> bool {
        if let Some(viewer) = &mut self.viewer {
            let (closed_panel, path) = match viewer {
                Viewer::Epub(v) => (v.close_panel(), v.path.clone()),
                Viewer::Comic(v) => (false, v.path.clone()),
                Viewer::Audio => match &mut self.audio {
                    Some(a) => (a.close_panel(), a.key.clone()),
                    None => (false, PathBuf::new()),
                },
            };
            if !closed_panel {
                self.close_viewer(&path);
            }
            return true;
        }
        if self.settings_page != SettingsPage::Main {
            self.settings_page = SettingsPage::Main;
            return true;
        }
        // Adding another server (it can be cancelled when there is an account to go back to).
        if self.flow.as_ref().is_some_and(Flow::can_cancel) {
            self.flow = None;
            return true;
        }
        if self.section != Section::Library {
            self.section = Section::Library;
            self.notice = None;
            return true;
        }
        if let Some(c) = &mut self.connected
            && let Some(view) = &mut c.open
        {
            if !view.back() {
                c.open = None;
            }
            return true;
        }
        false
    }

    /// Open the saved active account, if there is one; otherwise ask for a server.
    fn start(&mut self, ctx: &egui::Context) {
        self.started = true;
        // The theme chosen last time (dark on first run).
        ctx.set_theme(theme::preference(self.prefs.app_theme));
        self.connected = None;
        let Some(saved) = self.services.accounts.active().cloned() else {
            self.flow = Some(Flow::add_server(false));
            return;
        };
        match saved.open(self.services.client.clone(), self.services.store.clone()) {
            Ok(source) => {
                let mut c = Connected::new(source, saved, None);
                c.keep_covers_in(&self.services.covers_dir);
                c.load(ctx);
                self.connected = Some(c);
                self.flow = None;
            }
            Err(e) => {
                self.notice = Some(format!("Couldn't open {}: {e}", saved.label()));
                self.flow = Some(Flow::add_server(false));
            }
        }
    }

    /// Pick up background results before drawing.
    fn poll(&mut self, ctx: &egui::Context) {
        if !self.started {
            self.start(ctx);
        }
        self.poll_fetching(ctx);
        if let Some(u) = &mut self.updates {
            u.poll(ctx, (self.services.metered)());
        }
        self.poll_offline();
        self.enforce_budget(false);
        self.flush_progress(ctx);
        self.sync_changes(ctx);
        if let Some(task) = &mut self.bookmarking
            && let Some(result) = task.poll()
        {
            self.bookmarking = None;
            let text = match result {
                Ok(b) => {
                    if let Some(c) = &mut self.connected
                        && let Some(view) = &mut c.open
                        && let Some(item) = view.item_mut()
                        && item.summary.id == b.item_id
                    {
                        item.reload_bookmarks(ctx, &c.source);
                    }
                    format!("Bookmark added: {}", b.title)
                }
                Err(e) => format!("Couldn't add the bookmark: {e}"),
            };
            if let Some(a) = &mut self.audio {
                a.notice = Some(text);
            } else {
                self.notice = Some(text);
            }
        }
        if let Some(task) = &mut self.picking
            && let Some(paths) = task.poll()
        {
            self.picking = None;
            if !paths.is_empty() {
                self.open_files(paths);
            }
        }
        if let Some(task) = &mut self.signing_out
            && let Some(result) = task.poll()
        {
            self.signing_out = None;
            self.notice = Some(match result {
                Ok(()) => "Signed out.".into(),
                Err(e) => {
                    format!("Signed out on this device, but the server couldn't be told: {e}")
                }
            });
        }
        let Some(c) = &mut self.connected else {
            return;
        };
        let ended = c.poll(ctx);
        if let Some(warning) = c.source.take_warning() {
            self.notice = Some(warning);
        }
        // Keep the account switcher's name current.
        if let Some(info) = c.account.ready()
            && info.name() != c.saved.display_name
        {
            c.saved.display_name = info.name().to_string();
            let _ = self.services.accounts.upsert(c.saved.clone());
        }
        if ended && self.flow.is_none() {
            self.flow = Some(Flow::sign_in_again(
                c.source.clone(),
                &c.saved.username,
                "Your session has ended. Please sign in again.",
            ));
            self.section = Section::Library;
            self.settings_page = SettingsPage::Main;
        }
    }

    fn flow_event(&mut self, event: FlowEvent, ctx: &egui::Context) {
        match event {
            FlowEvent::Cancel => self.flow = None,
            FlowEvent::SignedIn {
                source,
                username,
                status,
            } => {
                // A public catalog, opened without signing in.
                let display_name = if username.is_empty() {
                    "Guest".to_string()
                } else {
                    String::new()
                };
                let saved = SavedAccount {
                    kind: source.kind(),
                    server: source.server_url(),
                    username,
                    display_name,
                    store_key: source.store_key().unwrap_or_default(),
                };
                if let Err(e) = self.services.accounts.upsert(saved.clone()) {
                    self.notice = Some(format!("Couldn't save the list of accounts: {e}"));
                }
                let mut c = Connected::new(source, saved, status);
                c.keep_covers_in(&self.services.covers_dir);
                c.load(ctx);
                self.connected = Some(c);
                self.flow = None;
                self.notice = None;
            }
        }
    }

    fn sign_out(&mut self, ctx: &egui::Context) {
        let Some(c) = self.connected.take() else {
            return;
        };
        let _ = self.services.sync.forget(&c.saved.store_key);
        self.syncing = None;
        self.last_sync = None;
        self.sync_unsupported = false;
        let source = c.source.clone();
        let ctx2 = ctx.clone();
        self.signing_out = Some(Task::spawn(
            move || ctx2.request_repaint(),
            move || source.sign_out(),
        ));
        if let Some(i) = self
            .services
            .accounts
            .list()
            .iter()
            .position(|a| a.store_key == c.saved.store_key)
        {
            let _ = self.services.accounts.remove(i);
        }
        self.settings_page = SettingsPage::Main;
        self.section = Section::Library;
        self.syncing = None;
        self.last_sync = None;
        self.sync_unsupported = false;
        self.start(ctx);
    }

    fn switch_account(&mut self, index: usize, ctx: &egui::Context) {
        if let Err(e) = self.services.accounts.set_active(index) {
            self.notice = Some(e.to_string());
        }
        self.section = Section::Library;
        self.start(ctx);
    }

    /// Call once: installs the Material theme.
    pub fn setup(ctx: &egui::Context) {
        theme::install(ctx);
    }

    /// Draw one frame, inside the safe area (clear of a phone's status bar, navigation bar,
    /// display cutout and keyboard, as the platform reports them in `RawInput::safe_area_insets`).
    pub fn show(&mut self, ui: &mut Ui) {
        in_safe_area(ui, |ui| self.show_inner(ui));
    }

    fn show_inner(&mut self, ui: &mut Ui) {
        self.poll(ui.ctx());
        if self.viewer.is_some() {
            self.show_viewer(ui);
            return;
        }
        let compact = ui.available_width() < COMPACT_WIDTH;
        let s = theme::scheme(ui.visuals().dark_mode);

        egui::Panel::top("app_bar")
            .frame(
                egui::Frame::new()
                    .fill(s.surface)
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("EchoBook").size(22.0).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !self.entitlements.is_supporter() {
                            ui.hyperlink_to("♥ Support EchoBook", SPONSOR_URL);
                        }
                    });
                });
            });

        if compact {
            egui::Panel::bottom("nav_bar")
                .frame(
                    egui::Frame::new()
                        .fill(s.surface_container)
                        .inner_margin(egui::Margin::symmetric(8, 8)),
                )
                .show(ui, |ui| {
                    ui.columns(Section::ALL.len(), |cols| {
                        for (col, section) in cols.iter_mut().zip(Section::ALL) {
                            col.vertical_centered(|ui| self.nav_item(ui, section));
                        }
                    });
                });
        } else {
            egui::Panel::left("nav_rail")
                .resizable(false)
                .exact_size(104.0)
                .frame(
                    egui::Frame::new()
                        .fill(s.surface_container)
                        .inner_margin(egui::Margin::symmetric(8, 16)),
                )
                .show(ui, |ui| {
                    // Scrolls on a short screen (a phone in landscape).
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            for section in Section::ALL {
                                self.nav_item(ui, section);
                                ui.add_space(8.0);
                            }
                        });
                    });
                });
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(s.surface)
                    .inner_margin(egui::Margin::same(24)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    // set_max_width sets the width: cap it at the screen, or a phone scrolls sideways.
                    // The library's grids use the whole width; text pages stay readable.
                    let cap = if self.section == Section::Library {
                        1600.0
                    } else {
                        720.0
                    };
                    ui.set_max_width(ui.available_width().min(cap));
                    if let Some(u) = &mut self.updates {
                        u.banner(ui);
                    }
                    match self.section {
                        Section::Library => self.library(ui),
                        Section::Continue => self.continue_section(ui),
                        Section::Downloads => self.downloads(ui),
                        Section::Settings => self.settings(ui),
                    }
                    if let Some(notice) = &self.notice {
                        ui.add_space(12.0);
                        card(ui, |ui| {
                            ui.label(notice);
                        });
                    }
                });
            });
        let ctx = ui.ctx().clone();
        self.removal_snackbar(&ctx);
    }

    /// The Continue section: open a file, then every book in progress as a grid of covers.
    fn continue_section(&mut self, ui: &mut Ui) {
        match library::show(ui, &self.services, self.picking.is_some()) {
            Some(library::LibraryAction::Open(paths)) => self.open_files(paths),
            Some(library::LibraryAction::Pick) => self.start_pick(ui.ctx()),
            None => {}
        }
        let cards = self.continue_cards();
        if cards.is_empty() {
            empty_state(
                ui,
                "▶",
                "Nothing in progress",
                "Books you're reading or listening to will show up here.",
            );
            return;
        }
        ui.add_space(8.0);
        let action = {
            let server = self
                .connected
                .as_mut()
                .map(|c| (c.saved.store_key.as_str(), &mut c.covers, &c.source));
            let mut covers = continue_shelf::Covers {
                files: &mut self.file_covers,
                server,
            };
            continue_shelf::grid(ui, &cards, None, &mut covers)
        };
        if let Some(action) = action {
            self.continue_action(action, ui.ctx());
        }
    }

    /// The Continue shelf's books: this device's and the connected server's, less hidden ones.
    fn continue_cards(&self) -> Vec<continue_shelf::Card> {
        let server = self.connected.as_ref().and_then(|c| {
            c.continuing
                .ready()
                .map(|list| (c.saved.store_key.as_str(), list.as_slice()))
        });
        continue_shelf::cards(&self.services.recents, server)
    }

    fn continue_action(&mut self, action: continue_shelf::Action, ctx: &egui::Context) {
        match action {
            continue_shelf::Action::Open(paths) => self.open_files(paths),
            continue_shelf::Action::OpenServer(item) => {
                if let Some(c) = &mut self.connected {
                    c.open_book(ctx, item);
                    self.section = Section::Library;
                }
            }
            continue_shelf::Action::Remove(card) => self.hide_from_continue(*card),
        }
    }

    /// The ✕ on a Continue card: the book leaves the shelf now (and its recent items with it);
    /// its downloaded files go, and the server is told, once the undo time is up.
    fn hide_from_continue(&mut self, card: continue_shelf::Card) {
        self.finish_removal();
        for item in &card.local {
            let _ = self.services.recents.remove(&item.path);
        }
        if let Some(link) = &card.link {
            let now = echobook_core::progress::now_ms();
            let _ = self
                .services
                .recents
                .hide(&link.account, &link.item_id, now);
        }
        self.removal = Some(Removal {
            title: card.summary.title.clone(),
            link: card.link,
            items: card.local,
            until: Instant::now() + UNDO_FOR,
        });
    }

    /// Put the book just removed back on the shelf.
    fn undo_removal(&mut self) {
        let Some(r) = self.removal.take() else {
            return;
        };
        let _ = self.services.recents.restore(r.items);
        if let Some(link) = r.link {
            let _ = self.services.recents.unhide(&link.account, &link.item_id);
        }
    }

    /// Make the pending removal final: delete the book's files this app keeps (downloads and
    /// copies of picked files, never files elsewhere on the device, nor the one open now), and
    /// hide it from Continue on the server where the server can.
    fn finish_removal(&mut self) {
        let Some(r) = self.removal.take() else {
            return;
        };
        let open = self.open_paths();
        let (cache, imports) = (
            self.services.cache_dir.clone(),
            self.services.imports_dir.clone(),
        );
        let owned = |p: &std::path::Path| p.starts_with(&cache) || p.starts_with(&imports);
        let now = echobook_core::progress::now_ms();
        for item in &r.items {
            for f in std::iter::once(&item.path).chain(item.audio.iter()) {
                if owned(f) && !open.contains(f) {
                    if f.starts_with(&cache) {
                        self.cache_index().pin(f, false, now);
                    }
                    let _ = std::fs::remove_file(f);
                }
            }
        }
        // A server book's folder in the cache: what was streamed of it, and any partial files.
        if let Some(link) = &r.link {
            let dir = echobook_core::download::cache_path(
                &self.services.cache_dir,
                &link.account,
                &link.item_id,
                "x",
                "x",
            );
            if let Some(dir) = dir.parent()
                && !open.iter().any(|p| p.starts_with(dir))
                && !echobook_core::stream::in_use(dir)
            {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
        self.storage_used = None;
        if let (Some(link), Some(c)) = (&r.link, &self.connected)
            && c.saved.store_key == link.account
        {
            // Unsupported (EchoBook until its server can) leaves the hide on this device only.
            let (s, id) = (c.source.clone(), link.item_id.clone());
            // A failure leaves the hide on this device; the server's shelf shows it elsewhere.
            std::thread::spawn(move || {
                let _ = s.hide_from_continue(&id);
            });
        }
    }

    /// Files open now (the book in the viewer, the audiobook in the player).
    fn open_paths(&self) -> Vec<PathBuf> {
        let mut open = Vec::new();
        match &self.viewer {
            Some(Viewer::Epub(v)) => open.push(v.path.clone()),
            Some(Viewer::Comic(v)) => open.push(v.path.clone()),
            _ => {}
        }
        if let Some(a) = &self.audio {
            open.push(a.key.clone());
            open.extend(a.book.tracks.iter().map(|t| t.path.clone()));
        }
        open
    }

    /// "Removed … · Undo" over the bottom of the screen while a removal can be undone.
    fn removal_snackbar(&mut self, ctx: &egui::Context) {
        let Some(r) = &self.removal else {
            return;
        };
        let left = r.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            self.finish_removal();
            return;
        }
        ctx.request_repaint_after(left);
        let s = theme::scheme(ctx.global_style().visuals.dark_mode);
        let title = r.title.clone();
        let mut undo = false;
        egui::Area::new(egui::Id::unique("continue_undo"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -96.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(s.on_surface)
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("Removed {title} from Continue"))
                                    .color(s.surface),
                            );
                            let b = ui.add(
                                Button::new(
                                    RichText::new("Undo").strong().color(s.primary_container),
                                )
                                .frame(false)
                                .min_size(egui::vec2(48.0, 40.0)),
                            );
                            undo = b.clicked();
                        });
                    });
            });
        if undo {
            self.undo_removal();
        }
    }

    fn nav_item(&mut self, ui: &mut Ui, section: Section) {
        let s = theme::scheme(ui.visuals().dark_mode);
        let selected = self.section == section;
        let pill = Button::new(RichText::new(section.icon()).size(20.0))
            .fill(if selected {
                s.secondary_container
            } else {
                Color32::TRANSPARENT
            })
            .min_size(egui::vec2(56.0, 32.0));
        let inner = ui.scope(|ui| {
            let pill = ui.add(pill).on_hover_text(section.label());
            ui.label(RichText::new(section.label()).size(12.0).strong());
            pill
        });
        // The whole item, label and the space around it included, is the touch target, not
        // just the small pill.
        let area =
            egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), inner.response.rect.y_range());
        let whole = ui.interact(
            area,
            ui.scope_id().with(("nav", section.label())),
            Sense::click(),
        );
        whole.widget_info(|| {
            egui::WidgetInfo::selected(egui::Role::Button, true, selected, section.label())
        });
        if inner.inner.clicked() || whole.clicked() {
            self.section = section;
            self.settings_page = SettingsPage::Main;
            self.notice = None;
        }
    }

    fn library(&mut self, ui: &mut Ui) {
        if self.flow.is_none() && self.connected.is_none() {
            self.flow = Some(Flow::add_server(false));
        }
        if let Some(flow) = &mut self.flow {
            if self.connected.is_none() {
                ui.label(RichText::new("Welcome to EchoBook").size(20.0).strong());
                ui.label("Read and listen to your ebooks and audiobooks, with your place kept in sync across devices.");
                ui.add_space(8.0);
            }
            if let Some(event) = flow.show(ui, &self.services) {
                let ctx = ui.ctx().clone();
                self.flow_event(event, &ctx);
            }
            return;
        }
        let status = self.fetching.as_ref().map(|(_, _, f)| f.describe());
        let offline = self.offline_state();
        let cards = self.continue_cards();
        let mut shelf_action = None;
        let mut see_all = false;
        let account = self
            .connected
            .as_ref()
            .map(|c| c.saved.store_key.clone())
            .unwrap_or_default();
        let files = &mut self.file_covers;
        let mut continue_row =
            |ui: &mut Ui, covers: &mut shelf::CoverCache, source: &Arc<dyn LibrarySource>| {
                if cards.is_empty() {
                    return;
                }
                let more = cards.len() > shelf::per_row(ui, shelf::MIN_CARD);
                see_all = shelf::shelf_heading(ui, "Continue", more);
                let mut covers = continue_shelf::Covers {
                    files,
                    server: Some((account.as_str(), covers, source)),
                };
                shelf_action = continue_shelf::grid(ui, &cards, Some(1), &mut covers);
                ui.add_space(8.0);
            };
        let action = match &mut self.connected {
            Some(c) => c.home(ui, status.as_deref(), &offline, &mut continue_row),
            None => None,
        };
        if see_all {
            self.section = Section::Continue;
        }
        if let Some(a) = shelf_action {
            self.continue_action(a, ui.ctx());
        }
        if let Some(action) = action {
            let ctx = ui.ctx().clone();
            self.browse_action(action, &ctx);
        }
    }

    /// Open a book from a server: download the ebook, or start a play session.
    fn browse_action(&mut self, action: BrowseAction, ctx: &egui::Context) {
        let Some(c) = &self.connected else {
            return;
        };
        if self.fetching.is_some() {
            return;
        }
        let source = c.source.clone();
        let account = c.saved.store_key.clone();
        // Opening at a bookmark is reading, with somewhere to go once the book is open.
        let (action, place) = match action {
            BrowseAction::ReadAt(detail, place) => (BrowseAction::Read(detail), Some(place)),
            other => (other, None),
        };
        self.pending_place = place;
        match action {
            BrowseAction::Download(detail) => {
                self.download_offline(source, account, detail, ctx);
                return;
            }
            BrowseAction::RemoveDownload(id) => {
                self.remove_offline(&account, &id);
                return;
            }
            _ => {}
        }
        let (detail, start) = match action {
            BrowseAction::Read(detail) => {
                let Some(file) = detail.ebook.clone() else {
                    return;
                };
                let id = detail.summary.id.clone();
                let path = remote::cached(&self.services.cache_dir, &account, &id, &id, &file);
                if path.exists() {
                    self.open_remote_ebook(&account, &detail, path);
                    return;
                }
                let ctx2 = ctx.clone();
                // Fetching what the user asked to read is never held back for Wi-Fi.
                let fetcher = echobook_core::download::TrackFetcher::start(
                    source.clone(),
                    vec![file],
                    vec![path.clone()],
                    0,
                    move || ctx2.request_repaint(),
                );
                self.touch_cache(&path);
                self.fetching = Some((
                    source,
                    account,
                    Fetching::Ebook {
                        detail,
                        path,
                        fetcher,
                    },
                ));
                return;
            }
            BrowseAction::Listen(detail) => (detail, None),
            BrowseAction::ListenFrom(detail, secs) => (detail, Some(secs)),
            BrowseAction::Download(_)
            | BrowseAction::RemoveDownload(_)
            | BrowseAction::ReadAt(..) => return,
        };
        // One play session at a time: end the one playing now.
        if self.remote.is_some() {
            self.end_remote();
            self.audio = None;
            if matches!(self.viewer, Some(Viewer::Audio)) {
                self.viewer = None;
            }
        }
        let (s, id) = (source.clone(), detail.summary.id.clone());
        let device = echobook_core::echobook::default_device_name();
        let ctx2 = ctx.clone();
        let task = Task::spawn(
            move || ctx2.request_repaint(),
            move || s.start_playback(&id, &device),
        );
        self.fetching = Some((
            source,
            account,
            Fetching::Session {
                detail,
                start,
                task,
            },
        ));
    }

    /// Which of the active account's books are downloaded, or downloading.
    fn offline_state(&self) -> browse::Offline {
        let mut offline = browse::Offline::default();
        let Some(c) = &self.connected else {
            return offline;
        };
        let account = &c.saved.store_key;
        for job in self.offline_jobs.iter().filter(|j| &j.account == account) {
            let what = job
                .fetcher
                .describe()
                .unwrap_or_else(|| "Downloading…".into());
            offline
                .downloading
                .insert(job.detail.summary.id.clone(), what);
        }
        for item in self.services.recents.list() {
            if let Some(link) = &item.remote
                && &link.account == account
                && item.path.starts_with(&self.services.cache_dir)
            {
                offline.saved.insert(link.item_id.clone());
            }
        }
        offline
    }

    /// Download every file of a book (its tracks and ebook) into the offline cache, where
    /// Listen and Read find them too. Keeping single books offline is free.
    fn download_offline(
        &mut self,
        source: Arc<dyn LibrarySource>,
        account: String,
        detail: Box<ItemDetail>,
        ctx: &egui::Context,
    ) {
        let id = detail.summary.id.clone();
        if self
            .offline_jobs
            .iter()
            .any(|j| j.account == account && j.detail.summary.id == id)
        {
            return;
        }
        let cache = &self.services.cache_dir;
        let mut files = Vec::new();
        let mut paths = Vec::new();
        for (i, t) in detail.tracks.iter().enumerate() {
            files.push(t.clone());
            paths.push(remote::cached(
                cache,
                &account,
                &id,
                &format!("{:03}", i + 1),
                t,
            ));
        }
        if let Some(e) = &detail.ebook {
            files.push(e.clone());
            paths.push(remote::cached(cache, &account, &id, &id, e));
        }
        if files.is_empty() {
            return;
        }
        if let Some(p) = paths.first() {
            let now = echobook_core::progress::now_ms();
            self.cache_index().pin(p, true, now);
        }
        let ctx = ctx.clone();
        let fetcher = echobook_core::download::TrackFetcher::start_with(
            source,
            files,
            paths,
            0,
            self.fetch_policy(),
            move || ctx.request_repaint(),
        );
        self.offline_jobs.push(OfflineJob {
            account,
            detail,
            fetcher,
        });
    }

    /// Finished offline downloads become recent items, so they open without a network.
    fn poll_offline(&mut self) {
        let mut i = 0;
        while i < self.offline_jobs.len() {
            let job = &self.offline_jobs[i];
            let n = job.fetcher.paths().len();
            let failed = (0..n).find_map(|t| match job.fetcher.state(t) {
                echobook_core::download::TrackState::Failed(e) => Some(e),
                _ => None,
            });
            if let Some(e) = failed {
                let job = self.offline_jobs.remove(i);
                job.fetcher.cancel();
                self.notice = Some(format!(
                    "Couldn't download {}: {e}",
                    job.detail.summary.title
                ));
                continue;
            }
            if !job.fetcher.all_done() {
                i += 1;
                continue;
            }
            let job = self.offline_jobs.remove(i);
            let d = &job.detail;
            let link = RemoteLink {
                account: job.account.clone(),
                item_id: d.summary.id.clone(),
            };
            let author = (!d.summary.authors.is_empty()).then(|| d.summary.authors.clone());
            let paths = job.fetcher.paths();
            let (tracks, ebook) = paths.split_at(d.tracks.len());
            if let Some(first) = tracks.first() {
                let mut item =
                    RecentItem::new(ItemKind::Audio, first.clone(), d.summary.title.clone());
                item.author = author.clone();
                item.audio = tracks.to_vec();
                item.remote = Some(link.clone());
                let _ = self.services.recents.opened(item);
            }
            if let Some(path) = ebook.first()
                && let Some(kind) = ItemKind::from_path(path)
            {
                let mut item = RecentItem::new(kind, path.clone(), d.summary.title.clone());
                item.author = author;
                item.remote = Some(link);
                let _ = self.services.recents.opened(item);
            }
        }
    }

    /// Delete a book's offline copy and forget it.
    fn remove_offline(&mut self, account: &str, item_id: &str) {
        let items: Vec<RecentItem> = self
            .services
            .recents
            .list()
            .iter()
            .filter(|i| {
                i.remote
                    .as_ref()
                    .is_some_and(|l| l.account == account && l.item_id == item_id)
                    && i.path.starts_with(&self.services.cache_dir)
            })
            .cloned()
            .collect();
        for item in items {
            self.cache_index()
                .pin(&item.path, false, echobook_core::progress::now_ms());
            for f in std::iter::once(&item.path).chain(item.audio.iter()) {
                let _ = std::fs::remove_file(f);
            }
            let _ = self.services.recents.remove(&item.path);
        }
        self.storage_used = None;
    }

    /// The cache's index of books (last use, pins), for the cache folder in use.
    fn cache_index(&mut self) -> &mut echobook_core::storage::CacheIndex {
        let root = &self.services.cache_dir;
        if self.cache_index.as_ref().is_none_or(|i| i.root() != root) {
            self.cache_index = Some(echobook_core::storage::CacheIndex::load(root));
        }
        self.cache_index.as_mut().expect("loaded")
    }

    /// A book in the cache was opened now (for least-recently-used eviction).
    fn touch_cache(&mut self, file: &std::path::Path) {
        let now = echobook_core::progress::now_ms();
        self.cache_index().touch(file, now);
    }

    /// When background downloads may run: always, unless the user chose Wi-Fi only and the
    /// network is metered. What is being listened to is always fetched.
    fn fetch_policy(&self) -> echobook_core::download::FetchPolicy {
        let wifi_only = self.wifi_only.clone();
        let metered = self.services.metered.clone();
        echobook_core::download::FetchPolicy {
            background: Arc::new(move || {
                !(wifi_only.load(std::sync::atomic::Ordering::Relaxed) && metered())
            }),
        }
    }

    /// Keep the streamed books inside the budget now and then. The book playing, books being
    /// downloaded and pinned downloads stay.
    fn enforce_budget(&mut self, force: bool) {
        if !force
            && self
                .last_evict
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        {
            return;
        }
        self.last_evict = Some(Instant::now());
        self.storage_used = None;
        let budget_mb = self.prefs.cache_budget_mb;
        if budget_mb == 0 {
            return;
        }
        let protect = self.protected_cache();
        let removed = self.cache_index().evict(budget_mb * 1024 * 1024, &protect);
        self.forget_removed(&removed);
    }

    fn protected_cache(&self) -> Vec<PathBuf> {
        let mut protect: Vec<PathBuf> = Vec::new();
        if let Some(r) = &self.remote {
            protect.extend(r.key.parent().map(|p| p.to_path_buf()));
        }
        for j in &self.offline_jobs {
            protect.extend(
                j.fetcher
                    .paths()
                    .iter()
                    .filter_map(|p| p.parent())
                    .map(|p| p.to_path_buf()),
            );
        }
        protect
    }

    /// Recent items whose files were evicted from the cache.
    fn forget_removed(&mut self, removed: &[PathBuf]) {
        if removed.is_empty() {
            return;
        }
        let gone: Vec<PathBuf> = self
            .services
            .recents
            .list()
            .iter()
            .filter(|i| removed.iter().any(|d| i.path.starts_with(d)))
            .map(|i| i.path.clone())
            .collect();
        for p in gone {
            let _ = self.services.recents.remove(&p);
        }
    }

    /// Bytes in the cache, counted at most every few seconds.
    fn storage_used(&mut self) -> u64 {
        if let Some((t, n)) = self.storage_used
            && t.elapsed() < Duration::from_secs(5)
        {
            return n;
        }
        let n = self.cache_index().usage().iter().map(|b| b.bytes).sum();
        self.storage_used = Some((Instant::now(), n));
        n
    }

    /// Pick up a download or play session being prepared.
    fn poll_fetching(&mut self, ctx: &egui::Context) {
        let Some((source, account, fetching)) = self.fetching.take() else {
            return;
        };
        match fetching {
            Fetching::Ebook {
                detail,
                path,
                fetcher,
            } => match fetcher.state(0) {
                echobook_core::download::TrackState::Done => {
                    self.open_remote_ebook(&account, &detail, path)
                }
                echobook_core::download::TrackState::Failed(e) => {
                    self.pending_place = None;
                    self.notice = Some(format!("Couldn't download the ebook: {e}"));
                }
                _ => {
                    self.fetching = Some((
                        source,
                        account,
                        Fetching::Ebook {
                            detail,
                            path,
                            fetcher,
                        },
                    ))
                }
            },
            Fetching::Session {
                detail,
                start,
                mut task,
            } => match task.poll() {
                None => {
                    self.fetching = Some((
                        source,
                        account,
                        Fetching::Session {
                            detail,
                            start,
                            task,
                        },
                    ))
                }
                Some(Err(e)) => self.notice = Some(format!("Couldn't start listening: {e}")),
                Some(Ok(session)) => {
                    let start_secs =
                        start.unwrap_or_else(|| self.resume_secs(&account, &detail, &session));
                    let item = session.item_id.clone();
                    let paths: Vec<PathBuf> = session
                        .tracks
                        .iter()
                        .enumerate()
                        .map(|(i, t)| {
                            remote::cached(
                                &self.services.cache_dir,
                                &account,
                                &item,
                                &format!("{:03}", i + 1),
                                t,
                            )
                        })
                        .collect();
                    let first = remote::locate(&session.tracks, start_secs).track;
                    let ctx2 = ctx.clone();
                    if let Some(p) = paths.first() {
                        self.touch_cache(p);
                    }
                    let fetcher = echobook_core::download::TrackFetcher::start_with(
                        source.clone(),
                        session.tracks.clone(),
                        paths,
                        first,
                        self.fetch_policy(),
                        move || ctx2.request_repaint(),
                    );
                    self.fetching = Some((
                        source,
                        account,
                        Fetching::Tracks {
                            session,
                            start_secs,
                            fetcher,
                            first,
                        },
                    ));
                }
            },
            Fetching::Tracks {
                session,
                start_secs,
                fetcher,
                first,
            } => match fetcher.state(first) {
                // Play as soon as the first bytes are in; the rest streams in behind.
                echobook_core::download::TrackState::Done
                | echobook_core::download::TrackState::Downloading { .. }
                    if fetcher.has_data(first) =>
                {
                    self.play_remote(source, account, session, start_secs, fetcher)
                }
                echobook_core::download::TrackState::Failed(e) => {
                    let (s, id) = (source.clone(), session.id.clone());
                    std::thread::spawn(move || {
                        let _ = s.close_playback(&id, None);
                    });
                    self.notice = Some(format!("Couldn't download the audio: {e}"));
                }
                _ => {
                    self.fetching = Some((
                        source,
                        account,
                        Fetching::Tracks {
                            session,
                            start_secs,
                            fetcher,
                            first,
                        },
                    ))
                }
            },
        }
    }

    /// Where to start a server audiobook: the server's position, unless this device's is newer
    /// (latest update wins).
    fn resume_secs(
        &self,
        account: &str,
        detail: &ItemDetail,
        session: &echobook_core::source::PlaySession,
    ) -> f64 {
        let local = self.services.recents.list().iter().find(|i| {
            i.remote
                .as_ref()
                .is_some_and(|l| l.account == account && l.item_id == detail.summary.id)
                && i.kind == ItemKind::Audio
        });
        let local = local.and_then(|i| match (i.position, i.changed_ms) {
            (Some(Position::Audio(a)), Some(ms)) => Some((remote::seconds(&session.tracks, a), ms)),
            _ => None,
        });
        let queued = self
            .services
            .progress
            .get(account, &detail.summary.id)
            .and_then(|u| u.current_secs.map(|s| (s, u.changed_ms)));
        let newest_local = [local, queued]
            .into_iter()
            .flatten()
            .max_by_key(|(_, ms)| *ms);
        match newest_local {
            Some((secs, ms))
                if !echobook_core::progress::remote_wins(Some(ms), detail.progress.as_ref()) =>
            {
                secs
            }
            _ => session.start_secs,
        }
    }

    /// The first track needed is on disk: load the player.
    fn play_remote(
        &mut self,
        source: Arc<dyn LibrarySource>,
        account: String,
        session: echobook_core::source::PlaySession,
        start_secs: f64,
        fetcher: Arc<echobook_core::download::TrackFetcher>,
    ) {
        let book = remote::audio_book(&session, fetcher.paths());
        let start = remote::locate(&session.tracks, start_secs);
        let remote = RemotePlayback::new(source, account, session, fetcher.clone(), start_secs);
        let opened = (self.services.audio_output)()
            .map_err(|e| e.to_string())
            .and_then(|output| {
                player::AudioSession::new(
                    remote.key.clone(),
                    output,
                    book,
                    Box::new(remote::CachedOpener(fetcher)),
                    Some(start),
                )
                .map_err(|e| e.to_string())
            });
        match opened {
            Ok(session) => {
                self.audio = Some(session);
                self.read_along = None;
                self.viewer = Some(Viewer::Audio);
                self.remote = Some(remote);
            }
            Err(e) => {
                remote.close(start);
                self.notice = Some(format!("Couldn't start the player: {e}"));
            }
        }
    }

    /// Open a downloaded ebook, linked to its book on the server, at the newer of the two
    /// positions (latest update wins).
    fn open_remote_ebook(&mut self, account: &str, detail: &ItemDetail, path: PathBuf) {
        self.open_remote_ebook_at_progress(account, detail, path);
        if let Some(place) = self.pending_place.take() {
            self.go_to_place(&place);
        }
    }

    /// Move the open reader to a place a bookmark or highlight points at.
    fn go_to_place(&mut self, place: &Place) {
        match (&mut self.viewer, place) {
            (
                Some(Viewer::Epub(v)),
                Place::Epub {
                    spine,
                    href,
                    offset,
                    progression,
                },
            ) => {
                let spine = spine.or_else(|| {
                    let href = href.as_deref()?;
                    let href = href.split('#').next().unwrap_or(href);
                    v.book().spine.iter().position(|s| {
                        s.href == href
                            || s.href.ends_with(&format!("/{href}"))
                            || href.ends_with(&format!("/{}", s.href))
                    })
                });
                let Some(spine) = spine else {
                    return;
                };
                let spine = spine.min(v.book().spine.len().saturating_sub(1));
                v.go(echobook_core::locator::TextLocator::new(spine, 0));
                let chars = v.chapter().chars;
                let at = offset.unwrap_or_else(|| {
                    (progression.unwrap_or(0.0).clamp(0.0, 1.0) * chars as f64) as usize
                });
                if at > 0 {
                    v.go(echobook_core::locator::TextLocator::new(
                        spine,
                        at.min(chars),
                    ));
                }
            }
            (Some(Viewer::Comic(v)), Place::Page(page)) => {
                v.page = (*page).min(v.page_count().saturating_sub(1));
            }
            _ => {}
        }
    }

    fn open_remote_ebook_at_progress(&mut self, account: &str, detail: &ItemDetail, path: PathBuf) {
        self.open_files(vec![path.clone()]);
        if self.viewer.is_none() {
            return;
        }
        let link = RemoteLink {
            account: account.to_string(),
            item_id: detail.summary.id.clone(),
        };
        let author = (!detail.summary.authors.is_empty()).then(|| detail.summary.authors.clone());
        let _ = self.services.recents.update(&path, |i| {
            i.remote = Some(link);
            if i.author.is_none() {
                i.author = author;
            }
        });
        let local_ms = self.services.recents.get(&path).and_then(|i| i.changed_ms);
        let Some(p) = &detail.progress else {
            return;
        };
        if !echobook_core::progress::remote_wins(local_ms, Some(p)) {
            return;
        }
        let Some(loc) = &p.ebook_location else {
            return;
        };
        let epub = matches!(self.viewer, Some(Viewer::Epub(_)));
        match (&mut self.viewer, remote::remote_position(loc, epub)) {
            (Some(Viewer::Epub(v)), Some(Position::Text(t))) if v.position.spine != t.spine => {
                v.go(t)
            }
            (Some(Viewer::Comic(v)), Some(Position::Page { page })) => {
                v.page = page.min(v.page_count().saturating_sub(1));
            }
            _ => {}
        }
    }

    /// The reader or player moved: report it to the book's server, if it came from one.
    fn moved(&mut self, path: &std::path::Path, position: Position, ctx: &egui::Context) {
        if let (Position::Audio(a), Some(r)) = (position, &mut self.remote)
            && r.key == path
        {
            if let Some(update) = r.moved(ctx, a) {
                let (acc, item) = (r.account.clone(), r.session.item_id.clone());
                self.queue_progress(&acc, &item, update);
            }
            self.save_streamed();
            return;
        }
        let update = match (position, &mut self.viewer) {
            (Position::Text(loc), Some(Viewer::Epub(v))) => {
                let chars = v.chapter().chars;
                let spine = v.book().spine.len();
                remote::epub_update(loc, chars, spine)
            }
            (Position::Page { page }, Some(Viewer::Comic(v))) => {
                remote::page_update(page, v.page_count())
            }
            (Position::Audio(a), _) => match &self.audio {
                Some(s) => remote::audio_update(
                    (s.book.track_start_ms(a.track) + a.ms) as f64 / 1000.0,
                    s.book.duration_ms() as f64 / 1000.0,
                ),
                None => return,
            },
            _ => return,
        };
        // How far through, for the Continue shelf's bars, whether or not a server keeps it.
        let changed = update.changed_ms;
        let (listened, read) = (update.progress, update.ebook_progress);
        let _ = self.services.recents.update(path, |i| {
            i.changed_ms = Some(changed);
            if let Some(f) = listened {
                i.listen_progress = Some(f as f32);
            }
            if let Some(f) = read {
                i.read_progress = Some(f as f32);
            }
        });
        let Some(link) = self
            .services
            .recents
            .get(path)
            .and_then(|i| i.remote.clone())
        else {
            return;
        };
        self.queue_progress(&link.account, &link.item_id, update);
    }

    /// Once every track of a streamed book is downloaded, keep it in the recent items so it can
    /// be played again offline.
    fn save_streamed(&mut self) {
        let Some(r) = &mut self.remote else {
            return;
        };
        if r.saved || !r.fetcher.all_done() {
            return;
        }
        r.saved = true;
        let mut item = RecentItem::new(ItemKind::Audio, r.key.clone(), r.session.title.clone());
        item.author = r.session.author.clone();
        item.audio = r.fetcher.paths().to_vec();
        item.remote = Some(RemoteLink {
            account: r.account.clone(),
            item_id: r.session.item_id.clone(),
        });
        if let Some(a) = &self.audio {
            item.position = Some(Position::Audio(a.position()));
            item.changed_ms = Some(echobook_core::progress::now_ms());
        }
        let _ = self.services.recents.opened(item);
    }

    /// End the server play session, if one is playing, at the player's position.
    fn end_remote(&mut self) {
        let Some(r) = self.remote.take() else {
            return;
        };
        let pos = match &self.audio {
            Some(a) if a.key == r.key => a.position(),
            _ => r.last_position(),
        };
        let (account, item) = (r.account.clone(), r.session.item_id.clone());
        let update = r.close(pos);
        self.queue_progress(&account, &item, update);
    }

    fn queue_progress(&mut self, account: &str, item_id: &str, update: ProgressUpdate) {
        if let Err(e) = self.services.progress.push(account, item_id, update) {
            self.notice = Some(format!("Couldn't save your progress to send later: {e}"));
        }
    }

    /// Now and then, ask the active account's server what changed elsewhere (progress,
    /// bookmarks, highlights) since the last time, and refresh what is on screen.
    fn sync_changes(&mut self, ctx: &egui::Context) {
        if let Some(task) = &mut self.syncing {
            let Some(result) = task.poll() else {
                return;
            };
            self.syncing = None;
            let Some(c) = &mut self.connected else {
                return;
            };
            match result {
                Ok(changes) => {
                    let applied = self.services.sync.apply(&c.saved.store_key, changes);
                    if let Ok(applied) = applied
                        && !applied.is_empty()
                    {
                        // Taken off Continue on another device: off here too, until it moves on.
                        for (id, at) in &applied.hidden {
                            let _ = self.services.recents.hide(&c.saved.store_key, id, *at);
                        }
                        c.changed_elsewhere(ctx, &applied);
                    }
                }
                Err(echobook_core::Error::Unsupported(_)) => self.sync_unsupported = true,
                Err(_) => {}
            }
        }
        let Some(c) = &self.connected else {
            return;
        };
        if self.sync_unsupported
            || !matches!(
                c.status.ready().map(|s| &s.compatibility),
                Some(Compatibility::Ok)
            )
            || self
                .last_sync
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        {
            return;
        }
        self.last_sync = Some(Instant::now());
        let source = c.source.clone();
        let cursor = self.services.sync.cursor(&c.saved.store_key);
        let ctx = ctx.clone();
        self.syncing = Some(Task::spawn(
            move || ctx.request_repaint(),
            move || source.changes_since(cursor.as_deref()),
        ));
    }

    /// Send queued progress to the active account's server now and then, once it has said it
    /// is compatible.
    fn flush_progress(&mut self, ctx: &egui::Context) {
        if let Some(task) = &mut self.flushing {
            let Some(results) = task.poll() else {
                return;
            };
            self.flushing = None;
            for (p, result) in results {
                let done = match result {
                    Ok(_) => true,
                    // Refused for good (the book is gone, say): don't retry forever.
                    Err(echobook_core::Error::Api { status, .. }) => {
                        (400..500).contains(&status) && status != 429
                    }
                    Err(echobook_core::Error::Unsupported(_)) => true,
                    Err(_) => false,
                };
                if done {
                    let _ =
                        self.services
                            .progress
                            .done(&p.account, &p.item_id, p.update.changed_ms);
                }
            }
        }
        let Some(c) = &self.connected else {
            return;
        };
        if !matches!(
            c.status.ready().map(|s| &s.compatibility),
            Some(Compatibility::Ok)
        ) || self
            .last_flush
            .is_some_and(|t| t.elapsed() < Duration::from_secs(20))
        {
            return;
        }
        let pending = self.services.progress.pending(&c.saved.store_key);
        if pending.is_empty() {
            return;
        }
        self.last_flush = Some(Instant::now());
        let source = c.source.clone();
        let ctx = ctx.clone();
        self.flushing = Some(Task::spawn(
            move || ctx.request_repaint(),
            move || echobook_core::progress::flush(source.as_ref(), &pending),
        ));
    }

    fn account_card(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let mut action = None;
        card(ui, |ui| {
            ui.label(RichText::new("Account").strong());
            match &self.connected {
                Some(c) => {
                    let name = c
                        .account
                        .ready()
                        .map(|a| match &a.email {
                            Some(email) => format!("{} ({email})", a.name()),
                            None => a.name().to_string(),
                        })
                        .unwrap_or_else(|| c.saved.username.clone());
                    ui.label(format!("Signed in as {name}"));
                    url_label(ui, RichText::new(&c.saved.server).weak());
                    if let Some(status) = c.status.ready() {
                        ui.label(
                            RichText::new(format!(
                                "{} server {}",
                                c.source.kind().label(),
                                status.server_version
                            ))
                            .weak(),
                        );
                    }
                    ui.label(
                        RichText::new(format!(
                            "Your sign-in is kept in {}.",
                            self.services.store.describe()
                        ))
                        .weak(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if c.source.supports_device_list()
                            && ui.button("Signed-in devices").clicked()
                        {
                            action = Some(AccountAction::Sessions);
                        }
                        if ui.button("Sign out").clicked() {
                            action = Some(AccountAction::SignOut);
                        }
                    });
                }
                None => {
                    ui.label("Not signed in.");
                }
            }
            let active = self.services.accounts.active_index();
            let others: Vec<(usize, String)> = self
                .services
                .accounts
                .list()
                .iter()
                .enumerate()
                .filter(|(i, _)| Some(*i) != active)
                .map(|(i, a)| (i, a.label()))
                .collect();
            if !others.is_empty() {
                ui.label(RichText::new("Other accounts").strong());
                for (i, label) in others {
                    ui.horizontal_wrapped(|ui| {
                        url_label(ui, RichText::new(&label));
                        let b = ui
                            .button("Switch")
                            .on_hover_text(format!("Switch to {label}"));
                        let text = format!("Switch to {label}");
                        b.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, &text)
                        });
                        if b.clicked() {
                            action = Some(AccountAction::Switch(i));
                        }
                    });
                }
            }
            if ui.button("Add a server").clicked() {
                action = Some(AccountAction::AddServer);
            }
        });
        match action {
            Some(AccountAction::Sessions) => {
                if let Some(c) = &mut self.connected {
                    c.load_sessions(&ctx);
                }
                self.settings_page = SettingsPage::Sessions;
            }
            Some(AccountAction::SignOut) => self.sign_out(&ctx),
            Some(AccountAction::Switch(i)) => self.switch_account(i, &ctx),
            Some(AccountAction::AddServer) => {
                self.flow = Some(Flow::add_server(self.connected.is_some()));
                self.section = Section::Library;
            }
            None => {}
        }
    }

    fn downloads(&mut self, ui: &mut Ui) {
        ui.heading("Downloads");
        let used = self.storage_used();
        let budget = self.prefs.cache_budget_mb;
        ui.label(
            RichText::new(if budget == 0 {
                format!(
                    "Using {} on this device",
                    echobook_core::storage::format_bytes(used)
                )
            } else {
                format!(
                    "Using {} on this device. Streamed books are kept up to {}; downloads are \
                     kept until you remove them.",
                    echobook_core::storage::format_bytes(used),
                    echobook_core::storage::format_bytes(budget * 1024 * 1024)
                )
            })
            .weak(),
        );
        if let Some(r) = &self.remote
            && !r.fetcher.all_done()
        {
            card(ui, |ui| {
                ui.label(RichText::new(&r.session.title).strong());
                let (done, total) = r.fetcher.totals();
                if let Some(t) = total.filter(|t| *t > 0) {
                    ui.add(
                        egui::ProgressBar::new(done as f32 / t as f32)
                            .desired_height(4.0)
                            .show_percentage(),
                    );
                }
                ui.label(
                    r.fetcher
                        .describe()
                        .unwrap_or_else(|| "Caching while you listen".into()),
                );
            });
        }
        for job in &self.offline_jobs {
            card(ui, |ui| {
                ui.label(RichText::new(&job.detail.summary.title).strong());
                let (done, total) = job.fetcher.totals();
                if let Some(t) = total.filter(|t| *t > 0) {
                    ui.add(
                        egui::ProgressBar::new(done as f32 / t as f32)
                            .desired_height(4.0)
                            .show_percentage(),
                    );
                }
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        job.fetcher
                            .describe()
                            .unwrap_or_else(|| "Downloading…".into()),
                    );
                });
            });
        }
        let saved: Vec<RecentItem> = self
            .services
            .recents
            .list()
            .iter()
            .filter(|i| i.remote.is_some() && i.path.starts_with(&self.services.cache_dir))
            .cloned()
            .collect();
        let mut open = None;
        let mut remove = None;
        for item in &saved {
            card(ui, |ui| {
                ui.label(RichText::new(&item.title).strong());
                if let Some(a) = &item.author {
                    ui.label(RichText::new(a).weak());
                }
                ui.horizontal_wrapped(|ui| {
                    let verb = if item.kind == ItemKind::Audio {
                        "▶ Listen"
                    } else {
                        "📖 Read"
                    };
                    if filled_button(ui, verb).clicked() {
                        let mut paths = vec![item.path.clone()];
                        if item.kind == ItemKind::Audio && item.audio.len() > 1 {
                            paths = item.audio.clone();
                        }
                        open = Some(paths);
                    }
                    if icon_button(ui, "🗑", &format!("Remove the download of {}", item.title))
                        .clicked()
                        && let Some(link) = &item.remote
                    {
                        remove = Some(link.clone());
                    }
                });
            });
        }
        if let Some(link) = remove {
            self.remove_offline(&link.account, &link.item_id);
        }
        if let Some(paths) = open {
            self.open_files(paths);
        }
        if saved.is_empty() && self.offline_jobs.is_empty() {
            empty_state(
                ui,
                "⬇",
                "No downloads yet",
                "Download a book from its page in the library to read or listen offline.",
            );
        }
        ui.add_space(8.0);
        // Supporter features are guarded in one place (echobook-core::features) and explain
        // themselves when locked.
        if ui.button("Download a whole series…").clicked() {
            self.notice = match self.entitlements.guard(Feature::OfflineSeries) {
                Ok(()) => Some("Pick a series in the library to download it.".into()),
                Err(Locked(feature)) => Some(Locked(feature).to_string()),
            };
        }
    }

    fn settings(&mut self, ui: &mut Ui) {
        if self.settings_page == SettingsPage::Sessions {
            let back = ui.button("⬅ Settings").on_hover_text("Back to settings");
            if back.clicked() {
                self.settings_page = SettingsPage::Main;
            } else if let Some(c) = &mut self.connected {
                c.sessions_page(ui);
                return;
            } else {
                self.settings_page = SettingsPage::Main;
            }
        }
        ui.heading("Settings");
        self.account_card(ui);
        card(ui, |ui| {
            ui.label(RichText::new("Appearance").strong());
            let mut pref = self.prefs.app_theme;
            ui.horizontal(|ui| {
                ui.selectable_value(&mut pref, AppTheme::System, "System");
                ui.selectable_value(&mut pref, AppTheme::Light, "Light");
                ui.selectable_value(&mut pref, AppTheme::Dark, "Dark");
            });
            if pref != self.prefs.app_theme {
                self.prefs.app_theme = pref;
                ui.ctx().set_theme(theme::preference(pref));
                if let Err(e) = self.services.recents.set_prefs(self.prefs) {
                    self.notice = Some(format!("Couldn't save the setting: {e}"));
                }
            }
        });
        self.storage_settings(ui);
        if let Some(u) = &mut self.updates {
            u.settings(ui);
        }
        card(ui, |ui| {
            ui.label(RichText::new("Supporter").strong());
            if self.entitlements.is_supporter() {
                ui.label("Thank you for supporting EchoBook! Supporter features are unlocked.");
            } else {
                ui.label("Reading, listening, sync and single-book downloads are free. A few extras are unlocked for sponsors:");
                for f in Feature::ALL {
                    ui.label(format!("• {}", f.title()));
                }
                ui.hyperlink_to("Become a sponsor on GitHub", SPONSOR_URL);
            }
            if let Some(problem) = &self.license_problem {
                ui.colored_label(ui.visuals().error_fg_color, problem);
            }
        });
        card(ui, |ui| {
            ui.label(RichText::new("About").strong());
            ui.label(format!(
                "EchoBook {} ({}) · API v{}",
                env!("CARGO_PKG_VERSION"),
                match self.platform {
                    Platform::Desktop => "desktop",
                    Platform::Mobile => "mobile",
                },
                echobook_core::SUPPORTED_API
            ));
            ui.label("Free and open source (MIT). Built with egui.");
            ui.hyperlink_to(
                "Source code",
                "https://github.com/Sepiidae/echobook-clients",
            );
        });
    }
}

impl EchoBookUi {
    /// Settings → Storage: the cache budget, Wi-Fi only, and clearing streamed books.
    fn storage_settings(&mut self, ui: &mut Ui) {
        const BUDGETS: [(u64, &str); 7] = [
            (1024, "1 GB"),
            (2 * 1024, "2 GB"),
            (4 * 1024, "4 GB"),
            (8 * 1024, "8 GB"),
            (16 * 1024, "16 GB"),
            (32 * 1024, "32 GB"),
            (0, "No limit"),
        ];
        let used = self.storage_used();
        let mut prefs = self.prefs;
        let mut clear = false;
        card(ui, |ui| {
            ui.label(RichText::new("Storage").strong());
            ui.label(format!(
                "Books use {} on this device.",
                echobook_core::storage::format_bytes(used)
            ));
            ui.label(
                RichText::new(
                    "Books you listen to are saved as they stream, so they play offline later. \
                     Beyond this size the ones used least recently are removed; books you \
                     downloaded, and the one playing, always stay.",
                )
                .weak(),
            );
            ui.horizontal_wrapped(|ui| {
                ui.label("Keep streamed books up to");
                for (mb, label) in BUDGETS {
                    ui.selectable_value(&mut prefs.cache_budget_mb, mb, label);
                }
            });
            if self.platform == Platform::Mobile {
                ui.checkbox(
                    &mut prefs.wifi_only,
                    "Download in the background only on Wi-Fi",
                )
                .on_hover_text(
                    "On mobile data, only what you're listening to is fetched; the rest of the \
                     book waits for Wi-Fi.",
                );
            }
            clear = ui.button("🗑 Remove streamed books").clicked();
        });
        if prefs != self.prefs {
            let smaller = prefs.cache_budget_mb != self.prefs.cache_budget_mb;
            self.prefs = prefs;
            self.wifi_only
                .store(prefs.wifi_only, std::sync::atomic::Ordering::Relaxed);
            if let Err(e) = self.services.recents.set_prefs(self.prefs) {
                self.notice = Some(format!("Couldn't save the setting: {e}"));
            }
            if smaller {
                self.enforce_budget(true);
            }
        }
        if clear {
            let protect = self.protected_cache();
            let removed = self.cache_index().clear_unpinned(&protect);
            self.forget_removed(&removed);
            self.storage_used = None;
            self.notice = Some(format!(
                "Removed {} streamed book{}.",
                removed.len(),
                if removed.len() == 1 { "" } else { "s" }
            ));
        }
    }
}

enum AccountAction {
    Sessions,
    SignOut,
    Switch(usize),
    AddServer,
}

/// Audio files play in natural name order ("2 …" before "10 …"), whatever order they were
/// picked in.
fn sort_tracks(paths: &mut [PathBuf]) {
    paths.sort_by(|a, b| {
        let name = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned());
        echobook_reader::cbz::natural_cmp(
            &name(a).unwrap_or_default(),
            &name(b).unwrap_or_default(),
        )
    });
}

/// A button showing only a symbol, with a tooltip and an accessible name.
pub fn icon_button(ui: &mut Ui, icon: &str, label: &str) -> egui::Response {
    let response = ui.button(icon).on_hover_text(label);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    response
}

/// Material "filled" button: primary colour, fully rounded.
pub fn filled_button(ui: &mut Ui, text: &str) -> egui::Response {
    let s = theme::scheme(ui.visuals().dark_mode);
    ui.add(Button::new(RichText::new(text).color(s.on_primary).strong()).fill(s.primary))
}

/// Material card: a filled surface-container box with rounded corners.
/// Run `add` in a `Ui` limited to the safe area. egui's root `Ui` covers the whole screen,
/// including what is under the system bars.
pub fn in_safe_area<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let rect = ui.ctx().content_rect();
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), add)
        .inner
}

/// A server address or account label. A long URL has no spaces to wrap at, and would widen the
/// whole column past the edge of a phone screen, so it is cut short with "…" (hover for all).
pub fn url_label(ui: &mut Ui, text: RichText) -> egui::Response {
    let full = text.text().to_owned();
    ui.add(egui::Label::new(text).truncate())
        .on_hover_text(full)
}

pub fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let s = theme::scheme(ui.visuals().dark_mode);
    egui::Frame::new()
        .fill(s.surface_container)
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(4.0);
}

pub(crate) fn empty_state(ui: &mut Ui, icon: &str, title: &str, text: &str) {
    ui.add_space(24.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(icon).size(40.0));
        ui.label(RichText::new(title).size(20.0).strong());
        ui.label(text);
    });
}

#[cfg(test)]
#[path = "../../echobook-reader/tests/fixtures/mod.rs"]
mod fixtures;

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(app: &mut EchoBookUi, ctx: &egui::Context, width: f32) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 720.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.show(ui));
        output.textures_delta.clear();
    }

    /// Draw frames until `done` holds (background requests finish in between), or give up.
    fn frames_until(app: &mut EchoBookUi, ctx: &egui::Context, done: impl Fn(&EchoBookUi) -> bool) {
        for _ in 0..500 {
            frame(app, ctx, 1024.0);
            if done(app) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the screen never got there");
    }

    /// Audiobookshelf through the screens against a mock server: detect it, sign in with an API
    /// key, browse a library and a book's page, read the ebook at the server's place, listen
    /// (session, track download, close), and send the queued progress.
    #[test]
    fn audiobookshelf_through_the_screens() {
        use serde_json::json;
        let mut server = mockito::Server::new();
        let j = |v: serde_json::Value| v.to_string();
        server
            .mock("GET", "/status")
            .with_body(j(json!({"app": "audiobookshelf", "serverVersion": "3.0.1",
                "isInit": true, "authMethods": ["local"]})))
            .create();
        server
            .mock("GET", "/api/me")
            .match_header("authorization", "Bearer key-1")
            .with_body(j(json!({"id": "u1", "username": "ann", "bookmarks": [
                {"libraryItemId": "li_1", "title": "Start", "time": 1, "createdAt": 1}]})))
            .create();
        server
            .mock("GET", "/api/libraries")
            .with_body(j(
                json!({"libraries": [{"id": "lib_1", "name": "Books", "mediaType": "book"}]}),
            ))
            .create();
        let item = json!({"id": "li_1", "libraryId": "lib_1", "mediaType": "book",
            "media": {"metadata": {"title": "Two Chapters", "authorName": "Ann"},
                      "duration": 2.0, "numTracks": 1, "ebookFormat": "epub"}});
        server
            .mock("GET", "/api/libraries/lib_1/items")
            .match_query(mockito::Matcher::Any)
            .with_body(j(json!({"results": [item], "total": 1})))
            .create();
        server
            .mock("GET", "/api/items/li_1")
            .match_query(mockito::Matcher::Any)
            .with_body(j(json!({"id": "li_1", "libraryId": "lib_1", "mediaType": "book",
                "media": {"metadata": {"title": "Two Chapters", "authorName": "Ann",
                                       "description": "<p>A test.</p>"},
                          "duration": 2.0,
                          "audioFiles": [{"index": 1, "ino": "11", "duration": 2.0,
                                          "mimeType": "audio/wav", "metadata": {"filename": "a.wav"}}],
                          "chapters": [{"start": 0, "end": 2, "title": "Only"}],
                          "ebookFile": {"ino": "22", "ebookFormat": "epub", "metadata": {"filename": "b.epub"}}},
                "userMediaProgress": {"libraryItemId": "li_1", "currentTime": 0.5, "duration": 2.0,
                    "progress": 0.25, "ebookLocation": "epubcfi(/6/4!/4)", "ebookProgress": 0.5,
                    "lastUpdate": 1000}})))
            .create();
        let epub = crate::fixtures::epub3();
        let ebook = server
            .mock("GET", "/api/items/li_1/ebook")
            .with_body(epub)
            .expect(1)
            .create();
        server
            .mock("POST", "/api/items/li_1/play")
            .with_body(j(
                json!({"id": "ses_1", "libraryItemId": "li_1", "displayTitle": "Two Chapters",
                "duration": 2.0, "playMethod": 0, "currentTime": 0.5,
                "chapters": [{"start": 0, "end": 2, "title": "Only"}],
                "audioTracks": [{"index": 1, "startOffset": 0, "duration": 2.0,
                    "contentUrl": "/api/items/li_1/file/11", "mimeType": "audio/wav",
                    "metadata": {"filename": "a.wav"}}]}),
            ))
            .create();
        server
            .mock("GET", "/api/items/li_1/file/11")
            .with_body(wav_bytes(2))
            .create();
        let close = server
            .mock("POST", "/api/session/ses_1/close")
            .with_body("OK")
            .create();
        server
            .mock("GET", "/api/me/progress/li_1")
            .with_body(j(
                json!({"libraryItemId": "li_1", "currentTime": 0.5, "lastUpdate": 1000}),
            ))
            .create();
        // Once for the reading position, once for the listening position at close (the mock's
        // progress never gets newer, so the queued copy is sent too).
        let patch = server
            .mock("PATCH", "/api/me/progress/li_1")
            .with_body("OK")
            .expect(2)
            .create();

        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut app = quiet_app();
        let cache = tempfile::tempdir().unwrap();
        app.services.cache_dir = cache.path().to_path_buf();
        frame(&mut app, &ctx, 1024.0);
        let Some(Flow::Server(form)) = &mut app.flow else {
            panic!("expected the add-server screen")
        };
        form.url = server.url();
        form.submit_now = true;
        frames_until(&mut app, &ctx, |a| {
            matches!(a.flow, Some(Flow::Credentials(_)))
        });
        let Some(Flow::Credentials(form)) = &mut app.flow else {
            unreachable!()
        };
        form.set_api_key("key-1");
        form.submit_now = true;
        frames_until(&mut app, &ctx, |a| {
            a.connected
                .as_ref()
                .is_some_and(|c| c.libraries.ready().is_some())
        });
        let saved = app.services.accounts.active().unwrap().clone();
        assert_eq!(
            saved.kind,
            echobook_core::source::SourceKind::Audiobookshelf
        );
        assert!(saved.label().contains("(Audiobookshelf)"));

        // Browse: the library's books, then the book's page.
        let c = app.connected.as_mut().unwrap();
        let lib = c.libraries.ready().unwrap()[0].clone();
        c.open = Some(browse::LibraryView::new(lib, c.source.clone()));
        frames_until(&mut app, &ctx, |a| {
            a.connected
                .as_ref()
                .unwrap()
                .open
                .as_ref()
                .unwrap()
                .items()
                .len()
                == 1
        });
        let c = app.connected.as_mut().unwrap();
        let view = c.open.as_mut().unwrap();
        let summary = view.items()[0].clone();
        view.open_item(&ctx, summary);
        frames_until(&mut app, &ctx, |a| {
            let view = a.connected.as_ref().unwrap().open.as_ref().unwrap();
            view.item().unwrap().detail.ready().is_some()
        });
        frame(&mut app, &ctx, 360.0);
        let detail = {
            let view = app.connected.as_ref().unwrap().open.as_ref().unwrap();
            view.item().unwrap().detail.ready().unwrap().clone()
        };

        // Read: downloaded to the cache and opened at the server's chapter (spine 1).
        app.browse_action(BrowseAction::Read(Box::new(detail.clone())), &ctx);
        frames_until(&mut app, &ctx, |a| {
            matches!(a.viewer, Some(Viewer::Epub(_)))
        });
        ebook.assert();
        let Some(Viewer::Epub(v)) = &app.viewer else {
            unreachable!()
        };
        assert_eq!(v.position.spine, 1);
        let path = v.path.clone();
        assert!(path.starts_with(cache.path()));
        let link = app
            .services
            .recents
            .get(&path)
            .unwrap()
            .remote
            .clone()
            .unwrap();
        assert_eq!(link.item_id, "li_1");
        // Moving in the book queues progress for the server.
        app.moved(
            &path,
            Position::Text(echobook_core::locator::TextLocator::new(0, 0)),
            &ctx,
        );
        let queued = app.services.progress.get(&saved.store_key, "li_1").unwrap();
        assert_eq!(queued.ebook_location.as_deref(), Some("epubcfi(/6/2!/4)"));
        app.viewer = None;

        // Listen: a play session, the track downloaded, then played from the server's place.
        app.browse_action(BrowseAction::Listen(Box::new(detail)), &ctx);
        frames_until(&mut app, &ctx, |a| {
            matches!(a.viewer, Some(Viewer::Audio)) && a.remote.is_some()
        });
        assert_eq!(app.audio.as_ref().unwrap().book.chapters[0].title, "Only");
        assert_eq!(app.audio.as_ref().unwrap().position().ms, 500);
        // The streamed track decodes (on its own thread) and plays on from there.
        {
            let mut e = app.audio.as_ref().unwrap().player.engine();
            e.play();
            let mut buf = vec![0.0; 800];
            let end = Instant::now() + Duration::from_secs(10);
            while e.position_ms() < 700 {
                assert!(Instant::now() < end, "the streamed track never played");
                e.render(&mut buf);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(e.status().error.is_none());
        }
        frame(&mut app, &ctx, 1024.0);
        app.end_remote();
        for _ in 0..200 {
            if close.matched() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        close.assert();

        // The queued progress goes out once the server is known to be compatible.
        app.last_flush = None;
        frames_until(&mut app, &ctx, |a| {
            a.flushing.is_none() && a.services.progress.is_empty()
        });
        patch.assert();
    }

    /// Add a server, sign in with a two-factor code, see the libraries, open the devices page
    /// and sign out, all through the screens against a mock server.
    #[test]
    fn sign_in_flow_through_the_screens() {
        use serde_json::json;
        let mut server = mockito::Server::new();
        let j = |v: serde_json::Value| v.to_string();
        server
            .mock("GET", "/api/v1/meta")
            .with_body(j(json!({"version": "1.0.0", "api": {"min": 1, "max": 1},
                "min_client": {"web": "0.1.0", "desktop": "0.1.0", "mobile": "0.1.0"}})))
            .create();
        server
            .mock("GET", "/api/v1/setup")
            .with_body(j(json!({"needs_setup": false})))
            .create();
        server
            .mock("POST", "/api/v1/auth/login")
            .with_body(j(json!({"mfa_required": true, "mfa_token": "t"})))
            .create();
        server
            .mock("POST", "/api/v1/auth/login/mfa")
            .with_body(j(
                json!({"access_token": "a", "refresh_token": "r", "expires_in": 900}),
            ))
            .create();
        server
            .mock("GET", "/api/v1/me")
            .with_body(j(json!({"id": "u1", "username": "ann", "email": null,
                "display_name": "Ann", "is_admin": false, "is_active": true,
                "mfa_enabled": true, "created_at": "2027-01-01T00:00:00Z"})))
            .create();
        server
            .mock("GET", "/api/v1/repos")
            .with_body(j(json!([{"id": "r1", "name": "Fiction", "slug": "fiction",
                "description": "", "owner_user_id": "u1", "owner_org_id": null,
                "location_id": "l1", "path": "p", "path_template": "t", "dlna_enabled": false,
                "dlna_active": false, "my_permission": "manage",
                "created_at": "2027-01-01T00:00:00Z"}])))
            .create();
        server
            .mock("GET", "/api/v1/me/sessions")
            .with_body(j(json!([{"id": "s1", "device_name": "Test",
                "last_refreshed_at": "2027-01-01T00:00:00Z",
                "expires_at": "2027-02-01T00:00:00Z"}])))
            .create();
        let logout = server
            .mock("POST", "/api/v1/auth/logout")
            .with_status(204)
            .expect(1)
            .create();

        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut app = EchoBookUi::new(
            Platform::Desktop,
            Entitlements::free(),
            None,
            Services::in_memory(echobook_core::meta::Platform::Desktop),
        );
        frame(&mut app, &ctx, 1024.0);
        let Some(Flow::Server(form)) = &mut app.flow else {
            panic!("expected the add-server screen")
        };
        form.url = server.url();
        form.submit_now = true;
        frames_until(&mut app, &ctx, |a| {
            matches!(a.flow, Some(Flow::Credentials(_)))
        });

        let Some(Flow::Credentials(form)) = &mut app.flow else {
            unreachable!()
        };
        form.username = "ann".into();
        form.set_password("pw");
        form.submit_now = true;
        frames_until(&mut app, &ctx, |a| {
            matches!(a.flow, Some(Flow::SecondFactor(_)))
        });

        let Some(Flow::SecondFactor(form)) = &mut app.flow else {
            unreachable!()
        };
        form.code = "123456".into();
        form.submit_now = true;
        frames_until(&mut app, &ctx, |a| {
            a.connected
                .as_ref()
                .is_some_and(|c| c.libraries.ready().is_some() && c.account.ready().is_some())
        });
        let c = app.connected.as_ref().unwrap();
        assert_eq!(c.libraries.ready().unwrap()[0].name, "Fiction");
        assert_eq!(app.services.accounts.active().unwrap().display_name, "Ann");

        // Settings and the devices page draw at both sizes.
        app.section = Section::Settings;
        frame(&mut app, &ctx, 360.0);
        app.settings_page = SettingsPage::Sessions;
        app.connected.as_mut().unwrap().load_sessions(&ctx);
        frames_until(&mut app, &ctx, |a| {
            a.connected
                .as_ref()
                .is_some_and(|c| c.sessions.ready().is_some())
        });
        frame(&mut app, &ctx, 360.0);

        app.sign_out(&ctx);
        assert!(app.connected.is_none());
        assert!(app.services.accounts.list().is_empty());
        frames_until(&mut app, &ctx, |a| a.signing_out.is_none());
        logout.assert();
        assert!(matches!(app.flow, Some(Flow::Server(_))));
    }

    /// Render a few frames of every section at phone and desktop widths without a window,
    /// so layout code runs in CI.
    #[test]
    fn every_section_renders_at_both_sizes() {
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut app = EchoBookUi::new(
            Platform::Desktop,
            Entitlements::free(),
            None,
            Services::in_memory(echobook_core::meta::Platform::Desktop),
        );
        for width in [360.0, 1024.0] {
            for section in Section::ALL {
                app.section = section;
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 720.0),
                    )),
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| app.show(ui));
                // No renderer here to upload textures to.
                output.textures_delta.clear();
            }
        }
    }

    fn key(ctx: &egui::Context, app: &mut EchoBookUi, key: egui::Key) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 720.0),
            )),
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.show(ui));
        output.textures_delta.clear();
    }

    /// Open an EPUB and a comic from disk, move through them with the keyboard, close them, and
    /// find the positions remembered in the recent items.
    #[test]
    fn local_books_open_and_remember_their_place() {
        let dir = tempfile::tempdir().unwrap();
        let epub = dir.path().join("book.epub");
        let cbz = dir.path().join("comic.cbz");
        std::fs::write(&epub, crate::fixtures::epub3()).unwrap();
        std::fs::write(&cbz, crate::fixtures::cbz()).unwrap();

        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut app = EchoBookUi::new(
            Platform::Desktop,
            Entitlements::free(),
            None,
            Services::in_memory(echobook_core::meta::Platform::Desktop),
        );
        app.open_files(vec![epub.clone()]);
        assert!(
            matches!(app.viewer, Some(Viewer::Epub(_))),
            "{:?}",
            app.notice
        );
        for width in [360.0, 1024.0] {
            frame(&mut app, &ctx, width);
        }
        key(&ctx, &mut app, egui::Key::ArrowRight);
        frame(&mut app, &ctx, 1024.0);
        let Some(Viewer::Epub(v)) = &app.viewer else {
            unreachable!()
        };
        assert_eq!(v.position.spine, 1);
        // The contents page and font size controls draw.
        key(&ctx, &mut app, egui::Key::T);
        frame(&mut app, &ctx, 360.0);
        key(&ctx, &mut app, egui::Key::Escape);
        key(&ctx, &mut app, egui::Key::Escape);
        assert!(app.viewer.is_none());
        let item = app.services.recents.get(&epub).unwrap();
        assert_eq!(item.title, "The Test Book");
        assert_eq!(item.author.as_deref(), Some("Ann Author"));
        assert!(matches!(item.position, Some(Position::Text(l)) if l.spine == 1));

        app.prefs.comic_spread = true;
        app.open_files(vec![cbz.clone()]);
        assert!(
            matches!(app.viewer, Some(Viewer::Comic(_))),
            "{:?}",
            app.notice
        );
        frame(&mut app, &ctx, 1024.0);
        // Right to left: ← goes forward, from the cover to pages 2–3.
        key(&ctx, &mut app, egui::Key::ArrowLeft);
        frame(&mut app, &ctx, 360.0);
        key(&ctx, &mut app, egui::Key::Escape);
        let item = app.services.recents.get(&cbz).unwrap();
        assert_eq!(item.title, "Tiny");
        assert_eq!(item.position, Some(Position::Page { page: 1 }));
        assert!(app.services.recents.prefs().comic_spread);

        // Reopening starts where the reader left off.
        app.open_files(vec![epub.clone()]);
        let Some(Viewer::Epub(v)) = &app.viewer else {
            unreachable!()
        };
        assert_eq!(v.position.spine, 1);

        // PDFs say they aren't supported yet rather than failing oddly.
        app.viewer = None;
        app.open_files(vec![dir.path().join("x.pdf")]);
        assert!(app.notice.as_deref().unwrap().contains("PDF"));
        app.section = Section::Continue;
        frame(&mut app, &ctx, 360.0);
    }

    /// A mono 16-bit WAV of a quiet tone.
    /// The screens stay clear of the system bars the platform reports.
    #[test]
    fn screens_stay_inside_the_safe_area() {
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut app = EchoBookUi::new(
            Platform::Mobile,
            Entitlements::free(),
            None,
            Services::in_memory(echobook_core::meta::Platform::Mobile),
        );
        let insets = egui::epaint::MarginF32 {
            left: 10.0,
            top: 30.0,
            right: 20.0,
            bottom: 48.0,
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 800.0));
        let safe = egui::Rect::from_min_max(
            egui::pos2(insets.left, insets.top),
            egui::pos2(screen.max.x - insets.right, screen.max.y - insets.bottom),
        );
        for section in Section::ALL {
            app.section = section;
            let mut used = egui::Rect::NOTHING;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    safe_area_insets: Some(egui::SafeAreaInsets(insets)),
                    ..Default::default()
                },
                |ui| {
                    used = in_safe_area(ui, |ui| {
                        app.show_inner(ui);
                        ui.min_rect()
                    });
                },
            );
            out.textures_delta.clear();
            assert!(
                safe.expand(0.5).contains_rect(used),
                "{section:?}: drew over {used:?}, outside {safe:?}"
            );
            assert!(used.min.y >= insets.top, "{section:?}");
        }
    }

    /// On a phone the whole nav item is the touch target: a tap on the label, beside the
    /// small icon pill, still switches section.
    #[test]
    fn a_tap_anywhere_on_a_nav_item_switches() {
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut app = EchoBookUi::new(
            Platform::Mobile,
            Entitlements::free(),
            None,
            Services::in_memory(echobook_core::meta::Platform::Mobile),
        );
        let (w, h) = (360.0, 720.0);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
        // Settings is the last of four columns; tap its label row, well right of the pill.
        let at = egui::pos2(w * 7.0 / 8.0 + 36.0, h - 14.0);
        let mut run = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.show(ui));
            out.textures_delta.clear();
        };
        run(vec![]);
        run(vec![egui::Event::PointerMoved(at)]);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        run(vec![button(true)]);
        run(vec![button(false)]);
        assert_eq!(app.section, Section::Settings);
    }

    /// Tapping the server address field keeps the keyboard up: the field keeps focus (and so
    /// asks for the keyboard) every frame, also once the keyboard's inset shrinks the screen.
    #[test]
    fn the_server_address_field_keeps_the_keyboard_up() {
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        ctx.enable_accesskit();
        let mut app = EchoBookUi::new(
            Platform::Mobile,
            Entitlements::free(),
            None,
            Services::in_memory(echobook_core::meta::Platform::Mobile),
        );
        app.flow = Some(Flow::add_server(true));
        let (w, h) = (360.0, 1000.0);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
        let mut log = Vec::new();
        let mut run = |events: Vec<egui::Event>, keyboard: f32| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                safe_area_insets: Some(egui::SafeAreaInsets(egui::epaint::MarginF32 {
                    top: 24.0,
                    bottom: 48f32.max(keyboard),
                    ..Default::default()
                })),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.show(ui));
            out.textures_delta.clear();
            log.push(out.platform_output.ime.is_some());
            out.platform_output.accesskit_update
        };
        run(vec![], 0.0);
        run(vec![], 0.0);
        let tree = run(vec![], 0.0).expect("accesskit");
        let field = tree
            .nodes
            .iter()
            .find(|(_, n)| {
                n.role() == egui::accesskit::Role::TextInput
                    && n.placeholder() == Some("https://books.example.com")
            })
            .map(|(_, n)| n.bounds().expect("bounds"))
            .expect("the server address field");
        let at = egui::pos2(field.x0 as f32 + 40.0, field.y0 as f32 + 8.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        run(vec![egui::Event::PointerMoved(at)], 0.0);
        run(vec![button(true)], 0.0);
        run(vec![button(false), egui::Event::PointerGone], 0.0);
        // The keyboard slides up over a few frames.
        for keyboard in [0.0, 100.0, 200.0, 300.0, 300.0, 300.0, 300.0] {
            run(vec![], keyboard);
        }
        let after_tap = &log[5..];
        assert!(
            after_tap.iter().all(|&up| up),
            "keyboard per frame: {log:?}"
        );
    }

    /// The Android Back button closes the contents panel, then the book, then goes back to the
    /// first section, and only then says there's nothing left (the app goes to the background).
    #[test]
    fn back_button_walks_back_to_the_top() {
        let dir = tempfile::tempdir().unwrap();
        let epub = dir.path().join("book.epub");
        std::fs::write(&epub, crate::fixtures::epub3()).unwrap();
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut app = EchoBookUi::new(
            Platform::Mobile,
            Entitlements::free(),
            None,
            Services::in_memory(echobook_core::meta::Platform::Mobile),
        );
        app.open_files(vec![epub.clone()]);
        frame(&mut app, &ctx, 360.0);
        key(&ctx, &mut app, egui::Key::ArrowRight);
        key(&ctx, &mut app, egui::Key::T);
        frame(&mut app, &ctx, 360.0);

        assert!(app.back(), "closes the contents");
        assert!(matches!(app.viewer, Some(Viewer::Epub(_))));
        assert!(app.back(), "closes the book");
        assert!(app.viewer.is_none());
        assert_eq!(app.section, Section::Continue);
        let item = app.services.recents.get(&epub).unwrap();
        assert!(matches!(item.position, Some(Position::Text(l)) if l.spine == 1));

        app.flow = Some(Flow::add_server(true));
        assert!(app.back(), "cancels adding a server");
        assert!(app.flow.is_none());

        app.section = Section::Settings;
        app.settings_page = SettingsPage::Sessions;
        assert!(app.back());
        assert_eq!(app.settings_page, SettingsPage::Main);
        assert!(app.back());
        assert_eq!(app.section, Section::Library);
        assert!(!app.back(), "the top screen: leave the app");
    }

    /// A background picker (Android's) runs off the UI thread; the files open when it returns.
    #[test]
    fn a_background_picker_opens_what_it_returns() {
        let dir = tempfile::tempdir().unwrap();
        let cbz = dir.path().join("comic.cbz");
        std::fs::write(&cbz, crate::fixtures::cbz()).unwrap();
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut services = Services::in_memory(echobook_core::meta::Platform::Mobile);
        let picked = cbz.clone();
        let ui_thread = std::thread::current().id();
        services.pick_files = Some(FilePicker::Background(std::sync::Arc::new(move || {
            assert_ne!(
                std::thread::current().id(),
                ui_thread,
                "not on the UI thread"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
            vec![picked.clone()]
        })));
        let mut app = EchoBookUi::new(Platform::Mobile, Entitlements::free(), None, services);
        app.section = Section::Continue;
        frame(&mut app, &ctx, 360.0);
        app.start_pick(&ctx);
        frame(&mut app, &ctx, 360.0);
        assert!(app.picking.is_some(), "the picker is open");
        frames_until(&mut app, &ctx, |a| {
            matches!(a.viewer, Some(Viewer::Comic(_)))
        });
        assert!(app.picking.is_none());
    }

    fn wav(path: &std::path::Path, secs: u32) {
        let rate = 8_000u32;
        let n = rate * secs;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + n * 2).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&[1, 0, 1, 0]); // PCM, mono
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * 2).to_le_bytes());
        b.extend_from_slice(&[2, 0, 16, 0]); // block align, bits
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(n * 2).to_le_bytes());
        b.extend(std::iter::repeat_n([0u8, 1u8], n as usize).flatten());
        std::fs::write(path, b).unwrap();
    }

    /// Open a two-file audiobook without a sound card, drive it with the keyboard, close it, and
    /// reopen it where it stopped.
    #[test]
    fn audiobooks_play_and_remember_their_place() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("01 One.wav");
        let b = dir.path().join("02 Two.wav");
        wav(&a, 40);
        wav(&b, 40);
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut services = Services::in_memory(echobook_core::meta::Platform::Desktop);
        services.audio_output = std::sync::Arc::new(|| {
            Ok(Box::new(echobook_player::NullOutput {
                rate: 8_000,
                channels: 1,
            }))
        });
        let mut app = EchoBookUi::new(Platform::Desktop, Entitlements::free(), None, services);
        app.open_files(vec![a.clone(), b.clone()]);
        assert!(
            matches!(app.viewer, Some(Viewer::Audio)),
            "{:?}",
            app.notice
        );
        frame(&mut app, &ctx, 360.0);
        frame(&mut app, &ctx, 1024.0);
        key(&ctx, &mut app, egui::Key::Space);
        assert_eq!(
            app.audio.as_ref().unwrap().status().state,
            echobook_player::State::Playing
        );
        key(&ctx, &mut app, egui::Key::Space);
        key(&ctx, &mut app, egui::Key::ArrowRight);
        key(&ctx, &mut app, egui::Key::ArrowRight);
        assert_eq!(app.audio.as_ref().unwrap().status().position_ms, 60_000);
        key(&ctx, &mut app, egui::Key::Escape);
        assert!(app.audio.is_none());
        let item = app.services.recents.get(&a).unwrap();
        assert_eq!(item.audio.len(), 2);
        assert_eq!(
            item.position,
            Some(Position::Audio(echobook_core::locator::AudioPosition {
                track: 1,
                ms: 20_000
            }))
        );
        // Reopening from the recent list brings back both files and the place.
        app.open_files(vec![a.clone()]);
        let s = app.audio.as_ref().unwrap().status();
        assert_eq!((s.track, s.position_ms), (1, 60_000));
    }

    fn wav_bytes(secs: u32) -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.wav");
        wav(&p, secs);
        std::fs::read(p).unwrap()
    }

    fn quiet_app() -> EchoBookUi {
        let mut services = Services::in_memory(echobook_core::meta::Platform::Desktop);
        services.audio_output = std::sync::Arc::new(|| {
            Ok(Box::new(echobook_player::NullOutput {
                rate: 8_000,
                channels: 1,
            }))
        });
        EchoBookUi::new(Platform::Desktop, Entitlements::free(), None, services)
    }

    /// Play `ms` of audio through the silent output.
    fn play_for(app: &EchoBookUi, ms: usize) {
        let mut e = app.audio.as_ref().unwrap().player.engine();
        e.play();
        let mut buf = vec![0.0; 80];
        for _ in 0..ms / 10 {
            e.render(&mut buf);
        }
    }

    fn epub_view(app: &EchoBookUi) -> &reader::EpubView {
        match &app.viewer {
            Some(Viewer::Epub(v)) => v,
            _ => panic!("no EPUB open: {:?}", app.notice),
        }
    }

    /// EPUB + two chapter MP3s (WAV here) + alignment.json picked together: the sentence being
    /// read is highlighted, the reader turns to chapter 2 when the narration gets there, and
    /// tapping text seeks the audio.
    #[test]
    fn read_along_from_a_generated_alignment() {
        let dir = tempfile::tempdir().unwrap();
        let epub = dir.path().join("book.epub");
        std::fs::write(&epub, crate::fixtures::epub3()).unwrap();
        let mut book = echobook_reader::Epub::open(&epub).unwrap();
        let (ch1, ch2) = (book.chapter(0).unwrap(), book.chapter(1).unwrap());
        let span = |c: &echobook_reader::Chapter, t: &str| {
            let s = c.text[..c.text.find(t).unwrap()].chars().count();
            (s, s + t.chars().count())
        };
        let (a1, a2, a3) = (
            span(&ch1, "First sentence."),
            span(&ch1, "Second sentence."),
            span(&ch2, "The end."),
        );
        let seg = |(s, e): (usize, usize), start: u64, end: u64| {
            serde_json::json!({"kind": "text", "char_start": s, "char_end": e,
                "start_ms": start, "end_ms": end})
        };
        let alignment = serde_json::json!({"version": 1, "chapters": [
            {"index": 0, "href": "text/ch1.xhtml", "text_length": ch1.chars,
             "mp3": "chapter-001.wav", "segments": [seg(a1, 0, 1000), seg(a2, 1000, 2000)]},
            {"index": 1, "href": "text/ch2.xhtml", "text_length": ch2.chars,
             "mp3": "chapter-002.wav", "segments": [seg(a3, 0, 1000)]}]});
        let json = dir.path().join("alignment.json");
        std::fs::write(&json, alignment.to_string()).unwrap();
        let (m1, m2) = (
            dir.path().join("chapter-001.wav"),
            dir.path().join("chapter-002.wav"),
        );
        wav(&m1, 2);
        wav(&m2, 2);

        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut app = quiet_app();
        app.open_files(vec![m2.clone(), epub.clone(), json.clone(), m1.clone()]);
        assert!(app.read_along.is_some(), "{:?}", app.notice);
        frame(&mut app, &ctx, 1024.0);
        assert_eq!(epub_view(&app).highlight, Some(a1));

        play_for(&app, 1_200);
        frame(&mut app, &ctx, 360.0);
        assert_eq!(epub_view(&app).highlight, Some(a2));

        play_for(&app, 1_300);
        frame(&mut app, &ctx, 1024.0);
        let v = epub_view(&app);
        assert_eq!(v.position.spine, 1, "the reader turned to chapter 2");
        assert_eq!(v.highlight, Some(a3));

        // Tap "Second sentence." in chapter 1: the audio goes back there.
        let loc = echobook_core::locator::TextLocator::new(0, a2.0 + 2);
        let audio = app.audio.as_ref().unwrap();
        assert!(app.read_along.as_mut().unwrap().seek_to_text(loc, audio));
        let s = app.audio.as_ref().unwrap().status();
        assert_eq!((s.track, s.position_ms), (0, 1_000));

        // Closing keeps both places; reopening the EPUB alone brings the narration back.
        key(&ctx, &mut app, egui::Key::Escape);
        let item = app.services.recents.get(&epub).unwrap().clone();
        assert_eq!(item.audio.len(), 2);
        assert_eq!(item.alignment.as_deref(), Some(json.as_path()));
        assert!(item.audio_position.is_some());
        assert!(matches!(item.position, Some(Position::Text(_))));
        app.open_files(vec![epub.clone()]);
        assert!(app.read_along.is_some() && app.audio.is_some());
    }

    /// An EPUB 3 with its own narration: the listen button extracts the audio and syncs by the
    /// Media Overlay.
    #[test]
    fn read_along_from_media_overlays() {
        let dir = tempfile::tempdir().unwrap();
        let epub = dir.path().join("overlay.epub");
        let audio = wav_bytes(12);
        std::fs::write(
            &epub,
            crate::fixtures::epub3_with(&[("OEBPS/audio/ch1.mp3", &audio)]),
        )
        .unwrap();
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut app = quiet_app();
        app.open_files(vec![epub.clone()]);
        assert!(epub_view(&app).has_overlays);
        frame(&mut app, &ctx, 1024.0);
        app.listen_along();
        assert!(app.read_along.is_some(), "{:?}", app.notice);
        assert!(epub_view(&app).listening);
        play_for(&app, 5_000);
        frame(&mut app, &ctx, 1024.0);
        let v = epub_view(&app);
        let (s, e) = v.highlight.unwrap();
        assert_eq!(v.chapter().slice(s, e), "Second sentence.");
    }

    /// A mock EchoBook server with a library of `n` books (one with a very long title), a
    /// continue shelf, covers, and one book's files.
    fn echobook_server(n: usize) -> (mockito::ServerGuard, String) {
        use serde_json::json;
        let mut server = mockito::Server::new();
        let repo = "5b0c3c38-0000-4000-8000-0000000000a1";
        let author = "5b0c3c38-0000-4000-8000-0000000000c1";
        let book = |i: usize| {
            let title = if i == 0 {
                "The Extraordinarily Long and Winding Chronicle of Supercalifragilistic_unbroken_words_in_a_title_that_never_ends".to_string()
            } else {
                format!("Book {i}")
            };
            json!({"id": format!("5b0c3c38-0000-4000-8000-{i:012}"), "repo_id": repo,
                "title": title, "subtitle": null, "sort_title": "x",
                "contributors": [{"id": author, "name": "Ann Leckie", "sort_name": "Leckie, Ann",
                                  "role": "author"}],
                "series": if i.is_multiple_of(2) { json!({"id": "5b0c3c38-0000-4000-8000-0000000000d1",
                    "name": "Radch", "index": i}) } else { json!(null) },
                "language": "en", "published": "2013", "formats": ["epub", "mp3"],
                "duration_ms": 2000, "has_cover": true,
                "created_at": "2027-01-01T00:00:00Z", "updated_at": "2027-01-01T00:00:00Z"})
        };
        let books: Vec<_> = (0..n).map(book).collect();
        let json_mock = |server: &mut mockito::ServerGuard,
                         method: &str,
                         path: &str,
                         body: serde_json::Value| {
            server
                .mock(method, path)
                .match_query(mockito::Matcher::Any)
                .with_header("content-type", "application/json")
                .with_body(body.to_string())
                .create();
        };
        json_mock(
            &mut server,
            "GET",
            "/api/v1/meta",
            json!({"version": "0.4.0",
            "api": {"min": 1, "max": 1},
            "min_client": {"web": "0.0.0", "desktop": "0.0.0", "mobile": "0.0.0"}}),
        );
        json_mock(
            &mut server,
            "GET",
            "/api/v1/setup",
            json!({"needs_setup": false}),
        );
        json_mock(
            &mut server,
            "POST",
            "/api/v1/auth/refresh",
            json!({"access_token": "a1",
            "refresh_token": "r2", "expires_in": 900, "token_type": "bearer"}),
        );
        json_mock(
            &mut server,
            "GET",
            "/api/v1/me",
            json!({"id": "u", "username": "ann",
            "email": null, "display_name": "Ann", "is_admin": false, "is_active": true,
            "mfa_enabled": false, "created_at": "2027-01-01T00:00:00Z"}),
        );
        json_mock(
            &mut server,
            "GET",
            "/api/v1/repos",
            json!([{"id": repo, "name": "Books",
            "slug": "books", "description": "", "owner_user_id": null, "owner_org_id": null,
            "my_permission": "read", "created_at": "2027-01-01T00:00:00Z"}]),
        );
        json_mock(
            &mut server,
            "GET",
            &format!("/api/v1/repos/{repo}/books"),
            json!({"items": books, "total": n}),
        );
        json_mock(
            &mut server,
            "GET",
            &format!("/api/v1/repos/{repo}/authors"),
            json!({"items": [{"id": author, "name": "Ann Leckie", "sort_name": "Leckie, Ann",
                              "books": n}], "total": 1}),
        );
        json_mock(
            &mut server,
            "GET",
            &format!("/api/v1/repos/{repo}/series"),
            json!({"items": [{"id": "5b0c3c38-0000-4000-8000-0000000000d1", "name": "Radch",
                              "books": n / 2}], "total": 1}),
        );
        let progress = json!({"book_id": books[1]["id"], "file_id": null,
            "locator": {"type": "epub", "spine": 1, "total_progression": 0.5}, "percent": 0.5,
            "finished": false, "audio_file_id": null, "audio_seconds": null,
            "audio_total_seconds": null, "device_name": "Phone",
            "updated_at": "2027-01-01T10:00:00Z"});
        json_mock(
            &mut server,
            "GET",
            "/api/v1/me/continue",
            json!([{"book": {
            "id": books[1]["id"], "repo_id": repo, "title": "Book 1", "subtitle": null,
            "contributors": [], "formats": ["epub"], "duration_ms": null, "has_cover": true},
            "progress": progress}]),
        );
        server
            .mock(
                "GET",
                mockito::Matcher::Regex(r"^/api/v1/books/[^/]+/cover$".into()),
            )
            .with_header("content-type", "image/png")
            .with_body(crate::fixtures::png_1x1())
            .create();
        let first = books[1]["id"].as_str().unwrap().to_string();
        let mut detail = books[1].clone();
        let extra = json!({"status": "ready", "description": "<p>A test.</p>",
            "publisher": "Orbit", "identifiers": {}, "subjects": [], "folder": "x",
            "covers": [],
            "files": [
                {"id": "5b0c3c38-0000-4000-8000-0000000000f1", "name": "a.wav", "position": 1,
                 "format": "wav", "media_type": "audio/wav", "size": null, "sha256": "x",
                 "duration_ms": 2000, "page_count": null, "chapters": [], "toc": [],
                 "media_overlays": false},
                {"id": "5b0c3c38-0000-4000-8000-0000000000f2", "name": "b.epub", "position": 0,
                 "format": "epub", "media_type": "application/epub+zip", "size": null,
                 "sha256": "x", "duration_ms": null, "page_count": null, "chapters": [],
                 "toc": [], "media_overlays": false}]});
        for (k, v) in extra.as_object().unwrap() {
            detail[k] = v.clone();
        }
        json_mock(
            &mut server,
            "GET",
            &format!("/api/v1/books/{first}"),
            detail,
        );
        json_mock(
            &mut server,
            "GET",
            &format!("/api/v1/books/{first}/progress"),
            progress.clone(),
        );
        server
            .mock(
                "GET",
                format!("/api/v1/books/{first}/files/5b0c3c38-0000-4000-8000-0000000000f1")
                    .as_str(),
            )
            .with_body(wav_bytes(2))
            .create();
        server
            .mock(
                "GET",
                format!("/api/v1/books/{first}/files/5b0c3c38-0000-4000-8000-0000000000f2")
                    .as_str(),
            )
            .with_body(crate::fixtures::epub3())
            .create();
        let highlight = json!({"id": "5b0c3c38-0000-4000-8000-0000000000e1", "book_id": first,
            "kind": "highlight", "file_id": null,
            "locator": {"type": "epub", "href": "text/ch2.xhtml", "progression": 0.0},
            "end_locator": null, "text": "words from the web", "note": null, "color": "yellow",
            "created_at": "2027-01-01T10:00:00Z", "updated_at": "2027-01-01T10:00:00Z",
            "deleted": false, "deleted_at": null});
        json_mock(
            &mut server,
            "GET",
            &format!("/api/v1/books/{first}/bookmarks"),
            json!([highlight]),
        );
        server
            .mock("GET", "/api/v1/me/progress")
            .match_query(mockito::Matcher::Any)
            .with_header("content-type", "application/json")
            .with_header("EchoBook-Cursor", "p1")
            .with_body(json!([progress]).to_string())
            .create();
        server
            .mock("GET", "/api/v1/me/bookmarks")
            .match_query(mockito::Matcher::Any)
            .with_header("content-type", "application/json")
            .with_header("EchoBook-Cursor", "b1")
            .with_body(json!([highlight]).to_string())
            .create();
        (server, first)
    }

    /// An app signed in to `server` as a saved EchoBook account.
    fn echobook_app(server: &mockito::ServerGuard) -> EchoBookUi {
        let mut app = quiet_app();
        let base = echobook_core::api::http::normalize_server_url(&server.url()).unwrap();
        let key = echobook_core::echobook::account_key(&base, "ann");
        app.services
            .store
            .set(&key, &echobook_core::Secret::new("r1"))
            .unwrap();
        let i = app
            .services
            .accounts
            .upsert(SavedAccount {
                kind: echobook_core::source::SourceKind::EchoBook,
                server: server.url(),
                username: "ann".into(),
                display_name: String::new(),
                store_key: key,
            })
            .unwrap();
        app.services.accounts.set_active(i).unwrap();
        app
    }

    /// Run one frame at `size` and return every accessible widget's label and bounds.
    fn widgets(
        app: &mut EchoBookUi,
        ctx: &egui::Context,
        size: egui::Vec2,
    ) -> Vec<(String, egui::Rect)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.show(ui));
        out.textures_delta.clear();
        let tree = out.platform_output.accesskit_update.expect("accesskit");
        tree.nodes
            .iter()
            .filter_map(|(_, n)| {
                let b = n.bounds()?;
                let label = n.label().map(str::to_string).unwrap_or_default();
                Some((
                    label,
                    egui::Rect::from_min_max(
                        egui::pos2(b.x0 as f32, b.y0 as f32),
                        egui::pos2(b.x1 as f32, b.y1 as f32),
                    ),
                ))
            })
            .collect()
    }

    /// The EchoBook library on a phone and on a wide window: shelves and grids of same-size
    /// cards that never reach past the right edge; then a book's page, Read, and a download
    /// for offline that shows up in Downloads.
    #[test]
    fn echobook_library_fills_the_width_without_sideways_scrolling() {
        let (server, first) = echobook_server(30);
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        ctx.enable_accesskit();
        let mut app = echobook_app(&server);
        let cache = tempfile::tempdir().unwrap();
        app.services.cache_dir = cache.path().to_path_buf();
        frames_until(&mut app, &ctx, |a| {
            a.connected
                .as_ref()
                .is_some_and(|c| c.recent.ready().is_some() && c.continuing.ready().is_some())
        });

        for width in [360.0, 1280.0] {
            let size = egui::vec2(width, 800.0);
            // Covers arrive over a few frames.
            for _ in 0..20 {
                widgets(&mut app, &ctx, size);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let all = widgets(&mut app, &ctx, size);
            for (label, rect) in &all {
                assert!(
                    rect.max.x <= width + 0.5,
                    "{width}: {label:?} reaches {rect:?}"
                );
            }
            let cards: Vec<_> = all
                .iter()
                .filter(|(l, _)| l.contains(" by Ann Leckie"))
                .collect();
            assert!(cards.len() >= 2, "{width}: {:?}", all);
            // Every card the same size, the long title included.
            let h = cards[0].1.height();
            assert!(cards.iter().all(|(_, r)| (r.height() - h).abs() < 0.5));
            assert!(
                all.iter()
                    .any(|(l, _)| l.starts_with("Book 1") && l.ends_with("Read 50%")),
                "the continue shelf shows progress: {all:?}"
            );
            assert!(
                all.iter()
                    .any(|(l, _)| l.starts_with("Remove Book 1 from Continue")),
                "the continue card has its remove button"
            );
        }

        // The library: shelves, then every book.
        let c = app.connected.as_mut().unwrap();
        let lib = c.libraries.ready().unwrap()[0].clone();
        c.open = Some(browse::LibraryView::new(lib, c.source.clone()));
        frames_until(&mut app, &ctx, |a| {
            a.connected
                .as_ref()
                .unwrap()
                .open
                .as_ref()
                .unwrap()
                .items()
                .len()
                == 30
        });
        for width in [360.0, 1280.0] {
            let all = widgets(&mut app, &ctx, egui::vec2(width, 800.0));
            assert!(all.iter().all(|(_, r)| r.max.x <= width + 0.5));
            assert!(all.iter().any(|(l, _)| l == "Ann Leckie, 30 books"));
            assert!(all.iter().any(|(l, _)| l == "See all: Recently added"));
        }

        // A book's page: read, and keep it offline.
        let c = app.connected.as_mut().unwrap();
        let view = c.open.as_mut().unwrap();
        let summary = view.items().iter().find(|i| i.id == first).unwrap().clone();
        view.open_item(&ctx, summary);
        // The details, and the highlights and bookmarks, arrive separately.
        frames_until(&mut app, &ctx, |a| {
            let view = a.connected.as_ref().unwrap().open.as_ref().unwrap();
            let item = view.item().unwrap();
            item.detail.ready().is_some() && item.annotations_loaded()
        });
        let all = widgets(&mut app, &ctx, egui::vec2(360.0, 800.0));
        assert!(all.iter().all(|(_, r)| r.max.x <= 360.5));
        let labels: Vec<_> = all.iter().map(|(l, _)| l.as_str()).collect();
        assert!(labels.contains(&"▶ Listen"), "{labels:?}");
        assert!(labels.contains(&"📖 Read"));
        assert!(labels.contains(&"⬇ Download"));
        assert!(labels.iter().any(|l| l.starts_with("50% read")));
        assert!(
            labels
                .iter()
                .any(|l| l.starts_with("Highlights and bookmarks (1)")),
            "{labels:?}"
        );

        // The server's change feed was read, and the cursor kept for next time.
        frames_until(&mut app, &ctx, |a| {
            let key = &a.connected.as_ref().unwrap().saved.store_key;
            a.services.sync.cursor(key).is_some()
        });

        let detail = {
            let view = app.connected.as_ref().unwrap().open.as_ref().unwrap();
            view.item().unwrap().detail.ready().unwrap().clone()
        };
        app.browse_action(BrowseAction::Download(Box::new(detail.clone())), &ctx);
        frames_until(&mut app, &ctx, |a| a.offline_jobs.is_empty());
        let offline = app.offline_state();
        assert!(offline.saved.contains(&first), "{:?}", app.notice);
        app.section = Section::Downloads;
        let labels: Vec<_> = widgets(&mut app, &ctx, egui::vec2(360.0, 800.0))
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert!(
            labels.iter().any(|l| l.contains("Remove the download")),
            "{labels:?}"
        );

        // Read opens the downloaded copy without fetching it again.
        app.section = Section::Library;
        app.browse_action(BrowseAction::Read(Box::new(detail)), &ctx);
        frames_until(&mut app, &ctx, |a| {
            matches!(a.viewer, Some(Viewer::Epub(_)))
        });

        // A highlight made on the web opens the reader at its chapter (the second).
        app.viewer = None;
        let annotation = echobook_core::source::Place::Epub {
            spine: None,
            href: Some("text/ch2.xhtml".into()),
            offset: None,
            progression: Some(0.0),
        };
        let detail = {
            let view = app.connected.as_ref().unwrap().open.as_ref().unwrap();
            view.item().unwrap().detail.ready().unwrap().clone()
        };
        app.browse_action(BrowseAction::ReadAt(Box::new(detail), annotation), &ctx);
        let Some(Viewer::Epub(v)) = &app.viewer else {
            panic!("the reader didn't open")
        };
        assert_eq!(v.position.spine, 1);

        app.browse_action(BrowseAction::RemoveDownload(first.clone()), &ctx);
        assert!(!app.offline_state().saved.contains(&first));
    }

    /// The theme chosen in Settings is saved with the other settings and comes back after a
    /// restart; the first run is dark.
    #[test]
    fn the_chosen_theme_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let app_in = |dir: &std::path::Path| {
            let mut services = Services::in_memory(echobook_core::meta::Platform::Desktop);
            services.recents = echobook_core::recents::Recents::load(dir);
            EchoBookUi::new(Platform::Desktop, Entitlements::free(), None, services)
        };
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        ctx.enable_accesskit();
        let mut app = app_in(dir.path());
        app.section = Section::Settings;
        let size = egui::vec2(1024.0, 900.0);
        widgets(&mut app, &ctx, size);
        assert_eq!(
            ctx.options(|o| o.theme_preference),
            egui::ThemePreference::Dark
        );
        let all = widgets(&mut app, &ctx, size);
        let light = all
            .iter()
            .find(|(l, _)| l == "Light")
            .map(|(_, r)| r.center())
            .expect("the Light choice");
        for events in [
            vec![egui::Event::PointerMoved(light)],
            vec![egui::Event::PointerButton {
                pos: light,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            vec![egui::Event::PointerButton {
                pos: light,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        ] {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    events,
                    ..Default::default()
                },
                |ui| app.show(ui),
            );
            out.textures_delta.clear();
        }
        assert_eq!(
            ctx.options(|o| o.theme_preference),
            egui::ThemePreference::Light
        );

        // A restart: a new context, the same saved settings.
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut app = app_in(dir.path());
        frame(&mut app, &ctx, 800.0);
        assert_eq!(
            ctx.options(|o| o.theme_preference),
            egui::ThemePreference::Light
        );
    }

    /// The ✕ on a Continue card: the book leaves the shelf at once, comes back on undo, and
    /// once the undo time is up its downloaded files are deleted (files elsewhere are not).
    #[test]
    fn removing_a_book_from_continue_clears_its_downloads() {
        let mut app = quiet_app();
        let cache = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        app.services.cache_dir = cache.path().to_path_buf();
        let audio = cache.path().join("a.m4b");
        let ebook = cache.path().join("b.epub");
        let mine = elsewhere.path().join("mine.cbz");
        // A track streamed into the cache but not saved as a recent item yet.
        let streamed =
            echobook_core::download::cache_path(cache.path(), "acc", "li_1", "002", "mp3");
        std::fs::create_dir_all(streamed.parent().unwrap()).unwrap();
        for f in [&audio, &ebook, &mine, &streamed] {
            std::fs::write(f, b"x").unwrap();
        }
        let link = RemoteLink {
            account: "acc".into(),
            item_id: "li_1".into(),
        };
        for (kind, path) in [(ItemKind::Audio, &audio), (ItemKind::Epub, &ebook)] {
            let mut item = RecentItem::new(kind, path.clone(), "Ancillary Justice".into());
            item.remote = Some(link.clone());
            app.services.recents.opened(item).unwrap();
        }
        app.services
            .recents
            .opened(RecentItem::new(
                ItemKind::Comic,
                mine.clone(),
                "Mine".into(),
            ))
            .unwrap();
        let cards = app.continue_cards();
        assert_eq!(
            cards.len(),
            2,
            "one card for the audiobook and ebook of one book"
        );
        let book = cards
            .iter()
            .find(|c| c.summary.title == "Ancillary Justice")
            .unwrap()
            .clone();
        assert_eq!(book.summary.kind, echobook_core::source::ItemKind::Both);

        // Gone at once; back on undo.
        app.hide_from_continue(book.clone());
        assert_eq!(app.continue_cards().len(), 1);
        assert!(app.services.recents.is_hidden("acc", "li_1", 0));
        app.undo_removal();
        assert_eq!(app.continue_cards().len(), 2);
        assert!(!app.services.recents.is_hidden("acc", "li_1", 0));
        assert!(audio.exists());

        // Final once the undo time is up: the downloads go, other files stay.
        app.hide_from_continue(book);
        app.removal.as_mut().unwrap().until = Instant::now();
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        app.section = Section::Continue;
        frame(&mut app, &ctx, 360.0);
        assert!(app.removal.is_none());
        assert!(!audio.exists() && !ebook.exists() && !streamed.exists());
        assert!(mine.exists());
        assert_eq!(app.continue_cards().len(), 1);
    }
}
