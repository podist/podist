// SPDX-License-Identifier: MIT
//! The decode side, synchronous: items in, device-format frames out (02).
//!
//! An [`Item`] is a decoder plus an opaque id and a start position. [`Pipeline`] decodes the
//! current item, maps channels, resamples to the device rate, stretches for speed (bypassed
//! at exactly 1.0, R1), and hands out blocks of interleaved frames. When an item ends it
//! flushes the resampler and stretcher and continues straight into the queued next item in
//! the same output stream: no gap, no added silence (R2).
//!
//! Alongside the frames it reports [`Event`]s keyed by output frame index (the ring's
//! written-frame count): where each clock segment starts, where each item's audio ends, and
//! failures. The engine's decode thread drives it; tests drive it directly.

use std::collections::VecDeque;
use std::num::{NonZeroU16, NonZeroU32};

use wsola::TimeStretch;

use crate::clock::{Segment, SourceId};
use crate::decode::{DecodeError, Decoder, Format};
use crate::resample::{Resampler, remap_channels};

/// Speeds outside this range are clamped (02: 0.5–3.0x).
pub const MIN_SPEED: f32 = 0.5;
pub const MAX_SPEED: f32 = 3.0;

/// Ended items kept seekable: with items shorter than the ring, the audible one can be
/// several items back.
const HISTORY: usize = 4;

/// The speed actually used for `speed`: clamped to 0.5–3.0x; non-finite means 1.0.
#[must_use]
pub fn clamp_speed(speed: f32) -> f32 {
    if speed.is_finite() {
        speed.clamp(MIN_SPEED, MAX_SPEED)
    } else {
        1.0
    }
}

/// Something to play.
pub struct Item {
    pub id: SourceId,
    pub decoder: Box<dyn Decoder>,
    /// Where to start, in ms (e.g. a resume position or skip-at-start point).
    pub start_ms: u64,
}

impl std::fmt::Debug for Item {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Item")
            .field("id", &self.id)
            .field("start_ms", &self.start_ms)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Output from `segment.ring_frame` on belongs to this segment (new item, seek, speed).
    Segment(Segment),
    /// The item's audio ends just before output frame `end_frame`: it decoded to its end.
    ItemEnded { id: SourceId, end_frame: u64 },
    /// The item stopped with an error before its end (02: a short read is not an ending),
    /// at output frame `at_frame`.
    ItemFailed {
        id: SourceId,
        error: String,
        /// Reading the source failed (e.g. the network): trying again may work.
        read: bool,
        at_frame: u64,
    },
}

/// Whether `e` is a failure to read the source (trying again may work), not bad audio.
fn is_read(e: &DecodeError) -> bool {
    matches!(e, DecodeError::Io(_))
}

struct Active {
    id: SourceId,
    decoder: Box<dyn Decoder>,
    start_ms: u64,
    format: Format,
    resampler: Resampler,
}

/// See the module docs.
pub struct Pipeline {
    rate: u32,
    channels: u16,
    speed: f32,
    current: Option<Active>,
    /// Queued by the caller (`queue_next`).
    next: Option<Item>,
    /// Items rewound by a seek into an earlier item; they play before `next`.
    rewound: VecDeque<Item>,
    /// The current item failed: nothing is queued after it until a load or a seek.
    failed: bool,
    /// Items that ended recently, oldest first. Their audio may still be in the ring (the
    /// engine decodes ahead), so a seek can still target them.
    history: VecDeque<Active>,
    stretch: TimeStretch,
    produced: u64,
    decoded: Vec<f32>,
    mapped: Vec<f32>,
    resampled: Vec<f32>,
    stretched: Vec<f32>,
}

impl std::fmt::Debug for Pipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pipeline")
            .field("rate", &self.rate)
            .field("channels", &self.channels)
            .field("speed", &self.speed)
            .field("produced", &self.produced)
            .finish_non_exhaustive()
    }
}

impl Pipeline {
    /// A pipeline producing `channels` × `rate` output (the device's format). `None` if
    /// either is zero.
    #[must_use]
    pub fn new(rate: u32, channels: u16) -> Option<Self> {
        let stretch = TimeStretch::new(NonZeroU32::new(rate)?, NonZeroU16::new(channels)?).ok()?;
        Some(Self {
            rate,
            channels,
            speed: 1.0,
            current: None,
            next: None,
            rewound: VecDeque::new(),
            failed: false,
            history: VecDeque::new(),
            stretch,
            produced: 0,
            decoded: Vec::new(),
            mapped: Vec::new(),
            resampled: Vec::new(),
            stretched: Vec::new(),
        })
    }

