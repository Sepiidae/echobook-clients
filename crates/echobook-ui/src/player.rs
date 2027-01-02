//! The audiobook player screen, and a compact control bar for read-along.
//!
//! Keyboard (desktop): Space play/pause, ← → skip 30 s, Shift+← → chapters, [ ] speed, Esc close.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use echobook_core::features::{Entitlements, Feature, Locked};
use echobook_core::locator::{AudioPosition, Position};
use echobook_player::engine::{MAX_SPEED, MIN_SPEED, State, Status};
use echobook_player::{AudioBook, AudioOutput, Opener, Player};
use egui::{Key, Modifiers, RichText, Ui};

use crate::library::clock;
use crate::{ViewerEvent, card, icon_button};

/// How often the position is saved while playing.
const SAVE_EVERY: Duration = Duration::from_secs(5);
/// Sleep timer choices, in minutes. The basic timer is free.
const SLEEP_MINUTES: [u64; 4] = [15, 30, 45, 60];

/// An audiobook loaded into a player.
pub struct AudioSession {
    /// The recent item it belongs to.
    pub key: PathBuf,
    pub player: Player,
    /// Titles and chapters (a copy of what the engine has).
    pub book: AudioBook,
    last_saved: Instant,
    last_position: Option<AudioPosition>,
    show_chapters: bool,
    /// A message for the user (a locked feature, the sleep timer stopping playback).
    pub notice: Option<String>,
}

impl AudioSession {
    pub fn new(
        key: PathBuf,
        output: Box<dyn AudioOutput>,
        book: AudioBook,
        opener: Box<dyn Opener>,
        start: Option<AudioPosition>,
    ) -> echobook_player::Result<Self> {
        let player = Player::new(output)?;
        let start_ms = start
            .map(|p| book.track_start_ms(p.track) + p.ms)
            .unwrap_or(0);
        player.load(book.clone(), opener, start_ms);
        Ok(Self {
            key,
            player,
            book,
            last_saved: Instant::now(),
            last_position: None,
            show_chapters: false,
            notice: None,
        })
    }

    /// Close the chapter list if it's open (the Back button). True if it was.
    pub fn close_panel(&mut self) -> bool {
        std::mem::take(&mut self.show_chapters)
    }

    pub fn status(&self) -> Status {
        self.player.status()
    }

    /// The current position, as saved in recent items.
    pub fn position(&self) -> AudioPosition {
        let s = self.status();
        AudioPosition {
            track: s.track,
            ms: s.track_position_ms,
        }
    }

