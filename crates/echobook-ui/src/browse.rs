//! Browsing one library on a server: books (paged), authors, series, collections and search,
//! and a book's page with its cover, chapters, bookmarks and the Listen / Read buttons.
//!
//! Works for any [`LibrarySource`]; a kind of server that can't list books yet (EchoBook, for
//! now) says so instead of showing an empty list.

use std::sync::Arc;

use echobook_core::source::{
    Bookmark, Browse, Group, ItemDetail, ItemKind, ItemSummary, Library, LibrarySource, Page,
    SearchResults,
};
use echobook_core::task::Task;
use echobook_core::{Error, Result};
use egui::{Button, RichText, TextEdit, TextureHandle, Ui};

use crate::account::{Loadable, error_card};
use crate::library::clock;
use crate::{card, filled_button};

const PER_PAGE: usize = 50;

/// What a book's page asks the app to do.
#[derive(Debug, Clone)]
pub(crate) enum BrowseAction {
    /// Stream (download, then play) the audio, from the server's position.
    Listen(Box<ItemDetail>),
    /// Start listening at this many seconds (a bookmark).
    ListenFrom(Box<ItemDetail>, f64),
    /// Download the ebook and open it.
    Read(Box<ItemDetail>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Books,
    Authors,
    Series,
    Collections,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::Books, Tab::Authors, Tab::Series, Tab::Collections];

    fn label(self) -> &'static str {
        match self {
            Tab::Books => "Books",
            Tab::Authors => "Authors",
            Tab::Series => "Series",
            Tab::Collections => "Collections",
        }
    }
}

fn spawn<T: Send + 'static>(ui: &Ui, job: impl FnOnce() -> T + Send + 'static) -> Task<T> {
    let ctx = ui.ctx().clone();
    Task::spawn(move || ctx.request_repaint(), job)
}

/// One library being browsed.
pub(crate) struct LibraryView {
    pub library: Library,
    source: Arc<dyn LibrarySource>,
    tab: Tab,
    /// Books shown: all of them, or one author's, series' or collection's.
    browse: Browse,
    browse_title: Option<String>,
    items: Vec<ItemSummary>,
    total: usize,
    next_page: usize,
    loading: Option<Task<Result<Page<ItemSummary>>>>,
    items_error: Option<Error>,
    groups: Loadable<Vec<Group>>,
    pub query: String,
    search: Loadable<SearchResults>,
    /// The book whose page is open.
    pub item: Option<ItemView>,
    /// Set when the session ended during a request.
    pub ended: bool,
}

impl LibraryView {
    pub fn new(library: Library, source: Arc<dyn LibrarySource>) -> Self {
        Self {
            library,
            source,
            tab: Tab::Books,
            browse: Browse::All,
            browse_title: None,
            items: Vec::new(),
            total: 0,
            next_page: 0,
            loading: None,
            items_error: None,
            groups: Loadable::Idle,
            query: String::new(),
            search: Loadable::Idle,
            item: None,
            ended: false,
        }
    }

    /// Books loaded so far (for tests).
    #[cfg(test)]
    pub fn items(&self) -> &[ItemSummary] {
        &self.items
    }

    fn load_more(&mut self, ui: &Ui) {
        let (s, lib, browse, page) = (
            self.source.clone(),
            self.library.id.clone(),
            self.browse.clone(),
            self.next_page,
        );
        self.loading = Some(spawn(ui, move || s.items(&lib, &browse, page, PER_PAGE)));
    }

    fn show_books(&mut self, ui: &Ui, browse: Browse, title: Option<String>) {
        self.tab = Tab::Books;
        self.browse = browse;
        self.browse_title = title;
        self.items.clear();
        self.total = 0;
        self.next_page = 0;
        self.items_error = None;
        self.load_more(ui);
    }

    fn poll(&mut self) {
        if let Some(task) = &mut self.loading
            && let Some(result) = task.poll()
        {
            self.loading = None;
            match result {
                Ok(page) => {
                    self.items.extend(page.items);
                    self.total = page.total;
                    self.next_page += 1;
                }
                Err(Error::SignInRequired) => self.ended = true,
                Err(e) => self.items_error = Some(e),
            }
        }
        self.ended |= self.groups.poll();
        self.ended |= self.search.poll();
        if let Some(item) = &mut self.item {
            self.ended |= item.poll();
        }
    }

