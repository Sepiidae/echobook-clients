//! Servers, sign-in and the account: add a server, sign in (with a two-factor code), the
//! signed-in library list, the devices signed in to the account, and sign-out.
//!
//! Every network call runs on a background thread ([`echobook_core::task`]); this module only
//! draws and reacts to results. The logic (tokens, refresh, storage) is in `echobook-core`.

use std::path::Path;
use std::sync::Arc;

use echobook_core::accounts::{Accounts, SavedAccount};
use echobook_core::echobook::{ClientInfo, default_device_name};
use echobook_core::meta::{Compatibility, Platform as CorePlatform};
use echobook_core::progress::ProgressQueue;
use echobook_core::recents::Recents;
use echobook_core::source::{
    AccountInfo, Challenge, ContinueItem, DeviceSession, ItemSummary, Library, LibrarySource,
    ServerStatus, SignInStep, SourceKind,
};
use echobook_core::store::{MemoryStore, SecretStore, open_secure_store};
use echobook_core::sync::SyncStore;
use echobook_core::task::Task;
use echobook_core::{Error, Result, Secret};
use egui::{Button, Context, Key, Response, RichText, TextEdit, Ui};

use crate::{card, filled_button, theme};

/// Books on the "Continue" shelves.
const CONTINUE_SHELF: usize = 20;
/// Books from each library on the home's "Recently added" shelf.
const RECENT_PER_LIBRARY: usize = 12;

/// The newest books of every library, taking turns so one big library doesn't crowd out the
/// rest. A server that can't list them gives an empty shelf.
fn recent_in(source: &dyn LibrarySource, libraries: &[Library]) -> Result<Vec<ItemSummary>> {
    let mut lists = Vec::new();
    for lib in libraries {
        match source.recent_items(&lib.id, RECENT_PER_LIBRARY) {
            Ok(items) => lists.push(items.into_iter()),
            Err(Error::Unsupported(_)) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        }
    }
    let mut out = Vec::new();
    loop {
        let before = out.len();
        for list in &mut lists {
            out.extend(list.next());
        }
        if out.len() == before || out.len() >= RECENT_PER_LIBRARY * 2 {
            return Ok(out);
        }
    }
}

/// A book on the continue shelf is being listened to when its place is in the audio.
fn is_listening(c: &ContinueItem) -> bool {
    c.item.kind.has_audio() && (c.progress.current_secs > 0.0 || !c.item.kind.has_ebook())
}

fn continue_fraction(c: &ContinueItem) -> f32 {
    let p = &c.progress;
    if is_listening(c) && p.duration_secs > 0.0 {
        (p.current_secs / p.duration_secs) as f32
    } else {
        p.ebook_progress.unwrap_or(p.progress) as f32
    }
}

/// What the screens need from the device: who we are, where sign-ins are kept, and the saved
/// accounts.
/// Asks the user for files to open. Returns nothing if they cancel.
pub type PickFn = Arc<dyn Fn() -> Vec<std::path::PathBuf> + Send + Sync>;

/// How the platform picks local files.
#[derive(Clone)]
pub enum FilePicker {
    /// A dialog that runs on the UI thread and blocks it until it closes (desktop).
    Blocking(PickFn),
    /// A picker that waits on a background thread (Android, where the UI thread has to keep
    /// running while the system picker is open).
    Background(PickFn),
}

/// Opens the sound output for a new player.
pub type OutputFactory =
    Arc<dyn Fn() -> echobook_player::Result<Box<dyn echobook_player::AudioOutput>> + Send + Sync>;

/// The default sound card (cpal).
pub fn default_output() -> echobook_player::Result<Box<dyn echobook_player::AudioOutput>> {
    Ok(Box::new(
        echobook_player::cpal_output::CpalOutput::default_device()?,
    ))
}

