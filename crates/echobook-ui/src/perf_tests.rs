//! A big library on a phone (issue #42): 1500 books from a mock Audiobookshelf, drawn at phone
//! size. Only the rows on screen (and a few either side) may be laid out, only their covers
//! fetched, and the cover textures must stay within their memory budget.
//!
//! `cargo test -p echobook-ui big_library -- --nocapture` prints frame times.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use echobook_core::Secret;
use echobook_core::abs::AudiobookshelfSource;
use echobook_core::echobook::ClientInfo;
use echobook_core::meta::Platform;
use echobook_core::source::{Browse, Library, LibrarySource};
use echobook_core::store::MemoryStore;
use serde_json::json;

use super::{LibraryView, Offline};
use crate::shelf::{self, CoverCache};

const BOOKS: usize = 1500;
const PHONE: egui::Vec2 = egui::vec2(360.0, 780.0);

/// A mock Audiobookshelf with one library of `BOOKS` books, paged like the real one, and a
/// 600×900 PNG for every cover. Returns the server and a counter of cover requests.
fn big_abs() -> (mockito::ServerGuard, Arc<AtomicUsize>) {
    let mut server = mockito::Server::new();
    server
        .mock("GET", "/status")
        .with_body(
            json!({"app": "audiobookshelf", "serverVersion": "3.0.1", "isInit": true,
                   "authMethods": ["local"]})
            .to_string(),
        )
        .create();
    server
        .mock("GET", "/api/me")
        .with_body(json!({"id": "u1", "username": "ann", "bookmarks": []}).to_string())
        .create();
    server
        .mock("GET", "/api/libraries/lib_1/items")
        .match_query(mockito::Matcher::Any)
        .with_body_from_request(|req| {
            let query = req.path_and_query().split_once('?').map_or("", |(_, q)| q);
            let param = |name: &str| {
                query
                    .split('&')
                    .find_map(|kv| kv.strip_prefix(&format!("{name}=")))
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0)
            };
            let (page, limit) = (param("page"), param("limit").max(1));
            let results: Vec<_> = (page * limit..((page + 1) * limit).min(BOOKS))
                .map(|i| {
                    json!({"id": format!("li_{i}"), "libraryId": "lib_1", "mediaType": "book",
                        "media": {"metadata": {"title": format!("Family book number {i}"),
                                               "authorName": format!("Author {}", i % 97),
                                               "seriesName": format!("Series {} #{}", i % 31, i % 7)},
                                  "coverPath": "/metadata/cover.jpg", "duration": 3600.0,
                                  "numTracks": 1}})
                })
                .collect();
            json!({"results": results, "total": BOOKS})
                .to_string()
                .into_bytes()
        })
        .create();
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(600, 900, image::Rgba([40, 90, 160, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let covers = Arc::new(AtomicUsize::new(0));
    let counter = covers.clone();
    server
        .mock(
            "GET",
            mockito::Matcher::Regex(r"^/api/items/li_\d+/cover".into()),
        )
        .with_body_from_request(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            png.clone()
        })
        .create();
    (server, covers)
}

fn signed_in(server: &mockito::ServerGuard) -> Arc<dyn LibrarySource> {
    let client = ClientInfo {
        platform: Platform::Mobile,
        version: "0.1.0".into(),
    };
    let source =
        AudiobookshelfSource::new(&server.url(), client, Arc::new(MemoryStore::default())).unwrap();
    source.sign_in_with_key(&Secret::new("key-1")).unwrap();
    Arc::new(source)
}

/// A library view with every page of books already loaded.
fn loaded_view(source: &Arc<dyn LibrarySource>) -> LibraryView {
    let library = Library {
        id: "lib_1".into(),
        name: "Family".into(),
        description: String::new(),
        access: None,
        created: None,
    };
    let mut view = LibraryView::new(library, source.clone());
    while view.all.more() {
        let page = source
            .items("lib_1", &Browse::All, view.all.next_page, super::PER_PAGE)
            .unwrap();
        view.all.items.extend(page.items);
        view.all.total = page.total;
        view.all.next_page += 1;
    }
    assert_eq!(view.all.items.len(), BOOKS);
    view
}

/// One phone-sized frame of the library, scrolled to `offset`, laid out and tessellated as the
/// app does. Returns how long it took and which book cards were drawn.
fn phone_frame(
    ctx: &egui::Context,
    view: &mut LibraryView,
    covers: &mut CoverCache,
    offset: f32,
) -> (Duration, Vec<usize>) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, PHONE)),
        ..Default::default()
    };
    shelf::take_drawn();
    let start = Instant::now();
    let mut output = ctx.run_ui(input, |ui| {
        egui::ScrollArea::vertical()
            .vertical_scroll_offset(offset)
            .show(ui, |ui| {
                view.show(ui, covers, None, &Offline::default());
            });
    });
    output.textures_delta.clear();
    let _ = ctx.tessellate(output.shapes, output.pixels_per_point);
    (start.elapsed(), shelf::take_drawn())
}

