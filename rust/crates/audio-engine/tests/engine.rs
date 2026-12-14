// SPDX-License-Identifier: MIT
//! Engine tests with a manual sink: the test thread plays the device, rendering blocks.
#![expect(clippy::unwrap_used, reason = "test helpers outside #[test] fns")]

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use audio_engine::decode::{DecodeError, Decoder, Format, SymphoniaDecoder};
use audio_engine::engine::{Engine, EngineConfig, EngineError, EngineEvent, State, Status};

const DEFAULT_IDLE: Duration = audio_engine::engine::DEFAULT_IDLE_STOP;
use audio_engine::pipeline::Item;
use audio_engine::sink::{RenderFn, Sink, SinkConfig, SinkError, SinkInfo};

const RATE: u32 = 48_000;

type Slot = Arc<Mutex<Option<Box<dyn RenderFn>>>>;

/// A sink the test drives by hand.
#[derive(Default)]
struct ManualSink {
    renderer: Slot,
    channels: u16,
    /// Device latency in frames; `None`: no timestamps (the engine assumes none).
    latency: Option<u64>,
    rendered: Arc<AtomicU64>,
}

/// Counts the frames rendered, for `ManualSink::presented_frames`.
struct Counting {
    inner: Box<dyn RenderFn>,
    rendered: Arc<AtomicU64>,
    channels: u64,
}

impl RenderFn for Counting {
    fn render(&mut self, out: &mut [f32]) {
        self.inner.render(out);
        self.rendered
            .fetch_add(out.len() as u64 / self.channels, Ordering::Relaxed);
    }
}

impl Sink for ManualSink {
    fn open(&mut self, _config: SinkConfig) -> Result<SinkInfo, SinkError> {
        Ok(SinkInfo {
            sample_rate: RATE,
            channels: self.channels,
            session_id: None,
        })
    }
    fn start(&mut self, render: Box<dyn RenderFn>) -> Result<(), SinkError> {
        self.rendered.store(0, Ordering::Relaxed);
        *self.renderer.lock().unwrap() = Some(Box::new(Counting {
            inner: render,
            rendered: Arc::clone(&self.rendered),
            channels: u64::from(self.channels),
        }));
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SinkError> {
        *self.renderer.lock().unwrap() = None;
        Ok(())
    }
    fn presented_frames(&self) -> Option<(u64, Instant)> {
        let rendered = self.rendered.load(Ordering::Relaxed);
        self.latency
            .map(|l| (rendered.saturating_sub(l), Instant::now()))
    }
    fn session_id(&self) -> Option<i32> {
        None
    }
}

fn engine() -> (Engine, Slot) {
    engine_with_latency(None)
}

fn engine_with_latency(latency: Option<u64>) -> (Engine, Slot) {
    let slot: Slot = Arc::new(Mutex::new(None));
    let sink = ManualSink {
        renderer: Arc::clone(&slot),
        channels: 2,
        latency,
        ..ManualSink::default()
    };
    (
        Engine::new(Box::new(sink), EngineConfig::default()).unwrap(),
        slot,
    )
}

fn item(id: u64, name: &str) -> Item {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    Item {
        id,
        decoder: Box::new(SymphoniaDecoder::open(Box::new(File::open(path).unwrap())).unwrap()),
        start_ms: 0,
    }
}

/// Renders `ms` of audio in 10 ms device callbacks; returns the samples.
fn render(slot: &Slot, ms: u64) -> Vec<f32> {
    let mut all = Vec::new();
    let mut block = vec![0.0; 480 * 2];
    for _ in 0..ms / 10 {
        slot.lock().unwrap().as_mut().unwrap().render(&mut block);
        all.extend_from_slice(&block);
    }
    all
}

/// Renders `ms` at the pace of a real device (one 10 ms callback every 10 ms).
fn render_realtime(slot: &Slot, ms: u64) -> Vec<f32> {
    let mut all = Vec::new();
    for _ in 0..ms / 10 {
        all.extend(render(slot, 10));
        thread::sleep(Duration::from_millis(10));
    }
    all
}

/// Gives the decode thread time to fill the ring (it decodes far faster than real time).
fn settle() {
    thread::sleep(Duration::from_millis(150));
}

fn wait_for(engine: &mut Engine, state: State) {
    let start = Instant::now();
    while engine.update().state != state {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "never reached {state:?}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn near(ms: u64, expected: u64) -> bool {
    ms.abs_diff(expected) <= 20
}

#[test]
fn plays_pauses_and_reports_position() {
    let (mut e, slot) = engine();
    assert_eq!(e.update().state, State::Idle);
    assert_eq!(e.sink_info().sample_rate, RATE);
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    assert_eq!(e.update().state, State::Paused);
    e.play();
    let audio = render(&slot, 500);
    assert!(audio.iter().any(|s| s.abs() > 0.1), "audio came out");
    let s = e.update();
    assert_eq!(s.state, State::Playing);
    assert!(near(s.position.unwrap().ms, 500), "{s:?}");
    assert_eq!(e.take_events(), [EngineEvent::Started(1)]);

    e.pause();
    render(&slot, 200);
    let held = e.update().position.unwrap().ms;
    assert!(near(held, 510), "pause fades for 10 ms: {held}");
    render(&slot, 200);
    assert_eq!(
        e.update().position.unwrap().ms,
        held,
        "paused: position holds"
    );
    assert_eq!(e.update().state, State::Paused);
    assert_eq!(e.update().underruns, 0);
}

#[test]
fn seek_lands_where_asked() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    render(&slot, 100);
    e.seek(800);
    // The seek waits for the renderer to discard the ring: keep the device running.
    let start = Instant::now();
    loop {
        render(&slot, 10);
        // The target shows at once; past it means audio from there is playing.
        if e.update().position.is_some_and(|p| p.ms > 800) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "seek never landed"
        );
    }
    settle();
    render(&slot, 100);
    let ms = e.update().position.unwrap().ms;
    assert!((880..=930).contains(&ms), "{ms}");
}

