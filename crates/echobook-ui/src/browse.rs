//! Browsing one library on a server, as shelves and grids of covers: recently added, authors,
//! series and every book; an author's books grouped by series; a series in order; search; and
//! a book's page with its cover, details, progress, Listen / Read, download for offline,
//! chapters and bookmarks.
//!
//! Works for any [`LibrarySource`]. What a kind of server can't do ([`Error::Unsupported`]) is
//! left out instead of showing an error.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use echobook_core::source::{
    Annotation, Bookmark, Browse, Group, ItemDetail, ItemKind, ItemSummary, Library, LibrarySource,
    Page, Place, SearchResults,
};
use echobook_core::task::Task;
use echobook_core::{Error, Result};
use egui::{RichText, TextEdit, Ui};

use crate::account::{Loadable, error_card};
use crate::library::clock;
use crate::shelf::{self, CoverCache};
use crate::{card, filled_button};

const PER_PAGE: usize = 60;
/// Books on a library's "Recently added" shelf.
const RECENT: usize = 24;
/// Author and series cards are narrower than a cover needs.
const MIN_NAME_CARD: f32 = 150.0;

/// What a book's page asks the app to do.
#[derive(Debug, Clone)]
pub(crate) enum BrowseAction {
    /// Stream (download, then play) the audio, from the server's position.
    Listen(Box<ItemDetail>),
    /// Start listening at this many seconds (a bookmark).
    ListenFrom(Box<ItemDetail>, f64),
    /// Download the ebook and open it.
    Read(Box<ItemDetail>),
    /// Keep every file of the book on this device.
    Download(Box<ItemDetail>),
    /// Delete the offline copy of this book (by item id).
    RemoveDownload(String),
    /// Download the ebook if needed, and open it at a bookmark or highlight.
    ReadAt(Box<ItemDetail>, Place),
}

/// Which of this account's books are on the device, or on their way.
#[derive(Debug, Default)]
pub(crate) struct Offline {
    /// Item id → what the download is doing ("Downloading 3 of 10 files").
    pub downloading: HashMap<String, String>,
    /// Items whose every file is downloaded.
    pub saved: HashSet<String>,
}

fn spawn<T: Send + 'static>(ui: &Ui, job: impl FnOnce() -> T + Send + 'static) -> Task<T> {
    let ctx = ui.ctx().clone();
    Task::spawn(move || ctx.request_repaint(), job)
}

/// Books loaded a page at a time.
struct BookList {
    browse: Browse,
    items: Vec<ItemSummary>,
    total: usize,
    next_page: usize,
    loading: Option<Task<Result<Page<ItemSummary>>>>,
    error: Option<Error>,
    /// The books grouped by series (for an author's page), and how many books that was for,
    /// so the grouping isn't redone every frame.
    by_series: Option<(usize, SeriesGroups)>,
}

type SeriesGroups = Vec<(Option<String>, Vec<ItemSummary>)>;

impl BookList {
    fn new(browse: Browse) -> Self {
        Self {
            browse,
            items: Vec::new(),
            total: 0,
            next_page: 0,
            loading: None,
            error: None,
            by_series: None,
        }
    }

    /// [`by_series`] of the books loaded so far, worked out again only when more arrive.
    fn series_groups(&mut self) -> &SeriesGroups {
        if self.by_series.as_ref().map(|(n, _)| *n) != Some(self.items.len()) {
            self.by_series = Some((self.items.len(), by_series(&self.items)));
        }
        &self.by_series.as_ref().expect("just set").1
    }

    fn more(&self) -> bool {
        self.next_page == 0 || self.items.len() < self.total
    }

    fn load_more(&mut self, ui: &Ui, source: &Arc<dyn LibrarySource>, library: &str) {
        if self.loading.is_some() || self.error.is_some() || !self.more() {
            return;
        }
        let (s, lib, browse, page) = (
            source.clone(),
            library.to_string(),
            self.browse.clone(),
            self.next_page,
        );
        self.loading = Some(spawn(ui, move || s.items(&lib, &browse, page, PER_PAGE)));
    }

