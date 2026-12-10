// SPDX-License-Identifier: MIT
//! Pipeline tests, including the gap detector and clock checks from 08.
#![expect(
    clippy::unwrap_used,
    clippy::cast_precision_loss,
    clippy::float_cmp,
    reason = "test helpers outside #[test] fns; signal math on small counts; ms values \
              converted exactly from integers"
)]

use std::fs::File;
use std::path::PathBuf;

use audio_engine::clock::{Clock, Position};
use audio_engine::decode::{DecodeError, Decoder, Format, SymphoniaDecoder};
use audio_engine::pipeline::{Event, Item, Pipeline};

const RATE: u32 = 48_000;
const CH: u16 = 2;

fn fixture(name: &str) -> Box<dyn Decoder> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    Box::new(SymphoniaDecoder::open(Box::new(File::open(path).unwrap())).unwrap())
}

fn item(id: u64, name: &str) -> Item {
    Item {
        id,
        decoder: fixture(name),
        start_ms: 0,
    }
}

/// Runs the pipeline dry; returns all output and all events.
fn drain(p: &mut Pipeline, events: &mut Vec<Event>) -> Vec<f32> {
    let mut all = Vec::new();
    let mut block = Vec::new();
    while p.next_block(&mut block, events) {
        assert_ne!(block.len(), 0);
        all.extend_from_slice(&block);
    }
    assert_eq!(block.len(), 0);
    all
}

/// The longest run of (near-)silent frames: the gap detector (08).
fn longest_silence(samples: &[f32]) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for frame in samples.chunks_exact(usize::from(CH)) {
        if frame.iter().all(|s| s.abs() < 1e-3) {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    longest
}

const TEN_MS: usize = RATE as usize / 100;

#[test]
fn gapless_playlist_at_normal_speed_is_exact_and_has_no_gaps() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(item(1, "tone_44k_stereo.flac"), &mut events);
    p.queue_next(item(2, "tone_48k_mono.wav"));
    let mut out = Vec::new();
    let mut block = Vec::new();
    while p.next_block(&mut block, &mut events) {
        out.extend_from_slice(&block);
        if p.produced_frames() > 30_000 {
            break;
        }
    }
    // Queue the third mid-way through, like core does near the end of an item.
    out.extend(drain(&mut p, &mut events));
    assert!(!p.is_active());
    p.queue_next(item(3, "tone_44k_stereo.mp3"));
    assert!(p.is_active());
    out.extend(drain(&mut p, &mut events));

    let frames = out.len() / usize::from(CH);
    // 44 100 → 48 000, 24 000 (no resampling), 44 100 → 48 000: exact, no added frames.
    assert_eq!(frames, 48_000 + 24_000 + 48_000);
    assert!(
        longest_silence(&out) < TEN_MS,
        "silent run of {} frames",
        longest_silence(&out)
    );
    let ends: Vec<(u64, u64)> = events
        .iter()
        .filter_map(|e| match e {
            Event::ItemEnded { id, end_frame } => Some((*id, *end_frame)),
            _ => None,
        })
        .collect();
    assert_eq!(ends, [(1, 48_000), (2, 72_000), (3, 120_000)]);
}

#[test]
fn transitions_are_seamless_without_queue_gaps() {
    // All three queued up front; boundaries land exactly where each item ends.
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(item(1, "tone_44k_stereo.mp3"), &mut events);
    p.queue_next(item(2, "tone_44k_stereo.flac"));
    let mut block = Vec::new();
    let mut out = Vec::new();
    let mut queued_third = false;
    while p.next_block(&mut block, &mut events) {
        out.extend_from_slice(&block);
        if !queued_third
            && events
                .iter()
                .any(|e| matches!(e, Event::ItemEnded { id: 1, .. }))
        {
            p.queue_next(item(3, "tone_48k_mono.wav"));
            queued_third = true;
        }
    }
    assert_eq!(out.len() / 2, 48_000 + 48_000 + 24_000);
    assert!(longest_silence(&out) < TEN_MS);
    let segments: Vec<(u64, u64)> = events
        .iter()
        .filter_map(|e| match e {
            Event::Segment(s) => Some((s.ring_frame, s.source)),
            _ => None,
        })
        .collect();
    assert_eq!(segments, [(0, 1), (48_000, 2), (96_000, 3)]);
}

