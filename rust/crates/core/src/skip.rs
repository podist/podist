// SPDX-License-Identifier: GPL-3.0-or-later
//! Smart skip (10, R14, R15 snap): where a back/forward press lands, and how presses count
//! as single and double taps. No I/O; table-tested (08).

use std::time::{Duration, Instant};

/// A silence in an episode, in ms from its start (10: "what counts as silence").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Silence {
    pub start_ms: u64,
    pub end_ms: u64,
}

impl Silence {
    fn len_ms(self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }

    /// Where a jump to it lands: just before speech returns (10: landing point).
    #[must_use]
    pub fn landing_ms(self) -> u64 {
        self.end_ms
            .saturating_sub(LANDING_BEFORE_MS)
            .max(self.start_ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Back,
    Forward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tap {
    Single,
    Double,
}

/// The skip settings (10), global with the podcast's smart single tap applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkipSettings {
    /// Fixed steps.
    pub back_ms: u64,
    pub forward_ms: u64,
    /// A single tap also goes to a silence.
    pub smart_single: bool,
    /// How far a single (smart) and a double tap may jump to a silence.
    pub single_max_ms: u64,
    pub double_max_ms: u64,
    /// Silences shorter than this are passed over.
    pub min_silence_ms: u64,
}

impl Default for SkipSettings {
    /// 10's starting values (O15).
    fn default() -> Self {
        Self {
            back_ms: 15_000,
            forward_ms: 30_000,
            smart_single: false,
            single_max_ms: 60_000,
            double_max_ms: 120_000,
            min_silence_ms: 600,
        }
    }
}

/// What counts as silence (10): a run of frames this many dB under the median level of the
/// voiced ones, never under the floor (dBFS).
pub const SILENCE_BELOW_REFERENCE_DB: u8 = 30;
pub const SILENCE_FLOOR_DBFS: i8 = -60;
/// Silences from this long are found and kept: the shortest minimum the settings offer
/// (shorter ones than the setting are passed over when skipping).
pub const SILENCE_KEPT_MS: u64 = 300;

/// Silences closer than this are passed over (10: over-skipping guards).
pub const MIN_DISTANCE_MS: u64 = 5_000;
/// A jump lands this long before a silence ends (10: landing point).
pub const LANDING_BEFORE_MS: u64 = 150;
/// A second press within this of the one before is a double tap (10: gestures).
pub const DOUBLE_TAP: Duration = Duration::from_millis(350);
/// Skip at start snaps to a silence ending within this of its time (R15).
pub const SNAP_WITHIN_MS: u64 = 5_000;

/// Where a skip landed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Landing {
    pub ms: u64,
    /// The silence it landed on; `None` for a fixed step.
    pub silence: Option<Silence>,
}

/// Where a `tap` in `direction` from `pos_ms` lands (10). A double tap, or a single one with
/// smart single tap on, goes to the nearest silence that is far enough (5 s) and not too far
/// (the tap's max distance); otherwise, and when none qualifies, the fixed step. Never past
/// the end (`duration_ms`, if known) or before the start. `silences` are in order and only
/// cover analysed audio, so a jump to one never lands in audio not analysed.
#[must_use]
pub fn resolve_skip(
    pos_ms: u64,
    direction: Direction,
    tap: Tap,
    settings: &SkipSettings,
    silences: &[Silence],
    duration_ms: Option<u64>,
) -> Landing {
    let end = duration_ms.unwrap_or(u64::MAX);
    let smart = tap == Tap::Double || settings.smart_single;
    let max = match tap {
        Tap::Single => settings.single_max_ms,
        Tap::Double => settings.double_max_ms,
    };
    let long_enough = |s: &&Silence| s.len_ms() >= settings.min_silence_ms;
    let silence = smart
        .then(|| match direction {
            Direction::Forward => silences
                .iter()
                .filter(long_enough)
                .find(|s| s.start_ms >= pos_ms.saturating_add(MIN_DISTANCE_MS))
                .filter(|s| s.landing_ms() - pos_ms <= max && s.landing_ms() < end),
            Direction::Back => silences
                .iter()
                .rev()
                .filter(long_enough)
                .find(|s| s.end_ms.saturating_add(MIN_DISTANCE_MS) <= pos_ms)
                .filter(|s| pos_ms - s.landing_ms() <= max),
        })
        .flatten()
        .copied();
    let ms = match (silence, direction) {
        (Some(s), _) => s.landing_ms(),
        (None, Direction::Forward) => pos_ms.saturating_add(settings.forward_ms).min(end),
        (None, Direction::Back) => pos_ms.saturating_sub(settings.back_ms),
    };
    Landing { ms, silence }
}

/// Skip at start with snap (R15): the landing of the silence ending nearest `target_ms`,
/// within 5 s either side; `None` keeps the plain value.
#[must_use]
pub fn snap_start(target_ms: u64, silences: &[Silence], min_silence_ms: u64) -> Option<u64> {
    silences
        .iter()
        .filter(|s| s.len_ms() >= min_silence_ms && s.end_ms.abs_diff(target_ms) <= SNAP_WITHIN_MS)
        .min_by_key(|s| s.end_ms.abs_diff(target_ms))
        .map(|s| s.landing_ms())
}

/// What a press is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// The first of its run: acts at once from where playback is.
    Single,
    /// The second within the window: acts again as a double tap from where the single one
    /// started (`origin_ms`), correcting it (D76); `single_ms` is where the single one
    /// landed, so an unchanged target needn't seek again.
    Double { origin_ms: u64, single_ms: u64 },
    /// A third or later press of a run: one double tap is all (10: no escalation).
    Ignored,
}