pub struct Services {
    pub client: ClientInfo,
    pub store: Arc<dyn SecretStore>,
    pub accounts: Accounts,
    /// Recently opened local files and reader settings.
    pub recents: Recents,
    /// How to pick local files, where the platform has a file dialog.
    pub pick_files: Option<FilePicker>,
    /// Where audiobooks are played.
    pub audio_output: OutputFactory,
    /// Where books downloaded from a server are kept (the offline cache).
    pub cache_dir: std::path::PathBuf,
    /// Cover thumbnails, kept apart from the books so the offline cache's size and eviction
    /// count only books.
    pub covers_dir: std::path::PathBuf,
    /// Progress not yet sent to a server.
    pub progress: ProgressQueue,
    /// How far each account has synced the server's changes.
    pub sync: SyncStore,
    /// Whether the network now is metered (mobile data). The Android app asks the system; the
    /// desktop says no.
    pub metered: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Services {
    /// Saved accounts in `data_dir`, sign-ins in the OS keychain (or an encrypted file there).
    pub fn open(platform: CorePlatform, data_dir: &Path) -> Self {
        Self {
            client: ClientInfo::current(platform),
            store: open_secure_store(data_dir),
            accounts: Accounts::load(data_dir),
            recents: Recents::load(data_dir),
            pick_files: None,
            audio_output: Arc::new(default_output),
            cache_dir: data_dir.join("cache"),
            covers_dir: data_dir.join("covers"),
            progress: ProgressQueue::load(data_dir),
            sync: SyncStore::load(data_dir),
            metered: Arc::new(|| false),
        }
    }

    /// Nothing saved between runs (tests, or a device with no writable folder).
    pub fn in_memory(platform: CorePlatform) -> Self {
        Self {
            client: ClientInfo::current(platform),
            store: Arc::new(MemoryStore::default()),
            accounts: Accounts::in_memory(),
            recents: Recents::in_memory(),
            pick_files: None,
            audio_output: Arc::new(default_output),
            cache_dir: std::env::temp_dir().join(format!("echobook-cache-{}", std::process::id())),
            covers_dir: std::env::temp_dir()
                .join(format!("echobook-covers-{}", std::process::id())),
            progress: ProgressQueue::in_memory(),
            sync: SyncStore::in_memory(),
            metered: Arc::new(|| false),
        }
    }
}

fn spawn<T: Send + 'static>(ctx: &Context, job: impl FnOnce() -> T + Send + 'static) -> Task<T> {
    let ctx = ctx.clone();
    Task::spawn(move || ctx.request_repaint(), job)
}

/// Data fetched in the background.
pub(crate) enum Loadable<T> {
    Idle,
    Loading(Task<Result<T>>),
    Ready(T),
    Failed(Error),
}

impl<T: Send + 'static> Loadable<T> {
    pub fn start(&mut self, ctx: &Context, job: impl FnOnce() -> Result<T> + Send + 'static) {
        *self = Loadable::Loading(spawn(ctx, job));
    }

    /// Pick up a finished job. True if it failed because the session has ended.
    pub fn poll(&mut self) -> bool {
        if let Loadable::Loading(task) = self
            && let Some(result) = task.poll()
        {
            *self = match result {
                Ok(v) => Loadable::Ready(v),
                Err(e) => Loadable::Failed(e),
            };
        }
        matches!(self, Loadable::Failed(Error::SignInRequired))
    }

    pub fn ready(&self) -> Option<&T> {
        match self {
            Loadable::Ready(v) => Some(v),
            _ => None,
        }
    }
}

/// The steps before there is a signed-in account.
pub(crate) enum Flow {
    Server(ServerForm),
    Credentials(CredentialsForm),
    SecondFactor(CodeForm),
}

/// A server that answered, and what it said.
type Checked = (Arc<dyn LibrarySource>, ServerStatus);

/// Which kind of server the user says they're adding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KindChoice {
    /// Ask the server what it is ([`echobook_core::detect::detect`]).
    Auto,
    Fixed(SourceKind),
}

pub(crate) struct ServerForm {
    /// Submit on the next frame, as if the button were pressed (used by tests).
    pub submit_now: bool,
    pub url: String,
    pub kind: KindChoice,
    check: Option<Task<Result<Checked>>>,
    error: Option<String>,
    /// The server has no administrator yet: its address, to open in a browser.
    needs_setup: Option<String>,
    /// There is an account to go back to.
    pub can_cancel: bool,
}

pub(crate) struct CredentialsForm {
    /// Submit on the next frame, as if the button were pressed (used by tests).
    pub submit_now: bool,
    source: Arc<dyn LibrarySource>,
    status: Option<ServerStatus>,
    pub username: String,
    password: String,
    /// Sign in with an API key instead (servers that support it).
    pub use_key: bool,
    api_key: String,
    device_name: String,
    task: Option<Task<Result<Signed>>>,
    error: Option<String>,
    /// Why we're here, when it isn't the user's choice ("your session has ended").
    note: Option<String>,
}

pub(crate) struct CodeForm {
    /// Submit on the next frame, as if the button were pressed (used by tests).
    pub submit_now: bool,
    source: Arc<dyn LibrarySource>,
    status: Option<ServerStatus>,
    challenge: Challenge,
    username: String,
    pub code: String,
    task: Option<Task<Result<()>>>,
    error: Option<String>,
}

/// How a sign-in went.
enum Signed {
    Step(SignInStep),
    /// Signed in with an API key, as this user.
    Key(String),
}

