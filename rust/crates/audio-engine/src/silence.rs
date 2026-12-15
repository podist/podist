// SPDX-License-Identifier: MIT
//! Silence detection: the level of every 10 ms of audio, and the quiet runs in it.
//!
//! [`LevelMeter`] takes decoded chunks as they come (a file still growing included) and
//! keeps one level per frame; [`find_silences`] reads those levels against the audio's own
//! loudness, so a quiet recording and a loud one find the same pauses.

use crate::decode::Format;

/// Length of one level frame.
pub const FRAME_MS: u64 = 10;

/// The lowest level kept, in dBFS: digital silence reads as this.
pub const LEVEL_MIN: i8 = -127;

/// Measures each 10 ms frame of audio: the RMS level of its mono downmix, in whole dBFS.
/// Frame edges follow the sample count, so at rates that don't divide into 10 ms
/// (22,050 Hz: 220.5 samples) frames alternate in length and never drift from real time.
#[derive(Debug, Default)]
pub struct LevelMeter {
    format: Option<Format>,
    /// Samples per channel since the format began, and whole frames since then.
    samples: u64,
    frames: u64,
    /// Sum of squares of the frame so far, and its length in samples per channel.
    sum: f64,
    filled: u64,
    levels: Vec<i8>,
}

impl LevelMeter {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a chunk of interleaved samples in `format`. A change of format (a chained
    /// stream) drops the part frame before it.
    pub fn push(&mut self, format: Format, samples: &[f32]) {
        if self.format != Some(format) {
            self.format = Some(format);
            self.samples = 0;
            self.frames = 0;
            self.sum = 0.0;
            self.filled = 0;
        }
        let rate = u64::from(format.sample_rate.max(1));
        // Where the frame being filled ends, in samples since the format began.
        let end = |frames: u64| ((frames + 1) * rate * FRAME_MS).div_ceil(1000);
        let mut frame_end = end(self.frames);
        let channels = usize::from(format.channels.max(1));
        let scale = 1.0 / f64::from(format.channels.max(1));
        for frame in samples.chunks_exact(channels) {
            let mono = frame.iter().map(|&s| f64::from(s)).sum::<f64>() * scale;
            self.sum += mono * mono;
            self.filled += 1;
            self.samples += 1;
            if self.samples >= frame_end {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "a frame is at most a few thousand samples"
                )]
                let mean = self.sum / self.filled as f64;
                self.levels.push(to_db(mean));
                self.sum = 0.0;
                self.filled = 0;
                self.frames += 1;
                frame_end = end(self.frames);
            }
        }
    }

    /// One level per whole frame so far, in dBFS (`LEVEL_MIN` to 0).
    #[must_use]
    pub fn levels(&self) -> &[i8] {
        &self.levels
    }

    /// How much audio the levels cover.
    #[must_use]
    pub fn measured_ms(&self) -> u64 {
        self.levels.len() as u64 * FRAME_MS
    }
}

/// A mean square as whole dBFS, clamped to `LEVEL_MIN..=0`.
fn to_db(mean_square: f64) -> i8 {
    if mean_square <= 0.0 {
        return LEVEL_MIN;
    }
    let db = (10.0 * mean_square.log10()).round();
    #[expect(
        clippy::cast_possible_truncation,
        reason = "clamped to the i8 range first"
    )]
    let level = db.clamp(f64::from(LEVEL_MIN), 0.0) as i8;
    level
}

/// What counts as silence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SilenceRules {
    /// A frame this many dB below the reference level is quiet.
    pub below_reference_db: u8,
    /// Frames above this are voiced (their median is the reference), and a frame at or
    /// below it is always quiet, however quiet the audio.
    pub floor_dbfs: i8,
    /// A quiet run this long or longer is a silence.
    pub min_ms: u64,
}

/// A silence, in ms from the start of the audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start_ms: u64,
    pub end_ms: u64,
}

/// The silences in `levels`: runs of quiet frames at least `rules.min_ms` long. The
/// reference is the median level of the voiced frames. Unless `complete`, a quiet run
/// reaching the end of the levels is left out: where it ends isn't known yet.
#[must_use]
pub fn find_silences(levels: &[i8], rules: &SilenceRules, complete: bool) -> Vec<Span> {
    let threshold = threshold(levels, rules);
    let min_frames = rules.min_ms.div_ceil(FRAME_MS).max(1);
    let mut out = Vec::new();
    let mut run_start = None;
    for (i, &level) in levels.iter().enumerate() {
        let quiet = i16::from(level) <= threshold;
        match (quiet, run_start) {
            (true, None) => run_start = Some(i),
            (false, Some(start)) => {
                push_run(&mut out, start, i, min_frames);
                run_start = None;
            }
            _ => {}
        }
    }
    if let (Some(start), true) = (run_start, complete) {
        push_run(&mut out, start, levels.len(), min_frames);
    }
    out
}

fn push_run(out: &mut Vec<Span>, start: usize, end: usize, min_frames: u64) {
    if (end - start) as u64 >= min_frames {
        out.push(Span {
            start_ms: start as u64 * FRAME_MS,
            end_ms: end as u64 * FRAME_MS,
        });
    }
}

