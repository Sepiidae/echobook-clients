//! What Android's on-screen keyboard typed, as egui events. The Java shim's `TextInput` view
//! queues short messages (see `packaging/android/java/.../TextInput.java`):
//!
//! | message | meaning |
//! |---|---|
//! | `p<text>` | composing text (the word being typed) |
//! | `c<text>` | committed text |
//! | `b<n>` | delete `n` characters before the cursor |
//! | `e` | the keyboard's Done key |

use egui::{Event, ImeEvent, Key, Modifiers};

/// The egui events for one message from the keyboard (none if it isn't understood).
pub fn to_events(message: &str) -> Vec<Event> {
    let mut chars = message.chars();
    let kind = chars.next();
    let rest = chars.as_str();
    match kind {
        Some('p') => vec![Event::Ime(ImeEvent::Preedit {
            text: rest.to_string(),
            active_range_chars: None,
        })],
        Some('c') => vec![Event::Ime(ImeEvent::Commit(rest.to_string()))],
        Some('b') => {
            let n: usize = rest.parse().unwrap_or(0);
            (0..n.min(1000))
                .flat_map(|_| press(Key::Backspace))
                .collect()
        }
        Some('e') => press(Key::Enter).to_vec(),
        _ => Vec::new(),
    }
}

/// Decides, frame by frame, whether the on-screen keyboard should be up.
///
/// The keyboard stays up while the text field that asked for it keeps egui's focus, even on
/// frames where egui doesn't ask again. egui only asks while the field is inside its clip rect,
/// and when the keyboard comes up the visible area shrinks: for a frame, until the field is
/// scrolled back into view, the field is clipped and egui doesn't ask. Hiding the keyboard then
/// gave the visible area back, the field asked again, and the keyboard opened and closed in a
/// loop.
#[derive(Default)]
pub struct Keyboard {
    /// The focused widget the keyboard is for, and whether it's a password field.
    owner: Option<(Option<egui::Id>, bool)>,
    /// When no field asked for the keyboard any more: it's hidden a moment later, so moving
    /// from one field to the next (egui has no focused widget for a frame) doesn't close it.
    lost_at: Option<f64>,
    /// The keyboard has been on screen since `owner` asked for it.
    seen: bool,
    /// The keyboard's height still belongs to a keyboard the app just hid.
    stale: bool,
}

/// How long the keyboard stays up after no field wants it, in seconds.
const GRACE: f64 = 0.2;

impl Keyboard {
    /// Whether the keyboard should be up: None if not, else whether it's for a password. Call it
    /// at the end of the frame with the keyboard's current height (`inset`, in any unit).
    ///
    /// It takes egui's text-input request out of the frame's output, so eframe never sees it.
    /// The Java shim alone shows and hides the keyboard: if eframe saw the request too, it would
    /// ask Android for a keyboard on NativeActivity's own view, which isn't a text editor. Android
    /// shows that keyboard, hides it again at once, and the two requests race.
    ///
    /// If the keyboard goes away while the field still has focus, the user closed it (Back, or
    /// the keyboard's own button): the field gives up focus, so tapping it again asks again.
    pub fn update(&mut self, ctx: &egui::Context, inset: f32) -> Option<bool> {
        let request = ctx.output_mut(|o| o.ime.take());
        let focused = ctx.memory(|m| m.focused());
        let now = ctx.input(|i| i.time);
        match request {
            Some(r) => {
                let owner = (focused, r.purpose == egui::IMEPurpose::Password);
                if self.owner.is_none() {
                    self.stale = inset > 0.0;
                }
                if self.owner != Some(owner) {
                    self.seen = false;
                }
                self.owner = Some(owner);
                self.lost_at = None;
            }
            // The same field still has focus: it's only clipped this frame.
            None if focused.is_some() && self.owner.is_some_and(|(id, _)| id == focused) => {
                self.lost_at = None;
            }
            None if self.owner.is_some() => {
                let since = *self.lost_at.get_or_insert(now);
                if now - since >= GRACE {
                    self.owner = None;
                    self.lost_at = None;
                } else {
                    let left = GRACE - (now - since);
                    ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
                }
            }
            None => {}
        }
        if let (Some((id, _)), None) = (self.owner, self.lost_at) {
            if inset > 0.0 {
                self.seen |= !self.stale;
            } else if self.seen {
                if let Some(id) = id {
                    ctx.memory_mut(|m| m.surrender_focus(id));
                }
                self.owner = None;
            } else {
                self.stale = false;
            }
        }
        if self.owner.is_none() {
            self.seen = false;
            self.stale = false;
        }
        self.owner.map(|(_, password)| password)
    }
}

