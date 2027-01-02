//! The Continue shelf: every book the user is part way through, as one grid of cover cards like
//! the library's. A book's audiobook and ebook make one card, with a thin bar for listening and
//! one for reading along the cover's foot. Books opened on this device (recent items) and books
//! a server says are in progress are merged: the same server book is one card.
//!
//! Each card has a small ✕ that takes the book off the shelf and clears what this device keeps
//! of it (see `EchoBookUi::hide_from_continue`).

use std::path::PathBuf;
use std::sync::Arc;

use echobook_core::recents::{self, ItemKind as FileKind, RecentItem, Recents, RemoteLink};
use echobook_core::source::{ContinueItem, ItemKind, ItemSummary, LibrarySource};
use egui::{TextureHandle, Ui};

use crate::shelf::{self, Bars, CoverCache};

/// One book on the shelf.
#[derive(Debug, Clone)]
pub(crate) struct Card {
    /// What the card shows. Its `id` is the server's item id, or the file's path.
    pub summary: ItemSummary,
    pub bars: Bars,
    /// The server book, when this is one.
    pub link: Option<RemoteLink>,
    /// This book's recent items on the device, newest first.
    pub local: Vec<RecentItem>,
    /// Newest activity, in milliseconds since the Unix epoch, for the order.
    recency_ms: i64,
}

impl Card {
    /// The files to open: the newest recent item (all of an audiobook's tracks).
    fn files(&self) -> Option<Vec<PathBuf>> {
        let item = self.local.first()?;
        Some(if item.kind == FileKind::Audio && item.audio.len() > 1 {
            item.audio.clone()
        } else {
            vec![item.path.clone()]
        })
    }
}

/// What a press on the shelf asks for.
#[derive(Debug, Clone)]
pub(crate) enum Action {
    /// Open files on this device.
    Open(Vec<PathBuf>),
    /// Open a server book's page (nothing of it is on the device yet).
    OpenServer(ItemSummary),
    /// The ✕: take the book off the shelf and clear its storage.
    Remove(Box<Card>),
}

fn kind_of(card: &recents::ContinueBook) -> ItemKind {
    match (card.listens, card.reads) {
        (true, true) => ItemKind::Both,
        (true, false) => ItemKind::Audiobook,
        _ => ItemKind::Ebook,
    }
}

/// Listening and reading progress from a server's record, showing only what applies.
fn server_bars(c: &ContinueItem) -> Bars {
    let p = &c.progress;
    let fraction = if p.duration_secs > 0.0 {
        (p.current_secs / p.duration_secs) as f32
    } else {
        p.progress as f32
    };
    let listened = (c.item.kind.has_audio() && p.current_secs > 0.0).then_some(fraction);
    let read = p.ebook_progress.filter(|e| *e > 0.0).map(|e| e as f32);
    if listened.is_none() && read.is_none() {
        // A server that keeps one number for the book.
        return if c.item.kind.has_audio() {
            Bars {
                listened: Some(p.progress as f32),
                read: None,
            }
        } else {
            Bars {
                listened: None,
                read: Some(p.progress as f32),
            }
        };
    }
    Bars { listened, read }
}

