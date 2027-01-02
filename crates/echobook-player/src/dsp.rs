//! Sample processing between the decoder and the sound card: channel mapping, sample-rate
//! conversion, and time stretching (speed without a pitch change).

/// Map interleaved audio from `from` channels to `to` channels: mono is copied to every channel,
/// more channels than the output are folded down (mono output gets their average).
pub fn map_channels(input: &[f32], from: usize, to: usize, out: &mut Vec<f32>) {
    if from == to {
        out.extend_from_slice(input);
        return;
    }
    for frame in input.chunks_exact(from.max(1)) {
        if to == 1 {
            out.push(frame.iter().sum::<f32>() / frame.len() as f32);
        } else if from == 1 {
            out.extend(std::iter::repeat_n(frame[0], to));
        } else {
            for c in 0..to {
                out.push(frame[c.min(from - 1)]);
            }
        }
    }
}

/// Linear-interpolation sample-rate converter for interleaved audio. Good enough for speech,
/// cheap enough for phones.
#[derive(Debug, Clone)]
pub struct Resampler {
    from: u32,
    to: u32,
    channels: usize,
    /// Position of the next output frame, in input frames, relative to `last`.
    pos: f64,
    /// The last input frame of the previous chunk (interpolation needs one frame of history).
    last: Vec<f32>,
}

impl Resampler {
    pub fn new(from: u32, to: u32, channels: usize) -> Self {
        Self {
            from,
            to,
            channels,
            pos: 0.0,
            last: Vec::new(),
        }
    }

    pub fn is_identity(&self) -> bool {
        self.from == self.to
    }

    /// The input sample rate.
    pub fn from_rate(&self) -> u32 {
        self.from
    }

    pub fn reset(&mut self) {
        self.pos = 0.0;
        self.last.clear();
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.is_identity() {
            out.extend_from_slice(input);
            return;
        }
        let ch = self.channels;
        // Frames: history frame (if any) followed by the new ones.
        let mut frames: Vec<f32> = Vec::with_capacity(self.last.len() + input.len());
        frames.extend_from_slice(&self.last);
        frames.extend_from_slice(input);
        let n = frames.len() / ch;
        if n < 2 {
            self.last = frames;
            return;
        }
        let step = f64::from(self.from) / f64::from(self.to);
        while self.pos + 1.0 < n as f64 {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..ch {
                let a = frames[i * ch + c];
                let b = frames[(i + 1) * ch + c];
                out.push(a + (b - a) * t);
            }
            self.pos += step;
        }
        // Keep the last frame; positions are now relative to it.
        self.pos -= (n - 1) as f64;
        self.last = frames[(n - 1) * ch..].to_vec();
    }
}

/// WSOLA (waveform-similarity overlap-add) time stretching: plays `speed` times faster without
/// changing the pitch. Works on interleaved audio at the output rate.
#[derive(Debug, Clone)]
pub struct Stretcher {
    channels: usize,
    speed: f64,
    /// Overlap and output hop, in frames (~20 ms).
    hop: usize,
    /// How far either side of the ideal position to look for the best match, in frames.
    search: usize,
    input: Vec<f32>,
    /// Ideal position of the next segment in `input`, in frames.
    nominal: f64,
    /// Where the previous segment started in `input`; `None` before the first.
    prev: Option<usize>,
    fade: Vec<f32>,
}