    /// Draw the library, or the open book. Returns what to do, and whether to go back to the
    /// list of libraries.
    pub fn show(&mut self, ui: &mut Ui, status: Option<&str>) -> (Option<BrowseAction>, bool) {
        self.poll();
        if self.next_page == 0 && self.loading.is_none() && self.items_error.is_none() {
            self.load_more(ui);
        }
        if let Some(item) = &mut self.item {
            let back = ui.button("⬅ Back").on_hover_text("Back to the library");
            if back.clicked() {
                self.item = None;
                return (None, false);
            }
            return (item.show(ui, &self.source, status), false);
        }
        let back = ui
            .button("⬅ Libraries")
            .on_hover_text("Back to your libraries");
        if back.clicked() {
            return (None, true);
        }
        ui.heading(&self.library.name);
        if !self.library.description.is_empty() {
            ui.label(&self.library.description);
        }
        if let Some(access) = &self.library.access {
            ui.label(RichText::new(access).weak());
        }
        if let Some(Error::Unsupported(_)) = &self.items_error {
            card(ui, |ui| {
                ui.label(
                    RichText::new("Browsing the books in this library arrives in the next update.")
                        .weak(),
                );
            });
            return (None, false);
        }

        // Search.
        let mut run_search = false;
        ui.horizontal(|ui| {
            let label = ui.label("Search");
            let field = ui
                .add(
                    TextEdit::singleline(&mut self.query)
                        .hint_text("Title, author or series")
                        .desired_width(240.0),
                )
                .labelled_by(label.id);
            run_search = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Search").clicked() {
                run_search = true;
            }
            if !matches!(self.search, Loadable::Idle) && ui.button("Clear").clicked() {
                self.search = Loadable::Idle;
                self.query.clear();
            }
        });
        if run_search && !self.query.trim().is_empty() {
            let (s, lib, q) = (
                self.source.clone(),
                self.library.id.clone(),
                self.query.clone(),
            );
            self.search.start(ui.ctx(), move || s.search(&lib, &q));
        }
        let mut open: Option<ItemSummary> = None;
        let mut pick: Option<(Browse, String)> = None;
        match &self.search {
            Loadable::Idle => {}
            Loadable::Loading(_) => {
                ui.spinner();
            }
            Loadable::Failed(e) => error_card(ui, &e.to_string()),
            Loadable::Ready(found) => {
                ui.label(RichText::new("Search results").strong());
                if found.items.is_empty() && found.authors.is_empty() && found.series.is_empty() {
                    ui.label("Nothing found.");
                }
                for a in &found.authors {
                    if group_row(ui, "Author", a) {
                        pick = Some((Browse::Author(a.id.clone()), format!("By {}", a.name)));
                    }
                }
                for s in &found.series {
                    if group_row(ui, "Series", s) {
                        pick = Some((Browse::Series(s.id.clone()), s.name.clone()));
                    }
                }
                for item in &found.items {
                    if item_row(ui, item) {
                        open = Some(item.clone());
                    }
                }
                ui.separator();
            }
        }

        // Tabs.
        let mut tab = self.tab;
        ui.horizontal_wrapped(|ui| {
            for t in Tab::ALL {
                ui.selectable_value(&mut tab, t, t.label());
            }
        });
        if tab != self.tab {
            self.tab = tab;
            let (s, lib) = (self.source.clone(), self.library.id.clone());
            match tab {
                Tab::Books => self.show_books(ui, Browse::All, None),
                Tab::Authors => self.groups.start(ui.ctx(), move || s.authors(&lib)),
                Tab::Series => self.groups.start(ui.ctx(), move || s.series(&lib)),
                Tab::Collections => self.groups.start(ui.ctx(), move || s.collections(&lib)),
            }
        }