fn credentials(
    source: Arc<dyn LibrarySource>,
    status: Option<ServerStatus>,
    username: &str,
    note: Option<String>,
) -> CredentialsForm {
    CredentialsForm {
        submit_now: false,
        source,
        status,
        username: username.to_string(),
        password: String::new(),
        use_key: false,
        api_key: String::new(),
        device_name: default_device_name(),
        task: None,
        error: None,
        note,
    }
}

/// Open `url` as the chosen kind of server (asking it, for [`KindChoice::Auto`]) and check it.
fn connect(
    url: &str,
    choice: KindChoice,
    client: ClientInfo,
    store: Arc<dyn SecretStore>,
) -> Result<Checked> {
    let kind = match choice {
        KindChoice::Auto => echobook_core::detect::detect(url, &client)?,
        KindChoice::Fixed(k) => k,
    };
    let source = echobook_core::accounts::new_source(kind, url, client, store)?;
    let status = source.check_server()?;
    Ok((source, status))
}

/// What a flow screen asks its owner to do.
pub(crate) enum FlowEvent {
    SignedIn {
        source: Arc<dyn LibrarySource>,
        username: String,
        status: Option<ServerStatus>,
    },
    Cancel,
}

impl Flow {
    /// Adding another server, with an account to go back to: Back (or Cancel) can drop it.
    pub fn can_cancel(&self) -> bool {
        matches!(self, Flow::Server(f) if f.can_cancel)
    }

    pub fn add_server(can_cancel: bool) -> Self {
        Flow::Server(ServerForm {
            submit_now: false,
            url: String::new(),
            kind: KindChoice::Auto,
            check: None,
            error: None,
            needs_setup: None,
            can_cancel,
        })
    }

    /// Sign in again to a known account, whose session has ended.
    pub fn sign_in_again(source: Arc<dyn LibrarySource>, username: &str, note: &str) -> Self {
        let note = (!note.is_empty()).then(|| note.to_string());
        Flow::Credentials(credentials(source, None, username, note))
    }

    pub fn show(&mut self, ui: &mut Ui, services: &Services) -> Option<FlowEvent> {
        let next = match self {
            Flow::Server(form) => form.show(ui, services),
            Flow::Credentials(form) => form.show(ui),
            Flow::SecondFactor(form) => form.show(ui),
        };
        match next {
            Some(Step::Go(flow)) => {
                *self = flow;
                None
            }
            Some(Step::Done(event)) => Some(event),
            None => None,
        }
    }
}

enum Step {
    Go(Flow),
    Done(FlowEvent),
}

impl ServerForm {
    fn show(&mut self, ui: &mut Ui, services: &Services) -> Option<Step> {
        if let Some(task) = &mut self.check
            && let Some(result) = task.poll()
        {
            self.check = None;
            match result {
                Ok((source, status)) => {
                    if let Compatibility::ServerTooOld {
                        server,
                        found,
                        minimum,
                    } = &status.compatibility
                    {
                        self.error = Some(format!(
                            "{server} version too old: this server runs {found}, and EchoBook \
                             needs {server} {minimum} or newer. Update {server} to connect."
                        ));
                    } else if status.needs_setup {
                        self.needs_setup = Some(source.server_url());
                    } else if status.compatibility == Compatibility::ApiUnsupported {
                        self.error = Some(
                            "This server speaks a different version of the EchoBook API. \
                             Update EchoBook (or the server) to connect."
                                .into(),
                        );
                    } else {
                        return Some(Step::Go(Flow::Credentials(credentials(
                            source,
                            Some(status),
                            "",
                            None,
                        ))));
                    }
                }
                Err(e) => self.error = Some(e.to_string()),
            }
        }

        ui.heading("Connect to your server");
        ui.label(
            "Enter the address of your library server (EchoBook, Audiobookshelf, Kavita, Komga, \
             Calibre or Jellyfin) or OPDS catalog, the same one you use in a web browser.",
        );
        ui.add_space(8.0);
        let busy = self.check.is_some();
        let mut submit = std::mem::take(&mut self.submit_now);
        card(ui, |ui| {
            let label = ui.label("Server type");
            let current = match self.kind {
                KindChoice::Auto => "Detect automatically",
                KindChoice::Fixed(k) => k.label(),
            };
            egui::ComboBox::from_id_salt("server-kind")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.kind, KindChoice::Auto, "Detect automatically");
                    for kind in SourceKind::ALL {
                        ui.selectable_value(&mut self.kind, KindChoice::Fixed(kind), kind.label());
                    }
                })
                .response
                .labelled_by(label.id);
            let field = labeled_field(
                ui,
                "Server address",
                &mut self.url,
                match self.kind {
                    KindChoice::Fixed(k) => k.address_hint(),
                    KindChoice::Auto => "https://books.example.com",
                },
                false,
            );
            submit |= enter_pressed(ui, &field);
            if self.url.trim_start().starts_with("http://") {
                ui.label(
                    RichText::new(
                        "This address isn't encrypted (http). Your password would be sent in the \
                         clear, so use it only on a network you trust.",
                    )
                    .color(theme::scheme(ui.visuals().dark_mode).error),
                );
            }
            ui.horizontal(|ui| {
                submit |= ui
                    .add_enabled_ui(!busy, |ui| filled_button(ui, "Continue"))
                    .inner
                    .clicked();
                if busy {
                    ui.spinner();
                    ui.label("Checking the server…");
                }
            });
        });
        if let Some(url) = &self.needs_setup {
            card(ui, |ui| {
                ui.label(RichText::new("This server isn't set up yet").strong());
                ui.label(
                    "Open it in a web browser to create the first administrator, then come \
                     back here and sign in.",
                );
                ui.hyperlink_to(format!("Open {url}"), url);
            });
        }
        if let Some(error) = &self.error {
            error_card(ui, error);
        }
        let cancel = self.can_cancel && ui.button("Cancel").clicked();

        if submit && !busy {
            self.error = None;
            self.needs_setup = None;
            let (url, kind) = (self.url.clone(), self.kind);
            let (client, store) = (services.client.clone(), services.store.clone());
            self.check = Some(spawn(ui.ctx(), move || connect(&url, kind, client, store)));
        }
        cancel.then_some(Step::Done(FlowEvent::Cancel))
    }
}

