//! The library's building blocks: cover pictures loaded in the background and kept as textures,
//! and a responsive grid of uniform cards (books, authors, series, libraries) that fills the
//! width it is given and never needs sideways scrolling.
//!
//! Every card in a grid is the same size: a 2:3 cover, two lines of title and one of detail,
//! cut short with "…" rather than growing. The number of columns follows the width, so a phone
//! shows two and a wide window many.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use echobook_core::source::{ItemKind, ItemSummary, LibrarySource};
use echobook_core::task::Task;
use echobook_reader::picture::{self, Picture};
use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Color32, ColorImage, CornerRadius, FontId, Pos2, Rect, Response, RichText, Sense, Stroke,
    TextFormat, TextureHandle, Ui, UiBuilder, Vec2, vec2,
};

use crate::theme;

/// Covers being fetched at once. More would only queue behind each other on a phone's
/// connection, and the ones asked for first may have scrolled away by the time they arrive.
const MAX_IN_FLIGHT: usize = 4;
/// Covers are kept as thumbnails this size at most (a 2:3 card is at most a few hundred
/// pixels wide, even on a dense screen), never as the full-size picture the server sends.
pub const THUMB_WIDTH: u32 = 400;
pub const THUMB_HEIGHT: u32 = 600;
/// Bytes of cover textures kept; the least recently drawn go first. Covers on screen are
/// never dropped, whatever the budget.
pub const TEXTURE_BUDGET: usize = 64 * 1024 * 1024;
/// Rows drawn above and below what's on screen, so a fling shows covers already asked for.
pub const OVERSCAN_ROWS: usize = 1;
/// A cover on disk older than this is fetched again (the disk copy is used if that fails).
const DISK_FRESH: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The covers folder is trimmed to this, oldest first, when an account opens.
const DISK_BUDGET: u64 = 256 * 1024 * 1024;
/// The space between cards.
pub const GAP: f32 = 12.0;
/// The narrowest a book card gets before a column is dropped.
pub const MIN_CARD: f32 = 132.0;
/// The height of an author, series or library card.
pub const NAME_CARD_HEIGHT: f32 = 96.0;
/// Cover height for its width (book covers are 2:3).
const COVER_RATIO: f32 = 1.5;
const TITLE_SIZE: f32 = 14.0;
const DETAIL_SIZE: f32 = 12.5;

enum Slot {
    Loading,
    Ready {
        texture: TextureHandle,
        bytes: usize,
        /// The frame it was last drawn in.
        used: u64,
    },
    /// No cover, or it couldn't be fetched or decoded.
    Missing,
}

/// Cover pictures for one server, by item id: fetched only when a card is drawn, a few at a
/// time, decoded and shrunk to a thumbnail off the UI thread, kept as textures within a memory
/// budget, and (when [`CoverCache::keep_on_disk`] was called) kept on disk for next time and for
/// offline use.
#[derive(Default)]
pub struct CoverCache {
    slots: HashMap<String, Slot>,
    loading: Vec<(String, Task<Option<ColorImage>>)>,
    /// Bytes of the ready textures.
    bytes: usize,
    frame: u64,
    /// The covers folder, and the account the covers belong to.
    disk: Option<(PathBuf, String)>,
}

impl CoverCache {
    /// Keep thumbnails in `dir` (the app's cache) for `account`, and trim the folder in the
    /// background if it has grown past its budget.
    pub fn keep_on_disk(&mut self, dir: PathBuf, account: &str) {
        let trim = dir.clone();
        std::thread::spawn(move || trim_dir(&trim, DISK_BUDGET));
        self.disk = Some((dir, account.to_string()));
    }

    /// Covers being fetched now.
    pub fn in_flight(&self) -> usize {
        self.loading.len()
    }

    /// Cover textures held.
    pub fn textures(&self) -> usize {
        self.slots
            .values()
            .filter(|s| matches!(s, Slot::Ready { .. }))
            .count()
    }

