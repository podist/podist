// SPDX-License-Identifier: MIT
//! The real-time end of the pipeline: a lock-free ring of interleaved `f32` frames between
//! the decode thread ([`Feeder`]) and the device callback ([`Renderer`]), controlled by
//! [`Transport`], with a [`Timeline`] that tells which ring frame is audible.
//!
//! Pausing and seeking fade on the render side (02, D32), so they take effect at once
//! instead of after the buffered audio plays out. A seek is a flush handshake run by the
//! decode thread: it stops feeding and calls [`Feeder::request_flush`]; the renderer fades
//! out, discards everything buffered and acknowledges; only then does the decode thread feed
//! audio from the new position ([`Feeder::flush_done`]). If the renderer is gone (its sink
//! stopped), the flush counts as done: nothing is left to play.
//!
//! Counters:
//! - *ring frames written*: frames the feeder has pushed ([`Feeder::written_frames`]).
//!   Clock segments are keyed by this index.
//! - *device frames rendered*: frames handed to the device since the renderer was created,
//!   silence included ([`Transport::rendered_frames`]). The sink's presented-frame count is
//!   in the same units.
//! - Each callback records which device frames carried which ring frames; [`Timeline`]
//!   turns a presented device frame into the ring frame being heard. Discarded (flushed)
//!   audio and silence never map to a ring frame, so positions are exact across seeks and
//!   pauses.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rtrb::{Consumer, Producer, RingBuffer};

use crate::sink::RenderFn;

/// Pause and seek fade length (02).
pub const FADE_MS: u32 = 10;

/// Callbacks of history kept for [`Timeline`]; several seconds at any realistic buffer size.
const CHECKPOINTS: usize = 1024;

#[derive(Debug, Default)]
struct Shared {
    playing: AtomicBool,
    flush_requested: AtomicU64,
    /// Ring frames written when the latest flush was requested: only frames before this are
    /// discarded, so audio pushed after the request survives even if the flush is late.
    flush_upto: AtomicU64,
    flush_done: AtomicU64,
    /// Ring frame where the latest completed flush started discarding.
    discarded_from: AtomicU64,
    rendered: AtomicU64,
    underruns: AtomicU64,
    starved: AtomicBool,
    /// Everything requested is decoded and pushed: the ring running dry now is the end, not
    /// an underrun.
    finished: AtomicBool,
}

/// One callback: device frames `device_frame..device_frame + audio_frames` carried ring
/// frames `ring_frame..ring_frame + audio_frames`; the rest of the callback was silence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Checkpoint {
    device_frame: u64,
    ring_frame: u64,
    audio_frames: u64,
}

/// The four ends of one ring; see the module docs.
#[derive(Debug)]
pub struct RingEnds {
    pub feeder: Feeder,
    pub renderer: Renderer,
    pub transport: Transport,
    pub timeline: Timeline,
}

/// Creates the ring and its ends. `capacity_frames` should hold at least 2 s at
/// `sample_rate` (02). The renderer starts paused.
///
/// # Panics
/// If `channels` or `sample_rate` is zero.
#[must_use]
pub fn channel(capacity_frames: usize, channels: u16, sample_rate: u32) -> RingEnds {
    assert!(
        channels > 0 && sample_rate > 0,
        "channels and sample_rate must be non-zero"
    );
    let ch = usize::from(channels);
    let (producer, consumer) = RingBuffer::new(capacity_frames * ch);
    let (checkpoints_tx, checkpoints_rx) = RingBuffer::new(CHECKPOINTS);
    let shared = Arc::new(Shared::default());
    let fade_frames = (f64::from(sample_rate) * f64::from(FADE_MS) / 1000.0).max(1.0);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a gain step, far from f32 limits"
    )]
    let step = (1.0 / fade_frames) as f32;
    RingEnds {
        feeder: Feeder {
            producer,
            channels: ch,
            written: 0,
            shared: Arc::clone(&shared),
        },
        renderer: Renderer {
            consumer,
            checkpoints: checkpoints_tx,
            channels: ch,
            consumed: 0,
            gain: 0.0,
            step,
            armed: false,
            shared: Arc::clone(&shared),
        },
        transport: Transport { shared },
        timeline: Timeline {
            checkpoints: checkpoints_rx,
            history: VecDeque::new(),
        },
    }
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

    /// Asks the renderer to fade out and discard everything pushed so far (and nothing
    /// pushed later). Returns the sequence number for [`Feeder::flush_done`].
    #[must_use]
    pub fn request_flush(&mut self) -> u64 {
        self.shared
            .flush_upto
            .store(self.written, Ordering::Release);
        self.shared.flush_requested.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// The ring frame where the latest completed flush started discarding: the first frame
    /// that was not heard.
    #[must_use]
    pub fn discarded_from(&self) -> u64 {
        self.shared.discarded_from.load(Ordering::Acquire)
    }

    /// Whether flush `seq` has completed, i.e. everything pushed before it was consumed or
    /// discarded. Also true once the renderer is gone: nothing is left to play.
    #[must_use]
    pub fn flush_done(&self, seq: u64) -> bool {
        self.shared.flush_done.load(Ordering::Acquire) >= seq || self.producer.is_abandoned()
    }

    /// Whether the renderer is gone (its stream stopped): nothing more will be played or
    /// discarded from this ring.
    #[must_use]
    pub fn renderer_gone(&self) -> bool {
        self.producer.is_abandoned()
    }
}