        if self.tab == Tab::Books {
            if let Some(title) = &self.browse_title {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(title).size(18.0).strong());
                    if ui.button("All books").clicked() {
                        pick = Some((Browse::All, String::new()));
                    }
                });
            }
            for item in &self.items {
                if item_row(ui, item) {
                    open = Some(item.clone());
                }
            }
            if let Some(e) = &self.items_error {
                error_card(ui, &e.to_string());
                if ui.button("Try again").clicked() {
                    self.items_error = None;
                    self.load_more(ui);
                }
            } else if self.loading.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading books…");
                });
            } else if self.items.is_empty() {
                crate::empty_state(ui, "📚", "No books here", "This library has no books yet.");
            } else if self.items.len() < self.total {
                ui.label(
                    RichText::new(format!("{} of {} books", self.items.len(), self.total)).weak(),
                );
                if ui.button("Load more").clicked() {
                    self.load_more(ui);
                }
            }
        } else {
            let kind = match self.tab {
                Tab::Authors => "Author",
                Tab::Series => "Series",
                _ => "Collection",
            };
            match &self.groups {
                Loadable::Idle | Loadable::Loading(_) => {
                    ui.spinner();
                }
                Loadable::Failed(e) => error_card(ui, &e.to_string()),
                Loadable::Ready(list) if list.is_empty() => {
                    ui.label(format!("No {} yet.", self.tab.label().to_lowercase()));
                }
                Loadable::Ready(list) => {
                    for g in list {
                        if group_row(ui, kind, g) {
                            let browse = match self.tab {
                                Tab::Authors => Browse::Author(g.id.clone()),
                                Tab::Series => Browse::Series(g.id.clone()),
                                _ => Browse::Collection(g.id.clone()),
                            };
                            let title = match self.tab {
                                Tab::Authors => format!("By {}", g.name),
                                _ => g.name.clone(),
                            };
                            pick = Some((browse, title));
                        }
                    }
                }
            }
        }

        if let Some((browse, title)) = pick {
            let title = (browse != Browse::All).then_some(title);
            self.show_books(ui, browse, title);
        }
        if let Some(summary) = open {
            self.item = Some(ItemView::new(ui.ctx(), summary, self.source.clone()));
        }
        (None, false)
    }
}

fn kind_badge(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Audiobook => "🎧 Audiobook",
        ItemKind::Ebook => "📖 Ebook",
        ItemKind::Both => "🎧📖 Audiobook and ebook",
    }
}

/// A book in a list; true when it was clicked.
fn item_row(ui: &mut Ui, item: &ItemSummary) -> bool {
    let mut clicked = false;
    card(ui, |ui| {
        let title =
            ui.add(Button::new(RichText::new(&item.title).size(17.0).strong()).frame(false));
        let label = format!("Open {}", item.title);
        title.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        clicked = title.clicked();
        let mut line = Vec::new();
        if !item.authors.is_empty() {
            line.push(item.authors.clone());
        }
        if let Some(s) = &item.series {
            line.push(s.clone());
        }
        if !line.is_empty() {
            ui.label(line.join(" · "));
        }
        let mut meta = vec![kind_badge(item.kind).to_string()];
        if let Some(d) = item.duration_secs.filter(|d| *d > 0.0) {
            meta.push(clock((d * 1000.0) as u64));
        }
        if let Some(f) = &item.ebook_format {
            meta.push(f.to_uppercase());
        }
        ui.label(RichText::new(meta.join(" · ")).weak());
    });
    clicked
}

/// An author, series or collection in a list; true when it was clicked.
fn group_row(ui: &mut Ui, kind: &str, g: &Group) -> bool {
    let mut clicked = false;
    card(ui, |ui| {
        let b = ui.add(Button::new(RichText::new(&g.name).strong()).frame(false));
        let label = format!("{kind}: {}", g.name);
        b.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        clicked = b.clicked();
        let mut meta = vec![kind.to_string()];
        if let Some(n) = g.book_count {
            meta.push(if n == 1 {
                "1 book".into()
            } else {
                format!("{n} books")
            });
        }
        ui.label(RichText::new(meta.join(" · ")).weak());
    });
    clicked
}

