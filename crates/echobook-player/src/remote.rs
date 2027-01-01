//! Commands from outside the app's own screen: a media notification, the lock screen, headset
//! buttons, and the system's audio focus (a phone call, a navigation prompt) and "audio becoming
//! noisy" (headphones unplugged). The Android shell receives them as strings and applies them
//! here, so the rules are the same on every platform and testable without a device.

use crate::engine::{Engine, State};

/// Gain while another app's short sound (a navigation prompt) plays over the book.
pub const DUCK_VOLUME: f32 = 0.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Play,
    Pause,
    Toggle,
    /// Back 30 seconds.
    Back,
    /// Forward 30 seconds.
    Forward,
    NextChapter,
    PreviousChapter,
    /// Jump to this position in the whole book.
    SeekTo(u64),
    /// Another app needs the sound for a while (a call): pause, and resume when it's over.
    PauseTransient,
    /// Another app plays something short over us: lower the volume.
    Duck,
    /// The sound is ours again: full volume, and resume if a transient loss paused us.
    FocusGained,
}

impl Command {
    /// The name the Android shim uses (`"play"`, `"seek:90000"`, ...).
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "play" => Self::Play,
            "pause" => Self::Pause,
            "toggle" => Self::Toggle,
            "back" => Self::Back,
            "forward" => Self::Forward,
            "next_chapter" => Self::NextChapter,
            "previous_chapter" => Self::PreviousChapter,
            "pause_transient" => Self::PauseTransient,
            "duck" => Self::Duck,
            "focus_gained" => Self::FocusGained,
            _ => Self::SeekTo(s.strip_prefix("seek:")?.parse().ok()?),
        })
    }
}

/// Remembers what the system did to playback, so it can be undone.
#[derive(Debug, Default)]
pub struct Remote {
    /// A transient focus loss paused playback (as opposed to the user).
    paused_for_focus: bool,
}

impl Remote {
    pub fn apply(&mut self, e: &mut Engine, command: Command) {
        match command {
            Command::Play => {
                self.paused_for_focus = false;
                e.play();
            }
            Command::Pause => {
                self.paused_for_focus = false;
                e.pause();
            }
            Command::Toggle => {
                self.paused_for_focus = false;
                e.toggle();
            }
            Command::Back => e.skip(false),
            Command::Forward => e.skip(true),
            Command::NextChapter => e.next_chapter(),
            Command::PreviousChapter => e.previous_chapter(),
            Command::SeekTo(ms) => e.seek(ms),
            Command::PauseTransient => {
                if e.state() == State::Playing {
                    e.pause();
                    self.paused_for_focus = true;
                }
            }
            Command::Duck => e.set_volume(DUCK_VOLUME),
            Command::FocusGained => {
                e.set_volume(1.0);
                if self.paused_for_focus {
                    self.paused_for_focus = false;
                    e.play();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(Command::parse("play"), Some(Command::Play));
        assert_eq!(Command::parse("focus_gained"), Some(Command::FocusGained));
        assert_eq!(Command::parse("seek:90000"), Some(Command::SeekTo(90_000)));
        assert_eq!(Command::parse("seek:x"), None);
        assert_eq!(Command::parse("rewind"), None);
    }
}
