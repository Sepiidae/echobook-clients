//! Servers, sign-in and the account: add a server, sign in (with a two-factor code), the
//! signed-in library list, the devices signed in to the account, and sign-out.
//!
//! Every network call runs on a background thread ([`echobook_core::task`]); this module only
//! draws and reacts to results. The logic (tokens, refresh, storage) is in `echobook-core`.

use std::path::Path;
use std::sync::Arc;

use echobook_core::accounts::{Accounts, SavedAccount};
use echobook_core::echobook::{ClientInfo, EchoBookSource, default_device_name};
use echobook_core::meta::{Compatibility, Platform as CorePlatform};
use echobook_core::recents::Recents;
use echobook_core::source::{
    AccountInfo, Challenge, DeviceSession, Library, LibrarySource, ServerStatus, SignInStep,
};
use echobook_core::store::{MemoryStore, SecretStore, open_secure_store};
use echobook_core::task::Task;
use echobook_core::{Error, Result, Secret};
use egui::{Button, Context, Key, Response, RichText, TextEdit, Ui};

use crate::{card, filled_button, theme};

/// What the screens need from the device: who we are, where sign-ins are kept, and the saved
/// accounts.
/// Asks the user for files to open (a native file dialog on desktop). Returns nothing if they
/// cancel.
pub type FilePicker = Arc<dyn Fn() -> Vec<std::path::PathBuf> + Send + Sync>;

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

pub(crate) struct ServerForm {
    /// Submit on the next frame, as if the button were pressed (used by tests).
    pub submit_now: bool,
    pub url: String,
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
    device_name: String,
    task: Option<Task<Result<SignInStep>>>,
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
    pub fn add_server(can_cancel: bool) -> Self {
        Flow::Server(ServerForm {
            submit_now: false,
            url: String::new(),
            check: None,
            error: None,
            needs_setup: None,
            can_cancel,
        })
    }

    /// Sign in again to a known account, whose session has ended.
    pub fn sign_in_again(source: Arc<dyn LibrarySource>, username: &str, note: &str) -> Self {
        Flow::Credentials(CredentialsForm {
            submit_now: false,
            source,
            status: None,
            username: username.to_string(),
            password: String::new(),
            device_name: default_device_name(),
            task: None,
            error: None,
            note: Some(note.to_string()),
        })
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
                    if status.needs_setup {
                        self.needs_setup = Some(source.server_url());
                    } else if status.compatibility == Compatibility::ApiUnsupported {
                        self.error = Some(
                            "This server speaks a different version of the EchoBook API. \
                             Update EchoBook (or the server) to connect."
                                .into(),
                        );
                    } else {
                        return Some(Step::Go(Flow::Credentials(CredentialsForm {
                            submit_now: false,
                            source,
                            status: Some(status),
                            username: String::new(),
                            password: String::new(),
                            device_name: default_device_name(),
                            task: None,
                            error: None,
                            note: None,
                        })));
                    }
                }
                Err(e) => self.error = Some(e.to_string()),
            }
        }

        ui.heading("Connect to your server");
        ui.label(
            "Enter the address of your EchoBook server, the same one you use in a web browser.",
        );
        ui.add_space(8.0);
        let busy = self.check.is_some();
        let mut submit = std::mem::take(&mut self.submit_now);
        card(ui, |ui| {
            let field = labeled_field(
                ui,
                "Server address",
                &mut self.url,
                "https://echobook.example.com",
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
            match EchoBookSource::new(&self.url, services.client.clone(), services.store.clone()) {
                Ok(source) => {
                    let source: Arc<dyn LibrarySource> = Arc::new(source);
                    self.check = Some(spawn(ui.ctx(), move || {
                        let status = source.check_server()?;
                        Ok((source, status))
                    }));
                }
                Err(e) => self.error = Some(e.to_string()),
            }
        }
        cancel.then_some(Step::Done(FlowEvent::Cancel))
    }
}

impl CredentialsForm {
    #[cfg(test)]
    pub fn set_password(&mut self, password: &str) {
        self.password = password.to_string();
    }

