//! The comic viewer: one page or a two-page spread, fitted to the screen, to the width, or at
//! its original size. Manga marked right-to-left in `ComicInfo.xml` reads right to left.
//!
//! Keyboard (desktop): ← → turn pages, Home/End first/last, S toggles spreads, F cycles the fit,
//! Esc closes. Tapping the left or right third of the page turns it (phones).

use std::collections::HashMap;
use std::path::PathBuf;

use echobook_core::locator::Position;
use echobook_core::recents::{ComicFit, ReaderPrefs};
use echobook_reader::{Comic, picture};
use egui::{Key, Modifiers, RichText, Sense, TextureHandle, Ui};

use crate::{ViewerEvent, icon_button, theme};

/// Decoded pages kept in memory.
const CACHE_PAGES: usize = 8;

pub struct ComicView {
    pub path: PathBuf,
    comic: Comic,
    /// The first page on screen.
    pub page: usize,
    textures: HashMap<usize, Option<TextureHandle>>,
    /// Pages in the order they were loaded, for trimming the cache.
    loaded: Vec<usize>,
    /// Where a touch or drag on the page started and where it is now, to spot a swipe.
    swipe: Option<(egui::Pos2, egui::Pos2)>,
}

/// A mostly sideways drag longer than `min` points turns the page: right-to-left goes on
/// (`Some(true)`, like →), left-to-right goes back.
pub fn swipe_turn(from: egui::Pos2, to: egui::Pos2, min: f32) -> Option<bool> {
    let d = to - from;
    (d.x.abs() >= min && d.x.abs() > 2.0 * d.y.abs()).then_some(d.x < 0.0)
}

/// The pages shown together starting from `page`: the cover alone, then pairs (1–2, 3–4 …).
pub fn spread_pages(page: usize, spread: bool, count: usize) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    let page = page.min(count - 1);
    if !spread || page == 0 {
        return vec![page];
    }
    let first = if page % 2 == 1 { page } else { page - 1 };
    (first..(first + 2).min(count)).collect()
}

/// The first page of the next (`forward`) or previous view.
pub fn turn(page: usize, spread: bool, count: usize, forward: bool) -> usize {
    let current = spread_pages(page, spread, count);
    let (Some(&first), Some(&last)) = (current.first(), current.last()) else {
        return 0;
    };
    if forward {
        if last + 1 < count { last + 1 } else { first }
    } else if first == 0 {
        0
    } else {
        spread_pages(first - 1, spread, count)[0]
    }
}

impl ComicView {
    pub fn new(path: PathBuf, comic: Comic, start: Option<usize>) -> Self {
        let page = start.unwrap_or(0).min(comic.page_count().saturating_sub(1));
        Self {
            path,
            comic,
            page,
            textures: HashMap::new(),
            loaded: Vec::new(),
            swipe: None,
        }
    }

    pub fn page_count(&self) -> usize {
        self.comic.page_count()
    }