impl CredentialsForm {
    #[cfg(test)]
    pub fn set_password(&mut self, password: &str) {
        self.password = password.to_string();
    }

    #[cfg(test)]
    pub fn set_api_key(&mut self, key: &str) {
        self.use_key = true;
        self.api_key = key.to_string();
    }

    fn show(&mut self, ui: &mut Ui) -> Option<Step> {
        if let Some(task) = &mut self.task
            && let Some(result) = task.poll()
        {
            self.task = None;
            match result {
                Ok(Signed::Key(username)) => {
                    self.api_key.clear();
                    return Some(Step::Done(FlowEvent::SignedIn {
                        source: self.source.clone(),
                        username,
                        status: self.status.clone(),
                    }));
                }
                Ok(Signed::Step(step)) => {
                    self.password.clear();
                    return Some(match step {
                        SignInStep::SignedIn => Step::Done(FlowEvent::SignedIn {
                            source: self.source.clone(),
                            username: self.username.trim().to_string(),
                            status: self.status.clone(),
                        }),
                        SignInStep::SecondFactor(challenge) => {
                            Step::Go(Flow::SecondFactor(CodeForm {
                                submit_now: false,
                                source: self.source.clone(),
                                status: self.status.clone(),
                                challenge,
                                username: self.username.trim().to_string(),
                                code: String::new(),
                                task: None,
                                error: None,
                            }))
                        }
                    });
                }
                Err(e) => self.error = Some(e.to_string()),
            }
        }

        ui.heading("Sign in");
        crate::url_label(
            ui,
            RichText::new(format!(
                "{} · {}",
                self.source.kind().label(),
                self.source.server_url()
            ))
            .weak(),
        );
        if let Some(status) = &self.status {
            update_banner(ui, &status.compatibility);
        }
        if let Some(note) = &self.note {
            ui.label(note);
        }
        let busy = self.task.is_some();
        let mut submit = std::mem::take(&mut self.submit_now);
        let key_ok = self.source.supports_api_key();
        if !key_ok {
            self.use_key = false;
        }
        let user_label = self.source.kind().username_label();
        let anonymous_ok = self.source.allows_anonymous();
        card(ui, |ui| {
            if key_ok {
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut self.use_key, false, "Password");
                    ui.selectable_value(&mut self.use_key, true, "API key");
                });
            }
            if self.use_key {
                ui.label(RichText::new(self.source.kind().api_key_help()).weak());
                let key = labeled_field(ui, "API key", &mut self.api_key, "", true);
                submit |= enter_pressed(ui, &key);
            } else {
                if anonymous_ok {
                    ui.label(
                        RichText::new(
                            "Leave both empty if the catalog doesn't ask you to sign in.",
                        )
                        .weak(),
                    );
                }
                let user = labeled_field(ui, user_label, &mut self.username, "", false);
                submit |= enter_pressed(ui, &user);
                let pass = labeled_field(ui, "Password", &mut self.password, "", true);
                submit |= enter_pressed(ui, &pass);
            }
            ui.collapsing("This device", |ui| {
                labeled_field(
                    ui,
                    "Device name (shown in your list of signed-in devices)",
                    &mut self.device_name,
                    "",
                    false,
                );
            });
            ui.horizontal(|ui| {
                submit |= ui
                    .add_enabled_ui(!busy, |ui| filled_button(ui, "Sign in"))
                    .inner
                    .clicked();
                if busy {
                    ui.spinner();
                    ui.label("Signing in…");
                }
            });
        });
        if let Some(error) = &self.error {
            error_card(ui, error);
        }
        let back = ui.button("Use a different server").clicked();

        if submit && !busy {
            if self.use_key {
                if self.api_key.trim().is_empty() {
                    self.error = Some("Paste your API key.".into());
                } else {
                    self.error = None;
                    let source = self.source.clone();
                    let key = Secret::new(self.api_key.trim());
                    self.task = Some(spawn(ui.ctx(), move || {
                        source.sign_in_with_key(&key).map(Signed::Key)
                    }));
                }
            } else if !(anonymous_ok && self.username.trim().is_empty() && self.password.is_empty())
                && (self.username.trim().is_empty() || self.password.is_empty())
            {
                self.error = Some("Enter your username and password.".into());
            } else {
                self.error = None;
                let source = self.source.clone();
                let username = self.username.trim().to_string();
                let password = Secret::new(self.password.clone());
                let device = device_or_default(&self.device_name);
                self.task = Some(spawn(ui.ctx(), move || {
                    source
                        .sign_in(&username, &password, &device)
                        .map(Signed::Step)
                }));
            }
        }
        back.then(|| Step::Go(Flow::add_server(false)))
    }
}