/// The control side's handle: play, pause, and status.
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

    /// Device frames rendered, silence included.
    #[must_use]
    pub fn rendered_frames(&self) -> u64 {
        self.shared.rendered.load(Ordering::Acquire)
    }

    /// Times playback ran out of audio after it had been playing. Waiting for the first
    /// audio after a start or a seek is not counted.
    #[must_use]
    /// Times the ring ran dry while audio was still to come (not at the end of the queue).
    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Acquire)
    }

    /// Whether everything requested has been decoded and pushed (the engine says): running
    /// dry then is the end of the queue, not an underrun.
    pub fn set_finished(&self, finished: bool) {
        self.shared.finished.store(finished, Ordering::Release);
    }

    /// Whether the last callback wanted to play but had no audio (state `Buffering`, 02).
    #[must_use]
    pub fn is_starved(&self) -> bool {
        self.shared.starved.load(Ordering::Acquire)
    }
}

/// Tells which ring frame is audible. Owned by the control thread; not real-time.
#[derive(Debug)]
pub struct Timeline {
    checkpoints: Consumer<Checkpoint>,
    history: VecDeque<Checkpoint>,
}

impl Timeline {
    /// The ring frame being heard at device frame `presented` (from the sink, or the
    /// renderer's own count if the sink can't tell). During silence (paused, buffering,
    /// after a flush) it is the last ring frame that played. `None` before any audio.
    ///
    /// Call with non-decreasing `presented`: older history is dropped as it goes.
    pub fn audible_ring_frame(&mut self, presented: u64) -> Option<u64> {
        while let Ok(cp) = self.checkpoints.pop() {
            if cp.audio_frames > 0 {
                self.history.push_back(cp);
            }
        }
        // Keep the newest checkpoint at or before `presented`, and everything after it.
        while self.history.len() > 1 && self.history[1].device_frame <= presented {
            self.history.pop_front();
        }
        let cp = self
            .history
            .front()
            .filter(|c| c.device_frame <= presented)?;
        Some(cp.ring_frame + (presented - cp.device_frame).min(cp.audio_frames - 1))
    }
}

/// The device callback's end. Implements [`RenderFn`]; see the module docs.
#[derive(Debug)]
pub struct Renderer {
    consumer: Consumer<f32>,
    checkpoints: Producer<Checkpoint>,
    channels: usize,
    consumed: u64,
    gain: f32,
    step: f32,
    /// Audio has played since the last start or flush, so running dry is an underrun.
    armed: bool,
    shared: Arc<Shared>,
}

