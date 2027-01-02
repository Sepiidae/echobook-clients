//! EchoBook's listening engine, with no UI: MP3, M4B/M4A (AAC), FLAC, Ogg Vorbis and Ogg Opus;
//! chapters; seeking and ±30 s skips; 0.5–3× speed with the pitch kept (WSOLA time stretching);
//! and the basic sleep timer.
//!
//! - [`engine::Engine`] is the state machine. It is driven by whoever pulls audio from it, so tests
//!   run it without a sound card.
//! - [`output::Player`] ties an engine to an [`output::AudioOutput`] (cpal by default).
//! - [`remote`] applies commands from a media notification, headset or the system's audio focus.

pub mod book;
#[cfg(feature = "cpal")]
pub mod cpal_output;
pub mod dsp;
pub mod engine;
pub mod error;
pub mod mp4;
pub mod output;
pub mod remote;
pub mod source;
pub mod stream;

pub use book::{AudioBook, Chapter, Track};
pub use engine::{Engine, Opener, State, Status};
pub use error::{PlayerError, Result};
pub use output::{AudioOutput, NullOutput, Player};
pub use source::PcmSource;