    /// Bytes of cover textures held.
    pub fn texture_bytes(&self) -> usize {
        self.bytes
    }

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
        let disk = self.disk.as_ref().map(|(dir, account)| {
            echobook_core::download::cache_path(dir, account, &item.id, "cover", "jpg")
        });
        let (s, id) = (source.clone(), item.id.clone());
        self.get_with(ctx, &item.id, move || {
            load_cover(s.as_ref(), &id, disk.as_deref())
        })
    }

    /// The cover kept as `key`, if it has arrived; otherwise starts `load` (on a worker thread,
    /// within the same limits as server covers) to read the picture's bytes, for a book on this
    /// device. `load` gives nothing for a book without a cover.
    pub fn get_local(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        load: impl FnOnce() -> Option<Vec<u8>> + Send + 'static,
    ) -> Option<TextureHandle> {
        self.get_with(ctx, key, move || {
            let pic = picture::decode_fit(&load()?, THUMB_WIDTH, THUMB_HEIGHT).ok()?;
            Some(ColorImage::from_rgba_unmultiplied(
                [pic.width as usize, pic.height as usize],
                &pic.rgba,
            ))
        })
    }

    fn get_with(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        job: impl FnOnce() -> Option<ColorImage> + Send + 'static,
    ) -> Option<TextureHandle> {
        let frame = ctx.cumulative_frame_nr();
        if frame != self.frame {
            self.frame = frame;
            self.poll(ctx);
        }
        match self.slots.get_mut(key) {
            Some(Slot::Ready { texture, used, .. }) => {
                *used = frame;
                return Some(texture.clone());
            }
            Some(_) => return None,
            None => {}
        }
        // When every slot is busy, the next finished fetch repaints and this card asks again.
        if self.loading.len() < MAX_IN_FLIGHT {
            let ctx2 = ctx.clone();
            let task = Task::spawn(move || ctx2.request_repaint(), job);
            self.slots.insert(key.to_string(), Slot::Loading);
            self.loading.push((key.to_string(), task));
        }
        None
    }

    /// Turn finished fetches into textures.
    fn poll(&mut self, ctx: &egui::Context) {
        let mut arrived = false;
        let frame = self.frame;
        let mut i = 0;
        while i < self.loading.len() {
            let Some(result) = self.loading[i].1.poll() else {
                i += 1;
                continue;
            };
            let (id, _) = self.loading.swap_remove(i);
            let slot = match result {
                Some(image) => {
                    let bytes = image.width() * image.height() * 4;
                    self.bytes += bytes;
                    arrived = true;
                    Slot::Ready {
                        texture: ctx.load_texture(
                            format!("cover-{id}"),
                            image,
                            egui::TextureOptions::LINEAR,
                        ),
                        bytes,
                        used: frame,
                    }
                }
                None => Slot::Missing,
            };
            self.slots.insert(id, slot);
        }
        if arrived {
            self.evict();
        }
    }

    /// Drop the least recently drawn textures until the rest fit the budget (with some room,
    /// so this doesn't run for every cover that arrives). Covers drawn in the last frame stay.
    fn evict(&mut self) {
        if self.bytes <= TEXTURE_BUDGET {
            return;
        }
        let mut by_age: Vec<(u64, usize, String)> = self
            .slots
            .iter()
            .filter_map(|(k, s)| match s {
                Slot::Ready { used, bytes, .. } if *used + 1 < self.frame => {
                    Some((*used, *bytes, k.clone()))
                }
                _ => None,
            })
            .collect();
        by_age.sort_unstable();
        let target = TEXTURE_BUDGET / 10 * 9;
        for (_, bytes, k) in by_age {
            if self.bytes <= target {
                break;
            }
            self.slots.remove(&k);
            self.bytes -= bytes;
        }
    }
}

/// Fetch (or read from disk) and shrink one cover. Runs on a background thread.
fn load_cover(source: &dyn LibrarySource, id: &str, disk: Option<&Path>) -> Option<ColorImage> {
    let from_disk = || {
        let bytes = std::fs::read(disk?).ok()?;
        picture::decode_fit(&bytes, THUMB_WIDTH, THUMB_HEIGHT).ok()
    };
    let fresh = disk
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age < DISK_FRESH);
    let pic = match fresh.then(from_disk).flatten() {
        Some(pic) => pic,
        None => match source.cover(id) {
            Ok(bytes) => {
                let pic = picture::decode_fit(&bytes, THUMB_WIDTH, THUMB_HEIGHT).ok()?;
                if let Some(path) = disk {
                    save_thumbnail(path, &pic);
                }
                pic
            }
            // Offline: an old copy is better than none.
            Err(_) => from_disk()?,
        },
    };
    Some(ColorImage::from_rgba_unmultiplied(
        [pic.width as usize, pic.height as usize],
        &pic.rgba,
    ))
}

