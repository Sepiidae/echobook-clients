//! Decoded audio from files: symphonia for MP3, AAC (MP4/M4B/M4A), FLAC, Ogg Vorbis and WAV, plus
//! a pure-Rust Opus decoder for Ogg Opus.

use std::fs::File;
use std::path::Path;
use std::sync::OnceLock;

use symphonia::core::audio::{
    AsAudioBufferRef, AudioBuffer, AudioBufferRef, SampleBuffer, Signal, SignalSpec,
};
use symphonia::core::codecs::{
    CODEC_TYPE_NULL, CODEC_TYPE_OPUS, CodecDescriptor, CodecParameters, CodecRegistry, Decoder,
    DecoderOptions, FinalizeResult,
};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, Packet, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::{MetadataOptions, StandardTagKey};
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

use crate::error::{PlayerError, Result};

/// Interleaved 32-bit float audio, pulled a chunk at a time.
pub trait PcmSource: Send {
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> usize;
    /// Total length, if known.
    fn duration_ms(&self) -> Option<u64>;
    /// Append the next chunk of interleaved samples to `out`. `Ok(false)` at the end.
    fn read(&mut self, out: &mut Vec<f32>) -> Result<bool>;
    /// Jump to `ms` from the start. Returns where it landed.
    fn seek(&mut self, ms: u64) -> Result<u64>;
    /// Waiting for data (audio still arriving from a server): a read gives nothing for now.
    fn buffering(&self) -> bool {
        false
    }
}

/// Tags read from a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tags {
    pub title: Option<String>,
    pub album: Option<String>,
    pub artist: Option<String>,
}

fn registry() -> &'static CodecRegistry {
    static REGISTRY: OnceLock<CodecRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut r = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut r);
        r.register_all::<OpusDecoder>();
        r
    })
}

/// A `Read + Seek` of known length, as symphonia wants it.
struct ReadSeek<R> {
    inner: R,
    len: Option<u64>,
}

impl<R: std::io::Read> std::io::Read for ReadSeek<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<R: std::io::Seek> std::io::Seek for ReadSeek<R> {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl<R: std::io::Read + std::io::Seek + Send + Sync> MediaSource for ReadSeek<R> {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

/// A file decoded by symphonia.
pub struct FileSource {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    rate: u32,
    channels: usize,
    duration_ms: Option<u64>,
    time_base: Option<symphonia::core::units::TimeBase>,
    /// Frames still to drop after an accurate seek.
    skip: usize,
    pub tags: Tags,
}

impl FileSource {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(|e| PlayerError::Io(e.to_string()))?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        Self::open_stream(Box::new(file), ext)
    }

    /// Decode from any seekable byte source (a file still downloading, say). `len` is its
    /// length; `ext` the file extension, as a hint to the format.
    pub fn open_reader<R>(reader: R, len: Option<u64>, ext: &str) -> Result<Self>
    where
        R: std::io::Read + std::io::Seek + Send + Sync + 'static,
    {
        Self::open_stream(Box::new(ReadSeek { inner: reader, len }), ext)
    }

    fn open_stream(source: Box<dyn MediaSource>, ext: &str) -> Result<Self> {
        let mss = MediaSourceStream::new(source, Default::default());
        let mut hint = Hint::new();
        if !ext.is_empty() {
            let ext = ext.to_ascii_lowercase();
            // M4B is MP4 with another name.
            hint.with_extension(if ext == "m4b" { "m4a" } else { &ext });
        }
        let mut probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .map_err(|e| PlayerError::Unsupported(e.to_string()))?;
        let mut tags = Tags::default();
        let mut read_tags = |rev: &symphonia::core::meta::MetadataRevision| {
            for t in rev.tags() {
                let v = Some(t.value.to_string()).filter(|v| !v.trim().is_empty());
                match t.std_key {
                    Some(StandardTagKey::TrackTitle) => tags.title = tags.title.take().or(v),
                    Some(StandardTagKey::Album) => tags.album = tags.album.take().or(v),
                    Some(StandardTagKey::Artist) | Some(StandardTagKey::AlbumArtist) => {
                        tags.artist = tags.artist.take().or(v)
                    }
                    _ => {}
                }
            }
        };
        if let Some(m) = probed.metadata.get()
            && let Some(rev) = m.current()
        {
            read_tags(rev);
        }
        let mut format = probed.format;
        if let Some(rev) = format.metadata().current() {
            read_tags(rev);
        }
        let track = format
            .tracks()
            .iter()
            .find(|t| {
                t.codec_params.codec != CODEC_TYPE_NULL && t.codec_params.sample_rate.is_some()
            })
            .ok_or_else(|| PlayerError::Unsupported("a file with no audio".into()))?;
        let params = track.codec_params.clone();
        let track_id = track.id;
        let decoder = registry()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| PlayerError::Unsupported(e.to_string()))?;
        let rate = params.sample_rate.unwrap_or(44_100);
        let channels = params.channels.map(|c| c.count()).unwrap_or(2).max(1);
        let duration_ms = params.n_frames.map(|n| match params.time_base {
            Some(tb) => {
                let t = tb.calc_time(n);
                t.seconds * 1000 + (t.frac * 1000.0) as u64
            }
            None => n * 1000 / u64::from(rate),
        });
        Ok(Self {
            format,
            decoder,
            track_id,
            rate,
            channels,
            duration_ms,
            time_base: params.time_base,
            skip: 0,
            tags,
        })
    }
}

