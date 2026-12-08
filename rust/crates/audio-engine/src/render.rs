// SPDX-License-Identifier: MIT
//! The real-time end of the pipeline: a lock-free ring of interleaved `f32` frames between
//! the decode thread ([`Feeder`]) and the device callback ([`Renderer`]), controlled by
//! [`Transport`].
//!
//! Pausing and seeking fade on the render side (02: click-free), so they take effect at
//! once instead of after the buffered audio plays out. A seek is a flush handshake: the
//! decode thread stops feeding and calls [`Transport::request_flush`]; the renderer fades
//! out, discards everything buffered and acknowledges; only then does the decode thread
//! feed audio from the new position ([`Feeder::flush_done`]).
//!
//! Frame counters (all monotonic):
//! - *ring frames written*: frames the feeder has pushed ([`Feeder::written_frames`]).
//! - *ring frames consumed*: frames the renderer has taken out of the ring, played or
//!   discarded ([`Transport::consumed_frames`]). The position clock maps this index.
//! - *device frames rendered*: frames handed to the device, silence included
//!   ([`Transport::rendered_frames`]). Compared with what the sink reports as presented,
//!   this gives the output latency.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rtrb::{Consumer, Producer, RingBuffer};

use crate::sink::RenderFn;

/// Pause and seek fade length (02).
pub const FADE_MS: u32 = 10;

#[derive(Debug, Default)]
struct Shared {
    playing: AtomicBool,
    flush_requested: AtomicU64,
    flush_done: AtomicU64,
    consumed: AtomicU64,
    rendered: AtomicU64,
    underruns: AtomicU64,
    starved: AtomicBool,
}

/// Creates the ring and its three ends. `capacity_frames` should hold at least 2 s at
/// `sample_rate` (02). The renderer starts paused.
///
/// # Panics
/// If `channels` or `sample_rate` is zero.
#[must_use]
pub fn channel(
    capacity_frames: usize,
    channels: u16,
    sample_rate: u32,
) -> (Feeder, Renderer, Transport) {
    assert!(
        channels > 0 && sample_rate > 0,
        "channels and sample_rate must be non-zero"
    );
    let ch = usize::from(channels);
    let (producer, consumer) = RingBuffer::new(capacity_frames * ch);
    let shared = Arc::new(Shared::default());
    let fade_frames = (f64::from(sample_rate) * f64::from(FADE_MS) / 1000.0).max(1.0);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a gain step, far from f32 limits"
    )]
    let step = (1.0 / fade_frames) as f32;
    (
        Feeder {
            producer,
            channels: ch,
            written: 0,
            shared: Arc::clone(&shared),
        },
        Renderer {
            consumer,
            channels: ch,
            gain: 0.0,
            step,
            shared: Arc::clone(&shared),
        },
        Transport { shared },
    )
}

/// The decode thread's end.
#[derive(Debug)]
pub struct Feeder {
    producer: Producer<f32>,
    channels: usize,
    written: u64,
    shared: Arc<Shared>,
}

impl Feeder {
    /// Pushes as many whole frames of interleaved `samples` as fit; returns how many frames
    /// were written. A trailing partial frame is never written.
    pub fn push(&mut self, samples: &[f32]) -> usize {
        let frames = (samples.len() / self.channels).min(self.free_frames());
        let (written, _) = self
            .producer
            .push_partial_slice(&samples[..frames * self.channels]);
        debug_assert_eq!(written.len(), frames * self.channels);
        self.written += frames as u64;
        frames
    }

    /// Frames that fit right now.
    #[must_use]
    pub fn free_frames(&self) -> usize {
        self.producer.slots() / self.channels
    }

    /// Frames that are buffered and not yet consumed.
    #[must_use]
    pub fn buffered_frames(&self) -> usize {
        self.producer.buffer().capacity() / self.channels - self.free_frames()
    }

    #[must_use]
    pub fn written_frames(&self) -> u64 {
        self.written
    }

    /// Whether the flush with this sequence number (from [`Transport::request_flush`]) has
    /// completed, i.e. everything pushed before it has been consumed or discarded.
    #[must_use]
    pub fn flush_done(&self, seq: u64) -> bool {
        self.shared.flush_done.load(Ordering::Acquire) >= seq
    }
}

/// The control side's handle: start, pause, flush, and counters.
#[derive(Debug, Clone)]
pub struct Transport {
    shared: Arc<Shared>,
}

impl Transport {
    /// Fades in (when audio is available) and plays.
    pub fn play(&self) {
        self.shared.playing.store(true, Ordering::Release);
    }

