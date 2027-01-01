//! Sound output. The [`Engine`] is shared with the sound card's callback; [`Player`] is the handle
//! the UI keeps.

use std::sync::{Arc, Mutex, MutexGuard};

use crate::book::AudioBook;
use crate::engine::{Engine, Opener, Status};
use crate::error::Result;

/// Something that pulls audio from the engine: a sound card, or nothing at all.
pub trait AudioOutput {
    /// The sample rate and channel count the output wants.
    fn format(&self) -> (u32, usize);
    /// Begin pulling from `engine`. Keep whatever it returns alive for as long as sound plays.
    fn start(&mut self, engine: Arc<Mutex<Engine>>) -> Result<()>;
}

/// No sound card: the engine runs only when something calls [`Engine::render`] (tests, or a
/// device with no audio).
#[derive(Debug, Clone, Copy)]
pub struct NullOutput {
    pub rate: u32,
    pub channels: usize,
}

impl AudioOutput for NullOutput {
    fn format(&self) -> (u32, usize) {
        (self.rate, self.channels)
    }

    fn start(&mut self, _engine: Arc<Mutex<Engine>>) -> Result<()> {
        Ok(())
    }
}

struct NoBook;

impl Opener for NoBook {
    fn open(&self, _track: usize) -> Result<Box<dyn crate::source::PcmSource>> {
        Err(crate::error::PlayerError::Io("nothing loaded".into()))
    }
}

/// The UI's handle on playback.
pub struct Player {
    engine: Arc<Mutex<Engine>>,
    _output: Box<dyn AudioOutput>,
}

impl Player {
    pub fn new(mut output: Box<dyn AudioOutput>) -> Result<Self> {
        let (rate, channels) = output.format();
        let engine = Arc::new(Mutex::new(Engine::new(rate, channels, Box::new(NoBook))));
        output.start(engine.clone())?;
        Ok(Self {
            engine,
            _output: output,
        })
    }

    /// The default sound card, if the build has one; otherwise a silent output.
    pub fn with_default_output() -> Result<Self> {
        #[cfg(feature = "cpal")]
        {
            Self::new(Box::new(crate::cpal_output::CpalOutput::default_device()?))
        }
        #[cfg(not(feature = "cpal"))]
        {
            Self::new(Box::new(NullOutput {
                rate: 48_000,
                channels: 2,
            }))
        }
    }

    /// Lock the engine to control it. Keep the lock short: the sound card waits on it.
    pub fn engine(&self) -> MutexGuard<'_, Engine> {
        // A panic in the audio thread poisons the lock; carry on with the data as it is.
        self.engine.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn shared(&self) -> Arc<Mutex<Engine>> {
        self.engine.clone()
    }

    pub fn load(&self, book: AudioBook, opener: Box<dyn Opener>, start_ms: u64) {
        self.engine().load(book, opener, start_ms);
    }

    pub fn status(&self) -> Status {
        self.engine().status()
    }
}