/// Counts presses into taps (10, D22, D76). A press acts at once as a single tap; a second
/// in the same direction within 350 ms of the one before re-aims it as a double tap from
/// where the first started; further presses within 350 ms of the last are ignored.
#[derive(Debug, Default)]
pub struct TapCounter {
    run: Option<Run>,
}

#[derive(Debug)]
struct Run {
    direction: Direction,
    last: Instant,
    origin_ms: u64,
    single_ms: u64,
    doubled: bool,
}

impl TapCounter {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A press in `direction` at `now`, from `pos_ms`.
    pub fn press(&mut self, direction: Direction, now: Instant, pos_ms: u64) -> Press {
        if let Some(run) = self.run.as_mut()
            && run.direction == direction
            && now.saturating_duration_since(run.last) <= DOUBLE_TAP
        {
            run.last = now;
            if run.doubled {
                return Press::Ignored;
            }
            run.doubled = true;
            return Press::Double {
                origin_ms: run.origin_ms,
                single_ms: run.single_ms,
            };
        }
        self.run = Some(Run {
            direction,
            last: now,
            origin_ms: pos_ms,
            single_ms: pos_ms,
            doubled: false,
        });
        Press::Single
    }

    /// Where the single tap just pressed landed.
    pub fn landed(&mut self, ms: u64) {
        if let Some(run) = self.run.as_mut() {
            run.single_ms = ms;
        }
    }

    /// Playback moved by other means (a seek, a load): the next press starts a new run.
    pub fn reset(&mut self) {
        self.run = None;
    }
}

#[cfg(test)]
mod tests {
    use super::Direction::{Back, Forward};
    use super::Tap::{Double, Single};
    use super::*;