#[test]
fn stopping_after_an_item_drops_the_next_even_once_it_decodes() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_48k_mono.wav")); // 0.5 s
    e.set_next(1, Some(item(2, "tone_48k_mono.wav")));
    settle();
    e.play();
    // The ring holds both items by now: the second is already decoding.
    let first = render_realtime(&slot, 200);
    e.set_next(1, None);
    settle();
    let rest = render_realtime(&slot, 900);
    wait_for(&mut e, State::Ended);
    assert_eq!(
        e.take_events(),
        [EngineEvent::Started(1), EngineEvent::Ended(1)]
    );
    // Item 1 still plays to its end (about 0.3 s more), then silence.
    let heard = |audio: &[f32]| audio.iter().filter(|s| s.abs() > 1e-3).count() / 2;
    assert!(
        heard(&first) + heard(&rest) > 20_000,
        "item 1's rest was played"
    );
    assert!(heard(&rest[2 * 48_000 * 4 / 10..]) == 0, "nothing after it");
}

#[test]
fn stopping_after_an_item_too_late_changes_nothing() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_48k_mono.wav"));
    e.set_next(1, Some(item(2, "tone_48k_mono.wav")));
    settle();
    e.play();
    render_realtime(&slot, 700); // into item 2
    e.set_next(1, None);
    settle();
    let after = render_realtime(&slot, 500);
    // Item 2 plays on untouched: no dropout in its remaining ~0.25 s.
    let (frames, _) = after[..2 * 12_000].as_chunks::<2>();
    let longest = frames
        .iter()
        .fold((0, 0), |(longest, run), f| {
            let run = if f[0].abs() < 1e-3 { run + 1 } else { 0 };
            (longest.max(run), run)
        })
        .0;
    assert!(longest < 480, "a gap of {longest} frames");
    wait_for(&mut e, State::Ended);
    assert_eq!(
        e.take_events(),
        [
            EngineEvent::Started(1),
            EngineEvent::Ended(1),
            EngineEvent::Started(2),
            EngineEvent::Ended(2)
        ]
    );
}

#[test]
fn gapless_next_item_and_end_events() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_48k_mono.wav")); // 0.5 s
    e.set_next(1, Some(item(2, "tone_48k_mono.wav")));
    settle();
    e.play();
    let audio = render_realtime(&slot, 1100);
    // Two 0.5 s items back to back: from the end of the 10 ms fade-in to just before the
    // second one ends, including the boundary at 0.5 s, no silent run over 10 ms.
    let (frames, _) = audio[2 * 480..2 * 47_000].as_chunks::<2>();
    let longest = frames
        .iter()
        .fold((0, 0), |(longest, run), f| {
            let run = if f[0].abs() < 1e-3 { run + 1 } else { 0 };
            (longest.max(run), run)
        })
        .0;
    assert!(longest < 480, "a gap of {longest} frames");
    wait_for(&mut e, State::Ended);
    // One update after everything played still reports every transition, in order.
    assert_eq!(
        e.take_events(),
        [
            EngineEvent::Started(1),
            EngineEvent::Ended(1),
            EngineEvent::Started(2),
            EngineEvent::Ended(2)
        ]
    );
}