/// Watches the keyboard's height while it goes away, so the app can give the space back.
///
/// Android doesn't wake egui when the keyboard has finished closing, so the app looks again
/// every [`CLOSING_POLL`] while the height is still above zero. It stops once the height hasn't
/// changed for [`CLOSING_SETTLE`]: some devices keep reporting a height with no keyboard up, and
/// polling those forever kept the app redrawing 20 times a second while idle.
#[derive(Debug, Default)]
pub struct Closing {
    /// The last height seen, and when it last changed (seconds, egui's clock).
    last: Option<(f32, f64)>,
}

/// How often to look while the keyboard is closing.
pub const CLOSING_POLL: std::time::Duration = std::time::Duration::from_millis(50);
/// How long a height may stay the same before it counts as settled, in seconds. A keyboard's
/// closing animation takes about a quarter of that.
pub const CLOSING_SETTLE: f64 = 1.0;

impl Closing {
    /// When to look again (None: no need). `wanted`: the keyboard should be up; `inset`: its
    /// height now; `now`: egui's clock in seconds.
    pub fn poll_after(
        &mut self,
        wanted: bool,
        inset: f32,
        now: f64,
    ) -> Option<std::time::Duration> {
        if wanted || inset <= 0.0 {
            self.last = None;
            return None;
        }
        match self.last {
            Some((h, _)) if h == inset => {}
            _ => self.last = Some((inset, now)),
        }
        let (_, changed) = self.last?;
        (now - changed < CLOSING_SETTLE).then_some(CLOSING_POLL)
    }
}

