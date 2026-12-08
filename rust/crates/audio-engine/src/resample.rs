// SPDX-License-Identifier: MIT
//! Sample-rate conversion to the device rate (02), and channel mapping.
//!
//! [`Resampler`] uses rubato's FFT resampler (fixed ratio, best quality, fast). Equal rates
//! bypass it entirely (R1: no added processing). The resampler's startup delay is trimmed and
//! its tail flushed by [`Resampler::finish`], so a source of `n` frames comes out as exactly
//! `round(n × out_rate / in_rate)` frames: no added silence between gapless episodes.

use audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler as _};

/// Input frames per resampler call.
const CHUNK: usize = 1024;

#[derive(Debug, thiserror::Error)]
#[error("can't resample {from} Hz to {to} Hz: {reason}")]
pub struct ResampleError {
    pub from: u32,
    pub to: u32,
    reason: String,
}

/// Streaming resampler for interleaved `f32`.
pub struct Resampler {
    fft: Option<Fft<f32>>,
    channels: usize,
    in_rate: u32,
    out_rate: u32,
    /// Input not yet processed (less than one chunk).
    pending: Vec<f32>,
    /// Scratch for one call's output.
    scratch: Vec<f32>,
    /// Startup-delay frames still to drop from the output.
    delay_left: usize,
    in_frames: u64,
    out_frames: u64,
}

impl std::fmt::Debug for Resampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resampler")
            .field("in_rate", &self.in_rate)
            .field("out_rate", &self.out_rate)
            .field("channels", &self.channels)
            .finish_non_exhaustive()
    }
}

impl Resampler {
    /// # Errors
    /// [`ResampleError`] if rubato can't build a resampler for these rates.
    ///
    /// # Panics
    /// If `channels` is zero.
    pub fn new(in_rate: u32, out_rate: u32, channels: u16) -> Result<Self, ResampleError> {
        assert!(channels > 0, "channels must be non-zero");
        let ch = usize::from(channels);
        let fft = if in_rate == out_rate {
            None
        } else {
            Some(
                Fft::<f32>::new(
                    in_rate as usize,
                    out_rate as usize,
                    CHUNK,
                    ch,
                    FixedSync::Input,
                )
                .map_err(|e| ResampleError {
                    from: in_rate,
                    to: out_rate,
                    reason: e.to_string(),
                })?,
            )
        };
        let (scratch, delay_left) = fft.as_ref().map_or((Vec::new(), 0), |f| {
            (vec![0.0; f.output_frames_max() * ch], f.output_delay())
        });
        Ok(Self {
            fft,
            channels: ch,
            in_rate,
            out_rate,
            pending: Vec::with_capacity(CHUNK * ch),
            scratch,
            delay_left,
            in_frames: 0,
            out_frames: 0,
        })
    }

    /// Whether rates match and samples pass through untouched.
    #[must_use]
    pub fn is_bypass(&self) -> bool {
        self.fft.is_none()
    }