/// Reaching the end of the queue isn't an underrun (08: the long-run test counts them),
/// with the player's ticks updating the engine as it plays.
#[test]
fn the_end_of_the_queue_is_not_an_underrun() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_48k_mono.wav")); // 0.5 s
    settle();
    e.play();
    let start = Instant::now();
    let status = loop {
        render(&slot, 10);
        let status = e.update();
        if status.state == State::Ended {
            break status;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "never ended");
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!((status.underruns, status.xruns), (0, 0));
}

#[test]
fn speed_change_applies_at_once() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    render(&slot, 100);
    e.set_speed(1.5);
    assert!((e.update().speed - 1.5).abs() < f32::EPSILON);
    render_realtime(&slot, 100); // flush, refill at the new speed
    let from = e.update().position.unwrap().ms;
    render_realtime(&slot, 300); // stays well inside the 1 s file
    let advanced = e.update().position.unwrap().ms - from;
    assert!(
        advanced.abs_diff(450) <= 30,
        "300 ms at 1.5x = {advanced} ms"
    );
}

struct Failing;

impl Decoder for Failing {
    fn format(&self) -> Format {
        Format {
            sample_rate: RATE,
            channels: 1,
        }
    }
    fn duration_ms(&self) -> Option<u64> {
        None
    }
    fn next_chunk(&mut self, _out: &mut Vec<f32>) -> Result<bool, DecodeError> {
        Err(DecodeError::Io(std::io::Error::other("connection reset")))
    }
    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError> {
        Ok(ms)
    }
}

#[test]
fn failures_are_reported() {
    let (mut e, _slot) = engine();
    e.set_current(Item {
        id: 9,
        decoder: Box::new(Failing),
        start_ms: 0,
    });
    let start = Instant::now();
    loop {
        e.update();
        let events = e.take_events();
        if let Some(EngineEvent::Failed { id, error, read }) = events.first() {
            assert_eq!(*id, 9);
            assert!(error.contains("connection reset"));
            assert!(*read, "a read error: trying again may work");
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "no failure event");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn buffering_while_waiting_for_audio() {
    let (mut e, slot) = engine();
    e.play();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    render(&slot, 10); // before the decode thread has pushed anything (usually)
    let s = e.update().state;
    assert!(matches!(s, State::Buffering | State::Playing), "{s:?}");
}

struct BadSink;

impl Sink for BadSink {
    fn open(&mut self, _config: SinkConfig) -> Result<SinkInfo, SinkError> {
        Ok(SinkInfo {
            sample_rate: 0,
            channels: 2,
            session_id: None,
        })
    }
    fn start(&mut self, _render: Box<dyn RenderFn>) -> Result<(), SinkError> {
        Err(SinkError::Backend("no".into()))
    }
    fn stop(&mut self) -> Result<(), SinkError> {
        Ok(())
    }
    fn presented_frames(&self) -> Option<(u64, Instant)> {
        None
    }
    fn session_id(&self) -> Option<i32> {
        None
    }
}

#[test]
fn unusable_sink_format_is_an_error() {
    let err = Engine::new(Box::new(BadSink), EngineConfig::default()).unwrap_err();
    assert!(matches!(err, EngineError::Format(_)), "{err:?}");
    assert!(err.to_string().contains("0 Hz"));
    let (e, _slot) = engine();
    assert!(format!("{e:?}").contains("Engine"));
}

/// Real episodes are longer than the ring, so the decode thread spends most of its time
/// waiting on a full ring. With a 100 ms ring that's every few callbacks.
#[test]
fn plays_through_with_a_ring_smaller_than_the_item() {
    let slot: Slot = Arc::new(Mutex::new(None));
    let sink = ManualSink {
        renderer: Arc::clone(&slot),
        channels: 2,
        ..ManualSink::default()
    };
    let config = EngineConfig {
        buffer_ms: 100,
        ..EngineConfig::default()
    };
    let mut e = Engine::new(Box::new(sink), config).unwrap();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    let audio = render_realtime(&slot, 900);
    let s = e.update();
    assert!(near(s.position.unwrap().ms, 900), "{s:?}");
    assert_eq!(s.underruns, 0, "the decode thread kept up");
    assert!(audio[2 * 480..].iter().filter(|x| x.abs() < 1e-3).count() < 2 * 480);
}

/// Speed set before anything plays (a podcast's default speed) applies from the start.
#[test]
fn speed_set_before_playback_starts_at_the_beginning() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle(); // the ring fills at 1.0x
    e.set_speed(1.5);
    settle();
    e.play();
    render_realtime(&slot, 200);
    let ms = e.update().position.unwrap().ms;
    assert!(
        ms.abs_diff(300) <= 30,
        "200 ms at 1.5x from the start = {ms}"
    );
}

/// Seeking within the audible item near its end, while the next one is already in the
/// ring, must not report the next one as started.
#[test]
fn seek_back_near_the_end_reports_no_false_start() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_48k_mono.wav")); // 0.5 s; the next one decodes into the ring too
    e.set_next(1, Some(item(2, "tone_48k_mono.wav")));
    settle();
    e.play();
    render_realtime(&slot, 300);
    e.update();
    assert_eq!(e.take_events(), [EngineEvent::Started(1)]);
    e.seek(100);
    render_realtime(&slot, 100);
    e.update();
    assert_eq!(
        e.take_events(),
        [],
        "no Started(2): it was discarded unheard"
    );
    let ms = e.update().position.unwrap().ms;
    assert!((150..=230).contains(&ms), "{ms}");
}

