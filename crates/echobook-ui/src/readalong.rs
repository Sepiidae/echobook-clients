//! Read-along: while the narration plays, highlight the sentence being read and turn to it;
//! tapping text plays from there. Always free (ARCHITECTURE §5).

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use echobook_core::locator::{AudioPosition, TextLocator};
use echobook_reader::Epub;
use echobook_reader::sync::{Alignment, Anchor, SyncMap};
use egui::{RichText, Ui};

use crate::player::AudioSession;
use crate::reader::EpubView;

pub struct ReadAlong {
    pub map: SyncMap,
    /// Turn pages to follow the narration.
    pub follow: bool,
    last: Option<Anchor>,
}

impl ReadAlong {
    pub fn new(map: SyncMap) -> Self {
        Self {
            map,
            follow: true,
            last: None,
        }
    }

    /// Build from an `alignment.json` for audio files with these names.
    pub fn from_alignment(
        book: &mut Epub,
        alignment: &Path,
        audio: &[PathBuf],
    ) -> Result<Self, String> {
        let bytes =
            std::fs::read(alignment).map_err(|e| format!("Couldn't read the alignment: {e}"))?;
        let parsed = Alignment::parse(&bytes).map_err(|e| e.to_string())?;
        let names: Vec<String> = audio
            .iter()
            .map(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .collect();
        let map = SyncMap::from_alignment(book, &parsed, &names).map_err(|e| e.to_string())?;
        Ok(Self::new(map))
    }

    /// Move the highlight (and, when following, the page) to what's playing now.
    pub fn sync(&mut self, view: &mut EpubView, audio: &AudioSession) {
        let status = audio.status();
        let pos = AudioPosition {
            track: status.track,
            ms: status.track_position_ms,
        };
        let anchor = self.map.at_audio(pos).copied();
        if anchor != self.last {
            self.last = anchor;
            if let Some(a) = anchor
                && self.follow
                && a.spine != view.position.spine
            {
                view.go(a.locator());
            }
        }
        view.follow_highlight = self.follow;
        view.highlight = anchor
            .filter(|a| a.spine == view.position.spine)
            .map(|a| (a.text_start, a.text_end));
    }

    /// Play from the narration of the text at `loc`.
    pub fn seek_to_text(&mut self, loc: TextLocator, audio: &AudioSession) -> bool {
        let Some(a) = self.map.at_text(loc).copied() else {
            return false;
        };
        let mut e = audio.player.engine();
        let start = e.book().track_start_ms(a.track) + a.start_ms;
        e.seek(start);
        e.play();
        true
    }

    /// The bar under the page: transport, follow switch, and how precise the sync is.
    pub fn bar(ui: &mut Ui, audio: &mut AudioSession, read_along: Option<&mut ReadAlong>) {
        audio.transport(ui);
        ui.horizontal_wrapped(|ui| {
            match read_along {
                Some(r) => {
                    ui.checkbox(&mut r.follow, "Follow the narration")
                        .on_hover_text("Turn pages and scroll to the sentence being read");
                    ui.label(RichText::new(r.map.source.describe()).weak());
                }
                None => {
                    ui.label(
                        RichText::new("Playing without text sync: open an alignment file with the audio to follow along.")
                            .weak(),
                    );
                }
            }
            if let Some(n) = &audio.notice {
                ui.label(n);
            }
        });
    }
}

/// Copy the narration files out of an EPUB so the player can open them. They go in a folder in
/// the system's temporary directory named after the book.
pub fn extract_tracks(
    book: &mut Epub,
    key: &Path,
    tracks: &[String],
) -> Result<Vec<PathBuf>, String> {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    let dir = std::env::temp_dir()
        .join("echobook-narration")
        .join(format!("{:016x}", h.finish()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (i, entry) in tracks.iter().enumerate() {
        let name = entry.rsplit('/').next().unwrap_or("audio");
        // Keep only harmless characters in the file name.
        let safe: String = name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || ".-_".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let path = dir.join(format!("{i:03}-{safe}"));
        if !path.exists() {
            let bytes = book.resource(entry).map_err(|e| e.to_string())?;
            std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        }
        out.push(path);
    }
    Ok(out)
}