#[test]
fn gapless_playlist_at_1_5x_has_no_gaps_and_two_thirds_the_length() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    p.set_speed(1.5);
    let mut events = Vec::new();
    p.load(item(1, "tone_44k_stereo.flac"), &mut events);
    p.queue_next(item(2, "tone_44k_stereo.mp3"));
    let mut out = Vec::new();
    let mut block = Vec::new();
    let mut queued_third = false;
    while p.next_block(&mut block, &mut events) {
        out.extend_from_slice(&block);
        if !queued_third
            && events
                .iter()
                .any(|e| matches!(e, Event::ItemEnded { id: 1, .. }))
        {
            p.queue_next(item(3, "tone_48k_mono.wav"));
            queued_third = true;
        }
    }
    let frames = out.len() / 2;
    let expected = 120_000.0 / 1.5;
    assert!(
        (frames as f64 - expected).abs() < expected * 0.03,
        "{frames} frames, expected about {expected}"
    );
    assert!(longest_silence(&out) < TEN_MS, "{}", longest_silence(&out));
}

/// Clock check (08): after N output frames, the reported position matches ±20 ms.
#[test]
fn clock_tracks_position_at_1x_and_1_5x() {
    for (speed, ms_per_s) in [(1.0_f32, 1000.0), (1.5, 1500.0)] {
        let mut p = Pipeline::new(RATE, CH).unwrap();
        p.set_speed(speed);
        let mut events = Vec::new();
        p.load(item(7, "tone_44k_stereo.flac"), &mut events);
        drain(&mut p, &mut events);
        let mut clock = Clock::new(RATE);
        for e in &events {
            if let Event::Segment(s) = e {
                clock.push(*s);
            }
        }
        for out_frames in [4_800_u64, 12_000, 24_000] {
            let expected = out_frames as f64 / f64::from(RATE) * ms_per_s;
            let Position { source, ms } = clock.position(out_frames).unwrap();
            assert_eq!(source, 7);
            assert!(
                (ms as f64 - expected).abs() <= 20.0,
                "{speed}x after {out_frames} frames: {ms} ms, expected {expected}"
            );
        }
    }
}

#[test]
fn start_position_skips_ahead() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(
        Item {
            id: 1,
            decoder: fixture("tone_44k_stereo.flac"),
            start_ms: 250,
        },
        &mut events,
    );
    let out = drain(&mut p, &mut events);
    assert!(matches!(events[0], Event::Segment(s) if s.source_ms == 250.0 && s.ring_frame == 0));
    let frames = out.len() / 2;
    assert!(frames.abs_diff(36_000) <= 2, "{frames}");
}

#[test]
fn seek_starts_a_new_segment_at_the_landing_point() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(item(1, "tone_44k_stereo.flac"), &mut events);
    let mut block = Vec::new();
    assert!(p.next_block(&mut block, &mut events));
    let at = p.produced_frames();
    events.clear();
    p.seek(None, 500, &mut events);
    assert!(matches!(
        events[..],
        [Event::Segment(s)] if s.ring_frame == at && s.source_ms == 500.0
    ));
    let rest = drain(&mut p, &mut events).len() / 2;
    assert!(rest.abs_diff(24_000) <= 2, "{rest}");
}

#[test]
fn speed_is_clamped_and_seek_without_an_item_does_nothing() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    p.set_speed(10.0);
    assert!((p.speed() - 3.0).abs() < f32::EPSILON);
    p.set_speed(0.1);
    assert!((p.speed() - 0.5).abs() < f32::EPSILON);
    p.set_speed(f32::NAN);
    assert!((p.speed() - 1.0).abs() < f32::EPSILON);
    let mut events = Vec::new();
    p.seek(None, 1000, &mut events);
    assert_eq!(events.len(), 0);
    let mut block = Vec::new();
    assert!(!p.next_block(&mut block, &mut events), "nothing to play");
    assert!(Pipeline::new(0, 2).is_none());
    assert!(format!("{p:?}").contains("Pipeline"));
}

/// A decoder for edge cases: plays `chunks` of a tone, optionally switching format half way,
/// then ends or fails.
struct Fake {
    format: Format,
    chunks: u32,
    switch_to: Option<Format>,
    fail_at_end: bool,
    seek_fails: bool,
}

impl Decoder for Fake {
    fn format(&self) -> Format {
        self.format
    }
    fn duration_ms(&self) -> Option<u64> {
        None
    }
    fn next_chunk(&mut self, out: &mut Vec<f32>) -> Result<bool, DecodeError> {
        out.clear();
        if self.chunks == 0 {
            return if self.fail_at_end {
                Err(DecodeError::Io(std::io::Error::other("connection reset")))
            } else {
                Ok(false)
            };
        }
        self.chunks -= 1;
        if self.chunks == 2
            && let Some(f) = self.switch_to.take()
        {
            self.format = f;
        }
        let ch = usize::from(self.format.channels);
        let frames = self.format.sample_rate as usize / 10;
        out.extend((0..frames).flat_map(|i| {
            let s = (0.5 * (i as f32 * 0.05).sin()).max(-0.5) + 0.01;
            std::iter::repeat_n(s, ch)
        }));
        Ok(true)
    }
    fn seek(&mut self, _ms: u64) -> Result<u64, DecodeError> {
        if self.seek_fails {
            Err(DecodeError::Seek("not seekable".into()))
        } else {
            Ok(0)
        }
    }
}

