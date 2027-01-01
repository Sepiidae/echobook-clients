//! The EPUB reader screen: one chapter at a time in a scrolling page, with the table of contents,
//! font size and page colours (light, dark, sepia).
//!
//! Keyboard (desktop): ← → previous/next chapter, Page Up/Page Down or Space to scroll a screen,
//! Ctrl/⌘ + and − for the font size, T for the contents, Esc to close.

use std::collections::HashMap;
use std::path::PathBuf;

use echobook_core::locator::{Position, TextLocator};
use echobook_core::recents::{PageTheme, ReaderPrefs};
use echobook_reader::content::{Block, BlockKind, Chapter, Link, Span};
use echobook_reader::{Epub, picture};
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align, Color32, FontId, Key, Modifiers, Response, RichText, Sense, Stroke, TextureHandle, Ui,
};

use crate::theme::{self, Page};
use crate::{ViewerEvent, icon_button};

/// Normal body text size in points, before the reader's font scale.
const BODY_SIZE: f32 = 18.0;

pub struct EpubView {
    pub path: PathBuf,
    book: Epub,
    chapter: Chapter,
    /// Decoded images of the current chapter (`None`: couldn't be decoded).
    images: HashMap<String, Option<TextureHandle>>,
    /// Where the reader is: the start of the first block on screen.
    pub position: TextLocator,
    /// Scroll to this offset in the current chapter on the next frame.
    scroll_to: Option<usize>,
    show_toc: bool,
    /// A web link waiting for the user to confirm it.
    confirm_url: Option<String>,
    error: Option<String>,
    /// Characters to highlight in the current chapter (read-along).
    pub highlight: Option<(usize, usize)>,
    /// Scroll the highlight into view when it moves.
    pub follow_highlight: bool,
    last_highlight: Option<(usize, usize)>,
    /// The book has its own narration (EPUB 3 Media Overlays).
    pub has_overlays: bool,
    /// Narration is playing along (the app sets this).
    pub listening: bool,
    /// The position last reported with [`ViewerEvent::Moved`].
    reported: TextLocator,
}

impl EpubView {
    pub fn new(path: PathBuf, mut book: Epub, start: Option<TextLocator>) -> Self {
        let start = start
            .filter(|l| l.spine < book.spine.len())
            .unwrap_or_default();
        let (chapter, error) = match book.chapter(start.spine) {
            Ok(c) => (c, None),
            Err(e) => (Chapter::default(), Some(e.to_string())),
        };
        let has_overlays = book.manifest.iter().any(|m| m.media_overlay.is_some());
        Self {
            path,
            book,
            chapter,
            images: HashMap::new(),
            position: start,
            scroll_to: Some(start.offset),
            show_toc: false,
            confirm_url: None,
            error,
            highlight: None,
            follow_highlight: true,
            last_highlight: None,
            has_overlays,
            listening: false,
            reported: start,
        }
    }

    pub fn title(&self) -> &str {
        &self.book.metadata.title
    }

    pub fn book(&mut self) -> &mut Epub {
        &mut self.book
    }

    pub fn chapter(&self) -> &Chapter {
        &self.chapter
    }

    /// Go to a place in the book (loading another chapter if needed).
    pub fn go(&mut self, to: TextLocator) {
        if to.spine >= self.book.spine.len() {
            return;
        }
        if to.spine != self.position.spine || self.chapter.href.is_empty() {
            match self.book.chapter(to.spine) {
                Ok(c) => {
                    self.chapter = c;
                    self.images.clear();
                    self.error = None;
                }
                Err(e) => {
                    self.error = Some(e.to_string());
                    self.chapter = Chapter::default();
                }
            }
            self.highlight = None;
        }
        self.position = to;
        self.scroll_to = Some(to.offset);
        self.show_toc = false;
    }

    fn step_chapter(&mut self, forward: bool) {
        let n = self.book.spine.len();
        let s = self.position.spine;
        let next = if forward { s + 1 } else { s.wrapping_sub(1) };
        if next < n {
            self.go(TextLocator::new(next, 0));
        }
    }

    /// Draw the reader. `prefs` may be changed by the controls here.
    /// Close the contents panel if it's open (the Back button). True if it was.
    pub fn close_panel(&mut self) -> bool {
        std::mem::take(&mut self.show_toc)
    }