impl CodeForm {
    fn show(&mut self, ui: &mut Ui) -> Option<Step> {
        if let Some(task) = &mut self.task
            && let Some(result) = task.poll()
        {
            self.task = None;
            match result {
                Ok(()) => {
                    return Some(Step::Done(FlowEvent::SignedIn {
                        source: self.source.clone(),
                        username: self.username.clone(),
                        status: self.status.clone(),
                    }));
                }
                Err(e) => {
                    self.code.clear();
                    self.error = Some(e.to_string());
                }
            }
        }

        ui.heading("Two-factor sign-in");
        ui.label(
            "Enter the 6-digit code from your authenticator app. If you don't have it, enter \
             one of your recovery codes instead.",
        );
        let busy = self.task.is_some();
        let mut submit = std::mem::take(&mut self.submit_now);
        card(ui, |ui| {
            let field = labeled_field(ui, "Code", &mut self.code, "123456", false);
            submit |= enter_pressed(ui, &field);
            ui.horizontal(|ui| {
                submit |= ui
                    .add_enabled_ui(!busy, |ui| filled_button(ui, "Verify"))
                    .inner
                    .clicked();
                if busy {
                    ui.spinner();
                    ui.label("Checking the code…");
                }
            });
        });
        if let Some(error) = &self.error {
            error_card(ui, error);
        }
        let back = ui.button("Start again").clicked();

        if submit && !busy && !self.code.trim().is_empty() {
            self.error = None;
            let source = self.source.clone();
            let challenge = self.challenge.clone();
            let code = self.code.clone();
            self.task = Some(spawn(ui.ctx(), move || {
                source.submit_second_factor(&challenge, &code)
            }));
        }
        back.then(|| Step::Go(Flow::sign_in_again(self.source.clone(), &self.username, "")))
    }
}

fn device_or_default(name: &str) -> String {
    let name = name.trim();
    let name = if name.is_empty() {
        default_device_name()
    } else {
        name.to_string()
    };
    name.chars().take(128).collect()
}

/// A signed-in (or saved) account and what has been loaded from it.
pub(crate) struct Connected {
    pub source: Arc<dyn LibrarySource>,
    pub saved: SavedAccount,
    pub status: Loadable<ServerStatus>,
    pub account: Loadable<AccountInfo>,
    pub libraries: Loadable<Vec<Library>>,
    /// The library being browsed.
    pub open: Option<crate::browse::LibraryView>,
    /// Books part way through, for the "Continue" shelves.
    pub continuing: Loadable<Vec<ContinueItem>>,
    /// The newest books in every library.
    pub recent: Loadable<Vec<ItemSummary>>,
    /// Cover pictures, shared by every screen of this account.
    pub covers: crate::shelf::CoverCache,
    pub sessions: Loadable<Vec<DeviceSession>>,
    revoking: Option<(String, Task<Result<()>>)>,
    revoke_error: Option<String>,
}