    /// Fades out and holds: nothing more is consumed until [`Transport::play`].
    pub fn pause(&self) {
        self.shared.playing.store(false, Ordering::Release);
    }

    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    /// Asks the renderer to fade out and discard everything buffered. Returns the sequence
    /// number to wait for with [`Feeder::flush_done`]. The feeder must not push until then.
    #[must_use]
    pub fn request_flush(&self) -> u64 {
        self.shared.flush_requested.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Ring frames consumed (played or discarded). See the module docs.
    #[must_use]
    pub fn consumed_frames(&self) -> u64 {
        self.shared.consumed.load(Ordering::Acquire)
    }

    /// Device frames rendered, silence included.
    #[must_use]
    pub fn rendered_frames(&self) -> u64 {
        self.shared.rendered.load(Ordering::Acquire)
    }

    /// How many times playback ran out of buffered audio while playing.
    #[must_use]
    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Acquire)
    }

    /// Whether the last callback ran out of audio while playing (state `Buffering`, 02).
    #[must_use]
    pub fn is_starved(&self) -> bool {
        self.shared.starved.load(Ordering::Acquire)
    }
}

/// The device callback's end. Implements [`RenderFn`]; see the module docs.
#[derive(Debug)]
pub struct Renderer {
    consumer: Consumer<f32>,
    channels: usize,
    gain: f32,
    step: f32,
    shared: Arc<Shared>,
}

impl Renderer {
    /// Discards everything buffered and acknowledges flush `requested`.
    fn flush(&mut self, requested: u64) {
        let samples = self.consumer.slots();
        if let Ok(chunk) = self.consumer.read_chunk(samples) {
            chunk.commit_all();
        }
        self.shared
            .consumed
            .fetch_add((samples / self.channels) as u64, Ordering::AcqRel);
        self.shared.flush_done.store(requested, Ordering::Release);
    }
}