    pub fn show(&mut self, ui: &mut Ui, prefs: &mut ReaderPrefs) -> Vec<ViewerEvent> {
        let mut events = Vec::new();
        let page = *theme::page(prefs.theme);
        let s = theme::scheme(ui.visuals().dark_mode);

        let scroll_screens = self.keyboard(ui, prefs, &mut events);

        egui::Panel::top("reader_bar")
            .frame(
                egui::Frame::new()
                    .fill(s.surface_container)
                    .inner_margin(egui::Margin::symmetric(8, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if icon_button(ui, "⬅", "Close the book").clicked() {
                        events.push(ViewerEvent::Close);
                    }
                    let toc = icon_button(ui, "☰", "Table of contents (T)");
                    if toc.clicked() {
                        self.show_toc = !self.show_toc;
                    }
                    if icon_button(ui, "A−", "Smaller text (Ctrl −)").clicked() {
                        *prefs = prefs.with_font_scale(prefs.font_scale - 0.1);
                    }
                    if icon_button(ui, "A+", "Larger text (Ctrl +)").clicked() {
                        *prefs = prefs.with_font_scale(prefs.font_scale + 0.1);
                    }
                    if self.has_overlays
                        && !self.listening
                        && icon_button(ui, "🎧", "Listen along with the book's narration").clicked()
                    {
                        events.push(ViewerEvent::ListenAlong);
                    }
                    for (theme, label) in [
                        (PageTheme::Light, "Light"),
                        (PageTheme::Dark, "Dark"),
                        (PageTheme::Sepia, "Sepia"),
                    ] {
                        ui.selectable_value(&mut prefs.theme, theme, label)
                            .on_hover_text(format!("{label} pages"));
                    }
                });
                ui.label(RichText::new(self.heading()).strong());
            });