/// An item's end that played before a load (without an update in between) is still
/// reported.
#[test]
fn an_end_heard_before_a_load_is_not_lost() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_48k_mono.wav"));
    settle();
    e.play();
    render_realtime(&slot, 600); // past its end, no update yet
    e.set_current(item(2, "tone_48k_mono.wav"));
    settle();
    render_realtime(&slot, 50);
    e.update();
    let events = e.take_events();
    assert!(events.contains(&EngineEvent::Ended(1)), "{events:?}");
}

/// A queued item that fails to start is reported after the current one ends, not seconds
/// before (the decode thread runs ahead).
#[test]
fn failures_come_in_time_order() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_48k_mono.wav"));
    e.set_next(
        1,
        Some(Item {
            id: 2,
            decoder: Box::new(Failing),
            start_ms: 0,
        }),
    );
    settle();
    e.play();
    render_realtime(&slot, 200);
    e.update();
    assert_eq!(
        e.take_events(),
        [EngineEvent::Started(1)],
        "Failed(2) not yet"
    );
    render_realtime(&slot, 400);
    wait_for(&mut e, State::Ended);
    let events = e.take_events();
    assert!(
        matches!(
            &events[..],
            [EngineEvent::Ended(1), EngineEvent::Failed { id: 2, .. }]
        ),
        "{events:?}"
    );
}

#[test]
fn reported_speed_is_the_clamped_one() {
    let (mut e, _slot) = engine();
    e.set_speed(5.0);
    assert!((e.update().speed - 3.0).abs() < f32::EPSILON);
    e.set_speed(f32::NAN);
    assert!((e.update().speed - 1.0).abs() < f32::EPSILON);
}

/// A sink the test scripts: its format, whether its stream died, and a record of opens.
struct Scripted {
    renderer: Slot,
    format: Arc<Mutex<(u32, u16)>>,
    dead: Arc<std::sync::atomic::AtomicBool>,
    sessions: Arc<Mutex<Vec<Option<i32>>>>,
}

impl Sink for Scripted {
    fn open(&mut self, config: SinkConfig) -> Result<SinkInfo, SinkError> {
        self.sessions.lock().unwrap().push(config.session_id);
        let (sample_rate, channels) = *self.format.lock().unwrap();
        Ok(SinkInfo {
            sample_rate,
            channels,
            session_id: Some(7),
        })
    }
    fn start(&mut self, render: Box<dyn RenderFn>) -> Result<(), SinkError> {
        self.dead.store(false, std::sync::atomic::Ordering::SeqCst);
        *self.renderer.lock().unwrap() = Some(render);
        Ok(())
    }
    fn stop(&mut self) -> Result<(), SinkError> {
        *self.renderer.lock().unwrap() = None;
        Ok(())
    }
    fn presented_frames(&self) -> Option<(u64, Instant)> {
        None
    }
    fn session_id(&self) -> Option<i32> {
        Some(7)
    }
    fn is_disconnected(&self) -> bool {
        self.dead.load(std::sync::atomic::Ordering::SeqCst)
    }
}

struct Rig {
    engine: Engine,
    slot: Slot,
    format: Arc<Mutex<(u32, u16)>>,
    dead: Arc<std::sync::atomic::AtomicBool>,
    sessions: Arc<Mutex<Vec<Option<i32>>>>,
}

