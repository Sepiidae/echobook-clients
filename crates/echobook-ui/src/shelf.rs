//! The library's building blocks: cover pictures loaded in the background and kept as textures,
//! and a responsive grid of uniform cards (books, authors, series, libraries) that fills the
//! width it is given and never needs sideways scrolling.
//!
//! Every card in a grid is the same size: a 2:3 cover, two lines of title and one of detail,
//! cut short with "…" rather than growing. The number of columns follows the width, so a phone
//! shows two and a wide window many.

use std::collections::HashMap;
use std::sync::Arc;

use echobook_core::source::{ItemKind, ItemSummary, LibrarySource};
use echobook_core::task::Task;
use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Color32, ColorImage, CornerRadius, FontId, Pos2, Rect, Response, RichText, Sense, Stroke,
    TextFormat, TextureHandle, Ui, Vec2, vec2,
};

use crate::theme;

/// Covers being fetched at once.
const MAX_IN_FLIGHT: usize = 6;
/// Cover textures kept; the least recently drawn go first.
const MAX_TEXTURES: usize = 400;
/// The space between cards.
pub const GAP: f32 = 12.0;
/// The narrowest a book card gets before a column is dropped.
pub const MIN_CARD: f32 = 132.0;
/// Cover height for its width (book covers are 2:3).
const COVER_RATIO: f32 = 1.5;
const TITLE_SIZE: f32 = 14.0;
const DETAIL_SIZE: f32 = 12.5;

enum Slot {
    Loading(Task<Option<ColorImage>>),
    Ready(TextureHandle, u64),
    /// No cover, or it couldn't be fetched or decoded.
    Missing,
}

/// Cover pictures for one server, by item id.
#[derive(Default)]
pub struct CoverCache {
    slots: HashMap<String, Slot>,
    frame: u64,
}

impl CoverCache {
    /// The cover for `item`, if it has arrived; asks for it otherwise.
    pub fn get(
        &mut self,
        ctx: &egui::Context,
        source: &Arc<dyn LibrarySource>,
        item: &ItemSummary,
    ) -> Option<TextureHandle> {
        if !item.has_cover {
            return None;
        }
        self.frame = ctx.cumulative_frame_nr();
        let frame = self.frame;
        if let Some(Slot::Loading(task)) = self.slots.get_mut(&item.id)
            && let Some(result) = task.poll()
        {
            let slot = match result {
                Some(image) => Slot::Ready(
                    ctx.load_texture(
                        format!("cover-{}", item.id),
                        image,
                        egui::TextureOptions::LINEAR,
                    ),
                    frame,
                ),
                None => Slot::Missing,
            };
            self.slots.insert(item.id.clone(), slot);
            self.evict();
        }
        match self.slots.get_mut(&item.id) {
            Some(Slot::Ready(tex, used)) => {
                *used = frame;
                return Some(tex.clone());
            }
            Some(_) => return None,
            None => {}
        }
        let in_flight = self
            .slots
            .values()
            .filter(|s| matches!(s, Slot::Loading(_)))
            .count();
        if in_flight < MAX_IN_FLIGHT {
            let (s, id, ctx2) = (source.clone(), item.id.clone(), ctx.clone());
            let task = Task::spawn(
                move || ctx2.request_repaint(),
                move || {
                    let bytes = s.cover(&id).ok()?;
                    let pic = echobook_reader::picture::decode(&bytes).ok()?;
                    Some(ColorImage::from_rgba_unmultiplied(
                        [pic.width as usize, pic.height as usize],
                        &pic.rgba,
                    ))
                },
            );
            self.slots.insert(item.id.clone(), Slot::Loading(task));
        } else {
            // Try again on a later frame, when a slot frees up.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        None
    }

    fn evict(&mut self) {
        let ready = self
            .slots
            .values()
            .filter(|s| matches!(s, Slot::Ready(..)))
            .count();
        if ready <= MAX_TEXTURES {
            return;
        }
        let mut by_age: Vec<(u64, String)> = self
            .slots
            .iter()
            .filter_map(|(k, s)| match s {
                Slot::Ready(_, used) => Some((*used, k.clone())),
                _ => None,
            })
            .collect();
        by_age.sort();
        for (_, k) in by_age.into_iter().take(ready - MAX_TEXTURES) {
            self.slots.remove(&k);
        }
    }
}

/// How many columns fit in `width`, and how wide each card is.
pub fn columns(width: f32, min_card: f32) -> (usize, f32) {
    if width < min_card {
        return (1, width.max(1.0).floor());
    }
    let cols = (((width + GAP) / (min_card + GAP)).floor() as usize).max(1);
    let card = (width - GAP * (cols as f32 - 1.0)) / cols as f32;
    (cols, card.floor())
}

/// The height of a book card `width` wide: the cover, then two lines of title and one of detail.
pub fn book_card_height(width: f32) -> f32 {
    width * COVER_RATIO + 8.0 + TITLE_SIZE * 1.3 * 2.0 + 4.0 + DETAIL_SIZE * 1.3 + 8.0
}

/// Text cut to `rows` lines with "…", in a `width`-wide box.
fn clipped(text: &str, size: f32, color: Color32, width: f32, rows: usize) -> LayoutJob {
    let mut job = LayoutJob::single_section(
        text.to_string(),
        TextFormat::simple(FontId::proportional(size), color),
    );
    job.wrap = TextWrapping {
        max_width: width,
        max_rows: rows,
        break_anywhere: rows == 1,
        overflow_character: Some('…'),
    };
    job
}

/// A coloured block with initials, for a book without a cover (or before it arrives).
fn placeholder(ui: &Ui, rect: Rect, title: &str) {
    let s = theme::scheme(ui.visuals().dark_mode);
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(8), s.secondary_container);
    let initials: String = title
        .split_whitespace()
        .filter_map(|w| w.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .collect::<String>()
        .to_uppercase();
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initials,
        FontId::proportional((rect.width() * 0.28).clamp(16.0, 48.0)),
        s.on_surface_variant,
    );
}