    /// Per-frame housekeeping: repaint while playing, report the position now and then, and pick
    /// up the sleep timer stopping playback.
    pub fn tick(&mut self, ctx: &egui::Context, force_save: bool) -> Option<ViewerEvent> {
        let status = self.status();
        if status.state == State::Playing {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        {
            let mut e = self.player.engine();
            if e.slept {
                e.slept = false;
                self.notice = Some("The sleep timer paused playback.".into());
            }
        }
        let pos = AudioPosition {
            track: status.track,
            ms: status.track_position_ms,
        };
        let due = force_save
            || (self.last_saved.elapsed() >= SAVE_EVERY && status.state == State::Playing)
            || (status.state != State::Playing && self.last_position != Some(pos));
        if due && self.last_position != Some(pos) {
            self.last_saved = Instant::now();
            self.last_position = Some(pos);
            return Some(ViewerEvent::Moved(Position::Audio(pos)));
        }
        None
    }

    fn keyboard(&mut self, ui: &mut Ui, events: &mut Vec<ViewerEvent>) {
        if ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let mut e = self.player.engine();
        ui.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::Space) {
                e.toggle();
            }
            if i.consume_key(Modifiers::SHIFT, Key::ArrowRight) {
                e.next_chapter();
            }
            if i.consume_key(Modifiers::SHIFT, Key::ArrowLeft) {
                e.previous_chapter();
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowRight) {
                e.skip(true);
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                e.skip(false);
            }
            if i.consume_key(Modifiers::NONE, Key::OpenBracket) {
                let s = e.speed();
                e.set_speed(s - 0.25);
            }
            if i.consume_key(Modifiers::NONE, Key::CloseBracket) {
                let s = e.speed();
                e.set_speed(s + 0.25);
            }
            if i.consume_key(Modifiers::NONE, Key::Escape) {
                events.push(ViewerEvent::Close);
            }
        });
    }

    /// Previous chapter, back 30 s, play/pause, forward 30 s, next chapter.
    pub fn transport(&mut self, ui: &mut Ui) {
        let status = self.status();
        let mut e = self.player.engine();
        ui.horizontal(|ui| {
            // Five buttons with the theme's roomy padding don't fit across a phone.
            if ui.available_width() < 480.0 {
                ui.spacing_mut().button_padding.x = 10.0;
                ui.spacing_mut().item_spacing.x = 4.0;
            }
            if icon_button(ui, "⏮", "Previous chapter (Shift+←)").clicked() {
                e.previous_chapter();
            }
            if icon_button(ui, "↺30", "Back 30 seconds (←)").clicked() {
                e.skip(false);
            }
            let playing = status.state == State::Playing;
            let (icon, label) = if playing {
                ("⏸", "Pause (Space)")
            } else {
                ("▶", "Play (Space)")
            };
            if icon_button(ui, icon, label).clicked() {
                e.toggle();
            }
            if icon_button(ui, "30↻", "Forward 30 seconds (→)").clicked() {
                e.skip(true);
            }
            if icon_button(ui, "⏭", "Next chapter (Shift+→)").clicked() {
                e.next_chapter();
            }
        });
    }

    /// A slider over the whole book.
    fn scrubber(&mut self, ui: &mut Ui) {
        let status = self.status();
        let dur = status.duration_ms.max(1) as f64 / 1000.0;
        let mut at = status.position_ms as f64 / 1000.0;
        ui.horizontal(|ui| {
            ui.label(clock(status.position_ms));
            ui.spacing_mut().slider_width = (ui.available_width() - 80.0).max(80.0);
            let r = ui.add(
                egui::Slider::new(&mut at, 0.0..=dur)
                    .show_value(false)
                    .text(""),
            );
            r.widget_info(|| {
                egui::WidgetInfo::slider(
                    true,
                    at,
                    format!("Position, {}", clock(status.position_ms)),
                )
            });
            if r.drag_stopped() || (r.changed() && !r.dragged()) {
                self.player.engine().seek((at * 1000.0) as u64);
            }
            ui.label(clock(status.duration_ms));
        });
    }

    fn speed_and_sleep(&mut self, ui: &mut Ui, entitlements: &Entitlements) {
        let status = self.status();
        ui.horizontal_wrapped(|ui| {
            let mut speed = status.speed;
            ui.label("Speed");
            let r = ui.add(
                egui::Slider::new(&mut speed, MIN_SPEED..=MAX_SPEED)
                    .step_by(0.05)
                    .suffix("×"),
            );
            r.widget_info(|| egui::WidgetInfo::slider(true, f64::from(speed), "Playback speed"));
            if r.changed() {
                self.player.engine().set_speed(speed);
            }
            if ui.button("1×").on_hover_text("Normal speed").clicked() {
                self.player.engine().set_speed(1.0);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Sleep timer");
            match status.sleep_left_ms {
                Some(left) => {
                    ui.label(RichText::new(format!("{} left", clock(left))).strong());
                    if ui.button("Cancel").clicked() {
                        self.player.engine().set_sleep_timer(None);
                    }
                }
                None => {
                    for m in SLEEP_MINUTES {
                        let b = ui
                            .button(format!("{m} min"))
                            .on_hover_text(format!("Pause after {m} minutes of listening"));
                        if b.clicked() {
                            self.player.engine().set_sleep_timer(Some(m * 60_000));
                        }
                    }
                    // End of chapter is one of the sleep timer extras (§5, bit 5).
                    if ui.button("End of chapter").clicked() {
                        match entitlements.guard(Feature::SleepTimerPlus) {
                            Ok(()) => {
                                let mut e = self.player.engine();
                                let st = e.status();
                                let end = st
                                    .chapter
                                    .and_then(|c| e.chapters().get(c + 1))
                                    .map(|c| c.start_ms)
                                    .unwrap_or(st.duration_ms);
                                let left = end.saturating_sub(st.position_ms) as f32 / st.speed;
                                e.set_sleep_timer(Some(left as u64));
                            }
                            Err(Locked(f)) => self.notice = Some(Locked(f).to_string()),
                        }
                    }
                }
            }
        });
    }

    fn chapter_title(&self, status: &Status) -> Option<&str> {
        status
            .chapter
            .and_then(|c| self.book.chapters.get(c))
            .map(|c| c.title.as_str())
    }

    /// The full player screen.
    pub fn show(&mut self, ui: &mut Ui, entitlements: &Entitlements) -> Vec<ViewerEvent> {
        let mut events = Vec::new();
        self.keyboard(ui, &mut events);
        let status = self.status();
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(640.0));
                if icon_button(ui, "⬅", "Close the audiobook").clicked() {
                    events.push(ViewerEvent::Close);
                }
                ui.label(RichText::new(&self.book.title).size(24.0).strong());
                if let Some(a) = &self.book.author {
                    ui.label(RichText::new(a).weak());
                }
                if let Some(t) = self.chapter_title(&status) {
                    ui.label(RichText::new(t).size(18.0));
                }
                self.scrubber(ui);
                self.transport(ui);
                self.speed_and_sleep(ui, entitlements);
                if status.buffering {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Buffering…");
                    });
                }
                if let Some(err) = &status.error {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }
                if let Some(n) = &self.notice {
                    card(ui, |ui| {
                        ui.label(n);
                    });
                }
                let label = format!("Chapters ({})", self.book.chapters.len());
                let toggle = ui.button(if self.show_chapters {
                    format!("▼ {label}")
                } else {
                    format!("▶ {label}")
                });
                if toggle.clicked() {
                    self.show_chapters = !self.show_chapters;
                }
                if self.show_chapters {
                    let mut go = None;
                    for (i, c) in self.book.chapters.iter().enumerate() {
                        ui.horizontal(|ui| {
                            let current = status.chapter == Some(i);
                            let mut text = RichText::new(&c.title);
                            if current {
                                text = text.strong();
                            }
                            if ui.link(text).clicked() {
                                go = Some(i);
                            }
                            ui.label(RichText::new(clock(c.start_ms)).weak());
                        });
                    }
                    if let Some(i) = go {
                        self.player.engine().go_to_chapter(i);
                    }
                }
            });
        });
        let closing = events.contains(&ViewerEvent::Close);
        if let Some(e) = self.tick(ui.ctx(), closing) {
            events.insert(0, e);
        }
        events
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use echobook_player::{NullOutput, PcmSource, Track};

    /// Silence of a given length, for driving the screens without files.
    pub struct Silence(pub Vec<u64>);

    struct Quiet {
        frames: u64,
        at: u64,
    }

    impl PcmSource for Quiet {
        fn sample_rate(&self) -> u32 {
            8_000
        }
        fn channels(&self) -> usize {
            1
        }
        fn duration_ms(&self) -> Option<u64> {
            Some(self.frames / 8)
        }
        fn read(&mut self, out: &mut Vec<f32>) -> echobook_player::Result<bool> {
            if self.at >= self.frames {
                return Ok(false);
            }
            let n = (self.frames - self.at).min(400);
            out.extend(std::iter::repeat_n(0.0, n as usize));
            self.at += n;
            Ok(true)
        }
        fn seek(&mut self, ms: u64) -> echobook_player::Result<u64> {
            self.at = (ms * 8).min(self.frames);
            Ok(self.at / 8)
        }
    }

    impl Opener for Silence {
        fn open(&self, track: usize) -> echobook_player::Result<Box<dyn PcmSource>> {
            Ok(Box::new(Quiet {
                frames: self.0[track] * 8,
                at: 0,
            }))
        }
    }

    pub fn session(lengths_ms: &[u64]) -> AudioSession {
        let mut book = AudioBook {
            title: "Quiet".into(),
            tracks: lengths_ms
                .iter()
                .enumerate()
                .map(|(i, &d)| Track {
                    path: format!("{i}.mp3").into(),
                    title: format!("Part {}", i + 1),
                    duration_ms: d,
                })
                .collect(),
            ..Default::default()
        };
        book.build_chapters(vec![Vec::new(); lengths_ms.len()]);
        AudioSession::new(
            "/q.mp3".into(),
            Box::new(NullOutput {
                rate: 8_000,
                channels: 1,
            }),
            book,
            Box::new(Silence(lengths_ms.to_vec())),
            Some(AudioPosition { track: 1, ms: 500 }),
        )
        .unwrap()
    }

    #[test]
    fn the_transport_fits_a_phone() {
        let ctx = egui::Context::default();
        crate::EchoBookUi::setup(&ctx);
        let mut s = session(&[1_000, 2_000]);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360.0, 640.0));
        let mut row = egui::Rect::NOTHING;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                row = ui
                    .scope(|ui| {
                        s.transport(ui);
                        ui.min_rect()
                    })
                    .inner;
            },
        );
        out.textures_delta.clear();
        assert!(
            row.right() <= 360.0,
            "transport is {row:?} on a 360 pt screen"
        );
    }

    #[test]
    fn sessions_start_where_they_left_off_and_report_moves() {
        let mut s = session(&[1_000, 2_000]);
        assert_eq!(s.status().position_ms, 1_500);
        assert_eq!(s.position(), AudioPosition { track: 1, ms: 500 });
        let ctx = egui::Context::default();
        // Paused at a new place: reported once.
        assert!(matches!(s.tick(&ctx, false), Some(ViewerEvent::Moved(_))));
        assert_eq!(s.tick(&ctx, false), None);
        s.player.engine().seek(0);
        assert_eq!(
            s.tick(&ctx, false),
            Some(ViewerEvent::Moved(Position::Audio(AudioPosition {
                track: 0,
                ms: 0
            })))
        );
    }
}