/// A book's page.
pub(crate) struct ItemView {
    pub summary: ItemSummary,
    pub detail: Loadable<ItemDetail>,
    bookmarks: Loadable<Vec<Bookmark>>,
    cover: Option<Task<Result<Vec<u8>>>>,
    cover_texture: Option<TextureHandle>,
    removing: Option<Task<Result<()>>>,
    bookmark_error: Option<String>,
}

impl ItemView {
    pub fn new(ctx: &egui::Context, summary: ItemSummary, source: Arc<dyn LibrarySource>) -> Self {
        let mut detail = Loadable::Idle;
        let (s, id) = (source.clone(), summary.id.clone());
        detail.start(ctx, move || s.item(&id));
        let mut bookmarks = Loadable::Idle;
        if summary.kind.has_audio() {
            let (s, id) = (source.clone(), summary.id.clone());
            bookmarks.start(ctx, move || s.bookmarks(&id));
        }
        let cover = summary.has_cover.then(|| {
            let (s, id) = (source, summary.id.clone());
            let ctx = ctx.clone();
            Task::spawn(move || ctx.request_repaint(), move || s.cover(&id))
        });
        Self {
            summary,
            detail,
            bookmarks,
            cover,
            cover_texture: None,
            removing: None,
            bookmark_error: None,
        }
    }

    fn poll(&mut self) -> bool {
        let mut ended = self.detail.poll();
        ended |= self.bookmarks.poll();
        if let Some(task) = &mut self.removing
            && let Some(result) = task.poll()
        {
            self.removing = None;
            match result {
                Ok(()) => {}
                Err(Error::SignInRequired) => ended = true,
                Err(e) => self.bookmark_error = Some(e.to_string()),
            }
        }
        ended
    }

    /// Reload the bookmarks (after one was added elsewhere).
    pub fn reload_bookmarks(&mut self, ctx: &egui::Context, source: &Arc<dyn LibrarySource>) {
        let (s, id) = (source.clone(), self.summary.id.clone());
        self.bookmarks.start(ctx, move || s.bookmarks(&id));
    }