impl Connected {
    pub fn new(
        source: Arc<dyn LibrarySource>,
        saved: SavedAccount,
        status: Option<ServerStatus>,
    ) -> Self {
        Self {
            source,
            saved,
            status: status.map_or(Loadable::Idle, Loadable::Ready),
            account: Loadable::Idle,
            libraries: Loadable::Idle,
            open: None,
            continuing: Loadable::Idle,
            recent: Loadable::Idle,
            covers: crate::shelf::CoverCache::default(),
            sessions: Loadable::Idle,
            revoking: None,
            revoke_error: None,
        }
    }

    /// Keep cover thumbnails in `covers_dir`, so they load quickly next time and
    /// show offline.
    pub fn keep_covers_in(&mut self, covers_dir: &std::path::Path) {
        let account = format!("{}|{}", self.saved.server, self.saved.store_key);
        self.covers.keep_on_disk(covers_dir.to_path_buf(), &account);
    }

    /// Start loading whatever hasn't been loaded. The compatibility check runs first on every
    /// start, as the AGENTS rules require, but doesn't block reading.
    pub fn load(&mut self, ctx: &Context) {
        if matches!(self.status, Loadable::Idle) {
            let s = self.source.clone();
            self.status.start(ctx, move || s.check_server());
        }
        if matches!(self.account, Loadable::Idle) {
            let s = self.source.clone();
            self.account.start(ctx, move || s.account());
        }
        if matches!(self.libraries, Loadable::Idle) {
            let s = self.source.clone();
            self.libraries.start(ctx, move || s.libraries());
        }
    }

    /// Pick up finished jobs. True if the session has ended.
    pub fn poll(&mut self, ctx: &Context) -> bool {
        let mut ended = false;
        // A failed server check (offline, say) isn't a reason to stop; the banner just waits.
        self.status.poll();
        ended |= self.account.poll();
        ended |= self.libraries.poll();
        ended |= self.sessions.poll();
        ended |= self.continuing.poll();
        ended |= self.recent.poll();
        // The shelves need the libraries first.
        if let (Loadable::Ready(libs), Loadable::Idle) = (&self.libraries, &self.recent) {
            let (s, libs) = (self.source.clone(), libs.clone());
            self.recent.start(ctx, move || recent_in(s.as_ref(), &libs));
            let s = self.source.clone();
            self.continuing
                .start(ctx, move || s.continue_items(CONTINUE_SHELF));
        }
        if let Some(view) = &mut self.open {
            ended |= std::mem::take(&mut view.ended);
        }
        if let Some((_, task)) = &mut self.revoking
            && let Some(result) = task.poll()
        {
            self.revoking = None;
            match result {
                Ok(()) => self.revoke_error = None,
                Err(Error::SignInRequired) => ended = true,
                Err(e) => self.revoke_error = Some(e.to_string()),
            }
            let s = self.source.clone();
            self.sessions.start(ctx, move || s.sessions());
        }
        ended
    }

    /// Progress or annotations changed on another device: refresh the continue shelves and the
    /// open book's page.
    pub fn changed_elsewhere(&mut self, ctx: &Context, applied: &echobook_core::sync::Applied) {
        if !applied.progress.is_empty() && !matches!(self.continuing, Loadable::Loading(_)) {
            let s = self.source.clone();
            self.continuing
                .start(ctx, move || s.continue_items(CONTINUE_SHELF));
        }
        if let Some(view) = &mut self.open
            && let Some(item) = view.item_mut()
            && applied.touches(&item.summary.id)
        {
            item.reload(ctx, &self.source);
        }
    }

    fn reload_libraries(&mut self, ctx: &Context) {
        let s = self.source.clone();
        self.libraries.start(ctx, move || s.libraries());
        self.recent = Loadable::Idle;
        self.continuing = Loadable::Idle;
    }

    pub fn load_sessions(&mut self, ctx: &Context) {
        let s = self.source.clone();
        self.sessions.start(ctx, move || s.sessions());
    }

