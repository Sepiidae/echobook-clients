//! Output through cpal (Apache-2.0): CoreAudio, WASAPI, ALSA, AAudio.

use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::engine::Engine;
use crate::error::{PlayerError, Result};
use crate::output::AudioOutput;

pub struct CpalOutput {
    device: cpal::Device,
    config: cpal::StreamConfig,
    format: cpal::SampleFormat,
    stream: Option<cpal::Stream>,
}

impl CpalOutput {
    pub fn default_device() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| PlayerError::Output("no sound output device".into()))?;
        let supported = device
            .default_output_config()
            .map_err(|e| PlayerError::Output(e.to_string()))?;
        Ok(Self {
            device,
            format: supported.sample_format(),
            config: supported.config(),
            stream: None,
        })
    }
}

fn err(e: impl std::fmt::Display) -> PlayerError {
    PlayerError::Output(e.to_string())
}

impl AudioOutput for CpalOutput {
    fn format(&self) -> (u32, usize) {
        (self.config.sample_rate, usize::from(self.config.channels))
    }

    fn start(&mut self, engine: Arc<Mutex<Engine>>) -> Result<()> {
        let on_error = |e: cpal::Error| eprintln!("EchoBook audio output error: {e}");
        let stream = match self.format {
            cpal::SampleFormat::F32 => self
                .device
                .build_output_stream::<f32, _, _>(
                    self.config,
                    move |out, _| {
                        let mut e = engine.lock().unwrap_or_else(|p| p.into_inner());
                        e.render(out);
                    },
                    on_error,
                    None,
                )
                .map_err(err)?,
            cpal::SampleFormat::I16 => {
                let mut buf = Vec::new();
                self.device
                    .build_output_stream::<i16, _, _>(
                        self.config,
                        move |out, _| {
                            buf.resize(out.len(), 0.0);
                            engine
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .render(&mut buf);
                            for (o, s) in out.iter_mut().zip(&buf) {
                                *o = (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
                            }
                        },
                        on_error,
                        None,
                    )
                    .map_err(err)?
            }
            other => {
                return Err(PlayerError::Output(format!(
                    "unsupported sample format {other:?}"
                )));
            }
        };
        stream.play().map_err(err)?;
        self.stream = Some(stream);
        Ok(())
    }
}