/// Frames until the covers on screen have arrived (or a time limit).
fn settle(ctx: &egui::Context, view: &mut LibraryView, covers: &mut CoverCache, offset: f32) {
    for _ in 0..300 {
        phone_frame(ctx, view, covers, offset);
        if covers.in_flight() == 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn big_library_draws_only_what_is_on_screen() {
    let (server, cover_requests) = big_abs();
    let source = signed_in(&server);
    let mut view = loaded_view(&source);
    let ctx = egui::Context::default();
    crate::EchoBookUi::setup(&ctx);
    let mut covers = CoverCache::default();

    // First frames lay the page out; the library's other shelves are empty on this mock.
    let started = Instant::now();
    settle(&ctx, &mut view, &mut covers, 0.0);
    let settle_top = started.elapsed();
    let (top_time, top) = phone_frame(&ctx, &mut view, &mut covers, 0.0);
    let top_covers = cover_requests.load(Ordering::SeqCst);

    // Scrolled far down: the cards there, not the first ones.
    let card_h = shelf::book_card_height(shelf::columns(PHONE.x, shelf::MIN_CARD).1);
    let offset = 400.0 * (card_h + shelf::GAP);
    settle(&ctx, &mut view, &mut covers, offset);
    let (_, down) = phone_frame(&ctx, &mut view, &mut covers, offset);
    let down_covers = cover_requests.load(Ordering::SeqCst);

    // Frame time, once covers have arrived, over a flick through the list.
    let mut total = Duration::ZERO;
    let frames = 30;
    for f in 0..frames {
        let (t, _) = phone_frame(&ctx, &mut view, &mut covers, offset + f as f32 * 40.0);
        total += t;
    }
    let idle_repaint = ctx.has_requested_repaint();

    // Two columns on a phone; one screen holds about three rows of cards. Allow overscan.
    let rows_on_screen = (PHONE.y / (card_h + shelf::GAP)).ceil() as usize + 1;
    let bound = (rows_on_screen + 2 * shelf::OVERSCAN_ROWS) * 2;
    println!(
        "{BOOKS} books at {}x{}: {} cards laid out at the top and {} scrolled down (bound {bound}); \
         first frame {:.2} ms, settling {:.0} ms; covers fetched {top_covers} then {down_covers}; \
         {:.2} ms a frame scrolling; {} cover textures ({} KiB); repaint asked while idle: {idle_repaint}",
        PHONE.x,
        PHONE.y,
        top.len(),
        down.len(),
        top_time.as_secs_f64() * 1000.0,
        settle_top.as_secs_f64() * 1000.0,
        total.as_secs_f64() * 1000.0 / frames as f64,
        covers.textures(),
        covers.texture_bytes() / 1024
    );
    assert!(!top.is_empty() && top.len() <= bound, "{}", top.len());
    assert!(top.contains(&0));
    assert!(top_covers <= bound, "{top_covers}");
    assert!(!down.is_empty() && down.len() <= bound, "{}", down.len());
    assert!(down.iter().all(|&i| (780..840).contains(&i)), "{down:?}");
    assert!(down_covers <= 2 * bound, "{down_covers}");
    assert!(covers.texture_bytes() <= shelf::TEXTURE_BUDGET);
    assert!(!idle_repaint);
}

#[test]
fn big_library_covers_stay_within_budget_and_come_back_from_disk() {
    let (server, cover_requests) = big_abs();
    let source = signed_in(&server);
    let mut view = loaded_view(&source);
    let ctx = egui::Context::default();
    crate::EchoBookUi::setup(&ctx);
    let dir = tempfile::tempdir().unwrap();
    let mut covers = CoverCache::default();
    covers.keep_on_disk(dir.path().to_path_buf(), "acct");

    // Scroll through a long stretch a screen at a time, letting each screen's covers arrive.
    let card_h = shelf::book_card_height(shelf::columns(PHONE.x, shelf::MIN_CARD).1);
    let screens = 50;
    for n in 0..screens {
        settle(&ctx, &mut view, &mut covers, n as f32 * PHONE.y);
    }
    let fetched = cover_requests.load(Ordering::SeqCst);
    println!(
        "after {screens} screens: {fetched} covers fetched, {} textures ({} KiB)",
        covers.textures(),
        covers.texture_bytes() / 1024
    );
    assert!(fetched > 150, "{fetched}");
    assert!(covers.texture_bytes() <= shelf::TEXTURE_BUDGET);
    // Each cover is fetched once: nothing is evicted while on screen and fetched again.
    let rows = (screens as f32 * PHONE.y / (card_h + shelf::GAP)).ceil() as usize + 4;
    assert!(fetched <= rows * 2, "{fetched} for {rows} rows");

    // A new session (the app reopened) finds the thumbnails on disk: no new requests.
    let mut again = CoverCache::default();
    again.keep_on_disk(dir.path().to_path_buf(), "acct");
    settle(&ctx, &mut view, &mut again, 0.0);
    phone_frame(&ctx, &mut view, &mut again, 0.0);
    assert!(again.textures() > 0);
    assert_eq!(cover_requests.load(Ordering::SeqCst), fetched);
}