    /// Appends the resampled form of `input` (interleaved, whole frames) to `out`. Some
    /// output may be held back until more input or [`Resampler::finish`].
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels;
        self.in_frames += (input.len() / ch) as u64;
        if self.fft.is_none() {
            out.extend_from_slice(input);
            self.out_frames += (input.len() / ch) as u64;
            return;
        }
        self.pending.extend_from_slice(input);
        let mut used = 0;
        while (self.pending.len() - used) / ch >= CHUNK {
            self.run(used, None, out);
            used += CHUNK * ch;
        }
        self.pending.drain(..used);
    }

    /// End of stream: flushes everything held back, so the total output is exactly
    /// `round(input × out_rate / in_rate)` frames. Then ready for a new stream.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        if self.fft.is_some() {
            let expected = self.expected_out();
            let partial = self.pending.len() / self.channels;
            self.run(0, Some(partial), out);
            self.pending.clear();
            // Silence pushes the tail out; stop if the resampler ever stops producing.
            while self.out_frames < expected && self.run(0, Some(0), out) > 0 {}
            let excess = self.out_frames.saturating_sub(expected);
            #[expect(clippy::cast_possible_truncation, reason = "less than one chunk")]
            out.truncate(out.len() - excess as usize * self.channels);
        }
        self.reset();
    }

    /// Drops held-back input and state, e.g. after a seek.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.in_frames = 0;
        self.out_frames = 0;
        if let Some(fft) = &mut self.fft {
            fft.reset();
            self.delay_left = fft.output_delay();
        }
    }

    fn expected_out(&self) -> u64 {
        let n = u128::from(self.in_frames) * u128::from(self.out_rate);
        let d = u128::from(self.in_rate);
        u64::try_from((n + d / 2) / d).unwrap_or(u64::MAX)
    }

    /// One resampler call on `pending[offset..]` (a full chunk, or `partial` frames padded
    /// with silence), appending output after the startup delay is used up. Returns the
    /// frames the resampler produced (before trimming the delay).
    fn run(&mut self, offset: usize, partial: Option<usize>, out: &mut Vec<f32>) -> usize {
        let ch = self.channels;
        let Some(fft) = &mut self.fft else { return 0 };
        let in_frames = (self.pending.len() - offset) / ch;
        let out_frames_max = self.scratch.len() / ch;
        // Both sizes are consistent by construction, so these never fail.
        let (Ok(input), Ok(mut output)) = (
            InterleavedSlice::new(&self.pending[offset..], ch, in_frames),
            InterleavedSlice::new_mut(&mut self.scratch, ch, out_frames_max),
        ) else {
            return 0;
        };
        let indexing = partial.map(|n| Indexing {
            input_offset: 0,
            output_offset: 0,
            partial_len: Some(n),
            active_channels_mask: None,
        });
        let Ok((_, written)) = fft.process_into_buffer(&input, &mut output, indexing.as_ref())
        else {
            return 0;
        };
        let skip = self.delay_left.min(written);
        self.delay_left -= skip;
        out.extend_from_slice(&self.scratch[skip * ch..written * ch]);
        self.out_frames += (written - skip) as u64;
        written
    }
}