fn kind_icon(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Audiobook => "🎧",
        ItemKind::Ebook => "📖",
        ItemKind::Both => "🎧📖",
    }
}

/// A book card: cover, title, author. `progress` (0–1) draws a bar along the cover's foot.
pub fn book_card(
    ui: &mut Ui,
    width: f32,
    item: &ItemSummary,
    cover: Option<&TextureHandle>,
    progress: Option<f32>,
) -> Response {
    let s = theme::scheme(ui.visuals().dark_mode);
    let size = vec2(width, book_card_height(width));
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let label = match progress {
        Some(p) => format!(
            "{} by {}, {}% done",
            item.title,
            item.authors,
            (p * 100.0).round()
        ),
        None if item.authors.is_empty() => item.title.clone(),
        None => format!("{} by {}", item.title, item.authors),
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let cover_rect = Rect::from_min_size(rect.min, vec2(width, width * COVER_RATIO));
    match cover {
        Some(tex) => {
            // Fit inside the 2:3 box, centred, over the placeholder colour.
            ui.painter()
                .rect_filled(cover_rect, CornerRadius::same(8), s.surface_container_high);
            let tsize = tex.resolution_vec2();
            let scale =
                (cover_rect.width() / tsize.x.max(1.0)).min(cover_rect.height() / tsize.y.max(1.0));
            let img = Rect::from_center_size(cover_rect.center(), tsize * scale);
            egui::Image::new(tex)
                .corner_radius(CornerRadius::same(8))
                .paint_at(ui, img);
        }
        None => placeholder(ui, cover_rect, &item.title),
    }
    // What kind of book, in a small badge in the corner.
    let badge = kind_icon(item.kind);
    let badge_pos = cover_rect.right_top() + vec2(-6.0, 6.0);
    let galley = ui.painter().layout_no_wrap(
        badge.to_string(),
        FontId::proportional(12.0),
        s.on_primary_container,
    );
    let badge_rect = Rect::from_min_size(
        Pos2::new(badge_pos.x - galley.size().x - 10.0, badge_pos.y),
        galley.size() + vec2(10.0, 4.0),
    );
    ui.painter()
        .rect_filled(badge_rect, CornerRadius::same(10), s.primary_container);
    ui.painter().galley(
        badge_rect.min + vec2(5.0, 2.0),
        galley,
        s.on_primary_container,
    );
    if let Some(p) = progress {
        let bar = Rect::from_min_size(cover_rect.left_bottom() + vec2(0.0, -4.0), vec2(width, 4.0));
        ui.painter()
            .rect_filled(bar, CornerRadius::ZERO, s.outline_variant);
        let done = Rect::from_min_size(bar.min, vec2(width * p.clamp(0.0, 1.0), 4.0));
        ui.painter()
            .rect_filled(done, CornerRadius::ZERO, s.primary);
    }
    if response.hovered() || response.has_focus() {
        ui.painter().rect_stroke(
            cover_rect,
            CornerRadius::same(8),
            Stroke::new(2.0, s.primary),
            egui::StrokeKind::Outside,
        );
    }
    let mut y = cover_rect.bottom() + 8.0;
    let title = ui
        .painter()
        .layout_job(clipped(&item.title, TITLE_SIZE, s.on_surface, width, 2));
    ui.painter()
        .galley(Pos2::new(rect.left(), y), title, s.on_surface);
    y += TITLE_SIZE * 1.3 * 2.0 + 4.0;
    let detail = if item.authors.is_empty() {
        item.series.clone().unwrap_or_default()
    } else {
        item.authors.clone()
    };
    let detail = ui.painter().layout_job(clipped(
        &detail,
        DETAIL_SIZE,
        s.on_surface_variant,
        width,
        1,
    ));
    ui.painter()
        .galley(Pos2::new(rect.left(), y), detail, s.on_surface_variant);
    response.on_hover_text(label)
}

/// A card for an author, series or library: a tinted block with the name and a line below.
pub fn name_card(ui: &mut Ui, width: f32, icon: &str, name: &str, detail: &str) -> Response {
    let s = theme::scheme(ui.visuals().dark_mode);
    let height = 96.0;
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let label = if detail.is_empty() {
        name.to_string()
    } else {
        format!("{name}, {detail}")
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let fill = if response.hovered() || response.has_focus() {
        s.secondary_container
    } else {
        s.surface_container_high
    };
    ui.painter().rect_filled(rect, CornerRadius::same(12), fill);
    let inner = rect.shrink(12.0);
    ui.painter().text(
        inner.left_top(),
        egui::Align2::LEFT_TOP,
        icon,
        FontId::proportional(18.0),
        s.primary,
    );
    let text_w = inner.width() - 28.0;
    let title = ui
        .painter()
        .layout_job(clipped(name, 15.0, s.on_surface, text_w, 2));
    ui.painter()
        .galley(inner.left_top() + vec2(28.0, 0.0), title, s.on_surface);
    let d = ui.painter().layout_job(clipped(
        detail,
        DETAIL_SIZE,
        s.on_surface_variant,
        inner.width(),
        1,
    ));
    ui.painter().galley(
        Pos2::new(inner.left(), inner.bottom() - DETAIL_SIZE * 1.3),
        d,
        s.on_surface_variant,
    );
    response.on_hover_text(label)
}

/// Lay out `count` cards in rows, `min_card` wide at least; `draw(ui, index, width)` draws one.
/// Returns the index of the card that was clicked, if any. `rows` limits how many rows are
/// shown (a shelf shows one).
pub fn grid(
    ui: &mut Ui,
    count: usize,
    min_card: f32,
    rows: Option<usize>,
    mut draw: impl FnMut(&mut Ui, usize, f32) -> Response,
) -> Option<usize> {
    let (cols, width) = columns(ui.available_width(), min_card);
    let limit = rows.map_or(count, |r| (r * cols).min(count));
    let mut clicked = None;
    let mut i = 0;
    while i < limit {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for j in i..(i + cols).min(limit) {
                if draw(ui, j, width).clicked() {
                    clicked = Some(j);
                }
            }
        });
        ui.add_space(GAP - ui.spacing().item_spacing.y);
        i += cols;
    }
    clicked
}

