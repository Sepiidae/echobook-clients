//! EchoBook's screens, shared by the desktop and mobile apps (egui).
//!
//! The apps are thin shells: they create an [`EchoBookUi`], call [`EchoBookUi::setup`] once with
//! the egui context, and [`EchoBookUi::show`] with the root `Ui` every frame. All behaviour that isn't drawing lives
//! in `echobook-core`.

pub mod account;
pub mod comic;
pub mod library;
pub mod player;
pub mod readalong;
pub mod reader;
pub mod theme;

pub use account::{FilePicker, Services};

use account::{Connected, Flow, FlowEvent};
use std::path::PathBuf;

use echobook_core::accounts::SavedAccount;
use echobook_core::features::{Entitlements, Feature, Locked, SPONSOR_URL};
use echobook_core::locator::Position;
use echobook_core::recents::{ItemKind, ReaderPrefs, RecentItem};
use echobook_core::task::Task;
use egui::{Align, Button, Color32, Layout, RichText, Ui};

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
}

impl EchoBookUi {
    pub fn new(
        platform: Platform,
        entitlements: Entitlements,
        license_problem: Option<String>,
        services: Services,
    ) -> Self {
        let prefs = services.recents.prefs();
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
            signing_out: None,
            started: false,
            viewer: None,
            prefs,
            audio: None,
            read_along: None,
        }
    }

    /// Open local files: an EPUB, a comic, or audio. Problems are shown as a notice.
    pub fn open_files(&mut self, paths: Vec<PathBuf>) {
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
                Some(a) => (a.key.clone(), a.show(ui, &self.entitlements)),
                None => (PathBuf::new(), vec![ViewerEvent::Close]),
            },
        };
        for event in events {
            match event {
                ViewerEvent::Close => {
                    // Save where the narration was, then stop it with the book.
                    if let Some(a) = &self.audio
                        && matches!(self.viewer, Some(Viewer::Epub(_)))
                    {
                        let pos = a.position();
                        let _ = self
                            .services
                            .recents
                            .update(&path, |i| i.audio_position = Some(pos));
                    }
                    self.audio = None;
                    self.read_along = None;
                    self.viewer = None;
                    self.section = Section::Continue;
                }
                // Narration under an EPUB is saved apart from the reading position.
                ViewerEvent::Moved(Position::Audio(a))
                    if matches!(self.viewer, Some(Viewer::Epub(_))) =>
                {
                    let _ = self
                        .services
                        .recents
                        .update(&path, |i| i.audio_position = Some(a));
                }
                ViewerEvent::Moved(position) => {
                    let _ = self
                        .services
                        .recents
                        .update(&path, |i| i.position = Some(position));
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

    /// Open the saved active account, if there is one; otherwise ask for a server.
    fn start(&mut self, ctx: &egui::Context) {
        self.started = true;
        self.connected = None;
        let Some(saved) = self.services.accounts.active().cloned() else {
            self.flow = Some(Flow::add_server(false));
            return;
        };
        match saved.open(self.services.client.clone(), self.services.store.clone()) {
            Ok(source) => {
                let mut c = Connected::new(source, saved, None);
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
                let saved = SavedAccount {
                    kind: source.kind(),
                    server: source.server_url(),
                    username,
                    display_name: String::new(),
                    store_key: source.store_key().unwrap_or_default(),
                };
                if let Err(e) = self.services.accounts.upsert(saved.clone()) {
                    self.notice = Some(format!("Couldn't save the list of accounts: {e}"));
                }
                let mut c = Connected::new(source, saved, status);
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

    /// Draw one frame.
    pub fn show(&mut self, ui: &mut Ui) {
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
                    ui.vertical_centered(|ui| {
                        for section in Section::ALL {
                            self.nav_item(ui, section);
                            ui.add_space(8.0);
                        }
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
                    ui.set_max_width(720.0);
                    match self.section {
                        Section::Library => self.library(ui),
                        Section::Continue => match library::show(ui, &self.services) {
                            Some(library::LibraryAction::Open(paths)) => self.open_files(paths),
                            Some(library::LibraryAction::Remove(path)) => {
                                let _ = self.services.recents.remove(&path);
                            }
                            None => {}
                        },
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
        let response = ui.add(pill).on_hover_text(section.label());
        ui.label(RichText::new(section.label()).size(12.0).strong());
        if response.clicked() {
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
        if let Some(c) = &mut self.connected {
            c.home(ui);
        }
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
                    ui.label(RichText::new(&c.saved.server).weak());
                    if let Some(status) = c.status.ready() {
                        ui.label(
                            RichText::new(format!("EchoBook server {}", status.server_version))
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
                        if ui.button("Signed-in devices").clicked() {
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
                        ui.label(&label);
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
        empty_state(
            ui,
            "⬇",
            "No downloads yet",
            "Download a book to read or listen offline.",
        );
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
            let ctx = ui.ctx().clone();
            let mut pref = ctx.options(|o| o.theme_preference);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut pref, egui::ThemePreference::System, "System");
                ui.selectable_value(&mut pref, egui::ThemePreference::Light, "Light");
                ui.selectable_value(&mut pref, egui::ThemePreference::Dark, "Dark");
            });
            ctx.set_theme(pref);
        });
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
}