    pub fn title(&self) -> String {
        self.comic.title.clone().unwrap_or_else(|| {
            self.path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
    }

    fn texture(&mut self, ctx: &egui::Context, index: usize) -> Option<TextureHandle> {
        if !self.textures.contains_key(&index) {
            let tex = self
                .comic
                .page(index)
                .ok()
                .and_then(|b| picture::decode(&b).ok())
                .map(|pic| {
                    ctx.load_texture(
                        format!("comic-page-{index}"),
                        egui::ColorImage::from_rgba_unmultiplied(
                            [pic.width as usize, pic.height as usize],
                            &pic.rgba,
                        ),
                        egui::TextureOptions::LINEAR,
                    )
                });
            self.textures.insert(index, tex);
            self.loaded.push(index);
            while self.loaded.len() > CACHE_PAGES {
                let old = self.loaded.remove(0);
                self.textures.remove(&old);
            }
        }
        self.textures.get(&index).cloned().flatten()
    }

    fn go(&mut self, forward: bool, spread: bool) {
        // Right-to-left books turn the other way.
        let forward = forward != self.comic.right_to_left;
        self.page = turn(self.page, spread, self.comic.page_count(), forward);
    }

    pub fn show(&mut self, ui: &mut Ui, prefs: &mut ReaderPrefs) -> Vec<ViewerEvent> {
        let mut events = Vec::new();
        let before = self.page;
        let count = self.comic.page_count();
        let s = theme::scheme(ui.visuals().dark_mode);

        if !ui.ctx().egui_wants_keyboard_input() {
            ui.input_mut(|i| {
                if i.consume_key(Modifiers::NONE, Key::Escape) {
                    events.push(ViewerEvent::Close);
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowRight)
                    || i.consume_key(Modifiers::NONE, Key::PageDown)
                {
                    self.go(true, prefs.comic_spread);
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowLeft)
                    || i.consume_key(Modifiers::NONE, Key::PageUp)
                {
                    self.go(false, prefs.comic_spread);
                }
                if i.consume_key(Modifiers::NONE, Key::Home) {
                    self.page = 0;
                }
                if i.consume_key(Modifiers::NONE, Key::End) {
                    self.page = count.saturating_sub(1);
                }
                if i.consume_key(Modifiers::NONE, Key::S) {
                    prefs.comic_spread = !prefs.comic_spread;
                }
                if i.consume_key(Modifiers::NONE, Key::F) {
                    prefs.comic_fit = match prefs.comic_fit {
                        ComicFit::Page => ComicFit::Width,
                        ComicFit::Width => ComicFit::Original,
                        ComicFit::Original => ComicFit::Page,
                    };
                }
            });
        }

        egui::Panel::top("comic_bar")
            .frame(
                egui::Frame::new()
                    .fill(s.surface_container)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if icon_button(ui, "⬅", "Close the comic").clicked() {
                        events.push(ViewerEvent::Close);
                    }
                    ui.label(RichText::new(self.title()).strong());
                    let left = if self.comic.right_to_left {
                        "Next page (←)"
                    } else {
                        "Previous page (←)"
                    };
                    if icon_button(ui, "◀", left).clicked() {
                        self.go(false, prefs.comic_spread);
                    }
                    let shown = spread_pages(self.page, prefs.comic_spread, count);
                    let label = match shown.as_slice() {
                        [a, b] => format!("Pages {}–{} of {count}", a + 1, b + 1),
                        [a] => format!("Page {} of {count}", a + 1),
                        _ => String::new(),
                    };
                    ui.label(label);
                    let right = if self.comic.right_to_left {
                        "Previous page (→)"
                    } else {
                        "Next page (→)"
                    };
                    if icon_button(ui, "▶", right).clicked() {
                        self.go(true, prefs.comic_spread);
                    }
                    ui.separator();
                    for (fit, label) in [
                        (ComicFit::Page, "Fit page"),
                        (ComicFit::Width, "Fit width"),
                        (ComicFit::Original, "Original size"),
                    ] {
                        ui.selectable_value(&mut prefs.comic_fit, fit, label)
                            .on_hover_text("Cycle with F");
                    }
                    ui.checkbox(&mut prefs.comic_spread, "Two pages")
                        .on_hover_text("Show two pages side by side (S)");
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(egui::Color32::BLACK))
            .show(ui, |ui| self.pages(ui, prefs));

        if self.page != before {
            events.push(ViewerEvent::Moved(Position::Page { page: self.page }));
        }
        events
    }

    fn pages(&mut self, ui: &mut Ui, prefs: &ReaderPrefs) {
        let count = self.comic.page_count();
        let mut shown = spread_pages(self.page, prefs.comic_spread, count);
        if self.comic.right_to_left {
            shown.reverse();
        }
        let ctx = ui.ctx().clone();
        let textures: Vec<(usize, Option<TextureHandle>)> =
            shown.iter().map(|&i| (i, self.texture(&ctx, i))).collect();
        let sizes: Vec<egui::Vec2> = textures
            .iter()
            .map(|(_, t)| {
                t.as_ref()
                    .map(|t| egui::vec2(t.resolution()[0] as f32, t.resolution()[1] as f32))
                    .unwrap_or(egui::vec2(600.0, 900.0))
            })
            .collect();
        let total = egui::vec2(
            sizes.iter().map(|s| s.x).sum(),
            sizes.iter().map(|s| s.y).fold(0.0, f32::max),
        );
        let avail = ui.available_size();
        let scale = match prefs.comic_fit {
            ComicFit::Page => (avail.x / total.x).min(avail.y / total.y),
            ComicFit::Width => avail.x / total.x,
            ComicFit::Original => 1.0 / ui.ctx().pixels_per_point(),
        };
        let area = ui.max_rect();
        let mut turn_to = None;
        egui::ScrollArea::both()
            .id_salt(("comic", self.page, prefs.comic_fit as u8))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let pad = ((avail.x - total.x * scale) / 2.0).max(0.0);
                    ui.add_space(pad);
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for ((index, tex), size) in textures.iter().zip(&sizes) {
                        let size = *size * scale;
                        let label = format!("Page {} of {count}", index + 1);
                        let response = match tex {
                            Some(t) => ui.add(
                                egui::Image::from_texture(t)
                                    .fit_to_exact_size(size)
                                    .alt_text(&label)
                                    .sense(Sense::click()),
                            ),
                            None => ui.add_sized(
                                size,
                                egui::Label::new(
                                    RichText::new(format!("{label} couldn't be shown"))
                                        .color(egui::Color32::WHITE),
                                ),
                            ),
                        };
                        if response.clicked()
                            && let Some(pos) = response.interact_pointer_pos()
                        {
                            let x = (pos.x - area.left()) / area.width().max(1.0);
                            if x < 1.0 / 3.0 {
                                turn_to = Some(false);
                            } else if x > 2.0 / 3.0 {
                                turn_to = Some(true);
                            }
                        }
                    }
                });
            });
        // A swipe turns the page when the pages fit across, so there's nothing to pan sideways.
        let fits_across = total.x * scale <= avail.x + 1.0;
        let (down, pos) = ui.input(|i| (i.pointer.primary_down(), i.pointer.latest_pos()));
        match (&mut self.swipe, down) {
            (None, true) => {
                self.swipe = pos
                    .filter(|p| area.contains(*p) && fits_across)
                    .map(|p| (p, p));
            }
            (Some((_, last)), true) => {
                if let Some(p) = pos {
                    *last = p;
                }
            }
            (Some((from, last)), false) => {
                if let Some(right) = swipe_turn(*from, *last, 48.0) {
                    turn_to = Some(right);
                }
                self.swipe = None;
            }
            (None, false) => {}
        }
        if let Some(right) = turn_to {
            // A tap on the right works like →, whichever way the book reads.
            self.go(right, prefs.comic_spread);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spreads_keep_the_cover_alone() {
        assert_eq!(spread_pages(0, true, 5), [0]);
        assert_eq!(spread_pages(1, true, 5), [1, 2]);
        assert_eq!(spread_pages(2, true, 5), [1, 2]);
        assert_eq!(spread_pages(3, true, 4), [3]);
        assert_eq!(spread_pages(9, false, 4), [3]);
        assert_eq!(spread_pages(0, true, 0), Vec::<usize>::new());
    }

    #[test]
    fn sideways_swipes_turn_pages() {
        let p = egui::pos2;
        assert_eq!(
            swipe_turn(p(300.0, 400.0), p(100.0, 420.0), 48.0),
            Some(true)
        );
        assert_eq!(
            swipe_turn(p(100.0, 400.0), p(300.0, 380.0), 48.0),
            Some(false)
        );
        // Too short, or more up-and-down than sideways: a tap or a scroll, not a swipe.
        assert_eq!(swipe_turn(p(100.0, 400.0), p(130.0, 400.0), 48.0), None);
        assert_eq!(swipe_turn(p(100.0, 400.0), p(200.0, 600.0), 48.0), None);
    }

    #[test]
    fn turning_pages() {
        assert_eq!(turn(0, true, 5, true), 1);
        assert_eq!(turn(1, true, 5, true), 3);
        assert_eq!(turn(3, true, 5, true), 3);
        assert_eq!(turn(3, true, 5, false), 1);
        assert_eq!(turn(1, true, 5, false), 0);
        assert_eq!(turn(0, true, 5, false), 0);
        assert_eq!(turn(2, false, 5, true), 3);
        assert_eq!(turn(4, false, 5, true), 4);
    }
}