    /// Pick up a page. True if the session has ended.
    fn poll(&mut self) -> bool {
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
                Err(Error::SignInRequired) => return true,
                Err(e) => self.error = Some(e),
            }
        }
        false
    }

    /// The loading line, an error, or the "Load more" button under a list.
    fn footer(&mut self, ui: &mut Ui, source: &Arc<dyn LibrarySource>, library: &str) {
        if let Some(e) = &self.error {
            if matches!(e, Error::Unsupported(_)) {
                ui.label(RichText::new(e.to_string()).weak());
                return;
            }
            error_card(ui, &e.to_string());
            if ui.button("Try again").clicked() {
                self.error = None;
                self.load_more(ui, source, library);
            }
        } else if self.loading.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Loading books…");
            });
        } else if self.items.is_empty() {
            crate::empty_state(ui, "📚", "No books here", "There are no books here yet.");
        } else if self.items.len() < self.total {
            ui.label(RichText::new(format!("{} of {} books", self.items.len(), self.total)).weak());
            let more = ui.button("Load more");
            // Load the next page on its own once the button scrolls into view.
            if more.clicked() || ui.is_rect_visible(more.rect) {
                self.load_more(ui, source, library);
            }
        }
    }
}

/// A grid of book cards; returns the book that was clicked.
pub(crate) fn book_grid(
    ui: &mut Ui,
    items: &[ItemSummary],
    covers: &mut CoverCache,
    source: &Arc<dyn LibrarySource>,
    rows: Option<usize>,
    progress: &dyn Fn(&ItemSummary) -> shelf::Bars,
) -> Option<ItemSummary> {
    let ctx = ui.ctx().clone();
    shelf::grid(
        ui,
        items.len(),
        shelf::MIN_CARD,
        rows,
        shelf::book_card_height,
        |ui, i, w| {
            let item = &items[i];
            let tex = covers.get(&ctx, source, item);
            shelf::book_card(ui, w, item, tex.as_ref(), progress(item))
        },
    )
    .map(|i| items[i].clone())
}

/// A grid of author, series or collection cards; returns the one that was clicked.
fn group_grid(ui: &mut Ui, icon: &str, groups: &[Group], rows: Option<usize>) -> Option<Group> {
    shelf::grid(
        ui,
        groups.len(),
        MIN_NAME_CARD,
        rows,
        |_| shelf::NAME_CARD_HEIGHT,
        |ui, i, w| {
            let g = &groups[i];
            shelf::name_card(ui, w, icon, &g.name, &book_count(g.book_count))
        },
    )
    .map(|i| groups[i].clone())
}