    fn show(&mut self, ui: &mut Ui) -> Option<Step> {
        if let Some(task) = &mut self.task
            && let Some(result) = task.poll()
        {
            self.task = None;
            match result {
                Ok(step) => {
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
        ui.label(RichText::new(self.source.server_url()).weak());
        if let Some(status) = &self.status {
            update_banner(ui, &status.compatibility);
        }
        if let Some(note) = &self.note {
            ui.label(note);
        }
        let busy = self.task.is_some();
        let mut submit = std::mem::take(&mut self.submit_now);
        card(ui, |ui| {
            let user = labeled_field(ui, "Username or email", &mut self.username, "", false);
            submit |= enter_pressed(ui, &user);
            let pass = labeled_field(ui, "Password", &mut self.password, "", true);
            submit |= enter_pressed(ui, &pass);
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
            if self.username.trim().is_empty() || self.password.is_empty() {
                self.error = Some("Enter your username and password.".into());
            } else {
                self.error = None;
                let source = self.source.clone();
                let username = self.username.trim().to_string();
                let password = Secret::new(self.password.clone());
                let device = device_or_default(&self.device_name);
                self.task = Some(spawn(ui.ctx(), move || {
                    source.sign_in(&username, &password, &device)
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
    /// The library being looked at: its summary from the list, and its details.
    pub open: Option<(Library, Loadable<Library>)>,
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
            sessions: Loadable::Idle,
            revoking: None,
            revoke_error: None,
        }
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
        if let Some((_, detail)) = &mut self.open {
            ended |= detail.poll();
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

    fn reload_libraries(&mut self, ctx: &Context) {
        let s = self.source.clone();
        self.libraries.start(ctx, move || s.libraries());
    }

    pub fn load_sessions(&mut self, ctx: &Context) {
        let s = self.source.clone();
        self.sessions.start(ctx, move || s.sessions());
    }

    /// The signed-in home: the account's libraries, or one library's details.
    pub fn home(&mut self, ui: &mut Ui) {
        if let Loadable::Ready(status) = &self.status {
            update_banner(ui, &status.compatibility);
        }
        if let Some((summary, detail)) = &mut self.open {
            let back = ui
                .button("⬅ Libraries")
                .on_hover_text("Back to your libraries");
            if back.clicked() {
                self.open = None;
                return;
            }
            let lib = detail.ready().unwrap_or(summary);
            ui.heading(&lib.name);
            if !lib.description.is_empty() {
                ui.label(&lib.description);
            }
            card(ui, |ui| {
                if let Some(access) = &lib.access {
                    ui.label(access);
                }
                if let Some(created) = &lib.created {
                    ui.label(format!("Created {}", short_time(created)));
                }
                ui.label(
                    RichText::new("Browsing the books in a library arrives in the next update.")
                        .weak(),
                );
            });
            match detail {
                Loadable::Loading(_) => {
                    ui.spinner();
                }
                Loadable::Failed(e) if *e != Error::SignInRequired => {
                    error_card(ui, &e.to_string())
                }
                _ => {}
            }
            return;
        }

        let name = self
            .account
            .ready()
            .map(|a| a.name().to_string())
            .unwrap_or_else(|| self.saved.username.clone());
        ui.heading("Your libraries");
        ui.label(RichText::new(format!("{name} · {}", self.saved.server)).weak());
        ui.add_space(8.0);

        let mut open = None;
        let mut retry = false;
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
                     created in the EchoBook web app.",
                );
                retry = ui.button("Refresh").clicked();
            }
            Loadable::Ready(list) => {
                for lib in list {
                    card(ui, |ui| {
                        let title = ui.add(
                            Button::new(RichText::new(&lib.name).size(18.0).strong()).frame(false),
                        );
                        if title.clicked() {
                            open = Some(lib.clone());
                        }
                        if !lib.description.is_empty() {
                            ui.label(&lib.description);
                        }
                        if let Some(access) = &lib.access {
                            ui.label(RichText::new(access).weak());
                        }
                    });
                }
                retry = ui.button("Refresh").clicked();
            }
        }
        if retry {
            self.reload_libraries(ui.ctx());
        }
        if let Some(lib) = open {
            let mut detail = Loadable::Idle;
            let s = self.source.clone();
            let id = lib.id.clone();
            detail.start(ui.ctx(), move || s.library(&id));
            self.open = Some((lib, detail));
        }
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
    let label = ui.label(label);
    ui.add(
        TextEdit::singleline(value)
            .hint_text(hint)
            .password(password)
            .desired_width(f32::INFINITY),
    )
    .labelled_by(label.id)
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
