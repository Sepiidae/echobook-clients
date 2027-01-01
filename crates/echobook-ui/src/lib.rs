//! EchoBook's screens, shared by the desktop and mobile apps (egui).
//!
//! The apps are thin shells: they create an [`EchoBookUi`], call [`EchoBookUi::setup`] once with
//! the egui context, and [`EchoBookUi::show`] with the root `Ui` every frame. All behaviour that isn't drawing lives
//! in `echobook-core`.

pub mod theme;

use echobook_core::features::{Entitlements, Feature, Locked, SPONSOR_URL};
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

pub struct EchoBookUi {
    pub section: Section,
    pub server_url: String,
    pub entitlements: Entitlements,
    /// Why a licence key didn't unlock anything, if it didn't.
    pub license_problem: Option<String>,
    pub platform: Platform,
    notice: Option<String>,
}

impl EchoBookUi {
    pub fn new(
        platform: Platform,
        entitlements: Entitlements,
        license_problem: Option<String>,
    ) -> Self {
        Self {
            section: Section::Library,
            server_url: String::new(),
            entitlements,
            license_problem,
            platform,
            notice: None,
        }
    }

    /// Call once: installs the Material theme.
    pub fn setup(ctx: &egui::Context) {
        theme::install(ctx);
    }

    /// Draw one frame.
    pub fn show(&mut self, ui: &mut Ui) {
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
                        Section::Continue => empty_state(
                            ui,
                            "▶",
                            "Nothing in progress",
                            "Books you're reading or listening to will show up here.",
                        ),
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
            self.notice = None;
        }
    }

    fn library(&mut self, ui: &mut Ui) {
        ui.heading("Welcome to EchoBook");
        ui.label("Read and listen to your ebooks and audiobooks, with your place kept in sync across devices.");
        ui.add_space(8.0);
        card(ui, |ui| {
            ui.label(RichText::new("Connect to your server").strong());
            ui.add(
                egui::TextEdit::singleline(&mut self.server_url)
                    .hint_text("https://echobook.example.com")
                    .desired_width(f32::INFINITY),
            );
            if filled_button(ui, "Sign in").clicked() {
                self.notice = Some(
                    "Signing in arrives with the desktop milestone (M6). This build shows the app's look and navigation."
                        .into(),
                );
            }
        });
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
        ui.heading("Settings");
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

fn empty_state(ui: &mut Ui, icon: &str, title: &str, text: &str) {
    ui.add_space(24.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(icon).size(40.0));
        ui.label(RichText::new(title).size(20.0).strong());
        ui.label(text);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Render a few frames of every section at phone and desktop widths without a window,
    /// so layout code runs in CI.
    #[test]
    fn every_section_renders_at_both_sizes() {
        let ctx = egui::Context::default();
        EchoBookUi::setup(&ctx);
        let mut app = EchoBookUi::new(Platform::Desktop, Entitlements::free(), None);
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
}