fn rig(idle_stop: Duration) -> Rig {
    let slot: Slot = Arc::new(Mutex::new(None));
    let format = Arc::new(Mutex::new((RATE, 2)));
    let dead = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sessions = Arc::new(Mutex::new(Vec::new()));
    let sink = Scripted {
        renderer: Arc::clone(&slot),
        format: Arc::clone(&format),
        dead: Arc::clone(&dead),
        sessions: Arc::clone(&sessions),
    };
    let config = EngineConfig {
        idle_stop,
        ..EngineConfig::default()
    };
    Rig {
        engine: Engine::new(Box::new(sink), config).unwrap(),
        slot,
        format,
        dead,
        sessions,
    }
}

/// Renders `ms` in 10 ms callbacks at `rate` × `channels`, at real-time pace.
fn render_as(slot: &Slot, ms: u64, rate: u32, channels: usize) {
    let mut block = vec![0.0; rate as usize / 100 * channels];
    for _ in 0..ms / 10 {
        slot.lock().unwrap().as_mut().unwrap().render(&mut block);
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn paused_long_enough_the_stream_stops_and_play_restarts_it() {
    let mut r = rig(Duration::from_millis(50));
    r.engine.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    r.engine.play();
    render_as(&r.slot, 200, RATE, 2);
    r.engine.pause();
    render_as(&r.slot, 30, RATE, 2); // the fade-out
    let held = r.engine.update().position.unwrap().ms;
    thread::sleep(Duration::from_millis(80));
    r.engine.update();
    assert!(
        r.slot.lock().unwrap().is_none(),
        "stopped after the idle time"
    );
    assert_eq!(
        r.engine.update().position.unwrap().ms,
        held,
        "position kept"
    );
    r.engine.play();
    assert!(r.slot.lock().unwrap().is_some(), "play restarts the stream");
    render_as(&r.slot, 200, RATE, 2);
    let ms = r.engine.update().position.unwrap().ms;
    assert!(ms.abs_diff(held + 200) <= 30, "continues from {held}: {ms}");
}

#[test]
fn a_dead_stream_is_reopened_with_the_same_session() {
    let mut r = rig(DEFAULT_IDLE);
    r.engine.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    r.engine.play();
    render_as(&r.slot, 200, RATE, 2);
    let before = r.engine.update().position.unwrap().ms;
    r.dead.store(true, std::sync::atomic::Ordering::SeqCst); // headphones pulled
    r.engine.update();
    assert_eq!(
        *r.sessions.lock().unwrap(),
        [None, Some(7)],
        "same session: effects stay"
    );
    render_as(&r.slot, 200, RATE, 2);
    let ms = r.engine.update().position.unwrap().ms;
    assert!(
        ms.abs_diff(before + 200) <= 30,
        "carries on from {before}: {ms}"
    );
    assert_eq!(
        r.engine.update().underruns,
        0,
        "the new stream refilled in time"
    );
}

#[test]
fn a_new_device_format_rebuilds_and_continues_from_the_same_place() {
    let mut r = rig(DEFAULT_IDLE);
    r.engine.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    r.engine.play();
    render_as(&r.slot, 200, RATE, 2);
    let before = r.engine.update().position.unwrap().ms;
    *r.format.lock().unwrap() = (44_100, 1); // e.g. a Bluetooth device
    r.dead.store(true, std::sync::atomic::Ordering::SeqCst);
    r.engine.update();
    assert_eq!(r.engine.sink_info().sample_rate, 44_100);
    settle();
    render_as(&r.slot, 300, 44_100, 1);
    let s = r.engine.update();
    let ms = s.position.unwrap().ms;
    assert!(ms.abs_diff(before + 300) <= 40, "from {before}: {ms}");
    assert_eq!(s.state, State::Playing);
}

/// While the stream is idle-stopped, a seek restarts it first instead of waiting on a
/// renderer that isn't running.
#[test]
fn a_seek_while_idle_stopped_is_prompt_and_lands() {
    let mut r = rig(Duration::from_millis(50));
    r.engine.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    r.engine.play();
    render_as(&r.slot, 100, RATE, 2);
    r.engine.pause();
    render_as(&r.slot, 30, RATE, 2);
    thread::sleep(Duration::from_millis(80));
    r.engine.update();
    assert!(r.slot.lock().unwrap().is_none(), "idle-stopped");
    let start = Instant::now();
    r.engine.seek(500);
    assert!(
        start.elapsed() < Duration::from_millis(300),
        "no stall: {:?}",
        start.elapsed()
    );
    settle();
    r.engine.play();
    render_as(&r.slot, 100, RATE, 2);
    let ms = r.engine.update().position.unwrap().ms;
    assert!((570..=640).contains(&ms), "{ms}");
}

/// An item end heard just before a route change is still reported.
#[test]
fn an_end_just_before_a_format_change_is_reported() {
    let mut r = rig(DEFAULT_IDLE);
    r.engine.set_current(item(1, "tone_48k_mono.wav"));
    r.engine.set_next(1, Some(item(2, "tone_44k_stereo.flac")));
    settle();
    r.engine.play();
    render_as(&r.slot, 600, RATE, 2); // past item 1's end, no update yet
    *r.format.lock().unwrap() = (44_100, 1);
    r.dead.store(true, std::sync::atomic::Ordering::SeqCst);
    r.engine.update();
    let events = r.engine.take_events();
    assert!(events.contains(&EngineEvent::Ended(1)), "{events:?}");
}

/// A format change before anything played: playback still starts at the beginning.
#[test]
fn a_format_change_before_playing_starts_at_the_beginning() {
    let mut r = rig(DEFAULT_IDLE);
    r.engine.set_current(item(1, "tone_44k_stereo.flac"));
    settle(); // the ring fills, nothing heard
    *r.format.lock().unwrap() = (44_100, 2);
    r.dead.store(true, std::sync::atomic::Ordering::SeqCst);
    r.engine.update();
    settle();
    r.engine.play();
    render_as(&r.slot, 200, 44_100, 2);
    let ms = r.engine.update().position.unwrap().ms;
    assert!(ms.abs_diff(200) <= 30, "{ms}");
}

/// Paused when the route changes: the position stays known.
#[test]
fn position_survives_a_format_change_while_paused() {
    let mut r = rig(DEFAULT_IDLE);
    r.engine.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    r.engine.play();
    render_as(&r.slot, 200, RATE, 2);
    r.engine.pause();
    render_as(&r.slot, 30, RATE, 2);
    let held = r.engine.update().position.unwrap().ms;
    *r.format.lock().unwrap() = (44_100, 1);
    r.dead.store(true, std::sync::atomic::Ordering::SeqCst);
    r.engine.update();
    assert_eq!(r.engine.update().position.map(|p| p.ms), Some(held));
}

/// Played to the end without a pause: the stream still idle-stops.
#[test]
fn the_stream_idle_stops_after_playback_ends() {
    let mut r = rig(Duration::from_millis(50));
    r.engine.set_current(item(1, "tone_48k_mono.wav"));
    settle();
    r.engine.play();
    render_as(&r.slot, 600, RATE, 2);
    wait_for(&mut r.engine, State::Ended);
    thread::sleep(Duration::from_millis(80));
    r.engine.update();
    assert!(r.slot.lock().unwrap().is_none());
}

/// A restart after everything ended (route change, idle stop then play) must not replay the
/// end of the last item or report it ended twice.
#[test]
fn a_restart_after_the_end_replays_nothing() {
    let mut r = rig(DEFAULT_IDLE);
    r.engine.set_current(item(1, "tone_48k_mono.wav"));
    settle();
    r.engine.play();
    render_as(&r.slot, 600, RATE, 2);
    wait_for(&mut r.engine, State::Ended);
    assert_eq!(
        r.engine.take_events(),
        [EngineEvent::Started(1), EngineEvent::Ended(1)]
    );
    r.dead.store(true, std::sync::atomic::Ordering::SeqCst);
    r.engine.update();
    settle();
    render_as(&r.slot, 200, RATE, 2);
    r.engine.update();
    assert_eq!(
        r.engine.take_events(),
        [],
        "no replayed tail, no second Ended"
    );
}

/// Load B while paused, the stream idle-stops, then play: B from its start, and reported.
#[test]
fn an_item_loaded_before_an_idle_stop_starts_at_its_beginning() {
    let mut r = rig(Duration::from_millis(50));
    r.engine.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    r.engine.play();
    render_as(&r.slot, 200, RATE, 2);
    r.engine.pause();
    render_as(&r.slot, 30, RATE, 2);
    r.engine.set_current(item(2, "tone_44k_stereo.flac"));
    settle(); // B fills the ring
    r.engine.update(); // a load counts as activity; the idle timer starts again here
    thread::sleep(Duration::from_millis(80));
    r.engine.update();
    assert!(r.slot.lock().unwrap().is_none(), "idle-stopped");
    r.engine.take_events();
    r.engine.play();
    settle();
    render_as(&r.slot, 200, RATE, 2);
    let s = r.engine.update();
    assert_eq!(s.position.unwrap().source, 2);
    assert!(s.position.unwrap().ms.abs_diff(200) <= 30, "{s:?}");
    assert!(r.engine.take_events().contains(&EngineEvent::Started(2)));
}

/// A seek made while stopped isn't undone by the next restart.
#[test]
fn a_seek_survives_a_later_restart() {
    let mut r = rig(Duration::from_millis(50));
    r.engine.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    r.engine.play();
    render_as(&r.slot, 100, RATE, 2);
    r.engine.pause();
    render_as(&r.slot, 30, RATE, 2);
    thread::sleep(Duration::from_millis(80));
    r.engine.update(); // idle stop
    r.engine.seek(700); // restarts, seeks on the new ring
    settle();
    thread::sleep(Duration::from_millis(80));
    r.engine.update(); // idle stop again
    assert!(r.slot.lock().unwrap().is_none());
    r.engine.play(); // restart: must resume at 700, not at ~130
    settle();
    render_as(&r.slot, 100, RATE, 2);
    let ms = r.engine.update().position.unwrap().ms;
    assert!((770..=830).contains(&ms), "{ms}");
}

/// A seek right after loading a new item (nothing of it heard yet) moves the new item.
#[test]
fn a_seek_right_after_a_load_moves_the_new_item() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    render(&slot, 200);
    e.pause();
    render(&slot, 30);
    e.update();
    e.set_current(item(2, "tone_44k_stereo.flac"));
    e.seek(500);
    settle();
    e.play();
    render_realtime(&slot, 100);
    let p = e.update().position.unwrap();
    assert_eq!(p.source, 2);
    assert!((570..=640).contains(&p.ms), "{p:?}");
}

/// A seek while paused shows the target at once, not the last position heard.
#[test]
fn a_seek_while_paused_reports_the_target() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    render(&slot, 200);
    e.pause();
    render(&slot, 30);
    e.update();
    e.seek(700);
    assert_eq!(e.update().position.map(|p| p.ms), Some(700));
    settle();
    e.play();
    render_realtime(&slot, 100);
    let ms = e.update().position.unwrap().ms;
    assert!((770..=830).contains(&ms), "then plays on from there: {ms}");
}