/// The level at or below which a frame is quiet: `below_reference_db` under the median of
/// the voiced frames, but never under the floor.
fn threshold(levels: &[i8], rules: &SilenceRules) -> i16 {
    let floor = i16::from(rules.floor_dbfs);
    // Levels are whole dB in -127..=0: a histogram gives the median directly.
    let mut counts = [0usize; 128];
    let mut voiced = 0usize;
    for &level in levels {
        if i16::from(level) > floor {
            counts[usize::from(level.unsigned_abs())] += 1;
            voiced += 1;
        }
    }
    if voiced == 0 {
        return floor;
    }
    // From the loudest (0 dB) down, the level where half the voiced frames are reached.
    let half = voiced.div_ceil(2);
    let mut seen = 0;
    let mut median = floor;
    for (abs, &count) in counts.iter().enumerate() {
        seen += count;
        if seen >= half {
            median = -i16::try_from(abs).unwrap_or(127);
            break;
        }
    }
    (median - i16::from(rules.below_reference_db)).max(floor)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: SilenceRules = SilenceRules {
        below_reference_db: 30,
        floor_dbfs: -60,
        min_ms: 600,
    };

    fn format(channels: u16) -> Format {
        Format {
            sample_rate: 8_000,
            channels,
        }
    }

    /// `ms` of a constant-amplitude signal (its RMS is `amplitude`), interleaved.
    fn tone(ms: u64, amplitude: f32, channels: u16) -> Vec<f32> {
        let n = usize::try_from(ms * 8).unwrap() * usize::from(channels);
        (0..n)
            .map(|i| {
                if (i / usize::from(channels)) % 2 == 0 {
                    amplitude
                } else {
                    -amplitude
                }
            })
            .collect()
    }

    #[test]
    fn levels_are_the_rms_of_each_frame_in_dbfs() {
        let mut m = LevelMeter::new();
        m.push(format(1), &tone(30, 1.0, 1));
        m.push(format(1), &tone(20, 0.1, 1));
        m.push(format(1), &tone(10, 0.0, 1));
        // A part frame isn't a level yet.
        m.push(format(1), &tone(5, 0.5, 1));
        assert_eq!(m.levels(), &[0, 0, 0, -20, -20, LEVEL_MIN]);
        assert_eq!(m.measured_ms(), 60);
    }

    #[test]
    fn stereo_is_downmixed_so_opposite_channels_cancel() {
        let mut m = LevelMeter::new();
        m.push(format(2), &tone(10, 0.1, 2));
        let opposite: Vec<f32> = tone(10, 0.1, 2)
            .chunks(2)
            .flat_map(|f| [f[0], -f[1]])
            .collect();
        m.push(format(2), &opposite);
        assert_eq!(m.levels(), &[-20, LEVEL_MIN]);
    }

    #[test]
    fn frames_keep_to_real_time_at_rates_not_dividing_into_10_ms() {
        let mut m = LevelMeter::new();
        let f = Format {
            sample_rate: 22_050,
            channels: 1,
        };
        // 10 min, in 1 s chunks: exactly 60,000 frames, not 60,136 (220-sample frames).
        let second = vec![0.1; 22_050];
        for _ in 0..600 {
            m.push(f, &second);
        }
        assert_eq!(m.levels().len(), 60_000);
        assert_eq!(m.measured_ms(), 600_000);
    }

    #[test]
    fn frames_span_chunks_and_a_new_format_drops_the_part_frame() {
        let mut m = LevelMeter::new();
        let t = tone(10, 0.1, 1);
        m.push(format(1), &t[..30]);
        m.push(format(1), &t[30..]);
        assert_eq!(m.levels(), &[-20]);
        m.push(format(1), &t[..30]);
        let other = Format {
            sample_rate: 16_000,
            channels: 1,
        };
        m.push(other, &vec![0.1; 160]);
        assert_eq!(
            m.levels(),
            &[-20, -20],
            "one 10 ms frame at 16 kHz, nothing from before"
        );
    }

    /// Levels: `speech` frames at -20 dB, then the given runs.
    fn levels(runs: &[(i8, usize)]) -> Vec<i8> {
        runs.iter()
            .flat_map(|&(level, n)| std::iter::repeat_n(level, n))
            .collect()
    }

    #[test]
    fn a_silence_is_a_long_enough_run_well_below_the_speech() {
        // Speech at -20: quiet is -50 or below.
        let l = levels(&[
            (-20, 100),
            (-55, 60),
            (-20, 100),
            (-55, 59),
            (-20, 50),
            (-45, 80),
            (-20, 10),
        ]);
        assert_eq!(
            find_silences(&l, &RULES, true),
            vec![Span {
                start_ms: 1000,
                end_ms: 1600
            }],
            "59 frames is under 600 ms, and -45 is only 25 dB down"
        );
    }

    #[test]
    fn the_reference_follows_the_audio_but_not_under_the_floor() {
        // Quiet speech at -40: 30 dB down would be -70, so the floor (-60) decides.
        let l = levels(&[(-40, 100), (-65, 70), (-40, 100), (-58, 70), (-40, 10)]);
        assert_eq!(find_silences(&l, &RULES, true).len(), 1);
        // Loud speech at -10: -40 is quiet.
        let l = levels(&[(-10, 100), (-40, 70), (-10, 10)]);
        assert_eq!(find_silences(&l, &RULES, true).len(), 1);
        // The reference is the median of voiced frames: a long quiet stretch doesn't move it.
        let l = levels(&[
            (-20, 100),
            (LEVEL_MIN, 1000),
            (-20, 10),
            (-55, 70),
            (-20, 10),
        ]);
        assert_eq!(find_silences(&l, &RULES, true).len(), 2);
        // Nothing voiced: only the floor.
        let l = levels(&[(-70, 70)]);
        assert_eq!(find_silences(&l, &RULES, true).len(), 1);
    }

    #[test]
    fn a_run_reaching_the_end_counts_only_once_the_audio_is_complete() {
        let l = levels(&[(-20, 100), (-60, 70)]);
        assert_eq!(find_silences(&l, &RULES, false), []);
        assert_eq!(
            find_silences(&l, &RULES, true),
            vec![Span {
                start_ms: 1000,
                end_ms: 1700
            }]
        );
        assert_eq!(find_silences(&[], &RULES, true), []);
    }
}