    fn s(start_s: f64, end_s: f64) -> Silence {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "test values"
        )]
        Silence {
            start_ms: (start_s * 1000.0) as u64,
            end_ms: (end_s * 1000.0) as u64,
        }
    }

    /// Position, direction, tap, settings, duration; where it lands, and on which silence.
    type Case<'a> = (
        u64,
        Direction,
        Tap,
        &'a SkipSettings,
        Option<u64>,
        u64,
        Option<Silence>,
    );

    #[test]
    fn resolve_skip_table() {
        let plain = SkipSettings::default();
        let smart = SkipSettings {
            smart_single: true,
            ..plain
        };
        // Silences at 100–101 s, 150–150.3 s (short), 230–231 s.
        let silences = [s(100.0, 101.0), s(150.0, 150.3), s(230.0, 231.0)];
        let at = |silence: Silence| Some(silence);
        #[rustfmt::skip]
        let cases: [Case; 17] = [
            // Single taps without smart single tap: the fixed steps.
            (60_000, Forward, Single, &plain, None, 90_000, None),
            (60_000, Back, Single, &plain, None, 45_000, None),
            // Double forward: the next silence, landing 150 ms before its end.
            (60_000, Forward, Double, &plain, None, 100_850, at(silences[0])),
            // Under 5 s ahead is passed over: the next one is 133 s on, over 2 min: step.
            (96_000, Forward, Double, &plain, None, 126_000, None),
            // Exactly 5 s ahead qualifies.
            (95_000, Forward, Double, &plain, None, 100_850, at(silences[0])),
            // Too short (300 ms) is passed over, the one after is within 2 min.
            (120_000, Forward, Double, &plain, None, 230_850, at(silences[2])),
            // Smart single: within 60 s only.
            (60_000, Forward, Single, &smart, None, 100_850, at(silences[0])),
            (40_000, Forward, Single, &smart, None, 70_000, None),
            // Double back: the previous silence ending at least 5 s behind.
            (200_000, Back, Double, &plain, None, 100_850, at(silences[0])),
            (105_000, Back, Double, &plain, None, 90_000, None),
            (106_000, Back, Double, &plain, None, 100_850, at(silences[0])),
            (234_000, Back, Single, &smart, None, 219_000, None),
            (240_000, Back, Double, &plain, None, 230_850, at(silences[2])),
            (250_000, Back, Single, &smart, None, 230_850, at(silences[2])),
            // Never past the end, nor before the start; a silence past the end isn't one.
            (80_000, Forward, Single, &plain, Some(95_000), 95_000, None),
            (90_000, Forward, Double, &plain, Some(100_000), 100_000, None),
            (10_000, Back, Single, &plain, None, 0, None),
        ];
        for (pos, dir, tap, settings, duration, want_ms, want_silence) in cases {
            let got = resolve_skip(pos, dir, tap, settings, &silences, duration);
            assert_eq!(
                got,
                Landing {
                    ms: want_ms,
                    silence: want_silence
                },
                "{pos} {dir:?} {tap:?} smart={} {duration:?}",
                settings.smart_single
            );
        }
        // No silences at all: the fixed steps.
        assert_eq!(
            resolve_skip(60_000, Forward, Double, &plain, &[], None).ms,
            90_000
        );
        // Settings change the reach and what is long enough.
        let far = SkipSettings {
            double_max_ms: 180_000,
            min_silence_ms: 200,
            ..plain
        };
        assert_eq!(
            resolve_skip(140_000, Forward, Double, &far, &silences, None).ms,
            150_150
        );
        assert_eq!(
            resolve_skip(60_000, Back, Double, &far, &silences, None).ms,
            45_000
        );
    }

    #[test]
    fn snap_start_takes_the_nearest_silence_end_within_5_s() {
        let silences = [s(20.0, 26.0), s(33.0, 34.0), s(40.0, 40.2)];
        assert_eq!(snap_start(30_500, &silences, 600), Some(33_850));
        assert_eq!(snap_start(29_000, &silences, 600), Some(25_850));
        assert_eq!(
            snap_start(39_000, &silences, 600),
            Some(33_850),
            "40.2 s is too short"
        );
        assert_eq!(snap_start(39_000, &silences, 100), Some(40_050));
        assert_eq!(snap_start(50_000, &silences, 600), None);
        assert_eq!(snap_start(10_000, &[], 600), None);
    }

    #[test]
    fn presses_count_as_one_single_then_one_double() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut c = TapCounter::new();
        assert_eq!(c.press(Forward, t0, 10_000), Press::Single);
        c.landed(40_000);
        assert_eq!(
            c.press(Forward, t0 + ms(300), 40_000),
            Press::Double {
                origin_ms: 10_000,
                single_ms: 40_000
            }
        );
        // A third, within 350 ms of the second (not the first), is part of the run.
        assert_eq!(c.press(Forward, t0 + ms(600), 0), Press::Ignored);
        assert_eq!(c.press(Forward, t0 + ms(950), 0), Press::Ignored);
        // A pause starts a new run.
        assert_eq!(c.press(Forward, t0 + ms(1_301), 5_000), Press::Single);
        // The other direction starts a new run too.
        assert_eq!(c.press(Back, t0 + ms(1_400), 6_000), Press::Single);
        assert_eq!(
            c.press(Back, t0 + ms(1_500), 0),
            Press::Double {
                origin_ms: 6_000,
                single_ms: 6_000
            }
        );
        // A seek in between ends the run.
        c.reset();
        assert_eq!(c.press(Back, t0 + ms(1_600), 7_000), Press::Single);
        c.reset();
        c.landed(1);
        assert_eq!(c.press(Back, t0 + ms(1_700), 7_000), Press::Single);
    }
}