    /// Output frames handed out so far (the ring's written-frame count).
    #[must_use]
    pub fn produced_frames(&self) -> u64 {
        self.produced
    }

    #[must_use]
    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// Replaces whatever is playing (and anything queued) with `item`.
    pub fn load(&mut self, item: Item, events: &mut Vec<Event>) {
        self.failed = false;
        self.current = None;
        self.next = None;
        self.rewound.clear();
        self.history.clear();
        self.stretch.reset();
        self.activate(item, events);
    }

    /// Plays `item` after the current one (and any items rewound by a seek), gaplessly.
    /// Replaces an item queued earlier. Ignored after a failure, until a load or a seek.
    pub fn queue_next(&mut self, item: Item) {
        if !self.failed {
            self.next = Some(item);
        }
    }

    /// Drops every item waiting after the current one: queued, or rewound by a seek.
    pub fn drop_queued(&mut self) {
        self.next = None;
        self.rewound.clear();
    }

    /// The item decoding now, if any.
    #[must_use]
    pub fn current_id(&self) -> Option<SourceId> {
        self.current.as_ref().map(|a| a.id)
    }

    /// Whether item `id` is held: current, or ended and still returnable to.
    #[must_use]
    pub fn holds(&self, id: SourceId) -> bool {
        self.current_id() == Some(id) || self.history.iter().any(|a| a.id == id)
    }

    /// The item that ended last (it may still be audible), if any.
    #[must_use]
    pub fn last_ended(&self) -> Option<SourceId> {
        self.history.back().map(|a| a.id)
    }

    /// Every item held, in play order: recently ended ones (perhaps still audible), the
    /// current one, then those waiting (rewound, queued).
    #[must_use]
    pub fn lineup(&self) -> Vec<SourceId> {
        self.history
            .iter()
            .map(|a| a.id)
            .chain(self.current.as_ref().map(|a| a.id))
            .chain(self.rewound.iter().map(|i| i.id))
            .chain(self.next.as_ref().map(|i| i.id))
            .collect()
    }