fn fake(chunks: u32) -> Fake {
    Fake {
        format: Format {
            sample_rate: 44_100,
            channels: 2,
        },
        chunks,
        switch_to: None,
        fail_at_end: false,
        seek_fails: false,
    }
}

#[test]
fn a_failing_item_is_reported_and_nothing_queued_plays() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(
        Item {
            id: 1,
            decoder: Box::new(Fake {
                fail_at_end: true,
                ..fake(3)
            }),
            start_ms: 0,
        },
        &mut events,
    );
    p.queue_next(Item {
        id: 2,
        decoder: Box::new(fake(2)),
        start_ms: 0,
    });
    drain(&mut p, &mut events);
    assert!(events.iter().any(|e| matches!(
        e,
        Event::ItemFailed { id: 1, error, .. } if error.contains("connection reset")
    )));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::ItemEnded { id: 1, .. }))
    );
    // A failure is never an end (02): the item queued after it doesn't play.
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::Segment(seg) if seg.source == 2))
    );
    assert!(!p.is_active());
    // Nor does one queued after it, until a load.
    p.queue_next(Item {
        id: 3,
        decoder: Box::new(fake(3)),
        start_ms: 0,
    });
    assert!(!p.is_active());
}

#[test]
fn a_format_change_mid_stream_keeps_playing_at_the_right_rate() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(
        Item {
            id: 1,
            decoder: Box::new(Fake {
                switch_to: Some(Format {
                    sample_rate: 22_050,
                    channels: 1,
                }),
                ..fake(6)
            }),
            start_ms: 0,
        },
        &mut events,
    );
    let frames = drain(&mut p, &mut events).len() / 2;
    // 6 chunks of 0.1 s each, at either rate: 0.6 s of output at 48 kHz.
    assert!(frames.abs_diff(28_800) <= 4, "{frames}");
}

#[test]
fn failing_start_seek_and_mid_play_seek_are_reported() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(
        Item {
            id: 1,
            decoder: Box::new(Fake {
                seek_fails: true,
                ..fake(3)
            }),
            start_ms: 5_000,
        },
        &mut events,
    );
    assert!(matches!(&events[..], [Event::ItemFailed { id: 1, .. }]));
    assert!(!p.is_active());

    events.clear();
    p.load(
        Item {
            id: 2,
            decoder: Box::new(Fake {
                seek_fails: true,
                ..fake(3)
            }),
            start_ms: 0,
        },
        &mut events,
    );
    p.seek(None, 1_000, &mut events);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ItemFailed { id: 2, .. }))
    );
}

#[test]
fn unsupported_device_rate_for_an_item_fails_it() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(
        Item {
            id: 1,
            decoder: Box::new(Fake {
                format: Format {
                    sample_rate: 0,
                    channels: 2,
                },
                ..fake(1)
            }),
            start_ms: 0,
        },
        &mut events,
    );
    assert!(matches!(&events[..], [Event::ItemFailed { id: 1, .. }]));
    assert!(format!("{:?}", item(5, "tone_48k_mono.wav")).contains("Item"));
}

/// Near the end of an item the next one decodes ahead; a seek back into the item still being
/// heard must land there, and the next item must replay from its start afterwards.
#[test]
fn seek_back_into_the_item_that_just_ended() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(item(1, "tone_44k_stereo.flac"), &mut events);
    p.queue_next(item(2, "tone_48k_mono.wav"));
    let mut block = Vec::new();
    while !events
        .iter()
        .any(|e| matches!(e, Event::ItemEnded { id: 1, .. }))
    {
        assert!(p.next_block(&mut block, &mut events));
    }
    events.clear();
    p.seek(Some(1), 900, &mut events);
    assert!(matches!(events[..], [Event::Segment(s)] if s.source == 1 && s.source_ms == 900.0));
    let rest = drain(&mut p, &mut events).len() / 2;
    // 0.1 s left of item 1, then all of item 2 again.
    assert!(rest.abs_diff(4_800 + 24_000) <= 2, "{rest}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Segment(s) if s.source == 2 && s.source_ms == 0.0))
    );
}