    fn show(
        &mut self,
        ui: &mut Ui,
        source: &Arc<dyn LibrarySource>,
        status: Option<&str>,
    ) -> Option<BrowseAction> {
        if let Some(task) = &mut self.cover
            && let Some(result) = task.poll()
        {
            self.cover = None;
            if let Ok(pic) = result
                .map_err(|e| e.to_string())
                .and_then(|b| echobook_reader::picture::decode(&b).map_err(|e| e.to_string()))
            {
                self.cover_texture = Some(ui.ctx().load_texture(
                    format!("cover-{}", self.summary.id),
                    egui::ColorImage::from_rgba_unmultiplied(
                        [pic.width as usize, pic.height as usize],
                        &pic.rgba,
                    ),
                    egui::TextureOptions::LINEAR,
                ));
            }
        }
        let mut action = None;
        let s = &self.summary;
        ui.horizontal_top(|ui| {
            if let Some(tex) = &self.cover_texture {
                let size = tex.resolution_vec2();
                let scale = (160.0 / size.x.max(1.0)).min(220.0 / size.y.max(1.0));
                ui.add(
                    egui::Image::new(tex)
                        .fit_to_exact_size(size * scale)
                        .alt_text(format!("Cover of {}", s.title)),
                );
            }
            ui.vertical(|ui| {
                ui.heading(&s.title);
                if let Some(sub) = &s.subtitle {
                    ui.label(sub);
                }
                if !s.authors.is_empty() {
                    ui.label(format!("by {}", s.authors));
                }
                if !s.narrators.is_empty() {
                    ui.label(RichText::new(format!("Narrated by {}", s.narrators)).weak());
                }
                if let Some(series) = &s.series {
                    ui.label(RichText::new(series).weak());
                }
                ui.label(RichText::new(kind_badge(s.kind)).weak());
            });
        });

        match &self.detail {
            Loadable::Idle | Loadable::Loading(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading the book…");
                });
            }
            Loadable::Failed(e) => error_card(ui, &e.to_string()),
            Loadable::Ready(d) => {
                card(ui, |ui| {
                    if let Some(p) = &d.progress {
                        let pct = if p.finished {
                            "Finished".to_string()
                        } else if d.summary.kind.has_audio() && p.duration_secs > 0.0 {
                            format!(
                                "{}% listened · {}",
                                (p.progress * 100.0).round(),
                                clock((p.current_secs * 1000.0) as u64)
                            )
                        } else {
                            format!(
                                "{}% read",
                                (p.ebook_progress.unwrap_or(p.progress) * 100.0).round()
                            )
                        };
                        ui.label(pct);
                    }
                    ui.horizontal_wrapped(|ui| {
                        let busy = status.is_some();
                        if !d.tracks.is_empty()
                            && ui
                                .add_enabled_ui(!busy, |ui| filled_button(ui, "▶ Listen"))
                                .inner
                                .clicked()
                        {
                            action = Some(BrowseAction::Listen(Box::new(d.clone())));
                        }
                        if d.ebook.is_some()
                            && ui
                                .add_enabled_ui(!busy, |ui| filled_button(ui, "📖 Read"))
                                .inner
                                .clicked()
                        {
                            action = Some(BrowseAction::Read(Box::new(d.clone())));
                        }
                    });
                    if let Some(status) = status {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(status);
                        });
                    }
                    if d.tracks.is_empty() && d.ebook.is_none() {
                        ui.label("This book has no files EchoBook can open.");
                    }
                });
                if let Some(desc) = &d.description {
                    ui.label(strip_tags(desc));
                }
                let mut facts = Vec::new();
                if let Some(p) = &d.publisher {
                    facts.push(p.clone());
                }
                if let Some(p) = &d.published {
                    facts.push(p.clone());
                }
                if !facts.is_empty() {
                    ui.label(RichText::new(facts.join(" · ")).weak());
                }
                if !d.chapters.is_empty() {
                    ui.collapsing(format!("Chapters ({})", d.chapters.len()), |ui| {
                        for c in &d.chapters {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(clock((c.start_secs * 1000.0) as u64))
                                        .monospace()
                                        .weak(),
                                );
                                ui.label(&c.title);
                            });
                        }
                    });
                }
            }
        }

        if self.summary.kind.has_audio() {
            let detail = self.detail.ready().cloned();
            let mut remove = None;
            ui.collapsing("Bookmarks", |ui| match &self.bookmarks {
                Loadable::Idle | Loadable::Loading(_) => {
                    ui.spinner();
                }
                Loadable::Failed(e) => error_card(ui, &e.to_string()),
                Loadable::Ready(list) if list.is_empty() => {
                    ui.label("No bookmarks. Add one from the player while listening.");
                }
                Loadable::Ready(list) => {
                    for b in list {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(clock((b.time_secs * 1000.0) as u64)).monospace(),
                            );
                            ui.label(&b.title);
                            if let Some(d) = &detail
                                && crate::icon_button(ui, "▶", &format!("Play from {}", b.title))
                                    .clicked()
                            {
                                action = Some(BrowseAction::ListenFrom(
                                    Box::new(d.clone()),
                                    b.time_secs,
                                ));
                            }
                            if crate::icon_button(ui, "🗑", &format!("Delete bookmark {}", b.title))
                                .clicked()
                            {
                                remove = Some(b.time_secs);
                            }
                        });
                    }
                }
            });
            if let Some(e) = &self.bookmark_error {
                error_card(ui, e);
            }
            if let Some(t) = remove {
                if let Loadable::Ready(list) = &mut self.bookmarks {
                    list.retain(|b| b.time_secs != t);
                }
                let (s, id) = (source.clone(), self.summary.id.clone());
                self.removing = Some(spawn(ui, move || s.remove_bookmark(&id, t)));
            }
        }
        action
    }
}

/// Descriptions often come as HTML; show the text.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let text = out
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_lose_their_tags() {
        assert_eq!(
            strip_tags("<p>Breq &amp; <b>Seivarden</b></p>"),
            "Breq & Seivarden"
        );
    }
}