impl Renderer {
    /// Discards what was buffered when flush `requested` was asked for, records where the
    /// discard began, and acknowledges.
    fn flush(&mut self, requested: u64) {
        let upto = self.shared.flush_upto.load(Ordering::Acquire);
        let available = (self.consumer.slots() / self.channels) as u64;
        let frames = upto.saturating_sub(self.consumed).min(available);
        #[expect(clippy::cast_possible_truncation, reason = "bounded by the ring size")]
        if let Ok(chunk) = self.consumer.read_chunk(frames as usize * self.channels) {
            chunk.commit_all();
        }
        self.shared
            .discarded_from
            .store(self.consumed, Ordering::Release);
        self.consumed += frames;
        self.armed = false;
        self.shared.flush_done.store(requested, Ordering::Release);
    }
}

impl RenderFn for Renderer {
    fn render(&mut self, out: &mut [f32]) {
        let ch = self.channels;
        let frames = out.len() / ch;
        let device_frame = self
            .shared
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
        let ring_frame = self.consumed;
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
                self.consumed += done as u64;
            }
        }
        out[done * ch..].fill(0.0);
        // A full checkpoint ring means the control thread stopped reading; positions just
        // go stale, never wrong.
        let _ = self.checkpoints.push(Checkpoint {
            device_frame,
            ring_frame,
            audio_frames: done as u64,
        });

        let ran_dry = done < frames && done == available;
        if ran_dry {
            // Silence from here on anyway. Resetting the gain makes the next audio fade in
            // instead of clicking, and lets a pending flush finish even if the ring emptied
            // mid-fade (the feeder waits for that flush, so no more audio would come).
            self.gain = 0.0;
        }
        if done > 0 {
            self.armed = true;
        }
        if target > 0.0 && ran_dry {
            // Wanted to play but ran dry: buffering. An underrun only if audio had been
            // playing (not while waiting for the first audio after a start or seek).
            if !self.shared.starved.swap(true, Ordering::AcqRel)
                && self.armed
                && !self.shared.finished.load(Ordering::Acquire)
            {
                self.shared.underruns.fetch_add(1, Ordering::AcqRel);
            }
        } else if done > 0 || target <= 0.0 {
            // Got audio, or not trying to play (paused, flushing): not buffering.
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

    fn setup(cap: usize) -> RingEnds {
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
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            ..
        } = setup(100);
        assert_eq!(feeder.push(&ones(50)), 50);
        let out = render(&mut renderer, 20);
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(feeder.buffered_frames(), 50);
        assert_eq!(transport.rendered_frames(), 20);
        assert!(!transport.is_playing());
        assert!(!transport.is_starved(), "paused is not starved");
    }

    #[test]
    fn play_fades_in_over_10_ms() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            ..
        } = setup(100);
        feeder.push(&ones(50));
        transport.play();
        assert!(transport.is_playing());
        let l = left(&render(&mut renderer, 15));
        assert_eq!(l[0], 0.0);
        assert!((l[5] - 0.5).abs() < 1e-6, "{l:?}");
        assert!(l.windows(2).all(|w| w[1] >= w[0]), "monotonic: {l:?}");
        assert!(l[10..].iter().all(|&s| (s - 1.0).abs() < 1e-6), "{l:?}");
        assert_eq!(feeder.buffered_frames(), 35);
    }

    #[test]
    fn pause_fades_out_then_holds() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            ..
        } = setup(100);
        feeder.push(&ones(80));
        transport.play();
        render(&mut renderer, 20); // fully faded in
        transport.pause();
        let l = left(&render(&mut renderer, 20));
        assert!((l[0] - 1.0).abs() < 1e-6);
        assert!(l.windows(2).all(|w| w[1] <= w[0]), "monotonic: {l:?}");
        assert!(l[10..].iter().all(|&s| s == 0.0), "{l:?}");
        assert_eq!(feeder.buffered_frames(), 50, "10 frames of fade, then hold");
        render(&mut renderer, 20);
        assert_eq!(
            feeder.buffered_frames(),
            50,
            "nothing consumed while paused"
        );
        transport.play();
        render(&mut renderer, 5);
        assert_eq!(feeder.buffered_frames(), 45);
    }

    #[test]
    fn running_dry_is_an_underrun_and_resumes_with_a_fade() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            ..
        } = setup(100);
        feeder.push(&ones(15));
        transport.play();
        let l = left(&render(&mut renderer, 20));
        assert!(l[15..].iter().all(|&s| s == 0.0));
        assert!(transport.is_starved());
        assert_eq!(transport.underruns(), 1);
        render(&mut renderer, 10); // still dry: same underrun, not a new one
        assert_eq!(transport.underruns(), 1);
        feeder.push(&ones(20));
        let l = left(&render(&mut renderer, 20));
        assert_eq!(l[0], 0.0, "fades back in, no click: {l:?}");
        assert!((l[19] - 1.0).abs() < 1e-6);
        assert!(!transport.is_starved());
    }

    #[test]
    fn running_dry_when_finished_is_the_end_not_an_underrun() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            ..
        } = setup(100);
        feeder.push(&ones(15));
        transport.set_finished(true);
        transport.play();
        render(&mut renderer, 20);
        assert!(
            transport.is_starved(),
            "still starved: that's how the end is seen"
        );
        assert_eq!(transport.underruns(), 0);
    }

    #[test]
    fn waiting_for_first_audio_is_buffering_not_an_underrun() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            ..
        } = setup(100);
        transport.play();
        render(&mut renderer, 10);
        assert!(transport.is_starved());
        assert_eq!(transport.underruns(), 0);
        // Same after a seek: the refill gap isn't a dropout.
        feeder.push(&ones(30));
        render(&mut renderer, 20);
        let seq = feeder.request_flush();
        render(&mut renderer, 20);
        assert!(feeder.flush_done(seq));
        render(&mut renderer, 10);
        assert_eq!(transport.underruns(), 0);
    }

    #[test]
    fn pausing_while_starved_is_not_buffering() {
        let RingEnds {
            mut renderer,
            transport,
            ..
        } = setup(100);
        transport.play();
        render(&mut renderer, 10);
        assert!(transport.is_starved());
        transport.pause();
        render(&mut renderer, 10);
        assert!(!transport.is_starved());
    }

    #[test]
    fn flush_fades_out_discards_and_acknowledges() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            ..
        } = setup(100);
        feeder.push(&ones(100));
        transport.play();
        render(&mut renderer, 20);
        let seq = feeder.request_flush();
        assert!(!feeder.flush_done(seq));
        let l = left(&render(&mut renderer, 20));
        assert!(l[10..].iter().all(|&s| s == 0.0), "{l:?}");
        assert!(feeder.flush_done(seq));
        assert_eq!(feeder.buffered_frames(), 0);
        // New audio after the flush fades in.
        feeder.push(&ones(20));
        let l = left(&render(&mut renderer, 20));
        assert_eq!(l[0], 0.0);
        assert!((l[19] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn flush_reports_where_it_discarded_and_keeps_later_audio() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            ..
        } = setup(100);
        feeder.push(&ones(60));
        transport.play();
        render(&mut renderer, 20); // ring 0..20 played
        let seq = feeder.request_flush();
        // Audio pushed after the request (a late flush, e.g. after a device stall) is kept.
        feeder.push(&[0.5; 2 * 10]);
        render(&mut renderer, 20); // 10 frames of fade (ring 20..30), then the discard
        assert!(feeder.flush_done(seq));
        assert_eq!(feeder.discarded_from(), 30, "first frame not heard");
        assert_eq!(feeder.buffered_frames(), 10, "the 10 later frames survive");
    }

    #[test]
    fn flush_completes_when_the_ring_empties_mid_fade() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            ..
        } = setup(100);
        feeder.push(&ones(15));
        transport.play();
        render(&mut renderer, 12); // faded in, 3 frames left
        let seq = feeder.request_flush();
        render(&mut renderer, 10); // fade-out runs out of audio after 3 frames
        assert!(
            feeder.flush_done(seq),
            "must not wait for audio the feeder won't send"
        );
        assert!(!transport.is_starved(), "flushing is not buffering");
    }

    #[test]
    fn flush_while_paused_completes_immediately() {
        let RingEnds {
            mut feeder,
            mut renderer,
            ..
        } = setup(100);
        feeder.push(&ones(40));
        let seq = feeder.request_flush();
        render(&mut renderer, 1);
        assert!(feeder.flush_done(seq));
        assert_eq!(feeder.buffered_frames(), 0);
    }

    #[test]
    fn flush_is_done_once_the_renderer_is_gone() {
        let RingEnds {
            mut feeder,
            renderer,
            ..
        } = setup(100);
        feeder.push(&ones(40));
        let seq = feeder.request_flush();
        assert!(!feeder.flush_done(seq));
        drop(renderer); // the sink stopped
        assert!(
            feeder.flush_done(seq),
            "a stopped sink must not hang a seek"
        );
        assert!(feeder.renderer_gone());
    }

    #[test]
    fn push_writes_whole_frames_up_to_capacity() {
        let RingEnds { mut feeder, .. } = setup(10);
        assert_eq!(feeder.push(&[0.5; 5]), 2, "the half frame is left out");
        assert_eq!(feeder.push(&ones(20)), 8, "only 8 frames fit");
        assert_eq!(feeder.free_frames(), 0);
        assert_eq!(feeder.buffered_frames(), 10);
        assert_eq!(feeder.written_frames(), 10);
    }

    #[test]
    fn wraps_around_the_ring() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            ..
        } = setup(8);
        transport.play();
        let mut seen = Vec::new();
        for block in 0..5u8 {
            let frames: Vec<f32> = (0..6)
                .flat_map(|i| [f32::from(block * 10 + i); 2])
                .collect();
            assert_eq!(feeder.push(&frames), 6);
            seen.extend(left(&render(&mut renderer, 6)));
        }
        // After the 10-frame fade, samples come out in order across the wrap point.
        let expected: Vec<f32> = (0..5u8)
            .flat_map(|b| (0..6).map(move |i| f32::from(b * 10 + i)))
            .collect();
        assert_eq!(&seen[10..], &expected[10..]);
    }

    #[test]
    fn timeline_maps_presented_device_frames_to_ring_frames() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            mut timeline,
        } = setup(100);
        assert_eq!(timeline.audible_ring_frame(0), None, "nothing played yet");
        feeder.push(&ones(50));
        transport.play();
        render(&mut renderer, 20); // device 0..20 = ring 0..20
        render(&mut renderer, 20); // device 20..40 = ring 20..40
        assert_eq!(timeline.audible_ring_frame(5), Some(5));
        assert_eq!(timeline.audible_ring_frame(25), Some(25));
        // Latency: the device has presented frame 30 while 40 have been rendered.
        assert_eq!(timeline.audible_ring_frame(30), Some(30));
    }

    #[test]
    fn timeline_holds_through_silence_and_skips_flushed_audio() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            mut timeline,
        } = setup(100);
        feeder.push(&ones(100));
        transport.play();
        render(&mut renderer, 20); // device 0..20 = ring 0..20
        transport.pause();
        render(&mut renderer, 20); // device 20..30 = ring 20..30 (fade), then silence
        render(&mut renderer, 20); // device 40..60: silence
        assert_eq!(timeline.audible_ring_frame(25), Some(25));
        assert_eq!(
            timeline.audible_ring_frame(55),
            Some(29),
            "paused: holds at the last frame heard"
        );

        // Seek while paused: the 70 buffered frames (ring 30..100) are discarded unheard.
        let seq = feeder.request_flush();
        render(&mut renderer, 20); // device 60..80
        assert!(feeder.flush_done(seq));
        feeder.push(&ones(20)); // ring 100..120, the new position
        transport.play();
        render(&mut renderer, 20); // device 80..100 = ring 100..120
        assert_eq!(
            timeline.audible_ring_frame(75),
            Some(29),
            "silence before the new audio"
        );
        assert_eq!(
            timeline.audible_ring_frame(85),
            Some(105),
            "never a discarded frame"
        );
    }

    #[test]
    fn an_empty_callback_changes_nothing() {
        let RingEnds {
            mut feeder,
            mut renderer,
            transport,
            ..
        } = setup(100);
        feeder.push(&ones(10));
        transport.play();
        render(&mut renderer, 0);
        assert_eq!(feeder.buffered_frames(), 10);
        assert!(!transport.is_starved());
        assert_eq!(transport.rendered_frames(), 0);
    }

    #[test]
    #[should_panic(expected = "non-zero")]
    fn zero_channels_is_rejected() {
        let _ = channel(10, 0, RATE);
    }
}