/// Keep a thumbnail as a JPEG (skipped for pictures with transparency, which JPEG would lose).
fn save_thumbnail(path: &Path, pic: &Picture) {
    if pic.rgba.iter().skip(3).step_by(4).any(|&a| a != 255) {
        return;
    }
    let Ok(jpeg) = picture::encode_jpeg(pic, 85) else {
        return;
    };
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    // Write then rename, so a half-written file is never read back.
    let tmp = path.with_extension("part");
    if std::fs::write(&tmp, jpeg).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// Delete the oldest files under `dir` until it holds at most `budget` bytes.
fn trim_dir(dir: &Path, budget: u64) {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() {
                stack.push(e.path());
            } else {
                let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                files.push((modified, meta.len(), e.path()));
            }
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= budget {
        return;
    }
    files.sort();
    for (_, len, path) in files {
        if total <= budget {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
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

/// How far through a book the user is: listening and reading, each 0–1, when known.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Bars {
    pub listened: Option<f32>,
    pub read: Option<f32>,
}

impl Bars {
    pub const NONE: Bars = Bars {
        listened: None,
        read: None,
    };

    fn is_empty(self) -> bool {
        self.listened.is_none() && self.read.is_none()
    }

    /// "Listened 42%, read 17%".
    pub fn describe(self) -> String {
        let pct = |f: f32| (f.clamp(0.0, 1.0) * 100.0).round();
        match (self.listened, self.read) {
            (Some(l), Some(r)) => format!("Listened {}%, read {}%", pct(l), pct(r)),
            (Some(l), None) => format!("Listened {}%", pct(l)),
            (None, Some(r)) => format!("Read {}%", pct(r)),
            (None, None) => String::new(),
        }
    }
}

/// The thickness of one progress bar along a cover's foot, and the gap between two.
const BAR: f32 = 5.0;
const BAR_GAP: f32 = 2.0;

/// Thin bars along the foot of a cover, left to right: listening on top in the primary colour,
/// reading below in the tertiary one, each over a track, on a solid strip so they read the same
/// over any picture.
fn draw_bars(ui: &Ui, cover: Rect, bars: Bars) {
    if bars.is_empty() {
        return;
    }
    let s = theme::scheme(ui.visuals().dark_mode);
    let rows: Vec<(f32, Color32)> = [(bars.listened, s.primary), (bars.read, s.tertiary)]
        .into_iter()
        .filter_map(|(f, c)| Some((f?, c)))
        .collect();
    let height = rows.len() as f32 * (BAR + BAR_GAP) + BAR_GAP;
    let strip = Rect::from_min_max(
        Pos2::new(cover.left(), cover.bottom() - height),
        cover.right_bottom(),
    );
    let painter = ui.painter();
    painter.rect_filled(
        strip,
        CornerRadius {
            nw: 0,
            ne: 0,
            sw: 8,
            se: 8,
        },
        s.surface_container_high,
    );
    let inner = strip.shrink2(vec2(6.0, 0.0));
    for (n, (fraction, colour)) in rows.into_iter().enumerate() {
        let top = strip.top() + BAR_GAP + n as f32 * (BAR + BAR_GAP);
        let track = Rect::from_min_size(Pos2::new(inner.left(), top), vec2(inner.width(), BAR));
        painter.rect_filled(track, CornerRadius::same(2), s.outline_variant);
        let done = Rect::from_min_size(
            track.min,
            vec2(track.width() * fraction.clamp(0.0, 1.0), BAR),
        );
        painter.rect_filled(done, CornerRadius::same(2), colour);
    }
}

/// A book card: cover, title, author, and the listening and reading bars along the cover's foot.
pub fn book_card(
    ui: &mut Ui,
    width: f32,
    item: &ItemSummary,
    cover: Option<&TextureHandle>,
    bars: Bars,
) -> Response {
    let s = theme::scheme(ui.visuals().dark_mode);
    let size = vec2(width, book_card_height(width));
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let mut label = if item.authors.is_empty() {
        item.title.clone()
    } else {
        format!("{} by {}", item.title, item.authors)
    };
    if !bars.is_empty() {
        label = format!("{label}, {}", bars.describe());
    }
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
    draw_bars(ui, cover_rect, bars);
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

/// The cover's area of a book card drawn at `card` (see [`book_card`]).
pub fn cover_rect(card: Rect) -> Rect {
    Rect::from_min_size(card.min, vec2(card.width(), card.width() * COVER_RATIO))
}

/// A small round ✕ over the top-left corner of a card's cover, with a touch target well
/// beyond the mark. True when pressed. `label` says what it does, for screen readers.
pub fn remove_button(ui: &mut Ui, card: Rect, id: egui::Id, label: &str) -> bool {
    const TARGET: f32 = 44.0;
    const MARK: f32 = 26.0;
    let s = theme::scheme(ui.visuals().dark_mode);
    let target = Rect::from_min_size(card.min, Vec2::splat(TARGET));
    let response = ui.interact(target, id, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let centre = card.min + Vec2::splat(6.0 + MARK / 2.0);
    let hot = response.hovered() || response.has_focus();
    let painter = ui.painter();
    painter.circle_filled(
        centre,
        MARK / 2.0,
        if hot {
            s.primary
        } else {
            s.surface_container_high
        },
    );
    painter.circle_stroke(centre, MARK / 2.0, Stroke::new(1.0, s.outline));
    let ink = if hot { s.on_primary } else { s.on_surface };
    let d = MARK * 0.2;
    for (a, b) in [(vec2(-d, -d), vec2(d, d)), (vec2(-d, d), vec2(d, -d))] {
        painter.line_segment([centre + a, centre + b], Stroke::new(2.0, ink));
    }
    response.on_hover_text(label).clicked()
}

/// A card for an author, series or library: a tinted block with the name and a line below.
pub fn name_card(ui: &mut Ui, width: f32, icon: &str, name: &str, detail: &str) -> Response {
    let s = theme::scheme(ui.visuals().dark_mode);
    let (rect, response) = ui.allocate_exact_size(vec2(width, NAME_CARD_HEIGHT), Sense::click());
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

/// Lay out `count` cards in rows, `min_card` wide at least and `height(width)` tall;
/// `draw(ui, index, width)` draws one. Returns the index of the card that was clicked, if any.
/// `rows` limits how many rows are shown (a shelf shows one).
///
/// The grid takes its full height in the layout, but only the rows that are on screen (and
/// [`OVERSCAN_ROWS`] either side) are drawn, so a library of thousands of books costs the same
/// per frame as one of ten.
pub fn grid(
    ui: &mut Ui,
    count: usize,
    min_card: f32,
    rows: Option<usize>,
    height: impl Fn(f32) -> f32,
    mut draw: impl FnMut(&mut Ui, usize, f32) -> Response,
) -> Option<usize> {
    let (cols, width) = columns(ui.available_width(), min_card);
    let limit = rows.map_or(count, |r| (r * cols).min(count));
    if limit == 0 {
        return None;
    }
    let total_rows = limit.div_ceil(cols);
    let card_h = height(width);
    let stride = card_h + GAP;
    let size = vec2(
        cols as f32 * width + (cols as f32 - 1.0) * GAP,
        total_rows as f32 * stride - GAP,
    );
    let (rect, area) = ui.allocate_exact_size(size, Sense::hover());
    // The same space after the grid as between its rows.
    ui.add_space(GAP - ui.spacing().item_spacing.y);

    let clip = ui.clip_rect();
    let row_at = |y: f32| ((y - rect.top()) / stride).max(0.0);
    let first = (row_at(clip.top()).floor() as usize).saturating_sub(OVERSCAN_ROWS);
    let last = (row_at(clip.bottom()).ceil() as usize + OVERSCAN_ROWS).min(total_rows);
    let mut clicked = None;
    for row in first..last {
        for col in 0..cols {
            let j = row * cols + col;
            if j >= limit {
                break;
            }
            let min = rect.min + vec2(col as f32 * (width + GAP), row as f32 * stride);
            let card = Rect::from_min_size(min, vec2(width, card_h));
            #[cfg(test)]
            DRAWN.with(|d| d.borrow_mut().push(j));
            let response = ui
                .scope_builder(
                    UiBuilder::new().id_salt(area.id.with(j)).max_rect(card),
                    |ui| draw(ui, j, width),
                )
                .inner;
            if response.clicked() {
                clicked = Some(j);
            }
        }
    }
    clicked
}

#[cfg(test)]
thread_local! {
    /// The cards drawn on this thread since [`take_drawn`] was last called.
    static DRAWN: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The indices of the cards drawn since the last call (for tests).
#[cfg(test)]
pub fn take_drawn() -> Vec<usize> {
    DRAWN.with(|d| std::mem::take(&mut *d.borrow_mut()))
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
