//! Local files: open a book from the device and pick up recent ones where they were left.

use std::path::PathBuf;

use echobook_core::locator::Position;
use echobook_core::recents::{ItemKind, RecentItem};
use egui::{Key, Modifiers, RichText, Ui};

use crate::{FilePicker, Services, card, empty_state, filled_button};

pub(crate) enum LibraryAction {
    Open(Vec<PathBuf>),
    /// Start a background file picker.
    Pick,
    Remove(PathBuf),
}

fn kind_icon(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Epub => "📖",
        ItemKind::Comic => "🖼",
        ItemKind::Pdf => "📄",
        ItemKind::Audio => "🎧",
    }
}

/// "Chapter 3", "Page 12", "1:02:03" for a saved position.
pub fn describe_position(item: &RecentItem) -> Option<String> {
    let text = match item.position? {
        Position::Text(l) => format!("Chapter {}", l.spine + 1),
        Position::Page { page } => format!("Page {}", page + 1),
        Position::Audio(a) => format!("Track {} · {}", a.track + 1, clock(a.ms)),
    };
    Some(text)
}

/// `h:mm:ss` or `m:ss`.
pub fn clock(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// The "Continue" section: an open-file button (where there's a file dialog) and recent items.
/// `picking`: a background picker is open.
pub(crate) fn show(ui: &mut Ui, services: &Services, picking: bool) -> Option<LibraryAction> {
    let mut action = None;
    ui.heading("Continue");
    if let Some(picker) = &services.pick_files {
        let shortcut = ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O));
        if picking {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Opening…");
            });
        } else {
            let button = filled_button(ui, "Open a file…")
                .on_hover_text("Open an EPUB, comic (CBZ) or audiobook from this device (Ctrl+O)");
            if button.clicked() || shortcut {
                match picker {
                    FilePicker::Blocking(pick) => {
                        let paths = pick();
                        if !paths.is_empty() {
                            action = Some(LibraryAction::Open(paths));
                        }
                    }
                    FilePicker::Background(_) => action = Some(LibraryAction::Pick),
                }
            }
        }
    }
    let items = services.recents.list();
    if items.is_empty() {
        empty_state(
            ui,
            "▶",
            "Nothing in progress",
            "Books you're reading or listening to will show up here.",
        );
        return action;
    }
    ui.label(RichText::new("Recent").strong());
    for item in items {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(kind_icon(item.kind)).size(28.0));
                ui.vertical(|ui| {
                    ui.label(RichText::new(&item.title).strong());
                    let mut detail = Vec::new();
                    if let Some(a) = &item.author {
                        detail.push(a.clone());
                    }
                    if let Some(p) = describe_position(item) {
                        detail.push(p);
                    }
                    if !detail.is_empty() {
                        ui.label(RichText::new(detail.join(" · ")).weak());
                    }
                    ui.horizontal(|ui| {
                        let open = ui.button("Open");
                        let label = format!("Open {}", item.title);
                        open.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, &label)
                        });
                        if open.clicked() {
                            let mut paths = vec![item.path.clone()];
                            if item.kind == ItemKind::Audio && item.audio.len() > 1 {
                                paths = item.audio.clone();
                            }
                            action = Some(LibraryAction::Open(paths));
                        }
                        let remove = ui.button("Remove").on_hover_text("Remove from this list");
                        let label = format!("Remove {} from recent items", item.title);
                        remove.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, &label)
                        });
                        if remove.clicked() {
                            action = Some(LibraryAction::Remove(item.path.clone()));
                        }
                    });
                });
            });
        });
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(61_500), "1:01");
        assert_eq!(clock(3_723_000), "1:02:03");
    }
}