/// How many cards a one-row shelf shows at this width.
pub fn per_row(ui: &Ui, min_card: f32) -> usize {
    columns(ui.available_width(), min_card).0
}

/// A shelf's heading, with a "See all" button when there is more. True when it was pressed.
pub fn shelf_heading(ui: &mut Ui, title: &str, more: bool) -> bool {
    let mut pressed = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(20.0).strong());
        if more {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let b = ui
                    .button("See all")
                    .on_hover_text(format!("See all: {title}"));
                let label = format!("See all: {title}");
                b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
                pressed = b.clicked();
            });
        }
    });
    pressed
}

/// A linear progress bar for the book page.
pub fn progress_bar(ui: &mut Ui, fraction: f32, label: &str) {
    let s = theme::scheme(ui.visuals().dark_mode);
    let w = ui.available_width().min(360.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(w, 6.0), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, label));
    ui.painter()
        .rect_filled(rect, CornerRadius::same(3), s.outline_variant);
    let done = Rect::from_min_size(rect.min, vec2(w * fraction.clamp(0.0, 1.0), 6.0));
    ui.painter()
        .rect_filled(done, CornerRadius::same(3), s.primary);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_fill_the_width() {
        // A phone: two columns, no overflow.
        let (cols, w) = columns(328.0, MIN_CARD);
        assert_eq!(cols, 2);
        assert!(cols as f32 * w + (cols as f32 - 1.0) * GAP <= 328.0);
        // A wide window: many, each at least the minimum.
        let (cols, w) = columns(1400.0, MIN_CARD);
        assert!(cols >= 9);
        assert!(w >= MIN_CARD);
        assert!(cols as f32 * w + (cols as f32 - 1.0) * GAP <= 1400.0);
        // Narrower than one card: one card, as wide as there is room.
        assert_eq!(columns(100.0, MIN_CARD).0, 1);
    }
}