    /// The signed-in home: shelves of books to continue and recently added, then the account's
    /// libraries; or one library being browsed. `status` is a download or playback being
    /// prepared, shown on the book's page.
    pub fn home(
        &mut self,
        ui: &mut Ui,
        status: Option<&str>,
        offline: &crate::browse::Offline,
    ) -> Option<crate::browse::BrowseAction> {
        if let Loadable::Ready(status) = &self.status {
            update_banner(ui, &status.compatibility);
        }
        if let Some(view) = &mut self.open {
            let (action, back) = view.show(ui, &mut self.covers, status, offline);
            if back {
                self.open = None;
            }
            return action;
        }

        let name = self
            .account
            .ready()
            .map(|a| a.name().to_string())
            .unwrap_or_else(|| self.saved.username.clone());
        ui.heading("Home");
        crate::url_label(
            ui,
            RichText::new(format!("{name} · {}", self.saved.server)).weak(),
        );
        ui.add_space(8.0);

        let source = self.source.clone();
        let mut open_item: Option<ItemSummary> = None;

        // Continue listening / reading.
        if let Loadable::Ready(list) = &self.continuing {
            let (listening, reading): (Vec<&ContinueItem>, Vec<&ContinueItem>) =
                list.iter().partition(|c| is_listening(c));
            for (title, shelf) in [
                ("Continue listening", listening),
                ("Continue reading", reading),
            ] {
                if shelf.is_empty() {
                    continue;
                }
                crate::shelf::shelf_heading(ui, title, false);
                let items: Vec<ItemSummary> = shelf.iter().map(|c| c.item.clone()).collect();
                let done: std::collections::HashMap<&str, f32> = shelf
                    .iter()
                    .map(|c| (c.item.id.as_str(), continue_fraction(c)))
                    .collect();
                let progress = |i: &ItemSummary| done.get(i.id.as_str()).copied();
                if let Some(item) = crate::browse::book_grid(
                    ui,
                    &items,
                    &mut self.covers,
                    &source,
                    Some(1),
                    &progress,
                ) {
                    open_item = Some(item);
                }
                ui.add_space(8.0);
            }
        }

        // Recently added, across libraries.
        if let Loadable::Ready(items) = &self.recent
            && !items.is_empty()
        {
            crate::shelf::shelf_heading(ui, "Recently added", false);
            if let Some(item) =
                crate::browse::book_grid(ui, items, &mut self.covers, &source, Some(2), &|_| None)
            {
                open_item = Some(item);
            }
            ui.add_space(8.0);
        }

        let mut open = None;
        let mut retry = false;
        crate::shelf::shelf_heading(ui, "Libraries", false);
        match &self.libraries {
            Loadable::Idle | Loadable::Loading(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading your libraries…");
                });
            }
            Loadable::Failed(e) => {
                error_card(ui, &e.to_string());
                retry = ui.button("Try again").clicked();
            }
            Loadable::Ready(list) if list.is_empty() => {
                crate::empty_state(
                    ui,
                    "📚",
                    "No libraries yet",
                    "Libraries you own or that are shared with you appear here. They are \
                     created in the server's web app.",
                );
                retry = ui.button("Refresh").clicked();
            }
            Loadable::Ready(list) => {
                if let Some(i) = crate::shelf::grid(
                    ui,
                    list.len(),
                    180.0,
                    None,
                    |_| crate::shelf::NAME_CARD_HEIGHT,
                    |ui, i, w| {
                        let lib = &list[i];
                        let detail = lib.access.clone().unwrap_or_default();
                        crate::shelf::name_card(ui, w, "🏛", &lib.name, &detail)
                    },
                ) {
                    open = Some(list[i].clone());
                }
                retry = ui.button("Refresh").clicked();
            }
        }
        if retry {
            self.reload_libraries(ui.ctx());
        }
        if let Some(lib) = open {
            self.open = Some(crate::browse::LibraryView::new(lib, self.source.clone()));
        }
        if let Some(item) = open_item {
            let library = self
                .libraries
                .ready()
                .and_then(|l| l.iter().find(|l| l.id == item.library_id).cloned())
                .unwrap_or_else(|| Library {
                    id: item.library_id.clone(),
                    name: "Library".into(),
                    description: String::new(),
                    access: None,
                    created: None,
                });
            self.open = Some(crate::browse::LibraryView::for_item(
                ui.ctx(),
                library,
                self.source.clone(),
                item,
            ));
        }
        None
    }

    /// The devices signed in to this account, each with a sign-out button.
    pub fn sessions_page(&mut self, ui: &mut Ui) {
        ui.heading("Signed-in devices");
        ui.label(
            "Every device signed in to your account. Signing a device out here ends its session; \
             it will have to sign in again. If you sign out this device, you'll go back to the \
             sign-in screen.",
        );
        ui.add_space(8.0);
        if let Some(error) = &self.revoke_error {
            error_card(ui, error);
        }
        let mut revoke = None;
        let mut reload = false;
        match &self.sessions {
            Loadable::Idle | Loadable::Loading(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading devices…");
                });
            }
            Loadable::Failed(e) => {
                error_card(ui, &e.to_string());
                reload = ui.button("Try again").clicked();
            }
            Loadable::Ready(list) => {
                if list.is_empty() {
                    ui.label("No devices are signed in.");
                }
                for session in list {
                    card(ui, |ui| {
                        let name = if session.device_name.trim().is_empty() {
                            "Unnamed device"
                        } else {
                            session.device_name.as_str()
                        };
                        ui.label(RichText::new(name).strong());
                        ui.label(format!("Last active {}", short_time(&session.last_active)));
                        ui.label(format!("Signed in until {}", short_time(&session.expires)));
                        let busy = self
                            .revoking
                            .as_ref()
                            .is_some_and(|(id, _)| *id == session.id);
                        if busy {
                            ui.spinner();
                        } else {
                            let button = ui
                                .add_enabled(self.revoking.is_none(), Button::new("Sign out"))
                                .on_hover_text(format!("Sign out {name}"));
                            // Screen readers hear which device the button is for.
                            let label = format!("Sign out {name}");
                            button.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::Role::Button, true, &label)
                            });
                            if button.clicked() {
                                revoke = Some(session.id.clone());
                            }
                        }
                    });
                }
                reload = ui.button("Refresh").clicked();
            }
        }
        if reload {
            self.load_sessions(ui.ctx());
        }
        if let Some(id) = revoke {
            let s = self.source.clone();
            let task_id = id.clone();
            self.revoking = Some((id, spawn(ui.ctx(), move || s.revoke_session(&task_id))));
        }
    }
}