/// A seek past the end ends the item, though its tail was never heard.
#[test]
fn a_seek_past_the_end_ends_the_item() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    render_realtime(&slot, 100);
    e.seek(60_000);
    let start = Instant::now();
    while e.update().state != State::Ended {
        render(&slot, 10);
        assert!(start.elapsed() < Duration::from_secs(5), "never ended");
    }
    assert!(e.take_events().contains(&EngineEvent::Ended(1)));
}

/// The seek target stands while pre-seek audio still drains from the device.
#[test]
fn a_seek_while_playing_reports_the_target_until_new_audio() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    render_realtime(&slot, 100);
    e.seek(600);
    for _ in 0..3 {
        render(&slot, 5);
        let ms = e.update().position.unwrap().ms;
        assert!(ms >= 600, "target, not the old position: {ms}");
    }
}

/// A seek past the end reports the end, not the requested target.
#[test]
fn a_seek_past_the_end_reports_the_end() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    render_realtime(&slot, 100);
    e.seek(60_000);
    assert_eq!(
        e.update().position.unwrap().ms,
        60_000,
        "the target, until it lands"
    );
    let start = Instant::now();
    while e.update().position.unwrap().ms > 1000 {
        render(&slot, 10);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "never clamped to the item"
        );
    }
}

/// A start past the end ends the item, with nothing heard on the stream.
#[test]
fn a_start_past_the_end_ends() {
    let (mut e, slot) = engine();
    e.set_current(Item {
        start_ms: 2_000_000,
        ..item(1, "tone_44k_stereo.flac")
    });
    e.play();
    let start = Instant::now();
    while e.update().state != State::Ended {
        render(&slot, 10);
        assert!(start.elapsed() < Duration::from_secs(5), "never ended");
    }
    assert!(e.take_events().contains(&EngineEvent::Ended(1)));
}

