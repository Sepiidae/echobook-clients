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