/// "Update needed" when the server wants a newer app.
pub(crate) fn update_banner(ui: &mut Ui, compatibility: &Compatibility) {
    let text = match compatibility {
        Compatibility::Ok => return,
        Compatibility::ClientTooOld { required } => format!(
            "Update needed: this server needs EchoBook {required} or newer. You can keep \
             browsing, but reading progress won't sync until you update."
        ),
        Compatibility::ApiUnsupported => {
            "Update needed: this server speaks a different version of the EchoBook API.".into()
        }
        Compatibility::ServerTooOld {
            server,
            found,
            minimum,
        } => format!(
            "{server} version too old: this server runs {found}; EchoBook needs {minimum} or \
             newer. Progress won't sync until the server is updated."
        ),
    };
    let s = theme::scheme(ui.visuals().dark_mode);
    egui::Frame::new()
        .fill(s.primary_container)
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(s.on_primary_container).strong());
        });
    ui.add_space(4.0);
}

/// An error, in the error colour, inside a card so it stands out.
pub(crate) fn error_card(ui: &mut Ui, message: &str) {
    card(ui, |ui| {
        let color = theme::scheme(ui.visuals().dark_mode).error;
        ui.label(RichText::new(format!("⚠ {message}")).color(color));
    });
}

/// A text field with a visible label that screen readers announce with it.
fn labeled_field(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    hint: &str,
    password: bool,
) -> Response {
    let label_response = ui.label(label);
    let field = ui
        .add(
            TextEdit::singleline(value)
                // A stable id: focus must survive the layout changing under it (a phone's
                // keyboard coming up).
                .id_salt(("field", label))
                .hint_text(hint)
                .password(password)
                .desired_width(f32::INFINITY),
        )
        .labelled_by(label_response.id);
    if !field.has_focus() {
        // The field's fill matches the card it sits on: outline it, as Material does, so
        // it can be found before it is tapped. (Focused, egui outlines it itself.)
        let s = crate::theme::scheme(ui.visuals().dark_mode);
        ui.painter().rect_stroke(
            field.rect,
            ui.visuals().widgets.inactive.corner_radius,
            egui::Stroke::new(1.0, s.outline),
            egui::StrokeKind::Inside,
        );
    }
    keep_in_view(ui, &field);
    field
}

/// Scroll a focused field back into view when the visible area changes (a phone's keyboard
/// coming up covers the bottom of the screen).
fn keep_in_view(ui: &Ui, field: &Response) {
    if !field.has_focus() {
        return;
    }
    let area = ui.ctx().content_rect();
    let key = field.id.with("visible_area");
    let changed = ui.ctx().data_mut(|d| {
        let before = d.get_temp::<egui::Rect>(key);
        d.insert_temp(key, area);
        before.is_some_and(|b| b != area)
    });
    if changed || field.gained_focus() {
        field.scroll_to_me(Some(egui::Align::Center));
    }
}

fn enter_pressed(ui: &Ui, field: &Response) -> bool {
    field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
}

/// `2027-01-01T10:00:00+00:00` → `2027-01-01 10:00`.
pub(crate) fn short_time(iso: &str) -> String {
    match iso.get(..16) {
        Some(s) if s.as_bytes().get(10) == Some(&b'T') => s.replacen('T', " ", 1),
        _ => iso.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_shortened() {
        assert_eq!(
            short_time("2027-01-01T10:00:00.5+00:00"),
            "2027-01-01 10:00"
        );
        assert_eq!(short_time("soon"), "soon");
    }
}