        egui::Panel::bottom("reader_nav")
            .frame(
                egui::Frame::new()
                    .fill(s.surface_container)
                    .inner_margin(egui::Margin::symmetric(8, 4)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let n = self.book.spine.len();
                    let p = self.position.spine;
                    // A phone has room for arrows only; the buttons keep their names for screen
                    // readers.
                    let narrow = ui.available_width() < 480.0;
                    let chapter_button = |ui: &mut Ui, enabled: bool, forward: bool| {
                        let (short, long, name, hint) = if forward {
                            ("▶", "Next ▶", "Next chapter", "Next chapter (→)")
                        } else {
                            (
                                "◀",
                                "◀ Previous",
                                "Previous chapter",
                                "Previous chapter (←)",
                            )
                        };
                        let r = ui
                            .add_enabled(
                                enabled,
                                egui::Button::new(if narrow { short } else { long }),
                            )
                            .on_hover_text(hint);
                        r.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, enabled, name)
                        });
                        r.clicked()
                    };
                    if chapter_button(ui, p > 0, false) {
                        self.step_chapter(false);
                    }
                    let progress = self.position.progression(self.chapter.chars);
                    let text = format!("Chapter {} of {n} · {:.0}%", p + 1, progress * 100.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if chapter_button(ui, p + 1 < n, true) {
                            self.step_chapter(true);
                        }
                        ui.with_layout(
                            egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                            |ui| ui.add(egui::Label::new(text).truncate()),
                        );
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(page.background)
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ui, |ui| {
                if self.show_toc {
                    self.toc(ui, &page);
                } else {
                    self.page(ui, prefs, &page, scroll_screens, &mut events);
                }
            });

        if let Some(url) = self.confirm_url.clone() {
            let mut open = true;
            egui::Window::new("Open a web link?")
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    ui.label("This link leaves the book and opens in your browser:");
                    ui.label(RichText::new(&url).monospace());
                    ui.horizontal(|ui| {
                        if ui.button("Open").clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(&url));
                            self.confirm_url = None;
                        }
                        if ui.button("Cancel").clicked() {
                            self.confirm_url = None;
                        }
                    });
                });
            if !open {
                self.confirm_url = None;
            }
        }

        if self.position != self.reported {
            self.reported = self.position;
            events.push(ViewerEvent::Moved(Position::Text(self.position)));
        }
        events
    }

    fn heading(&self) -> String {
        let chapter = self
            .chapter
            .title
            .clone()
            .or_else(|| {
                self.book
                    .toc
                    .iter()
                    .rev()
                    .find(|t| t.spine == Some(self.position.spine))
                    .map(|t| t.title.clone())
            })
            .unwrap_or_default();
        if chapter.is_empty() || chapter == self.book.metadata.title {
            self.book.metadata.title.clone()
        } else {
            format!("{} · {chapter}", self.book.metadata.title)
        }
    }

    /// Keyboard shortcuts. Returns how many screens to scroll (±1) if asked.
    fn keyboard(
        &mut self,
        ui: &mut Ui,
        prefs: &mut ReaderPrefs,
        events: &mut Vec<ViewerEvent>,
    ) -> f32 {
        if ui.ctx().egui_wants_keyboard_input() {
            return 0.0;
        }
        let mut scroll = 0.0;
        ui.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                if self.show_toc {
                    self.show_toc = false;
                } else {
                    events.push(ViewerEvent::Close);
                }
            }
            if i.consume_key(Modifiers::NONE, Key::T) {
                self.show_toc = !self.show_toc;
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowRight) {
                self.step_chapter(true);
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                self.step_chapter(false);
            }
            if i.consume_key(Modifiers::NONE, Key::PageDown)
                || i.consume_key(Modifiers::NONE, Key::Space)
            {
                scroll = 1.0;
            }
            if i.consume_key(Modifiers::NONE, Key::PageUp)
                || i.consume_key(Modifiers::SHIFT, Key::Space)
            {
                scroll = -1.0;
            }
            if i.consume_key(Modifiers::COMMAND, Key::Plus)
                || i.consume_key(Modifiers::COMMAND, Key::Equals)
            {
                *prefs = prefs.with_font_scale(prefs.font_scale + 0.1);
            }
            if i.consume_key(Modifiers::COMMAND, Key::Minus) {
                *prefs = prefs.with_font_scale(prefs.font_scale - 0.1);
            }
        });
        scroll
    }

    fn toc(&mut self, ui: &mut Ui, page: &Page) {
        ui.label(
            RichText::new("Contents")
                .size(22.0)
                .strong()
                .color(page.strong),
        );
        let mut go = None;
        egui::ScrollArea::vertical().id_salt("toc").show(ui, |ui| {
            if self.book.toc.is_empty() {
                ui.label(RichText::new("This book has no table of contents.").color(page.muted));
                for i in 0..self.book.spine.len() {
                    if ui
                        .link(RichText::new(format!("Chapter {}", i + 1)).color(page.link))
                        .clicked()
                    {
                        go = Some(TextLocator::new(i, 0));
                    }
                }
            }
            for (i, entry) in self.book.toc.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.add_space(entry.depth as f32 * 20.0);
                    let current = entry.spine == Some(self.position.spine);
                    let mut text = RichText::new(&entry.title).color(page.link);
                    if current {
                        text = text.strong();
                    }
                    if ui.link(text).clicked() {
                        go = Some(TextLocator::new(usize::MAX, i));
                    }
                });
            }
        });
        if let Some(target) = go {
            let target = if target.spine == usize::MAX {
                let entry = self.book.toc[target.offset].clone();
                self.book.resolve_toc(&entry)
            } else {
                Some(target)
            };
            if let Some(t) = target {
                self.go(t);
            }
        }
    }

    fn page(
        &mut self,
        ui: &mut Ui,
        prefs: &ReaderPrefs,
        page: &Page,
        scroll_screens: f32,
        events: &mut Vec<ViewerEvent>,
    ) {
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
            return;
        }
        let size = BODY_SIZE * prefs.font_scale;
        // Follow read-along: scroll when the highlighted sentence changes.
        if self.follow_highlight
            && self.highlight.is_some()
            && self.highlight != self.last_highlight
            && self.scroll_to.is_none()
        {
            self.scroll_to = self.highlight.map(|h| h.0);
        }
        self.last_highlight = self.highlight;

        let target_block = self.scroll_to.and_then(|o| self.chapter.block_at(o));
        let mut first_visible = None;
        let mut link_clicked: Option<Link> = None;
        let mut tapped = None;
        let spine = self.position.spine;
        let ctx = ui.ctx().clone();

        let EpubView {
            book,
            chapter,
            images,
            highlight,
            ..
        } = self;
        egui::ScrollArea::vertical()
            .id_salt(("chapter", spine))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if scroll_screens != 0.0 {
                    ui.scroll_with_delta(egui::vec2(
                        0.0,
                        -scroll_screens * ui.clip_rect().height() * 0.9,
                    ));
                }
                let width = ui.available_width().min(size * 38.0);
                let margin = ((ui.available_width() - width) / 2.0).max(0.0);
                ui.horizontal(|ui| {
                    ui.add_space(margin);
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing.y = size * 0.6;
                        let clip_top = ui.clip_rect().top();
                        for (i, block) in chapter.blocks.iter().enumerate() {
                            let (response, clicked) = match &block.kind {
                                BlockKind::Image { src, alt } => {
                                    let tex = images.entry(src.clone()).or_insert_with(|| {
                                        let bytes = book.resource(src).ok()?;
                                        let pic = picture::decode(&bytes).ok()?;
                                        Some(ctx.load_texture(
                                            src.clone(),
                                            egui::ColorImage::from_rgba_unmultiplied(
                                                [pic.width as usize, pic.height as usize],
                                                &pic.rgba,
                                            ),
                                            egui::TextureOptions::LINEAR,
                                        ))
                                    });
                                    (image_block(ui, tex.as_ref(), alt, page), None)
                                }
                                BlockKind::Rule => {
                                    let r = ui.separator();
                                    (r, None)
                                }
                                _ => text_block(ui, block, page, size, *highlight),
                            };
                            if Some(i) == target_block {
                                ui.scroll_to_rect(response.rect, Some(Align::TOP));
                            }
                            if first_visible.is_none() && response.rect.bottom() > clip_top + 1.0 {
                                first_visible = Some(block.start);
                            }
                            if let Some(local) = clicked {
                                match link_at(&block.spans, local) {
                                    Some(link) => link_clicked = Some(link.clone()),
                                    None => tapped = Some(block.start + local),
                                }
                            }
                        }
                        ui.add_space(size * 2.0);
                    });
                });
            });

        if self.scroll_to.take().is_none()
            && let Some(offset) = first_visible
        {
            self.position = TextLocator::new(spine, offset);
        }
        if let Some(offset) = tapped {
            events.push(ViewerEvent::Tapped(Position::Text(TextLocator::new(
                spine, offset,
            ))));
        }
        match link_clicked {
            Some(Link::External(url)) => self.confirm_url = Some(url),
            Some(link) => {
                if let Some(to) = self.book.resolve_link(spine, &link) {
                    self.go(to);
                }
            }
            None => {}
        }
    }
}