impl PcmSource for FileSource {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> usize {
        self.channels
    }

    fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        // Give up after many bad packets in a row rather than spinning.
        for _ in 0..64 {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(false);
                }
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(PlayerError::Decode(e.to_string())),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                // A damaged packet: skip it.
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => return Err(PlayerError::Decode(e.to_string())),
            };
            let spec = *decoded.spec();
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let mut buf = SampleBuffer::<f32>::new(frames as u64, spec);
            buf.copy_interleaved_ref(decoded);
            let ch = spec.channels.count().max(1);
            let samples = buf.samples();
            let skip = self.skip.min(frames);
            self.skip -= skip;
            // A stream whose channel count changes midway is mapped to the first layout.
            if ch == self.channels {
                out.extend_from_slice(&samples[skip * ch..]);
            } else {
                for f in skip..frames {
                    for c in 0..self.channels {
                        out.push(samples[f * ch + c.min(ch - 1)]);
                    }
                }
            }
            return Ok(true);
        }
        Err(PlayerError::Decode("too many damaged packets".into()))
    }

    fn seek(&mut self, ms: u64) -> Result<u64> {
        let time = Time::new(ms / 1000, (ms % 1000) as f64 / 1000.0);
        let seeked = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| PlayerError::Decode(format!("couldn't seek: {e}")))?;
        self.decoder.reset();
        let to_ms = |ts: u64| match self.time_base {
            Some(tb) => {
                let t = tb.calc_time(ts);
                t.seconds * 1000 + (t.frac * 1000.0) as u64
            }
            None => ts * 1000 / u64::from(self.rate),
        };
        let actual = to_ms(seeked.actual_ts);
        let required = to_ms(seeked.required_ts);
        self.skip = (required.saturating_sub(actual) * u64::from(self.rate) / 1000) as usize;
        Ok(required.max(actual))
    }
}

/// Symphonia has no Opus decoder; this adapts the pure-Rust `opus-decoder` crate.
struct OpusDecoder {
    params: CodecParameters,
    inner: opus_decoder::OpusDecoder,
    channels: usize,
    buf: AudioBuffer<f32>,
    pcm: Vec<f32>,
}

impl Decoder for OpusDecoder {
    fn try_new(
        params: &CodecParameters,
        _options: &DecoderOptions,
    ) -> symphonia::core::errors::Result<Self> {
        let channels = params.channels.map(|c| c.count()).unwrap_or(2);
        if !(1..=2).contains(&channels) {
            return symphonia::core::errors::unsupported_error(
                "opus: only mono and stereo are supported",
            );
        }
        let inner = opus_decoder::OpusDecoder::new(48_000, channels)
            .map_err(|_| SymError::Unsupported("opus: couldn't start the decoder"))?;
        let spec = SignalSpec::new(
            48_000,
            params.channels.unwrap_or(
                symphonia::core::audio::Channels::FRONT_LEFT
                    | symphonia::core::audio::Channels::FRONT_RIGHT,
            ),
        );
        // 120 ms is the longest Opus packet.
        let max = 5760;
        Ok(Self {
            params: params.clone(),
            inner,
            channels,
            buf: AudioBuffer::new(max as u64, spec),
            pcm: vec![0.0; max * channels],
        })
    }

    fn supported_codecs() -> &'static [CodecDescriptor] {
        &[symphonia::core::support_codec!(
            CODEC_TYPE_OPUS,
            "opus",
            "Opus (opus-decoder)"
        )]
    }

    fn reset(&mut self) {
        self.inner.reset();
    }

    fn codec_params(&self) -> &CodecParameters {
        &self.params
    }

    fn decode(&mut self, packet: &Packet) -> symphonia::core::errors::Result<AudioBufferRef<'_>> {
        let n = self
            .inner
            .decode_float(packet.buf(), &mut self.pcm, false)
            .map_err(|_| SymError::DecodeError("opus: bad packet"))?;
        self.buf.clear();
        self.buf.render_reserved(Some(n));
        for c in 0..self.channels {
            let plane = self.buf.chan_mut(c);
            for (i, s) in plane.iter_mut().enumerate().take(n) {
                *s = self.pcm[i * self.channels + c];
            }
        }
        self.buf
            .trim(packet.trim_start() as usize, packet.trim_end() as usize);
        Ok(self.buf.as_audio_buffer_ref())
    }

    fn finalize(&mut self) -> FinalizeResult {
        FinalizeResult::default()
    }

    fn last_decoded(&self) -> AudioBufferRef<'_> {
        self.buf.as_audio_buffer_ref()
    }
}