/// The shelf's cards: the recent items grouped into books, merged with what the connected
/// server (`account`, its in-progress books) says, less what was hidden; newest first.
pub(crate) fn cards(recents: &Recents, server: Option<(&str, &[ContinueItem])>) -> Vec<Card> {
    let list = recents.list();
    let mut cards: Vec<Card> = recents::continue_books(list)
        .into_iter()
        .map(|book| {
            let local: Vec<RecentItem> = book.items.iter().map(|&i| list[i].clone()).collect();
            let newest = &local[0];
            let changed = local.iter().filter_map(|i| i.changed_ms).max();
            let opened = (newest.opened_at as i64).saturating_mul(1000);
            Card {
                summary: ItemSummary {
                    id: book.remote.as_ref().map_or_else(
                        || newest.path.to_string_lossy().into_owned(),
                        |l| l.item_id.clone(),
                    ),
                    library_id: String::new(),
                    title: book.title.clone(),
                    subtitle: None,
                    authors: book.author.clone().unwrap_or_default(),
                    narrators: String::new(),
                    series: None,
                    kind: kind_of(&book),
                    duration_secs: None,
                    ebook_format: None,
                    has_cover: true,
                },
                bars: Bars {
                    listened: book.listens.then_some(book.listen_progress.unwrap_or(0.0)),
                    read: book.reads.then_some(book.read_progress.unwrap_or(0.0)),
                },
                link: book.remote,
                local,
                recency_ms: opened.max(changed.unwrap_or(0)),
            }
        })
        .collect();
    if let Some((account, items)) = server {
        for c in items {
            if recents.is_hidden(account, &c.item.id, c.progress.last_update_ms) {
                continue;
            }
            let same = cards.iter_mut().find(|card| {
                card.link
                    .as_ref()
                    .is_some_and(|l| l.account == account && l.item_id == c.item.id)
            });
            match same {
                Some(card) => {
                    // The server's record is newer than this device's: another device moved on.
                    if c.progress.last_update_ms > card.recency_ms {
                        let theirs = server_bars(c);
                        card.bars = Bars {
                            listened: theirs.listened.or(card.bars.listened),
                            read: theirs.read.or(card.bars.read),
                        };
                        card.recency_ms = c.progress.last_update_ms;
                    }
                    card.summary = ItemSummary {
                        kind: card.summary.kind,
                        ..c.item.clone()
                    };
                }
                None => cards.push(Card {
                    summary: c.item.clone(),
                    bars: server_bars(c),
                    link: Some(RemoteLink {
                        account: account.to_string(),
                        item_id: c.item.id.clone(),
                    }),
                    local: Vec::new(),
                    recency_ms: c.progress.last_update_ms,
                }),
            }
        }
    }
    // Hidden (here or, through the server's change feed, on another device) and not moved on.
    cards.retain(|c| {
        c.link
            .as_ref()
            .is_none_or(|l| !recents.is_hidden(&l.account, &l.item_id, c.recency_ms))
    });
    cards.sort_by_key(|c| std::cmp::Reverse(c.recency_ms));
    cards
}

/// The picture inside a book on the device: an EPUB's cover, a comic's first page.
fn file_cover(item: &RecentItem) -> Option<(String, impl FnOnce() -> Option<Vec<u8>> + use<>)> {
    let kind = item.kind;
    if !matches!(kind, FileKind::Epub | FileKind::Comic) {
        return None;
    }
    let path = item.path.clone();
    let key = format!("file:{}", path.display());
    Some((key, move || match kind {
        FileKind::Epub => {
            let mut book = echobook_reader::epub::Epub::open(&path).ok()?;
            let cover = book.cover.clone()?;
            book.resource(&cover).ok()
        }
        _ => echobook_reader::cbz::Comic::open(&path).ok()?.page(0).ok(),
    }))
}

/// Where covers come from: pictures inside files on the device, and the connected server's.
pub(crate) struct Covers<'a> {
    pub files: &'a mut CoverCache,
    /// The connected account's key, its covers and its source.
    pub server: Option<(&'a str, &'a mut CoverCache, &'a Arc<dyn LibrarySource>)>,
}

impl Covers<'_> {
    fn get(&mut self, ctx: &egui::Context, card: &Card) -> Option<TextureHandle> {
        if let Some((key, load)) = card.local.iter().find_map(file_cover) {
            return self.files.get_local(ctx, &key, load);
        }
        let (account, covers, source) = self.server.as_mut()?;
        let link = card.link.as_ref()?;
        if link.account != *account {
            return None;
        }
        covers.get(ctx, source, &card.summary)
    }
}