/// Maps interleaved frames from `in_ch` to `out_ch` channels, appending to `out`:
/// same count copies; mono goes to every output channel; down to mono averages; otherwise
/// the first channels are kept and extra output channels are silent.
///
/// # Panics
/// If either channel count is zero.
pub fn remap_channels(input: &[f32], in_ch: usize, out_ch: usize, out: &mut Vec<f32>) {
    assert!(in_ch > 0 && out_ch > 0, "channel counts must be non-zero");
    if in_ch == out_ch {
        out.extend_from_slice(input);
        return;
    }
    out.reserve(input.len() / in_ch * out_ch);
    for frame in input.chunks_exact(in_ch) {
        if in_ch == 1 {
            out.extend(std::iter::repeat_n(frame[0], out_ch));
        } else if out_ch == 1 {
            #[expect(clippy::cast_precision_loss, reason = "channel counts are tiny")]
            out.push(frame.iter().sum::<f32>() / in_ch as f32);
        } else {
            out.extend((0..out_ch).map(|c| frame.get(c).copied().unwrap_or(0.0)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[expect(clippy::cast_precision_loss, reason = "test signal math")]
    fn sine(freq: f64, rate: u32, frames: usize, channels: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                #[expect(clippy::cast_possible_truncation, reason = "test signal")]
                let s = (0.5
                    * (2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(rate)).sin())
                    as f32;
                std::iter::repeat_n(s, channels)
            })
            .collect()
    }

    #[expect(clippy::cast_precision_loss, reason = "test signal math")]
    fn frequency(samples: &[f32], channels: usize, rate: u32) -> f64 {
        let ch: Vec<f32> = samples.iter().step_by(channels).copied().collect();
        let edge = ch.len() / 10;
        let mid = &ch[edge..ch.len() - edge];
        let crossings = mid.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        crossings as f64 * f64::from(rate) / mid.len() as f64
    }

    fn resample_all(r: &mut Resampler, input: &[f32], chunk_frames: usize, ch: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for c in input.chunks(chunk_frames * ch) {
            r.process(c, &mut out);
        }
        r.finish(&mut out);
        out
    }

    #[test]
    fn equal_rates_bypass_untouched() {
        let mut r = Resampler::new(48_000, 48_000, 2).unwrap();
        assert!(r.is_bypass());
        let input = sine(440.0, 48_000, 1000, 2);
        let out = resample_all(&mut r, &input, 333, 2);
        assert_eq!(out, input, "bit-identical (R1)");
    }

    #[test]
    fn exact_length_and_pitch_44k_to_48k() {
        let mut r = Resampler::new(44_100, 48_000, 2).unwrap();
        assert!(!r.is_bypass());
        let input = sine(440.0, 44_100, 44_100, 2);
        let out = resample_all(&mut r, &input, 4096, 2);
        assert_eq!(out.len() / 2, 48_000, "no added or lost frames");
        assert!((frequency(&out, 2, 48_000) - 440.0).abs() < 2.0);
        let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.5).abs() < 0.02, "peak {peak}");
    }

    #[test]
    fn startup_delay_is_trimmed() {
        // An impulse at frame 0 should come out at (about) frame 0, not after the delay.
        let mut r = Resampler::new(44_100, 48_000, 1).unwrap();
        let mut input = vec![0.0f32; 8_000];
        input[0] = 1.0;
        let out = resample_all(&mut r, &input, 8_000, 1);
        let at = out
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .unwrap()
            .0;
        assert!(at <= 2, "impulse at {at}");
    }

    #[test]
    fn chunking_does_not_change_the_result() {
        let input = sine(1000.0, 48_000, 20_000, 1);
        let a = resample_all(
            &mut Resampler::new(48_000, 44_100, 1).unwrap(),
            &input,
            20_000,
            1,
        );
        let b = resample_all(
            &mut Resampler::new(48_000, 44_100, 1).unwrap(),
            &input,
            77,
            1,
        );
        assert_eq!(a.len(), 18_375);
        assert_eq!(a.len(), b.len());
        let diff = a
            .iter()
            .zip(&b)
            .map(|(x, y)| (x - y).abs())
            .fold(0.0, f32::max);
        assert!(diff < 1e-5, "{diff}");
    }

    #[test]
    fn short_input_still_comes_out_whole() {
        let mut r = Resampler::new(22_050, 48_000, 2).unwrap();
        let out = resample_all(&mut r, &sine(440.0, 22_050, 100, 2), 100, 2);
        assert_eq!(out.len() / 2, 218, "round(100 × 48000 / 22050)");
    }

    #[test]
    fn finish_resets_for_the_next_stream() {
        let mut r = Resampler::new(44_100, 48_000, 1).unwrap();
        let input = sine(440.0, 44_100, 10_000, 1);
        let first = resample_all(&mut r, &input, 1000, 1);
        let second = resample_all(&mut r, &input, 1000, 1);
        assert_eq!(first, second);
    }

    #[test]
    fn unsupported_rates_are_an_error() {
        let err = Resampler::new(0, 48_000, 2).unwrap_err();
        assert!(
            err.to_string()
                .starts_with("can't resample 0 Hz to 48000 Hz"),
            "{err}"
        );
        assert!(format!("{:?}", Resampler::new(44_100, 48_000, 2).unwrap()).contains("44100"));
    }

    #[test]
    fn remap_same_mono_up_and_down() {
        let mut out = Vec::new();
        remap_channels(&[0.1, 0.2, 0.3, 0.4], 2, 2, &mut out);
        assert_eq!(out, [0.1, 0.2, 0.3, 0.4]);
        out.clear();
        remap_channels(&[0.5, -0.5], 1, 2, &mut out);
        assert_eq!(out, [0.5, 0.5, -0.5, -0.5]);
        out.clear();
        remap_channels(&[0.2, 0.4, 1.0, 0.0], 2, 1, &mut out);
        assert_eq!(out, [0.3, 0.5]);
        out.clear();
        remap_channels(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6], 6, 2, &mut out);
        assert_eq!(out, [0.1, 0.2], "5.1 keeps front left/right");
        out.clear();
        remap_channels(&[0.1, 0.2], 2, 4, &mut out);
        assert_eq!(out, [0.1, 0.2, 0.0, 0.0]);
    }
}