/// The link under character `local` of a block, if any.
fn link_at(spans: &[Span], local: usize) -> Option<&Link> {
    let mut at = 0;
    for s in spans {
        let n = s.text.chars().count();
        if local < at + n {
            return s.link.as_ref();
        }
        at += n;
    }
    None
}

fn image_block(ui: &mut Ui, tex: Option<&TextureHandle>, alt: &str, page: &Page) -> Response {
    match tex {
        Some(tex) => {
            let [w, h] = tex.resolution().map(|v| v as f32);
            let scale = (ui.available_width() / w).min(1.0);
            let label = if alt.is_empty() { "Picture" } else { alt };
            ui.vertical_centered(|ui| {
                ui.add(
                    egui::Image::from_texture(tex)
                        .fit_to_exact_size(egui::vec2(w * scale, h * scale))
                        .alt_text(label),
                )
            })
            .inner
        }
        None => ui.label(
            RichText::new(format!(
                "[picture{}]",
                if alt.is_empty() {
                    String::new()
                } else {
                    format!(": {alt}")
                }
            ))
            .color(page.muted)
            .italics(),
        ),
    }
}

/// Lay out and draw one block of text. Returns its response and, if it was clicked, the
/// character index that was clicked inside the block.
fn text_block(
    ui: &mut Ui,
    block: &Block,
    page: &Page,
    size: f32,
    highlight: Option<(usize, usize)>,
) -> (Response, Option<usize>) {
    let (scale, indent, bullet) = match block.kind {
        BlockKind::Heading(1) => (1.6, 0.0, None),
        BlockKind::Heading(2) => (1.4, 0.0, None),
        BlockKind::Heading(3) => (1.25, 0.0, None),
        BlockKind::Heading(_) => (1.1, 0.0, None),
        BlockKind::Quote => (1.0, size * 1.5, None),
        BlockKind::ListItem => (1.0, size * 0.5, Some("•")),
        _ => (1.0, 0.0, None),
    };
    let font = size * scale;
    let local_hl = highlight.and_then(|(s, e)| {
        let (s, e) = (s.max(block.start), e.min(block.end()));
        (s < e).then(|| (s - block.start, e - block.start))
    });
    let mut job = block_job(block, page, font, local_hl);
    let inner = ui.horizontal_top(|ui| {
        if indent > 0.0 {
            ui.add_space(indent);
        }
        if let Some(b) = bullet {
            ui.label(RichText::new(b).size(font).color(page.text));
        }
        job.wrap.max_width = ui.available_width();
        let galley = ui.painter().layout_job(job);
        let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::click());
        ui.painter().galley(rect.min, galley.clone(), page.text);
        let text = galley.text().to_string();
        let role = if matches!(block.kind, BlockKind::Heading(_)) {
            egui::Role::Heading
        } else {
            egui::Role::Paragraph
        };
        response.widget_info(|| egui::WidgetInfo::labeled(role, true, &text));
        let index_at = |pos: egui::Pos2| galley.cursor_from_pos(pos - rect.min).index.0;
        if let Some(pos) = response.hover_pos()
            && link_at(&block.spans, index_at(pos)).is_some()
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let clicked = response
            .clicked()
            .then(|| response.interact_pointer_pos())
            .flatten()
            .map(index_at);
        (response, clicked)
    });
    inner.inner
}

