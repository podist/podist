// SPDX-License-Identifier: MIT
//! Maps ring frames back to source positions (02: position clock with a segment map).
//!
//! Whenever the decode thread starts feeding from a new place (a new source, a seek, a
//! speed change) it records a [`Segment`]: from ring frame `ring_frame` on, output frames
//! come from `source` starting at `source_ms`, advancing `speed` source seconds per output
//! second. The position of whatever the listener hears is the audible ring frame (frames
//! consumed minus output latency) mapped through the segment in effect.

use std::collections::VecDeque;

/// Opaque id of what is playing; the engine never interprets it.
pub type SourceId = u64;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    /// First ring frame (in the feeder's written-frame count) of this segment.
    pub ring_frame: u64,
    pub source: SourceId,
    /// Source position of that first frame.
    pub source_ms: f64,
    /// Source time per output time: 1.0 normal, 1.5 = 50% faster.
    pub speed: f64,
}

/// A source position: what is audible and where in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub source: SourceId,
    pub ms: u64,
}

#[derive(Debug, Clone)]
pub struct Clock {
    sample_rate: f64,
    segments: VecDeque<Segment>,
}

impl Clock {
    /// # Panics
    /// If `sample_rate` is zero.
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        assert!(sample_rate > 0, "sample_rate must be non-zero");
        Self {
            sample_rate: f64::from(sample_rate),
            segments: VecDeque::new(),
        }
    }

    /// Records a segment. Segments arrive in ring order; one starting at or before the
    /// last recorded start replaces the later ones (they were flushed before playing).
    pub fn push(&mut self, segment: Segment) {
        while self
            .segments
            .back()
            .is_some_and(|s| s.ring_frame >= segment.ring_frame)
        {
            self.segments.pop_back();
        }
        self.segments.push_back(segment);
    }

    /// Position at `ring_frame`, or `None` before the first segment.
    #[must_use]
    pub fn position(&self, ring_frame: u64) -> Option<Position> {
        let seg = self
            .segments
            .iter()
            .rev()
            .find(|s| s.ring_frame <= ring_frame)?;
        #[expect(
            clippy::cast_precision_loss,
            reason = "frame counts stay far below 2^52"
        )]
        let elapsed_ms = (ring_frame - seg.ring_frame) as f64 / self.sample_rate * 1000.0;
        let ms = (seg.source_ms + elapsed_ms * seg.speed).max(0.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "non-negative and far below u64::MAX"
        )]
        Some(Position {
            source: seg.source,
            ms: ms.round() as u64,
        })
    }

    /// Drops segments starting at or after `ring_frame`: their audio was discarded unheard.
    pub fn truncate(&mut self, ring_frame: u64) {
        while self
            .segments
            .back()
            .is_some_and(|s| s.ring_frame >= ring_frame)
        {
            self.segments.pop_back();
        }
    }

    /// Forgets segments that ended before `ring_frame`, keeping the one in effect there.
    pub fn prune(&mut self, ring_frame: u64) {
        while self.segments.len() > 1 && self.segments[1].ring_frame <= ring_frame {
            self.segments.pop_front();
        }
    }

    /// The recorded segments, oldest first.
    pub fn segments(&self) -> impl Iterator<Item = &Segment> {
        self.segments.iter()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.segments.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn seg(ring_frame: u64, source: SourceId, source_ms: f64, speed: f64) -> Segment {
        Segment {
            ring_frame,
            source,
            source_ms,
            speed,
        }
    }

    fn ms(clock: &Clock, frame: u64) -> u64 {
        clock.position(frame).unwrap().ms
    }

    #[test]
    #[should_panic(expected = "non-zero")]
    fn zero_sample_rate_is_rejected() {
        let _ = Clock::new(0);
    }

    #[test]
    fn nothing_before_the_first_segment() {
        let mut c = Clock::new(RATE);
        assert_eq!(c.position(0), None);
        c.push(seg(100, 1, 0.0, 1.0));
        assert_eq!(c.position(99), None);
        assert_eq!(c.position(100), Some(Position { source: 1, ms: 0 }));
    }

    #[test]
    fn normal_speed_advances_one_ms_per_ms() {
        let mut c = Clock::new(RATE);
        c.push(seg(0, 1, 5_000.0, 1.0));
        assert_eq!(ms(&c, 48_000), 6_000);
        assert_eq!(ms(&c, 24), 5_001, "0.5 ms rounds up");
    }

    #[test]
    fn faster_speed_covers_more_source_per_output_second() {
        let mut c = Clock::new(RATE);
        c.push(seg(0, 1, 0.0, 1.5));
        assert_eq!(ms(&c, 48_000), 1_500);
        assert_eq!(ms(&c, 480_000), 15_000, "after 10 s of output");
    }

    #[test]
    fn speed_change_and_seek_start_new_segments() {
        let mut c = Clock::new(RATE);
        c.push(seg(0, 1, 0.0, 1.0));
        c.push(seg(48_000, 1, 1_000.0, 2.0)); // speed change at 1 s
        c.push(seg(96_000, 1, 60_000.0, 2.0)); // seek to 60 s
        assert_eq!(ms(&c, 24_000), 500);
        assert_eq!(ms(&c, 72_000), 2_000);
        assert_eq!(ms(&c, 96_000 + 4_800), 60_200);
    }

    #[test]
    fn gapless_transition_switches_source_at_the_exact_frame() {
        let mut c = Clock::new(RATE);
        c.push(seg(0, 1, 0.0, 1.0));
        c.push(seg(1_000_000, 2, 30_000.0, 1.0)); // next episode, starting at its skip point
        assert_eq!(c.position(999_999).unwrap().source, 1);
        assert_eq!(
            c.position(1_000_000),
            Some(Position {
                source: 2,
                ms: 30_000
            })
        );
    }

    #[test]
    fn a_segment_at_or_before_the_last_replaces_flushed_ones() {
        let mut c = Clock::new(RATE);
        c.push(seg(0, 1, 0.0, 1.0));
        c.push(seg(500, 1, 9_999.0, 1.0)); // never played: flushed by a seek
        c.push(seg(500, 1, 20_000.0, 1.0));
        assert_eq!(c.len(), 2);
        assert_eq!(ms(&c, 500), 20_000);
        c.push(seg(400, 1, 30_000.0, 1.0));
        assert_eq!(c.len(), 2, "replaces the one at 500");
    }

    #[test]
    fn prune_keeps_the_segment_in_effect() {
        let mut c = Clock::new(RATE);
        assert!(c.is_empty());
        c.push(seg(0, 1, 0.0, 1.0));
        c.push(seg(100, 1, 0.0, 1.0));
        c.push(seg(200, 1, 0.0, 1.0));
        c.prune(150);
        assert_eq!(c.len(), 2);
        assert_eq!(c.segments().next().unwrap().ring_frame, 100);
        assert!(c.position(150).is_some());
        c.prune(10_000);
        assert_eq!(c.len(), 1);
        c.push(seg(300, 2, 0.0, 1.0));
        c.truncate(300);
        assert_eq!(
            c.len(),
            1,
            "the discarded segment is gone, the one in effect stays"
        );
        assert!(!c.is_empty());
    }
}