/// A skip right after a load counts from the new item's start.
#[test]
fn a_skip_after_a_load_counts_from_the_new_start() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    render_realtime(&slot, 500);
    e.set_current(item(2, "tone_44k_stereo.flac"));
    e.skip_by(200);
    let pos = e.update().position.unwrap();
    assert_eq!((pos.source, pos.ms), (2, 200));
}

/// Repeated skips right after a load add up (they don't all count from the start).
#[test]
fn repeated_skips_after_a_load_add_up() {
    let (mut e, _slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    for _ in 0..3 {
        e.skip_by(200);
    }
    assert_eq!(e.update().position.map(|p| p.ms), Some(600));
}

/// A natural end is reported when its last frame is heard, not when the ring runs dry
/// (the device still has a latency's worth to play).
#[test]
fn an_end_waits_for_the_device_latency() {
    let (mut e, slot) = engine_with_latency(Some(9_600)); // 200 ms
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    render(&slot, 1_100); // the 1 s file has left the ring; ~900 ms heard
    assert_ne!(e.update().state, State::Ended);
    assert!(!e.take_events().contains(&EngineEvent::Ended(1)));
    render(&slot, 300);
    assert_eq!(e.update().state, State::Ended);
    assert!(e.take_events().contains(&EngineEvent::Ended(1)));
}

/// Loading the item that is playing again (same id) is heard as a new start: skips then
/// count from the new position.
#[test]
fn reloading_the_same_item_starts_it_again() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    render_realtime(&slot, 100);
    e.take_events();
    e.set_current(Item {
        start_ms: 500,
        ..item(1, "tone_44k_stereo.flac")
    });
    let start = Instant::now();
    while !e.take_events().contains(&EngineEvent::Started(1)) {
        render(&slot, 10);
        e.update();
        assert!(start.elapsed() < Duration::from_secs(5), "never started");
    }
    render_realtime(&slot, 100);
    e.skip_by(-100);
    let ms = e.update().position.unwrap().ms;
    assert!((480..=560).contains(&ms), "from the new position: {ms}");
}