/// A layout job for a block's spans, with the highlighted characters (block-local) marked.
fn block_job(
    block: &Block,
    page: &Page,
    size: f32,
    highlight: Option<(usize, usize)>,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let heading = matches!(block.kind, BlockKind::Heading(_));
    let mut at = 0usize;
    for span in &block.spans {
        let st = span.style;
        let mut format = TextFormat {
            font_id: if st.code {
                FontId::monospace(size * 0.9)
            } else {
                FontId::proportional(if st.small { size * 0.7 } else { size })
            },
            color: if span.link.is_some() {
                page.link
            } else if st.bold || heading {
                page.strong
            } else {
                page.text
            },
            italics: st.italic || matches!(block.kind, BlockKind::Quote),
            line_height: Some(size * 1.5),
            ..Default::default()
        };
        if span.link.is_some() || st.underline {
            format.underline = Stroke::new(1.0, format.color);
        }
        if st.strike {
            format.strikethrough = Stroke::new(1.0, format.color);
        }
        // Split the span where the highlight starts and ends.
        let n = span.text.chars().count();
        let mut cuts = vec![0, n];
        if let Some((hs, he)) = highlight {
            for c in [hs, he] {
                if c > at && c < at + n {
                    cuts.push(c - at);
                }
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        let chars: Vec<char> = span.text.chars().collect();
        for w in cuts.windows(2) {
            let piece: String = chars[w[0]..w[1]].iter().collect();
            let mut f = format.clone();
            if let Some((hs, he)) = highlight
                && at + w[0] >= hs
                && at + w[1] <= he
            {
                f.background = page.highlight;
            } else {
                f.background = Color32::TRANSPARENT;
            }
            job.append(&piece, 0.0, f);
        }
        at += n;
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use echobook_reader::content::Style;

    fn span(text: &str, link: Option<Link>) -> Span {
        Span {
            text: text.into(),
            style: Style::default(),
            link,
        }
    }

    #[test]
    fn links_and_highlights_map_to_characters() {
        let link = Link::External("https://example.com".into());
        let spans = vec![
            span("abc ", None),
            span("link", Some(link.clone())),
            span("!", None),
        ];
        assert_eq!(link_at(&spans, 0), None);
        assert_eq!(link_at(&spans, 4), Some(&link));
        assert_eq!(link_at(&spans, 7), Some(&link));
        assert_eq!(link_at(&spans, 8), None);
        let block = Block {
            kind: BlockKind::Paragraph,
            spans,
            start: 10,
            len: 9,
        };
        let job = block_job(&block, &theme::PAGE_LIGHT, 18.0, Some((2, 6)));
        assert_eq!(job.text, "abc link!");
        let lit: String = job
            .sections
            .iter()
            .filter(|s| s.format.background == theme::PAGE_LIGHT.highlight)
            .map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(lit, "c li");
    }
}
