//! Local files: open a book from the device and pick up recent ones where they were left.

use std::path::PathBuf;

use egui::{Key, Modifiers, Ui};

use crate::{FilePicker, Services, filled_button};

pub(crate) enum LibraryAction {
    Open(Vec<PathBuf>),
    /// Start a background file picker.
    Pick,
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

/// The top of the "Continue" section: its heading and an open-file button (where there's a file
/// dialog). The books follow (see `continue_shelf`). `picking`: a background picker is open.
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