/// Back-to-back flushes with nothing heard between them, then a seek past the end: the item
/// still ends (the discarded stretches add up).
#[test]
fn back_to_back_seeks_then_past_the_end_ends() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_44k_stereo.flac"));
    settle();
    e.play();
    render_realtime(&slot, 100);
    e.seek(600);
    e.set_speed(1.5);
    e.seek(60_000);
    let start = Instant::now();
    while e.update().state != State::Ended {
        render(&slot, 10);
        assert!(start.elapsed() < Duration::from_secs(5), "never ended");
    }
}

/// The status once request `revision` is applied (as a caller of the engine waits for it),
/// the device calling back meanwhile (silence while paused) like a real one.
fn applied(e: &mut Engine, slot: &Slot, revision: u64) -> Status {
    let start = std::time::Instant::now();
    loop {
        let s = e.update();
        if s.revision >= revision {
            return s;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "revision {revision} never applied"
        );
        render(slot, 10);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_status_reports_current_next_and_the_revision_applied() {
    let (mut e, slot) = engine();
    let r1 = e.set_current(item(1, "tone_48k_mono.wav"));
    let s = applied(&mut e, &slot, r1);
    assert_eq!((s.revision, s.current, s.next), (r1, Some(1), None));
    let r2 = e.set_next(1, Some(item(2, "tone_48k_mono.wav")));
    assert!(r2 > r1);
    let s = applied(&mut e, &slot, r2);
    assert_eq!((s.revision, s.current, s.next), (r2, Some(1), Some(2)));
    // Replaced, then dropped: the status follows.
    let r3 = e.set_next(1, Some(item(3, "tone_48k_mono.wav")));
    assert_eq!(applied(&mut e, &slot, r3).next, Some(3));
    let r4 = e.set_next(1, None);
    let s = applied(&mut e, &slot, r4);
    assert_eq!((s.revision, s.next), (r4, None));
    // Requests that apply at once count too.
    let r5 = e.pause();
    assert_eq!(e.update().revision, r5);
}

#[test]
fn a_next_entry_set_after_the_end_plays_at_once() {
    let (mut e, slot) = engine();
    e.set_current(item(1, "tone_48k_mono.wav")); // 0.5 s
    settle();
    e.play();
    render_realtime(&slot, 700);
    wait_for(&mut e, State::Ended);
    let r = e.set_next(1, Some(item(2, "tone_48k_mono.wav")));
    applied(&mut e, &slot, r);
    render_realtime(&slot, 200);
    let s = e.update();
    assert_eq!((s.state, s.current), (State::Playing, Some(2)));
    // Not after something else: an entry that isn't heard any more changes nothing.
    let r = e.set_next(1, Some(item(3, "tone_48k_mono.wav")));
    assert_eq!(applied(&mut e, &slot, r).next, None);
    assert_eq!(
        e.take_events(),
        [
            EngineEvent::Started(1),
            EngineEvent::Ended(1),
            EngineEvent::Started(2)
        ]
    );
}