impl Stretcher {
    pub fn new(rate: u32, channels: usize) -> Self {
        let hop = (rate as usize / 50).max(64);
        let fade = (0..hop)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::PI * i as f32 / hop as f32).cos())
            .collect();
        Self {
            channels,
            speed: 1.0,
            hop,
            search: hop / 2,
            input: Vec::new(),
            nominal: 0.0,
            prev: None,
            fade,
        }
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    pub fn set_speed(&mut self, speed: f64) {
        if (speed - self.speed).abs() > f64::EPSILON {
            self.speed = speed;
            // Keep buffered audio, start matching afresh.
            let at = self
                .prev
                .map(|p| p + self.hop)
                .unwrap_or(self.nominal as usize);
            self.drop_front(at.min(self.frames()));
            self.prev = None;
            self.nominal = 0.0;
        }
    }

    pub fn reset(&mut self) {
        self.input.clear();
        self.prev = None;
        self.nominal = 0.0;
    }

    /// Frames waiting inside the stretcher (for latency accounting), in input frames.
    pub fn buffered_frames(&self) -> usize {
        self.frames().saturating_sub(self.nominal as usize)
    }

    fn frames(&self) -> usize {
        self.input.len() / self.channels
    }

    fn drop_front(&mut self, frames: usize) {
        self.input.drain(..frames * self.channels);
        self.nominal -= frames as f64;
        if let Some(p) = &mut self.prev {
            *p -= frames;
        }
    }

    /// Feed input; stretched output is appended to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels;
        if (self.speed - 1.0).abs() < 1e-6 && self.prev.is_none() && self.input.is_empty() {
            out.extend_from_slice(input);
            return;
        }
        self.input.extend_from_slice(input);
        let hop = self.hop;
        loop {
            let nominal = self.nominal.round() as usize;
            let lo = nominal.saturating_sub(self.search);
            let hi = nominal + self.search;
            // Need: candidate windows up to hi + hop, and the previous segment's continuation.
            let need = (hi + hop).max(self.prev.map(|p| p + 2 * hop).unwrap_or(0));
            if self.frames() < need {
                break;
            }
            let best = match self.prev {
                None => nominal,
                Some(p) => {
                    let target = p + hop;
                    // Coarse search every 4th position on every 4th frame, then refine around
                    // the best: about 1/30 of the work of a full search, which phones (and
                    // debug builds) need.
                    let score = |this: &Self, cand: usize, stride: usize| {
                        let mut acc = 0.0f32;
                        let mut i = 0;
                        while i < hop {
                            acc += this.mono(target + i) * this.mono(cand + i);
                            i += stride;
                        }
                        acc
                    };
                    let mut best = (f32::MIN, nominal);
                    let mut cand = lo;
                    while cand <= hi {
                        let sc = score(self, cand, 4);
                        if sc > best.0 {
                            best = (sc, cand);
                        }
                        cand += 4;
                    }
                    let centre = best.1;
                    let mut best = (f32::MIN, centre);
                    for cand in centre.saturating_sub(3).max(lo)..=(centre + 3).min(hi) {
                        let sc = score(self, cand, 2);
                        if sc > best.0 {
                            best = (sc, cand);
                        }
                    }
                    best.1
                }
            };
            match self.prev {
                None => {
                    // The first segment fades in from nothing... but that would dip the level,
                    // so the first half-segment is copied as is.
                    out.extend_from_slice(&self.input[best * ch..(best + hop) * ch]);
                }
                Some(p) => {
                    let tail = p + hop;
                    for i in 0..hop {
                        let w = self.fade[i];
                        for c in 0..ch {
                            let a = self.input[(tail + i) * ch + c];
                            let b = self.input[(best + i) * ch + c];
                            out.push(a * (1.0 - w) + b * w);
                        }
                    }
                }
            }
            self.prev = Some(best);
            self.nominal += hop as f64 * self.speed;
            // Forget input nothing will look at again.
            let keep_from = self
                .prev
                .unwrap_or(0)
                .min((self.nominal as usize).saturating_sub(self.search));
            if keep_from > 4 * hop {
                self.drop_front(keep_from);
            }
        }
    }

    #[inline]
    fn mono(&self, frame: usize) -> f32 {
        let ch = self.channels;
        if ch == 1 {
            self.input[frame]
        } else {
            self.input[frame * ch] + self.input[frame * ch + 1]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels() {
        let mut out = Vec::new();
        map_channels(&[1.0, 2.0], 1, 2, &mut out);
        assert_eq!(out, [1.0, 1.0, 2.0, 2.0]);
        out.clear();
        map_channels(&[1.0, 3.0], 2, 1, &mut out);
        assert_eq!(out, [2.0]);
        out.clear();
        map_channels(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 6, 2, &mut out);
        assert_eq!(out, [1.0, 2.0]);
    }

    #[test]
    fn resampling_changes_the_length_by_the_ratio() {
        let mut r = Resampler::new(22_050, 44_100, 1);
        let input: Vec<f32> = (0..22_050).map(|i| i as f32).collect();
        let mut out = Vec::new();
        for chunk in input.chunks(1000) {
            r.process(chunk, &mut out);
        }
        assert!((out.len() as i64 - 44_100).abs() <= 2, "{}", out.len());
        // A ramp stays a ramp: halfway values appear between input samples.
        assert_eq!(out[0], 0.0);
        assert_eq!(out[1], 0.5);
        assert_eq!(out[2], 1.0);
    }

    fn sine(rate: u32, hz: f32, secs: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize)
            .map(|i| (i as f32 * hz * std::f32::consts::TAU / rate as f32).sin())
            .collect()
    }

    /// Count upward zero crossings per second: a pitch estimate.
    fn pitch(samples: &[f32], rate: u32) -> f32 {
        let ups = samples
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        ups as f32 * rate as f32 / samples.len() as f32
    }

    #[test]
    fn stretching_keeps_pitch_and_changes_length() {
        let rate = 16_000;
        let input = sine(rate, 220.0, 4.0);
        for speed in [0.5, 1.5, 2.0, 3.0] {
            let mut s = Stretcher::new(rate, 1);
            s.set_speed(speed);
            let mut out = Vec::new();
            for chunk in input.chunks(512) {
                s.process(chunk, &mut out);
            }
            let expected = input.len() as f64 / speed;
            let ratio = out.len() as f64 / expected;
            assert!(
                (0.9..1.05).contains(&ratio),
                "speed {speed}: length ratio {ratio}"
            );
            let p = pitch(&out[rate as usize / 10..], rate);
            assert!((p - 220.0).abs() < 8.0, "speed {speed}: pitch {p}");
        }
    }

    #[test]
    fn normal_speed_passes_through() {
        let mut s = Stretcher::new(8_000, 2);
        let mut out = Vec::new();
        s.process(&[0.1, 0.2, 0.3, 0.4], &mut out);
        assert_eq!(out, [0.1, 0.2, 0.3, 0.4]);
    }
}