fn book_count(n: Option<usize>) -> String {
    match n {
        Some(1) => "1 book".into(),
        Some(n) => format!("{n} books"),
        None => String::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GroupKind {
    Authors,
    Series,
    Collections,
}

impl GroupKind {
    fn title(self) -> &'static str {
        match self {
            GroupKind::Authors => "Authors",
            GroupKind::Series => "Series",
            GroupKind::Collections => "Collections",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            GroupKind::Authors => "👤",
            GroupKind::Series => "📚",
            GroupKind::Collections => "🗂",
        }
    }

    fn browse(self, g: &Group) -> (Browse, String) {
        match self {
            GroupKind::Authors => (Browse::Author(g.id.clone()), g.name.clone()),
            GroupKind::Series => (Browse::Series(g.id.clone()), g.name.clone()),
            GroupKind::Collections => (Browse::Collection(g.id.clone()), g.name.clone()),
        }
    }
}

/// One screen inside a library; the library keeps a stack of them for Back.
enum Screen {
    /// Every author, series or collection.
    Groups(GroupKind),
    /// An author's books, grouped by series, or a series in order.
    Books {
        list: BookList,
        title: String,
    },
    /// A list already loaded (the whole "Recently added" shelf).
    Items {
        title: String,
        items: Vec<ItemSummary>,
    },
    Search(Loadable<SearchResults>),
    Book(Box<ItemView>),
}

/// One library being browsed.
pub(crate) struct LibraryView {
    pub library: Library,
    source: Arc<dyn LibrarySource>,
    stack: Vec<Screen>,
    /// Opened from the account's home to show one book: Back from it leaves the library.
    book_only: bool,
    all: BookList,
    recent: Loadable<Vec<ItemSummary>>,
    authors: Loadable<Vec<Group>>,
    series: Loadable<Vec<Group>>,
    collections: Loadable<Vec<Group>>,
    pub query: String,
    /// Set when the session ended during a request.
    pub ended: bool,
}

impl LibraryView {
    pub fn new(library: Library, source: Arc<dyn LibrarySource>) -> Self {
        Self {
            library,
            source,
            stack: Vec::new(),
            book_only: false,
            all: BookList::new(Browse::All),
            recent: Loadable::Idle,
            authors: Loadable::Idle,
            series: Loadable::Idle,
            collections: Loadable::Idle,
            query: String::new(),
            ended: false,
        }
    }

    /// Open straight onto one book's page (from a shelf on the account's home).
    pub fn for_item(
        ctx: &egui::Context,
        library: Library,
        source: Arc<dyn LibrarySource>,
        item: ItemSummary,
    ) -> Self {
        let mut view = Self::new(library, source.clone());
        view.book_only = true;
        view.stack
            .push(Screen::Book(Box::new(ItemView::new(ctx, item, source))));
        view
    }

    /// Books loaded so far (for tests).
    #[cfg(test)]
    pub fn items(&self) -> &[ItemSummary] {
        &self.all.items
    }

    /// The book whose page is open, if one is.
    pub fn item_mut(&mut self) -> Option<&mut ItemView> {
        match self.stack.last_mut() {
            Some(Screen::Book(v)) => Some(v),
            _ => None,
        }
    }

    /// The book whose page is open, if one is.
    #[cfg(test)]
    pub fn item(&self) -> Option<&ItemView> {
        match self.stack.last() {
            Some(Screen::Book(v)) => Some(v),
            _ => None,
        }
    }

    /// Open a book's page.
    pub fn open_item(&mut self, ctx: &egui::Context, item: ItemSummary) {
        self.stack.push(Screen::Book(Box::new(ItemView::new(
            ctx,
            item,
            self.source.clone(),
        ))));
    }

    /// Go back one screen. False when there is nothing to go back to inside the library.
    pub fn back(&mut self) -> bool {
        if self.stack.pop().is_some() {
            !(self.book_only && self.stack.is_empty())
        } else {
            false
        }
    }

    fn start_home(&mut self, ui: &Ui) {
        let ctx = ui.ctx().clone();
        if matches!(self.recent, Loadable::Idle) {
            let (s, lib) = (self.source.clone(), self.library.id.clone());
            self.recent
                .start(&ctx, move || s.recent_items(&lib, RECENT));
        }
        if matches!(self.authors, Loadable::Idle) {
            let (s, lib) = (self.source.clone(), self.library.id.clone());
            self.authors.start(&ctx, move || s.authors(&lib));
        }
        if matches!(self.series, Loadable::Idle) {
            let (s, lib) = (self.source.clone(), self.library.id.clone());
            self.series.start(&ctx, move || s.series(&lib));
        }
        if matches!(self.collections, Loadable::Idle) {
            let (s, lib) = (self.source.clone(), self.library.id.clone());
            self.collections.start(&ctx, move || s.collections(&lib));
        }
        self.all.load_more(ui, &self.source, &self.library.id);
    }

    fn poll(&mut self) {
        self.ended |= self.all.poll();
        self.ended |= self.recent.poll();
        self.ended |= self.authors.poll();
        self.ended |= self.series.poll();
        self.ended |= self.collections.poll();
        for screen in &mut self.stack {
            self.ended |= match screen {
                Screen::Books { list, .. } => list.poll(),
                Screen::Search(s) => s.poll(),
                Screen::Book(v) => v.poll(),
                _ => false,
            };
        }
    }

    fn open_book(&mut self, ui: &Ui, item: ItemSummary) {
        self.open_item(ui.ctx(), item);
    }

    /// Draw the library, or the screen open in it. Returns what to do, and whether to go back
    /// to the account's home.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        covers: &mut CoverCache,
        status: Option<&str>,
        offline: &Offline,
    ) -> (Option<BrowseAction>, bool) {
        self.poll();
        let back_label = if self.stack.is_empty() || (self.book_only && self.stack.len() == 1) {
            "⬅ Home"
        } else {
            "⬅ Back"
        };
        if ui.button(back_label).on_hover_text("Go back").clicked() {
            return (None, !self.back());
        }
        let source = self.source.clone();
        let lib = self.library.id.clone();
        let mut open: Option<ItemSummary> = None;
        let mut push: Option<Screen> = None;
        let mut action = None;
        match self.stack.last_mut() {
            None => {
                self.start_home(ui);
                return (self.home(ui, covers), false);
            }
            Some(Screen::Book(view)) => {
                action = view.show(ui, &source, covers, status, offline);
            }
            Some(Screen::Groups(kind)) => {
                let kind = *kind;
                ui.heading(kind.title());
                let list = match kind {
                    GroupKind::Authors => &self.authors,
                    GroupKind::Series => &self.series,
                    GroupKind::Collections => &self.collections,
                };
                match list {
                    Loadable::Idle | Loadable::Loading(_) => {
                        ui.spinner();
                    }
                    Loadable::Failed(e) => error_card(ui, &e.to_string()),
                    Loadable::Ready(groups) if groups.is_empty() => {
                        ui.label(format!("No {} yet.", kind.title().to_lowercase()));
                    }
                    Loadable::Ready(groups) => {
                        if let Some(g) = group_grid(ui, kind.icon(), groups, None) {
                            let (browse, title) = kind.browse(&g);
                            push = Some(Screen::Books {
                                list: BookList::new(browse),
                                title,
                            });
                        }
                    }
                }
            }
            Some(Screen::Books { list, title }) => {
                ui.heading(title.as_str());
                // An author or series has few enough books to load them all.
                list.load_more(ui, &source, &lib);
                if matches!(list.browse, Browse::Author(_)) {
                    for (series, books) in list.series_groups() {
                        let heading = series.as_deref().unwrap_or("Other books");
                        ui.label(RichText::new(heading).size(18.0).strong());
                        if let Some(item) =
                            book_grid(ui, books, covers, &source, None, &|_| shelf::Bars::NONE)
                        {
                            open = Some(item);
                        }
                    }
                } else if let Some(item) =
                    book_grid(ui, &list.items, covers, &source, None, &|_| {
                        shelf::Bars::NONE
                    })
                {
                    open = Some(item);
                }
                list.footer(ui, &source, &lib);
            }
            Some(Screen::Items { title, items }) => {
                ui.heading(title.as_str());
                if let Some(item) =
                    book_grid(ui, items, covers, &source, None, &|_| shelf::Bars::NONE)
                {
                    open = Some(item);
                }
            }
            Some(Screen::Search(results)) => {
                ui.heading(format!("Search: {}", self.query.trim()));
                match results {
                    Loadable::Idle | Loadable::Loading(_) => {
                        ui.spinner();
                    }
                    Loadable::Failed(e) => error_card(ui, &e.to_string()),
                    Loadable::Ready(found) => {
                        if found.items.is_empty()
                            && found.authors.is_empty()
                            && found.series.is_empty()
                        {
                            ui.label("Nothing found.");
                        }
                        for (kind, groups) in [
                            (GroupKind::Authors, &found.authors),
                            (GroupKind::Series, &found.series),
                        ] {
                            if groups.is_empty() {
                                continue;
                            }
                            ui.label(RichText::new(kind.title()).size(18.0).strong());
                            if let Some(g) = group_grid(ui, kind.icon(), groups, None) {
                                let (browse, title) = kind.browse(&g);
                                push = Some(Screen::Books {
                                    list: BookList::new(browse),
                                    title,
                                });
                            }
                        }
                        if !found.items.is_empty() {
                            ui.label(RichText::new("Books").size(18.0).strong());
                            if let Some(item) =
                                book_grid(ui, &found.items, covers, &source, None, &|_| {
                                    shelf::Bars::NONE
                                })
                            {
                                open = Some(item);
                            }
                        }
                    }
                }
            }
        }
        if let Some(screen) = push {
            self.stack.push(screen);
        }
        if let Some(item) = open {
            self.open_book(ui, item);
        }
        (action, false)
    }

    /// The library's shelves.
    fn home(&mut self, ui: &mut Ui, covers: &mut CoverCache) -> Option<BrowseAction> {
        let source = self.source.clone();
        ui.heading(&self.library.name);
        if !self.library.description.is_empty() {
            ui.label(&self.library.description);
        }
        if let Some(access) = &self.library.access {
            ui.label(RichText::new(access).weak());
        }
        if let Some(Error::Unsupported(what)) = &self.all.error {
            card(ui, |ui| {
                ui.label(RichText::new(format!("This server doesn't support {what}.")).weak());
            });
            return None;
        }

        // Search.
        let mut run_search = false;
        ui.horizontal(|ui| {
            let label = ui.label("Search");
            let width = (ui.available_width() - 100.0).clamp(80.0, 360.0);
            let field = ui
                .add(
                    TextEdit::singleline(&mut self.query)
                        .hint_text("Title, author or series")
                        .desired_width(width),
                )
                .labelled_by(label.id);
            run_search = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if crate::icon_button(ui, "🔍", "Search").clicked() {
                run_search = true;
            }
        });
        let mut push = None;
        if run_search && !self.query.trim().is_empty() {
            let (s, lib, q) = (source.clone(), self.library.id.clone(), self.query.clone());
            let mut results = Loadable::Idle;
            results.start(ui.ctx(), move || s.search(&lib, &q));
            push = Some(Screen::Search(results));
        }
        let mut open = None;

        // Recently added.
        if let Loadable::Ready(items) = &self.recent
            && !items.is_empty()
        {
            ui.add_space(8.0);
            let more = items.len() > shelf::per_row(ui, shelf::MIN_CARD);
            if shelf::shelf_heading(ui, "Recently added", more) {
                push = Some(Screen::Items {
                    title: "Recently added".into(),
                    items: items.clone(),
                });
            }
            open = open.or(book_grid(ui, items, covers, &source, Some(1), &|_| {
                shelf::Bars::NONE
            }));
        }

        // Authors, series and collections, a row of each.
        for kind in [
            GroupKind::Authors,
            GroupKind::Series,
            GroupKind::Collections,
        ] {
            let list = match kind {
                GroupKind::Authors => &self.authors,
                GroupKind::Series => &self.series,
                GroupKind::Collections => &self.collections,
            };
            let Loadable::Ready(groups) = list else {
                continue;
            };
            if groups.is_empty() {
                continue;
            }
            ui.add_space(8.0);
            let more = groups.len() > shelf::per_row(ui, MIN_NAME_CARD);
            if shelf::shelf_heading(ui, kind.title(), more) {
                push = Some(Screen::Groups(kind));
            }
            if let Some(g) = group_grid(ui, kind.icon(), groups, Some(1)) {
                let (browse, title) = kind.browse(&g);
                push = Some(Screen::Books {
                    list: BookList::new(browse),
                    title,
                });
            }
        }

        // Every book.
        ui.add_space(8.0);
        let title = if self.all.total > 0 {
            format!("All books ({})", self.all.total)
        } else {
            "All books".into()
        };
        shelf::shelf_heading(ui, &title, false);
        open = open.or(book_grid(
            ui,
            &self.all.items,
            covers,
            &source,
            None,
            &|_| shelf::Bars::NONE,
        ));
        let lib = self.library.id.clone();
        self.all.footer(ui, &source, &lib);

        if let Some(screen) = push {
            self.stack.push(screen);
        }
        if let Some(item) = open {
            self.open_book(ui, item);
        }
        None
    }
}