/// The cards as a grid (`rows` of them at most), each with its ✕.
pub(crate) fn grid(
    ui: &mut Ui,
    cards: &[Card],
    rows: Option<usize>,
    covers: &mut Covers,
) -> Option<Action> {
    let ctx = ui.ctx().clone();
    let mut remove = None;
    let clicked = shelf::grid(
        ui,
        cards.len(),
        shelf::MIN_CARD,
        rows,
        shelf::book_card_height,
        |ui, i, w| {
            let card = &cards[i];
            let tex = covers.get(&ctx, card);
            let response = shelf::book_card(ui, w, &card.summary, tex.as_ref(), card.bars);
            let label = format!(
                "Remove {} from Continue and delete what this device keeps of it",
                card.summary.title
            );
            let id = response.id.with("remove");
            if shelf::remove_button(ui, shelf::cover_rect(response.rect), id, &label) {
                remove = Some(i);
            }
            response
        },
    );
    if let Some(i) = remove {
        return Some(Action::Remove(Box::new(cards[i].clone())));
    }
    let card = &cards[clicked?];
    Some(match card.files() {
        Some(files) => Action::Open(files),
        None => Action::OpenServer(card.summary.clone()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use echobook_core::source::MediaProgress;

    fn server_item(
        id: &str,
        kind: ItemKind,
        secs: f64,
        ebook: Option<f64>,
        at: i64,
    ) -> ContinueItem {
        ContinueItem {
            item: ItemSummary {
                id: id.into(),
                library_id: "l".into(),
                title: format!("Book {id}"),
                subtitle: None,
                authors: "Ann".into(),
                narrators: String::new(),
                series: None,
                kind,
                duration_secs: Some(100.0),
                ebook_format: None,
                has_cover: true,
            },
            progress: MediaProgress {
                item_id: id.into(),
                current_secs: secs,
                duration_secs: 100.0,
                progress: secs / 100.0,
                finished: false,
                ebook_location: None,
                ebook_progress: ebook,
                last_update_ms: at,
            },
        }
    }

    #[test]
    fn device_and_server_books_merge_into_one_card_each() {
        let mut recents = Recents::in_memory();
        let mut audio = RecentItem::new(FileKind::Audio, "/c/a.m4b".into(), "Book li_1".into());
        audio.remote = Some(RemoteLink {
            account: "acc".into(),
            item_id: "li_1".into(),
        });
        audio.listen_progress = Some(0.1);
        audio.opened_at = 1;
        recents.opened(audio).unwrap();
        let mut local = RecentItem::new(FileKind::Comic, "/b/x.cbz".into(), "X".into());
        local.read_progress = Some(0.5);
        recents.opened(local).unwrap();
        recents.hide("acc", "li_gone", 5_000).unwrap();

        let server = [
            // Newer on the server than this device: its numbers win, and it gains a reading bar.
            server_item("li_1", ItemKind::Both, 42.0, Some(0.17), 9_000_000_000_000),
            server_item("li_2", ItemKind::Ebook, 0.0, Some(0.3), 2_000),
            server_item("li_gone", ItemKind::Audiobook, 10.0, None, 4_000),
        ];
        let cards = cards(&recents, Some(("acc", &server)));
        let ids: Vec<_> = cards.iter().map(|c| c.summary.id.as_str()).collect();
        assert_eq!(ids, ["li_1", "/b/x.cbz", "li_2"]);
        assert_eq!(
            cards[0].bars,
            Bars {
                listened: Some(0.42),
                read: Some(0.17)
            }
        );
        assert_eq!(cards[0].bars.describe(), "Listened 42%, read 17%");
        assert_eq!(cards[0].files(), Some(vec![PathBuf::from("/c/a.m4b")]));
        assert_eq!(cards[1].bars.read, Some(0.5));
        assert_eq!(cards[1].bars.listened, None);
        assert_eq!(cards[2].files(), None);
        assert_eq!(cards[2].bars.read, Some(0.3));
    }
}