impl RenderFn for Renderer {
    fn render(&mut self, out: &mut [f32]) {
        let ch = self.channels;
        let frames = out.len() / ch;
        self.shared
            .rendered
            .fetch_add(frames as u64, Ordering::AcqRel);

        let requested = self.shared.flush_requested.load(Ordering::Acquire);
        let flushing = requested > self.shared.flush_done.load(Ordering::Relaxed);
        let target: f32 = if !flushing && self.shared.playing.load(Ordering::Acquire) {
            1.0
        } else {
            0.0
        };

        let available = self.consumer.slots() / ch;
        let mut done = 0;
        if self.gain > 0.0 || target > 0.0 {
            let take = frames.min(available);
            if let Ok(chunk) = self.consumer.read_chunk(take * ch) {
                let (head, tail) = chunk.as_slices();
                while done < take {
                    // Fully faded out with nothing to fade back in to: hold here.
                    if self.gain <= 0.0 && target <= 0.0 {
                        break;
                    }
                    let base = done * ch;
                    for c in 0..ch {
                        let idx = base + c;
                        let sample = if idx < head.len() {
                            head[idx]
                        } else {
                            tail[idx - head.len()]
                        };
                        out[idx] = sample * self.gain;
                    }
                    self.gain = if target > self.gain {
                        (self.gain + self.step).min(target)
                    } else {
                        (self.gain - self.step).max(target)
                    };
                    done += 1;
                }
                chunk.commit(done * ch);
                self.shared
                    .consumed
                    .fetch_add(done as u64, Ordering::AcqRel);
            }
        }
        out[done * ch..].fill(0.0);

        let ran_dry = done < frames && done == available;
        if ran_dry {
            // Silence from here on anyway. Resetting the gain makes the next audio fade in
            // instead of clicking, and lets a pending flush finish even if the ring emptied
            // mid-fade (the feeder waits for that flush, so no more audio would come).
            self.gain = 0.0;
        }
        // Wanted to play but ran dry: buffering.
        if target > 0.0 && ran_dry {
            if !self.shared.starved.swap(true, Ordering::AcqRel) {
                self.shared.underruns.fetch_add(1, Ordering::AcqRel);
            }
        } else if done > 0 {
            self.shared.starved.store(false, Ordering::Release);
        }

        if flushing && self.gain <= 0.0 {
            self.flush(requested);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 1000; // 10 ms fade = 10 frames, easy to reason about

    fn setup(cap: usize) -> (Feeder, Renderer, Transport) {
        channel(cap, 2, RATE)
    }

    /// Interleaved stereo frames with value 1.0 in both channels.
    fn ones(frames: usize) -> Vec<f32> {
        vec![1.0; frames * 2]
    }

    fn render(r: &mut Renderer, frames: usize) -> Vec<f32> {
        let mut out = vec![f32::NAN; frames * 2];
        r.render(&mut out);
        out
    }

    fn left(out: &[f32]) -> Vec<f32> {
        out.iter().step_by(2).copied().collect()
    }

    #[test]
    fn starts_paused_and_consumes_nothing() {
        let (mut f, mut r, t) = setup(100);
        assert_eq!(f.push(&ones(50)), 50);
        let out = render(&mut r, 20);
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(t.consumed_frames(), 0);
        assert_eq!(t.rendered_frames(), 20);
        assert!(!t.is_playing());
        assert!(!t.is_starved(), "paused is not starved");
    }

    #[test]
    fn play_fades_in_over_10_ms() {
        let (mut f, mut r, t) = setup(100);
        f.push(&ones(50));
        t.play();
        let l = left(&render(&mut r, 15));
        assert_eq!(l[0], 0.0);
        assert!((l[5] - 0.5).abs() < 1e-6, "{l:?}");
        assert!(l.windows(2).all(|w| w[1] >= w[0]), "monotonic: {l:?}");
        assert!(l[10..].iter().all(|&s| (s - 1.0).abs() < 1e-6), "{l:?}");
        assert_eq!(t.consumed_frames(), 15);
    }

    #[test]
    fn pause_fades_out_then_holds_position() {
        let (mut f, mut r, t) = setup(100);
        f.push(&ones(80));
        t.play();
        render(&mut r, 20); // fully faded in
        t.pause();
        let l = left(&render(&mut r, 20));
        assert!((l[0] - 1.0).abs() < 1e-6);
        assert!(l.windows(2).all(|w| w[1] <= w[0]), "monotonic: {l:?}");
        assert!(l[10..].iter().all(|&s| s == 0.0), "{l:?}");
        let held = t.consumed_frames();
        assert_eq!(held, 30, "10 frames of fade, then hold");
        render(&mut r, 20);
        assert_eq!(t.consumed_frames(), held, "nothing consumed while paused");
        t.play();
        render(&mut r, 5);
        assert_eq!(t.consumed_frames(), held + 5);
    }

    #[test]
    fn running_dry_is_an_underrun_and_resumes_with_a_fade() {
        let (mut f, mut r, t) = setup(100);
        f.push(&ones(15));
        t.play();
        let l = left(&render(&mut r, 20));
        assert!(l[15..].iter().all(|&s| s == 0.0));
        assert!(t.is_starved());
        assert_eq!(t.underruns(), 1);
        render(&mut r, 10); // still dry: same underrun, not a new one
        assert_eq!(t.underruns(), 1);
        f.push(&ones(20));
        let l = left(&render(&mut r, 20));
        assert_eq!(l[0], 0.0, "fades back in, no click: {l:?}");
        assert!((l[19] - 1.0).abs() < 1e-6);
        assert!(!t.is_starved());
    }

    #[test]
    fn flush_fades_out_discards_and_acknowledges() {
        let (mut f, mut r, t) = setup(100);
        f.push(&ones(100));
        t.play();
        render(&mut r, 20);
        let seq = t.request_flush();
        assert!(!f.flush_done(seq));
        let l = left(&render(&mut r, 20));
        assert!(l[10..].iter().all(|&s| s == 0.0), "{l:?}");
        assert!(f.flush_done(seq));
        assert_eq!(f.buffered_frames(), 0);
        assert_eq!(
            t.consumed_frames(),
            100,
            "discarded frames count as consumed"
        );
        // New audio after the flush fades in.
        f.push(&ones(20));
        let l = left(&render(&mut r, 20));
        assert_eq!(l[0], 0.0);
        assert!((l[19] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn flush_completes_when_the_ring_empties_mid_fade() {
        let (mut f, mut r, t) = setup(100);
        f.push(&ones(15));
        t.play();
        render(&mut r, 12); // faded in, 3 frames left
        let seq = t.request_flush();
        render(&mut r, 10); // fade-out runs out of audio after 3 frames
        assert!(
            f.flush_done(seq),
            "must not wait for audio the feeder won't send"
        );
        assert!(!t.is_starved(), "flushing is not buffering");
    }

    #[test]
    fn flush_while_paused_completes_immediately() {
        let (mut f, mut r, t) = setup(100);
        f.push(&ones(40));
        let seq = t.request_flush();
        render(&mut r, 1);
        assert!(f.flush_done(seq));
        assert_eq!(f.buffered_frames(), 0);
        assert_eq!(t.consumed_frames(), 40);
    }

    #[test]
    fn push_writes_whole_frames_up_to_capacity() {
        let (mut f, _r, _t) = setup(10);
        assert_eq!(f.push(&[0.5; 5]), 2, "the half frame is left out");
        assert_eq!(f.push(&ones(20)), 8, "only 8 frames fit");
        assert_eq!(f.free_frames(), 0);
        assert_eq!(f.buffered_frames(), 10);
        assert_eq!(f.written_frames(), 10);
    }

    #[test]
    fn wraps_around_the_ring() {
        let (mut f, mut r, t) = setup(8);
        t.play();
        let mut seen = Vec::new();
        for block in 0..5u8 {
            let frames: Vec<f32> = (0..6)
                .flat_map(|i| [f32::from(block * 10 + i); 2])
                .collect();
            assert_eq!(f.push(&frames), 6);
            seen.extend(left(&render(&mut r, 6)));
        }
        // After the 10-frame fade, samples come out in order across the wrap point.
        let expected: Vec<f32> = (0..5u8)
            .flat_map(|b| (0..6).map(move |i| f32::from(b * 10 + i)))
            .collect();
        assert_eq!(&seen[10..], &expected[10..]);
        assert_eq!(t.consumed_frames(), 30);
    }

    #[test]
    #[should_panic(expected = "non-zero")]
    fn zero_channels_is_rejected() {
        let _ = channel(10, 0, RATE);
    }
}