/// "Imperial Radch #2" → "Imperial Radch".
fn series_name(line: &str) -> String {
    match line.rfind(" #") {
        Some(i)
            if line[i + 2..]
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.') =>
        {
            line[..i].to_string()
        }
        _ => line.to_string(),
    }
}

/// An author's books grouped by series, series in the order the books came, books without a
/// series last.
fn by_series(items: &[ItemSummary]) -> SeriesGroups {
    let mut groups: SeriesGroups = Vec::new();
    for item in items {
        let key = item.series.as_deref().map(series_name);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, list)) => list.push(item.clone()),
            None => groups.push((key, vec![item.clone()])),
        }
    }
    groups.sort_by_key(|(k, _)| k.is_none());
    groups
}

fn kind_badge(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Audiobook => "🎧 Audiobook",
        ItemKind::Ebook => "📖 Ebook",
        ItemKind::Both => "🎧📖 Audiobook and ebook",
    }
}

/// A book's page.
pub(crate) struct ItemView {
    pub summary: ItemSummary,
    pub detail: Loadable<ItemDetail>,
    bookmarks: Loadable<Vec<Bookmark>>,
    /// Bookmarks and highlights with a place in the ebook, from any device.
    annotations: Loadable<Vec<Annotation>>,
    /// A fresh copy of the details (progress changed elsewhere), shown once it arrives.
    refresh: Option<Task<Result<ItemDetail>>>,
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
        let mut annotations = Loadable::Idle;
        if summary.kind.has_ebook() {
            let (s, id) = (source, summary.id.clone());
            annotations.start(ctx, move || s.annotations(&id));
        }
        Self {
            summary,
            detail,
            bookmarks,
            annotations,
            refresh: None,
            removing: None,
            bookmark_error: None,
        }
    }

    fn poll(&mut self) -> bool {
        let mut ended = self.detail.poll();
        ended |= self.bookmarks.poll();
        ended |= self.annotations.poll();
        if let Some(task) = &mut self.refresh
            && let Some(result) = task.poll()
        {
            self.refresh = None;
            match result {
                Ok(d) => self.detail = Loadable::Ready(d),
                Err(Error::SignInRequired) => ended = true,
                Err(_) => {}
            }
        }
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

    /// Something about this book changed on another device: fetch its progress, bookmarks and
    /// highlights again, keeping what is shown until the new copies arrive.
    pub fn reload(&mut self, ctx: &egui::Context, source: &Arc<dyn LibrarySource>) {
        let (s, id) = (source.clone(), self.summary.id.clone());
        let ctx2 = ctx.clone();
        self.refresh = Some(Task::spawn(
            move || ctx2.request_repaint(),
            move || s.item(&id),
        ));
        if self.summary.kind.has_audio() {
            self.reload_bookmarks(ctx, source);
        }
        if self.summary.kind.has_ebook() {
            let (s, id) = (source.clone(), self.summary.id.clone());
            self.annotations.start(ctx, move || s.annotations(&id));
        }
    }

    /// Reload the bookmarks (after one was added elsewhere).
    pub fn reload_bookmarks(&mut self, ctx: &egui::Context, source: &Arc<dyn LibrarySource>) {
        let (s, id) = (source.clone(), self.summary.id.clone());
        self.bookmarks.start(ctx, move || s.bookmarks(&id));
    }

    fn header(&self, ui: &mut Ui) {
        let s = &self.summary;
        ui.label(RichText::new(&s.title).size(26.0).strong());
        if let Some(sub) = &s.subtitle {
            ui.label(RichText::new(sub).size(18.0));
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
        let mut meta = vec![kind_badge(s.kind).to_string()];
        if let Some(d) = s.duration_secs.filter(|d| *d > 0.0) {
            meta.push(clock((d * 1000.0) as u64));
        }
        ui.label(RichText::new(meta.join(" · ")).weak());
    }

    fn show(
        &mut self,
        ui: &mut Ui,
        source: &Arc<dyn LibrarySource>,
        covers: &mut CoverCache,
        status: Option<&str>,
        offline: &Offline,
    ) -> Option<BrowseAction> {
        let mut action = None;
        let tex = covers.get(ui.ctx(), source, &self.summary);
        let wide = ui.available_width() >= 560.0;
        let cover_w: f32 = if wide { 200.0 } else { 150.0 };
        let draw_cover = |ui: &mut Ui| {
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(cover_w, cover_w * 1.5), egui::Sense::hover());
            match &tex {
                Some(t) => {
                    let size = t.resolution_vec2();
                    let scale =
                        (rect.width() / size.x.max(1.0)).min(rect.height() / size.y.max(1.0));
                    egui::Image::new(t)
                        .corner_radius(egui::CornerRadius::same(12))
                        .alt_text(format!("Cover of {}", self.summary.title))
                        .paint_at(
                            ui,
                            egui::Rect::from_center_size(rect.center(), size * scale),
                        );
                }
                None => {
                    let s = crate::theme::scheme(ui.visuals().dark_mode);
                    ui.painter().rect_filled(
                        rect,
                        egui::CornerRadius::same(12),
                        s.secondary_container,
                    );
                }
            }
        };
        if wide {
            ui.horizontal_top(|ui| {
                draw_cover(ui);
                ui.vertical(|ui| {
                    self.header(ui);
                    action = self.actions(ui, status, offline);
                });
            });
        } else {
            ui.vertical_centered(draw_cover);
            self.header(ui);
            action = self.actions(ui, status, offline);
        }

        if let Loadable::Ready(d) = &self.detail {
            if let Some(desc) = &d.description {
                ui.add_space(8.0);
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
            let formats = formats_line(d);
            if !formats.is_empty() {
                ui.label(RichText::new(formats).weak());
            }
            if !d.chapters.is_empty() {
                ui.collapsing(format!("Chapters ({})", d.chapters.len()), |ui| {
                    for c in &d.chapters {
                        ui.horizontal_wrapped(|ui| {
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

        if let Some(a) = self.annotations_list(ui) {
            action = Some(a);
        }

        let bookmarks_supported =
            !matches!(self.bookmarks, Loadable::Failed(Error::Unsupported(_)));
        if self.summary.kind.has_audio() && bookmarks_supported {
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

    /// Whether the highlights and bookmarks have been asked for and answered (for tests).
    #[cfg(test)]
    pub fn annotations_loaded(&self) -> bool {
        matches!(self.annotations, Loadable::Ready(_) | Loadable::Failed(_))
    }

    /// Highlights and ebook bookmarks, from any device, each with a button that opens the
    /// reader there. Hidden when the server doesn't keep them.
    fn annotations_list(&self, ui: &mut Ui) -> Option<BrowseAction> {
        let list = match &self.annotations {
            Loadable::Ready(list) => list,
            _ => return None,
        };
        let shown: Vec<&Annotation> = list
            .iter()
            .filter(|a| matches!(a.place, Some(Place::Epub { .. } | Place::Page(_))))
            .collect();
        if shown.is_empty() {
            return None;
        }
        let detail = self.detail.ready();
        let mut action = None;
        ui.collapsing(
            format!("Highlights and bookmarks ({})", shown.len()),
            |ui| {
                for a in shown {
                    card(ui, |ui| {
                        let kind = if a.highlight { "Highlight" } else { "Bookmark" };
                        let place = a.place.as_ref().map(describe_place).unwrap_or_default();
                        ui.label(RichText::new(format!("{kind} · {place}")).weak());
                        if let Some(t) = &a.text {
                            ui.label(RichText::new(format!("“{t}”")).italics());
                        }
                        if let Some(n) = &a.note {
                            ui.label(n);
                        }
                        if let (Some(d), Some(p)) = (detail, &a.place)
                            && d.ebook.is_some()
                            && ui
                                .button("📖 Open here")
                                .on_hover_text(format!("Read from this {}", kind.to_lowercase()))
                                .clicked()
                        {
                            action = Some(BrowseAction::ReadAt(Box::new(d.clone()), p.clone()));
                        }
                    });
                }
            },
        );
        action
    }

    /// Progress, and the Listen / Read / Download buttons.
    fn actions(
        &self,
        ui: &mut Ui,
        status: Option<&str>,
        offline: &Offline,
    ) -> Option<BrowseAction> {
        let mut action = None;
        ui.add_space(8.0);
        match &self.detail {
            Loadable::Idle | Loadable::Loading(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading the book…");
                });
            }
            Loadable::Failed(e) => error_card(ui, &e.to_string()),
            Loadable::Ready(d) => {
                if let Some((fraction, text)) = progress_text(d) {
                    ui.label(&text);
                    shelf::progress_bar(ui, fraction, &text);
                }
                let busy = status.is_some();
                ui.horizontal_wrapped(|ui| {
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
                    let id = &d.summary.id;
                    let has_files = !d.tracks.is_empty() || d.ebook.is_some();
                    if let Some(what) = offline.downloading.get(id) {
                        ui.spinner();
                        ui.label(what);
                    } else if offline.saved.contains(id) {
                        ui.label("✔ Downloaded");
                        if crate::icon_button(ui, "🗑", "Remove the download").clicked() {
                            action = Some(BrowseAction::RemoveDownload(id.clone()));
                        }
                    } else if has_files && ui.button("⬇ Download").clicked() {
                        action = Some(BrowseAction::Download(Box::new(d.clone())));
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
            }
        }
        action
    }
}

/// "Chapter 3, 40%", "Page 12".
fn describe_place(p: &Place) -> String {
    match p {
        Place::Epub {
            spine, progression, ..
        } => {
            let chapter = spine.map_or("In the book".to_string(), |s| format!("Chapter {}", s + 1));
            match progression {
                Some(f) => format!("{chapter}, {}%", (f * 100.0).round()),
                None => chapter,
            }
        }
        Place::Page(page) => format!("Page {}", page + 1),
        Place::Audio(secs) => clock((secs * 1000.0) as u64),
    }
}

/// How far through the book the user is, and in words.
fn progress_text(d: &ItemDetail) -> Option<(f32, String)> {
    let p = d.progress.as_ref()?;
    Some(if p.finished {
        (1.0, "Finished".to_string())
    } else if d.summary.kind.has_audio() && p.current_secs > 0.0 && p.duration_secs > 0.0 {
        let left = (p.duration_secs - p.current_secs).max(0.0);
        (
            p.progress as f32,
            format!(
                "{}% listened · {} left",
                (p.progress * 100.0).round(),
                clock((left * 1000.0) as u64)
            ),
        )
    } else {
        let f = p.ebook_progress.unwrap_or(p.progress);
        (f as f32, format!("{}% read", (f * 100.0).round()))
    })
}

/// "MP3 · 12 files · EPUB".
fn formats_line(d: &ItemDetail) -> String {
    let mut parts = Vec::new();
    if let Some(first) = d.tracks.first() {
        let ext = first.extension().to_uppercase();
        parts.push(if d.tracks.len() == 1 {
            ext
        } else {
            format!("{ext} · {} files", d.tracks.len())
        });
    }
    if let Some(e) = &d.ebook {
        parts.push(e.extension().to_uppercase());
    }
    let size: u64 = d
        .tracks
        .iter()
        .chain(d.ebook.iter())
        .filter_map(|f| f.size)
        .sum();
    if size > 0 {
        parts.push(format!("{:.1} MB", size as f64 / 1_000_000.0));
    }
    parts.join(" · ")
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
#[path = "perf_tests.rs"]
mod perf_tests;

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

    fn item(title: &str, series: Option<&str>) -> ItemSummary {
        ItemSummary {
            id: title.into(),
            library_id: "l".into(),
            title: title.into(),
            subtitle: None,
            authors: String::new(),
            narrators: String::new(),
            series: series.map(Into::into),
            kind: ItemKind::Ebook,
            duration_secs: None,
            ebook_format: None,
            has_cover: false,
        }
    }

    #[test]
    fn an_authors_books_group_by_series() {
        let items = [
            item("Solo", None),
            item("A1", Some("Radch #1")),
            item("B1", Some("Other #1.5")),
            item("A2", Some("Radch #2")),
        ];
        let groups = by_series(&items);
        let keys: Vec<_> = groups.iter().map(|(k, v)| (k.clone(), v.len())).collect();
        assert_eq!(
            keys,
            [
                (Some("Radch".into()), 2),
                (Some("Other".into()), 1),
                (None, 1)
            ]
        );
        assert_eq!(series_name("Dune #x"), "Dune #x");
    }
}