    /// Whether an item is playing or queued.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.current.is_some() || self.next.is_some() || !self.rewound.is_empty()
    }

    fn take_queued(&mut self) -> Option<Item> {
        self.rewound.pop_front().or_else(|| self.next.take())
    }

    fn remember(&mut self, active: Active) {
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(active);
    }

    /// Puts an item that played (or started) back at the front of the queue, at its start.
    fn rewind(&mut self, mut active: Active, events: &mut Vec<Event>) {
        match active.decoder.seek(active.start_ms) {
            Ok(_) => self.rewound.push_front(Item {
                id: active.id,
                decoder: active.decoder,
                start_ms: active.start_ms,
            }),
            Err(e) => events.push(Event::ItemFailed {
                id: active.id,
                error: e.to_string(),
                read: is_read(&e),
                at_frame: self.produced,
            }),
        }
    }

    /// Moves item `id` to `ms` (`None`: the current item). The caller must discard output
    /// it hasn't played yet. If `id` is an item that already ended (still audible while
    /// later ones decode ahead), it becomes current again and the items after it go back to
    /// the front of the queue, rewound to their starts. An `id` that matches nothing does
    /// nothing.
    pub fn seek(&mut self, id: Option<SourceId>, ms: u64, events: &mut Vec<Event>) {
        self.failed = false;
        if let Some(id) = id
            && self.current.as_ref().map(|a| a.id) != Some(id)
        {
            let Some(at) = self.history.iter().position(|a| a.id == id) else {
                return;
            };
            let mut later: Vec<Active> = self.history.drain(at + 1..).collect();
            let target = self.history.pop_back();
            later.extend(self.current.take());
            for active in later.into_iter().rev() {
                self.rewind(active, events);
            }
            self.current = target;
        }
        self.seek_current(ms, events);
    }

    /// Makes item `id` (the current one, or one that ended and is still audible) current at
    /// `ms`, and drops everything after it, unseeked: playback ends after `id`. The caller
    /// must discard output it hasn't played yet. An unknown `id` only drops the queue.
    pub fn return_to(&mut self, id: SourceId, ms: u64, events: &mut Vec<Event>) {
        self.failed = false;
        self.drop_queued();
        if self.current.as_ref().map(|a| a.id) != Some(id) {
            let Some(at) = self.history.iter().position(|a| a.id == id) else {
                return;
            };
            self.history.truncate(at + 1);
            self.current = self.history.pop_back();
        }
        self.seek_current(ms, events);
    }

    fn seek_current(&mut self, ms: u64, events: &mut Vec<Event>) {
        let Some(active) = &mut self.current else {
            return;
        };
        let id = active.id;
        match active.decoder.seek(ms) {
            Ok(landed) => {
                active.resampler.reset();
                self.stretch.reset();
                events.push(self.segment(id, landed));
            }
            Err(e) => self.fail(e.to_string(), is_read(&e), events),
        }
    }

    /// Switches to a new output format (the device changed): the ring restarts at frame 0;
    /// the current item and recently ended ones keep going for the new format (call `seek`
    /// to place playback: the audible item may be one that already finished decoding).
    /// `false` if the format is unusable.
    pub fn reconfigure(&mut self, rate: u32, channels: u16, events: &mut Vec<Event>) -> bool {
        let (Some(r), Some(c)) = (NonZeroU32::new(rate), NonZeroU16::new(channels)) else {
            return false;
        };
        let Ok(mut stretch) = TimeStretch::new(r, c) else {
            return false;
        };
        stretch.set_tempo(self.speed);
        self.stretch = stretch;
        self.rate = rate;
        self.channels = channels;
        self.produced = 0;
        // Ended items stay seekable, with resamplers for the new format.
        self.history.retain_mut(
            |a| match Resampler::new(a.format.sample_rate, rate, channels) {
                Ok(r) => {
                    a.resampler = r;
                    true
                }
                Err(_) => false,
            },
        );
        if let Some(active) = &mut self.current {
            match Resampler::new(active.format.sample_rate, rate, channels) {
                Ok(r) => active.resampler = r,
                Err(e) => self.fail(e.to_string(), false, events),
            }
        }
        true
    }

    /// Sets the speed for audio produced from now on, clamped to 0.5–3.0x (02). To make it
    /// audible at once, the caller discards unplayed output and seeks to the audible
    /// position.
    pub fn set_speed(&mut self, speed: f32) {
        let speed = clamp_speed(speed);
        self.speed = speed;
        self.stretch.reset();
        self.stretch.set_tempo(speed);
    }

    /// Replaces `out` with the next block of output (interleaved, device format), reporting
    /// events in `events`. Returns `false` with `out` empty when there is nothing to play.
    pub fn next_block(&mut self, out: &mut Vec<f32>, events: &mut Vec<Event>) -> bool {
        out.clear();
        loop {
            if self.current.is_none() {
                match self.take_queued() {
                    Some(item) => self.activate(item, events),
                    None => return false,
                }
                continue;
            }
            match self.decode_step(out, events) {
                Step::Produced => {
                    if !out.is_empty() {
                        self.produced += (out.len() / usize::from(self.channels)) as u64;
                        return true;
                    }
                }
                Step::Ended(id) => {
                    let flushed = !out.is_empty();
                    self.produced += (out.len() / usize::from(self.channels)) as u64;
                    events.push(Event::ItemEnded {
                        id,
                        end_frame: self.produced,
                    });
                    if let Some(ended) = self.current.take() {
                        self.remember(ended);
                    }
                    // Start the queued item now, so that after an ItemEnded event the next
                    // item is current and `queue_next` lines up the one after it.
                    if let Some(item) = self.take_queued() {
                        self.activate(item, events);
                    }
                    if flushed {
                        return true;
                    }
                }
            }
        }
    }

    fn activate(&mut self, item: Item, events: &mut Vec<Event>) {
        let Item {
            id,
            mut decoder,
            start_ms,
        } = item;
        let landed = if start_ms > 0 {
            match decoder.seek(start_ms) {
                Ok(landed) => landed,
                Err(e) => {
                    events.push(Event::ItemFailed {
                        id,
                        error: e.to_string(),
                        read: is_read(&e),
                        at_frame: self.produced,
                    });
                    return;
                }
            }
        } else {
            0
        };
        let format = decoder.format();
        let resampler = match Resampler::new(format.sample_rate, self.rate, self.channels) {
            Ok(r) => r,
            Err(e) => {
                events.push(Event::ItemFailed {
                    id,
                    error: e.to_string(),
                    read: false,
                    at_frame: self.produced,
                });
                return;
            }
        };
        self.current = Some(Active {
            id,
            decoder,
            start_ms,
            format,
            resampler,
        });
        events.push(self.segment(id, landed));
    }

    fn segment(&self, id: SourceId, source_ms: u64) -> Event {
        #[expect(clippy::cast_precision_loss, reason = "ms values stay far below 2^52")]
        Event::Segment(Segment {
            ring_frame: self.produced,
            source: id,
            source_ms: source_ms as f64,
            speed: f64::from(self.speed),
        })
    }

    fn fail(&mut self, error: String, read: bool, events: &mut Vec<Event>) {
        if let Some(active) = self.current.take() {
            events.push(Event::ItemFailed {
                id: active.id,
                error,
                read,
                at_frame: self.produced,
            });
            // The stretcher may hold the failed item's audio; the next item starts clean.
            self.stretch.reset();
            self.resampled.clear();
            self.remember(active);
        }
        // A failure is an error, never an end (02): nothing queued plays after it.
        self.next = None;
        self.rewound.clear();
        self.failed = true;
    }

    /// Decodes one chunk of the current item into `out` (possibly nothing yet, while the
    /// resampler or stretcher fills up), or flushes everything at its end.
    fn decode_step(&mut self, out: &mut Vec<f32>, events: &mut Vec<Event>) -> Step {
        let (rate, channels) = (self.rate, self.channels);
        let Some(active) = &mut self.current else {
            return Step::Produced;
        };
        let id = active.id;
        self.resampled.clear();
        let decoded = &mut self.decoded;
        let mapped = &mut self.mapped;
        let resampled = &mut self.resampled;
        // Errors: the message, and whether reading the source failed.
        let result = (|| -> Result<bool, (String, bool)> {
            let more = active
                .decoder
                .next_chunk(decoded)
                .map_err(|e| (e.to_string(), is_read(&e)))?;
            if !more {
                active
                    .resampler
                    .finish(resampled)
                    .map_err(|e| (e.to_string(), false))?;
                return Ok(false);
            }
            let format = active.decoder.format();
            if format != active.format {
                // The stream changed format mid-way: flush the old resampler, start anew.
                active
                    .resampler
                    .finish(resampled)
                    .map_err(|e| (e.to_string(), false))?;
                active.resampler = Resampler::new(format.sample_rate, rate, channels)
                    .map_err(|e| (e.to_string(), false))?;
                active.format = format;
            }
            mapped.clear();
            remap_channels(
                decoded,
                usize::from(format.channels),
                usize::from(channels),
                mapped,
            );
            active
                .resampler
                .process(mapped, resampled)
                .map_err(|e| (e.to_string(), false))?;
            Ok(true)
        })();
        match result {
            Ok(more) => {
                self.stretch_into(out, !more);
                if more {
                    Step::Produced
                } else {
                    Step::Ended(id)
                }
            }
            Err((e, read)) => {
                self.fail(e, read, events);
                Step::Produced
            }
        }
    }

    /// Passes `resampled` through the stretcher into `out` (bypassed at 1.0x). At the end of
    /// an item, drains it so the next item starts clean.
    fn stretch_into(&mut self, out: &mut Vec<f32>, end: bool) {
        if (self.speed - 1.0).abs() < f32::EPSILON {
            out.extend_from_slice(&self.resampled);
            return;
        }
        self.stretch.push(&self.resampled);
        if end {
            self.stretch.set_draining();
        }
        let block = self.stretch.min_output_buff_size();
        self.stretched.resize(block * 8, 0.0);
        while let Ok(n) = self.stretch.pull(&mut self.stretched) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&self.stretched[..n]);
        }
        if end {
            self.stretch.reset();
        }
    }
}

enum Step {
    Produced,
    Ended(SourceId),
}