/// A, B playing; C queued after A ended. A seek back into A must keep C: A's tail, B, C.
#[test]
fn seek_back_keeps_the_item_queued_after_the_next() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(item(1, "tone_48k_mono.wav"), &mut events);
    p.queue_next(item(2, "tone_48k_mono.wav"));
    let mut block = Vec::new();
    while !events
        .iter()
        .any(|e| matches!(e, Event::ItemEnded { id: 1, .. }))
    {
        assert!(p.next_block(&mut block, &mut events));
    }
    p.queue_next(item(3, "tone_48k_mono.wav"));
    events.clear();
    p.seek(Some(1), 400, &mut events);
    let rest = drain(&mut p, &mut events).len() / 2;
    assert_eq!(
        rest,
        4_800 + 24_000 + 24_000,
        "A's last 100 ms, then B and C"
    );
    let order: Vec<u64> = events
        .iter()
        .filter_map(|e| match e {
            Event::ItemEnded { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(order, [1, 2, 3]);
}

/// Items shorter than the ring: the audible one can be two back.
#[test]
fn seek_into_an_item_two_back() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(item(1, "tone_48k_mono.wav"), &mut events);
    p.queue_next(item(2, "tone_48k_mono.wav"));
    let mut block = Vec::new();
    let mut queued_third = false;
    while !events
        .iter()
        .any(|e| matches!(e, Event::ItemEnded { id: 2, .. }))
    {
        assert!(p.next_block(&mut block, &mut events));
        if !queued_third
            && events
                .iter()
                .any(|e| matches!(e, Event::ItemEnded { id: 1, .. }))
        {
            p.queue_next(item(3, "tone_48k_mono.wav"));
            queued_third = true;
        }
    }
    events.clear();
    p.seek(Some(1), 250, &mut events);
    assert!(matches!(events[..], [Event::Segment(s)] if s.source == 1 && s.source_ms == 250.0));
    let rest = drain(&mut p, &mut events).len() / 2;
    assert_eq!(
        rest,
        12_000 + 24_000 + 24_000,
        "rest of A, then B and C again"
    );
}

#[test]
fn seek_to_an_unknown_item_does_nothing() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(item(1, "tone_48k_mono.wav"), &mut events);
    events.clear();
    p.seek(Some(42), 100, &mut events);
    assert_eq!(events.len(), 0);
    assert_eq!(
        drain(&mut p, &mut events).len() / 2,
        24_000,
        "item 1 untouched"
    );
}

/// At 1.5x, an item failing mid-stream must not leak its stretcher state into the next.
#[test]
fn failure_at_speed_starts_the_next_item_clean() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    p.set_speed(1.5);
    let mut events = Vec::new();
    p.load(
        Item {
            id: 1,
            decoder: Box::new(Fake {
                fail_at_end: true,
                ..fake(5)
            }),
            start_ms: 0,
        },
        &mut events,
    );
    drain(&mut p, &mut events);
    // After the failure, the next item (loaded: nothing plays on after a failure).
    let mut ev = Vec::new();
    p.load(item(2, "tone_48k_mono.wav"), &mut ev);
    let out = drain(&mut p, &mut ev);
    let second = &out[..];
    // Exactly what the item gives when played on its own at 1.5x: nothing leaked in.
    let mut alone = Pipeline::new(RATE, CH).unwrap();
    alone.set_speed(1.5);
    let mut ev = Vec::new();
    alone.load(item(2, "tone_48k_mono.wav"), &mut ev);
    let reference = drain(&mut alone, &mut ev);
    assert_eq!(second.len(), reference.len());
    assert!(
        second
            .iter()
            .zip(&reference)
            .all(|(a, b)| (a - b).abs() < 1e-6)
    );
}

#[test]
fn returning_to_an_ended_item_drops_the_later_ones_unseeked() {
    let mut p = Pipeline::new(RATE, CH).unwrap();
    let mut events = Vec::new();
    p.load(item(1, "tone_48k_mono.wav"), &mut events);
    // Item 2 can't seek: returning to item 1 must not try.
    p.queue_next(Item {
        id: 2,
        decoder: Box::new(Fake {
            seek_fails: true,
            ..fake(20)
        }),
        start_ms: 0,
    });
    let mut block = Vec::new();
    while p.current_id() != Some(2) {
        assert!(p.next_block(&mut block, &mut events));
    }
    events.clear();
    p.return_to(1, 300, &mut events);
    assert_eq!(p.current_id(), Some(1));
    assert!(
        !events.iter().any(|e| matches!(e, Event::ItemFailed { .. })),
        "{events:?}"
    );
    drain(&mut p, &mut events);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ItemEnded { id: 1, .. }))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::Segment(s) if s.source == 2))
    );
    // An unknown item only drops the queue.
    p.load(item(3, "tone_48k_mono.wav"), &mut events);
    p.queue_next(item(4, "tone_48k_mono.wav"));
    p.return_to(9, 0, &mut events);
    assert_eq!(p.current_id(), Some(3));
    events.clear();
    drain(&mut p, &mut events);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::Segment(s) if s.source == 4))
    );
}
