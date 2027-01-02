//! Desktop self-update: the check (on start, then daily), the "Update available" card with the
//! release notes, and Settings → Updates. The logic (feed, schedule, checksum) is in
//! `echobook_core::update`; this is the state machine and the screens.
//!
//! Nothing is installed silently: "automatic" downloads and verifies the update in the
//! background, and the user still decides when to install.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use echobook_core::task::Task;
use echobook_core::update::{Feed, Release, UpdateMode, UpdateSettings, platform_tag};
use egui::{RichText, Ui};

use crate::{card, filled_button};

/// After a failed check (offline, GitHub down) the next try is this much later.
const RETRY: Duration = Duration::from_secs(60 * 60);
/// How often the running app looks at the clock.
const TICK: Duration = Duration::from_secs(60);

pub(crate) struct Updater {
    dir: PathBuf,
    settings: UpdateSettings,
    checking: Option<Task<echobook_core::Result<Release>>>,
    downloading: Option<Task<echobook_core::Result<PathBuf>>>,
    /// A newer release the user hasn't dealt with.
    pub available: Option<Release>,
    /// The verified file, once downloaded.
    ready: Option<PathBuf>,
    error: Option<String>,
    first: bool,
    retry_at: Option<Instant>,
    /// Whether the last check was one the user asked for (it reports "up to date").
    manual: bool,
    up_to_date: bool,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Updater {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            settings: UpdateSettings::load(&dir),
            dir,
            checking: None,
            downloading: None,
            available: None,
            ready: None,
            error: None,
            first: true,
            retry_at: None,
            manual: false,
            up_to_date: false,
        }
    }

    fn save(&mut self) {
        if let Err(e) = self.settings.save(&self.dir) {
            self.error = Some(format!("Couldn't save the update setting: {e}"));
        }
    }

    fn start_check(&mut self, ctx: &egui::Context) {
        let ctx = ctx.clone();
        self.checking = Some(Task::spawn(
            move || ctx.request_repaint(),
            || Feed::github()?.latest(),
        ));
    }

    fn start_download(&mut self, ctx: &egui::Context) {
        let Some(release) = self.available.clone() else {
            return;
        };
        let dir = self.dir.join("updates");
        let ctx = ctx.clone();
        self.error = None;
        self.downloading = Some(Task::spawn(
            move || ctx.request_repaint(),
            move || Feed::github()?.download(&release, platform_tag(), &dir),
        ));
    }

    /// Run the schedule and pick up finished work. `metered` says whether the network is metered.
    pub fn poll(&mut self, ctx: &egui::Context, metered: bool) {
        if let Some(task) = &mut self.checking
            && let Some(result) = task.poll()
        {
            self.checking = None;
            match result {
                Ok(release) => {
                    self.settings.last_check = now();
                    self.save();
                    let offered = self.settings.offers(&release, env!("CARGO_PKG_VERSION"));
                    self.up_to_date = !offered;
                    self.available = offered.then_some(release);
                    if offered && self.settings.mode == UpdateMode::Automatic && !metered {
                        self.start_download(ctx);
                    }
                }
                // Offline or a feed problem: stay quiet unless the user asked, and try later.
                Err(e) => {
                    self.retry_at = Some(Instant::now() + RETRY);
                    if self.manual {
                        self.error = Some(format!("Couldn't check for updates: {e}"));
                    }
                }
            }
        }
        if let Some(task) = &mut self.downloading
            && let Some(result) = task.poll()
        {
            self.downloading = None;
            match result {
                Ok(path) => self.ready = Some(path),
                Err(e) => self.error = Some(format!("Couldn't download the update: {e}")),
            }
        }
        let idle = self.checking.is_none() && self.available.is_none() && self.ready.is_none();
        let waiting = self.retry_at.is_some_and(|t| Instant::now() < t);
        let due = if self.first {
            self.settings.mode != UpdateMode::Off && !metered
        } else {
            self.settings.check_due(now(), metered)
        };
        if idle && due && !waiting {
            self.first = false;
            self.manual = false;
            self.retry_at = None;
            self.start_check(ctx);
        }
        ctx.request_repaint_after(TICK);
    }

    /// The "Update available" card: notes, Install and Skip.
    pub fn banner(&mut self, ui: &mut Ui) {
        let Some(release) = self.available.clone() else {
            return;
        };
        let mut install = false;
        let mut skip = false;
        let mut later = false;
        card(ui, |ui| {
            ui.label(
                RichText::new(format!("Update available: EchoBook {}", release.version)).strong(),
            );
            ui.label(format!("You have {}.", env!("CARGO_PKG_VERSION")));
            if !release.notes.trim().is_empty() {
                egui::CollapsingHeader::new("What's new")
                    .id_salt("update_notes")
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(240.0)
                            .show(ui, |ui| {
                                ui.label(release.notes.trim());
                            });
                    });
            }
            if self.downloading.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Downloading and verifying…");
                });
            } else if let Some(path) = &self.ready {
                ui.label(format!(
                    "Downloaded and verified (SHA-256): {}. Quit EchoBook, unpack it over the \
                     installed app, and start it again.",
                    path.display()
                ));
                later = ui.button("Dismiss").clicked();
            } else {
                ui.horizontal(|ui| {
                    install = filled_button(ui, "Download and verify").clicked();
                    skip = ui.button("Skip this version").clicked();
                    later = ui.button("Remind me later").clicked();
                });
            }
            if let Some(e) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
        });
        if install {
            self.start_download(ui.ctx());
        }
        if skip {
            self.settings.skipped = Some(release.version);
            self.save();
            self.available = None;
        }
        if later {
            self.available = None;
            self.ready = None;
            // Not offered again until the next daily check.
        }
    }

    /// Settings → Updates.
    pub fn settings(&mut self, ui: &mut Ui) {
        let mut mode = self.settings.mode;
        let mut check = false;
        card(ui, |ui| {
            ui.label(RichText::new("Updates").strong());
            ui.label(
                RichText::new(
                    "EchoBook checks GitHub for a newer version when it starts and once a day, \
                     never on a metered connection. Nothing is installed without your say-so, \
                     and every download is checked against the release's SHA-256 list. If you \
                     installed a .deb or .rpm, update with your package manager instead.",
                )
                .weak(),
            );
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut mode, UpdateMode::Automatic, "Automatic")
                    .on_hover_text(
                        "Download updates in the background; you choose when to install.",
                    );
                ui.selectable_value(&mut mode, UpdateMode::Notify, "Notify only")
                    .on_hover_text("Tell me when an update is available.");
                ui.selectable_value(&mut mode, UpdateMode::Off, "Off")
                    .on_hover_text("Never check on my own.");
            });
            ui.horizontal(|ui| {
                check = ui
                    .add_enabled(self.checking.is_none(), egui::Button::new("Check now"))
                    .clicked();
                if self.checking.is_some() {
                    ui.spinner();
                } else if self.up_to_date && self.manual {
                    ui.label("You're up to date.");
                }
            });
            if self.available.is_none()
                && let Some(e) = &self.error
            {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            if let Some(v) = &self.settings.skipped {
                ui.label(RichText::new(format!("Skipped version: {v}")).weak());
            }
            ui.hyperlink_to(
                "Updating the apps (guide)",
                "https://github.com/Sepiidae/echobook/blob/main/docs/guide/apps.md",
            );
        });
        if mode != self.settings.mode {
            self.settings.mode = mode;
            self.save();
        }
        if check {
            self.manual = true;
            self.error = None;
            self.settings.skipped = None;
            self.up_to_date = false;
            self.retry_at = None;
            self.start_check(ui.ctx());
        }
    }
}