fn press(key: Key) -> [Event; 2] {
    [true, false].map(|pressed| Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closing_keyboard_is_watched_until_its_height_settles() {
        let mut c = Closing::default();
        // Up, or gone: nothing to watch.
        assert_eq!(c.poll_after(true, 800.0, 0.0), None);
        assert_eq!(c.poll_after(false, 0.0, 0.0), None);
        // Closing: look again while the height moves, and for a while after.
        assert_eq!(c.poll_after(false, 800.0, 1.0), Some(CLOSING_POLL));
        assert_eq!(c.poll_after(false, 400.0, 1.1), Some(CLOSING_POLL));
        assert_eq!(c.poll_after(false, 400.0, 1.5), Some(CLOSING_POLL));
        // A height that never goes away (some devices): stop asking, so an idle app sleeps.
        assert_eq!(c.poll_after(false, 400.0, 1.1 + CLOSING_SETTLE), None);
        assert_eq!(c.poll_after(false, 400.0, 60.0), None);
        // It moves again: watch again.
        assert_eq!(c.poll_after(false, 100.0, 61.0), Some(CLOSING_POLL));
        // Gone, then opened and closed again: a fresh watch.
        assert_eq!(c.poll_after(false, 0.0, 61.2), None);
        assert_eq!(c.poll_after(true, 800.0, 70.0), None);
        assert_eq!(c.poll_after(false, 800.0, 71.0), Some(CLOSING_POLL));
    }

    /// A phone screen: a scrolling column with an address field and a password field below
    /// the fold of a short screen, as on the Add-server screen. Frames are 1/30 s apart.
    struct Phone {
        ctx: egui::Context,
        keyboard: Keyboard,
        text: [String; 2],
        time: f64,
    }

    const ADDRESS: usize = 0;
    const PASSWORD: usize = 1;

    #[derive(Default, Clone, Copy)]
    struct Frame {
        /// The on-screen keyboard's height, in points.
        keyboard: f32,
        /// A field gains (true) or gives up (false) focus.
        focus: Option<(usize, bool)>,
        enter: bool,
    }

    /// What one frame did: the keyboard decision, whether egui itself asked for text input and
    /// whether a field has focus at the end.
    struct Shown {
        keyboard: Option<bool>,
        egui_asked: bool,
        focused: bool,
    }

    impl Phone {
        fn new() -> Self {
            Self {
                ctx: egui::Context::default(),
                keyboard: Keyboard::default(),
                text: Default::default(),
                time: 0.0,
            }
        }

        fn frame(&mut self, f: Frame) -> Shown {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(390.0, 850.0));
            self.time += 1.0 / 30.0;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(self.time),
                safe_area_insets: Some(egui::SafeAreaInsets(egui::epaint::MarginF32 {
                    bottom: f.keyboard,
                    ..Default::default()
                })),
                events: if f.enter {
                    press(Key::Enter).to_vec()
                } else {
                    Vec::new()
                },
                ..Default::default()
            };
            let (mut egui_asked, mut keyboard, mut focused) = (false, None, false);
            let texts = &mut self.text;
            let state = &mut self.keyboard;
            let mut out = self.ctx.run_ui(input, |ui| {
                echobook_ui::in_safe_area(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.add_space(500.0);
                        for (i, text) in texts.iter_mut().enumerate() {
                            let r = ui.add(
                                egui::TextEdit::singleline(text)
                                    .id_salt(("field", i))
                                    .password(i == PASSWORD),
                            );
                            match f.focus {
                                Some((n, true)) if n == i => r.request_focus(),
                                Some((n, false)) if n == i => r.surrender_focus(),
                                _ => {}
                            }
                            if r.has_focus() && !ui.clip_rect().contains_rect(r.rect) {
                                // What the real screen does (account::keep_in_view), a frame
                                // late.
                                r.scroll_to_me(Some(egui::Align::Center));
                            }
                        }
                        ui.add_space(600.0);
                    });
                });
                egui_asked = ui.ctx().output(|o| o.ime.is_some());
                keyboard = state.update(ui.ctx(), f.keyboard);
                focused = ui.ctx().memory(|m| m.focused()).is_some();
            });
            out.textures_delta.clear();
            assert!(out.platform_output.ime.is_none(), "eframe saw the request");
            Shown {
                keyboard,
                egui_asked,
                focused,
            }
        }

        /// Tap a field (egui's focus takes effect on the next frame).
        fn tap(&mut self, field: usize, keyboard: f32) -> Shown {
            self.frame(Frame {
                keyboard,
                focus: Some((field, true)),
                ..Default::default()
            });
            self.frame(Frame {
                keyboard,
                ..Default::default()
            })
        }

        /// Run frames until the keyboard decision is `want` (at most a second); every decision
        /// on the way.
        fn until(&mut self, f: Frame, want: Option<bool>) -> Vec<Option<bool>> {
            let mut seen = Vec::new();
            for _ in 0..30 {
                seen.push(self.frame(f).keyboard);
                if seen.last() == Some(&want) {
                    break;
                }
            }
            seen
        }

        /// Run a second of frames; what the last one did.
        fn wait(&mut self, f: Frame) -> Shown {
            (0..30).map(|_| self.frame(f)).last().unwrap()
        }
    }

    const UP: Frame = Frame {
        keyboard: 380.0,
        focus: None,
        enter: false,
    };

    /// The bug: when the keyboard came up, the visible area shrank and, for a frame, the field
    /// was clipped, so egui didn't ask for the keyboard and the app hid it. Hiding it gave the
    /// area back, the field asked again, and the keyboard opened and closed every few frames.
    #[test]
    fn the_keyboard_stays_up_while_the_field_is_clipped_for_a_frame() {
        let mut phone = Phone::new();
        assert_eq!(phone.tap(ADDRESS, 0.0).keyboard, Some(false));
        let mut egui_skipped_a_frame = false;
        for _ in 0..30 {
            let up = phone.frame(UP);
            egui_skipped_a_frame |= !up.egui_asked;
            assert_eq!(up.keyboard, Some(false), "the keyboard was hidden");
        }
        assert!(
            egui_skipped_a_frame,
            "the test no longer models the bug: egui asked on every frame"
        );
    }

    fn keyboard_up(phone: &mut Phone, field: usize) {
        let password = field == PASSWORD;
        assert_eq!(phone.tap(field, 0.0).keyboard, Some(password));
        assert_eq!(phone.wait(UP).keyboard, Some(password));
    }

    #[test]
    fn a_password_field_gets_a_password_keyboard() {
        keyboard_up(&mut Phone::new(), PASSWORD);
    }

    /// Moving to the next field keeps the keyboard up (egui has no focused field for a frame in
    /// between) and switches it to a password keyboard.
    #[test]
    fn moving_to_the_next_field_keeps_the_keyboard_up() {
        let mut phone = Phone::new();
        keyboard_up(&mut phone, ADDRESS);
        let gap = phone.frame(Frame {
            focus: Some((ADDRESS, false)),
            ..UP
        });
        assert_eq!(gap.keyboard, Some(false));
        assert_eq!(phone.frame(UP).keyboard, Some(false), "hid in the gap");
        let mut seen = vec![phone.tap(PASSWORD, 380.0).keyboard];
        seen.extend(phone.until(UP, Some(true)));
        assert!(!seen.contains(&None), "hid between fields: {seen:?}");
        assert_eq!(seen.last(), Some(&Some(true)));
        assert_eq!(phone.wait(UP).keyboard, Some(true));
    }

    #[test]
    fn the_keyboard_hides_when_focus_leaves_the_field() {
        let mut phone = Phone::new();
        keyboard_up(&mut phone, ADDRESS);
        phone.frame(Frame {
            focus: Some((ADDRESS, false)),
            ..UP
        });
        let left = phone.wait(UP);
        assert_eq!(left.keyboard, None);
        assert!(!left.focused);
    }

    #[test]
    fn enter_hides_the_keyboard() {
        let mut phone = Phone::new();
        keyboard_up(&mut phone, ADDRESS);
        phone.frame(Frame { enter: true, ..UP });
        let done = phone.wait(UP);
        assert_eq!(done.keyboard, None);
        assert!(!done.focused);
    }

    /// Back (or the keyboard's own hide button) closes the keyboard without telling the app: the
    /// field gives up focus, so a tap on it brings the keyboard back.
    #[test]
    fn closing_the_keyboard_unfocuses_the_field() {
        let mut phone = Phone::new();
        keyboard_up(&mut phone, ADDRESS);
        let closed = phone.wait(Frame::default());
        assert_eq!(closed.keyboard, None);
        assert!(!closed.focused);
        assert_eq!(phone.tap(ADDRESS, 0.0).keyboard, Some(false));
    }

    /// After the keyboard is hidden, its height lingers for a frame or two. Tapping a field
    /// then isn't mistaken for the user closing the keyboard when that height goes to 0.
    #[test]
    fn a_hidden_keyboards_height_is_not_a_close() {
        let mut phone = Phone::new();
        keyboard_up(&mut phone, ADDRESS);
        phone.frame(Frame {
            focus: Some((ADDRESS, false)),
            ..UP
        });
        assert_eq!(phone.wait(UP).keyboard, None);
        phone.tap(PASSWORD, 380.0);
        assert_eq!(phone.until(UP, Some(true)).last(), Some(&Some(true)));
        assert_eq!(phone.frame(Frame::default()).keyboard, Some(true));
        assert_eq!(phone.wait(UP).keyboard, Some(true));
    }

    /// Type into a real text field and read it back.
    fn type_into(messages: &[&str]) -> (String, bool) {
        let ctx = egui::Context::default();
        let mut text = String::new();
        let mut lost_focus_on_enter = false;
        let mut events: Vec<Event> = Vec::new();
        for frame in 0..messages.len() + 2 {
            let input = egui::RawInput {
                events: std::mem::take(&mut events),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut text).id_salt("field"));
                if frame == 0 {
                    r.request_focus();
                }
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    lost_focus_on_enter = true;
                }
            });
            out.textures_delta.clear();
            if let Some(m) = messages.get(frame) {
                events = to_events(m);
            }
        }
        (text, lost_focus_on_enter)
    }

    #[test]
    fn composing_then_committing() {
        let (text, _) = type_into(&["ph", "pht", "phttp", "chttp", "c://"]);
        assert_eq!(text, "http://");
    }

    #[test]
    fn backspace_and_done() {
        let (text, done) = type_into(&["cdevtestx", "b1", "e"]);
        assert_eq!(text, "devtest");
        assert!(done, "Done submits like Enter");
    }

    #[test]
    fn nonsense_is_ignored() {
        assert!(to_events("").is_empty());
        assert!(to_events("z").is_empty());
        assert!(to_events("bx").is_empty());
        assert_eq!(to_events("b2").len(), 4);
    }
}
