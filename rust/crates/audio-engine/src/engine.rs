// SPDX-License-Identifier: MIT
//! The engine: a sink, a decode thread driving the [`Pipeline`] into the ring, and a
//! handle for control and status (02, 01 threads).
//!
//! Commands that change what is decoded (load, queue, seek, speed) go to the decode thread
//! over a bounded channel. Play and pause act on the renderer directly. Status and events
//! are computed on demand from the [`Timeline`] (which ring frame is audible) and the
//! [`Clock`] (where that frame is in its source). The control logic runs on the caller's
//! thread for now; a dedicated control thread comes with route-change handling (M2).

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::clock::{Clock, Position, Segment, SourceId};
use crate::pipeline::{Event, Item, Pipeline, clamp_speed};
use crate::render::{Feeder, Renderer, RingEnds, Timeline, Transport, channel};
use crate::sink::{RenderFn, Sink, SinkConfig, SinkError, SinkInfo};

/// Ring size (02: at least 2 s; 4 s target for streams).
pub const DEFAULT_BUFFER_MS: u32 = 4000;

/// Paused this long, the stream stops to save power (02).
pub const DEFAULT_IDLE_STOP: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineConfig {
    pub sink: SinkConfig,
    pub buffer_ms: u32,
    pub idle_stop: Duration,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            sink: SinkConfig::default(),
            buffer_ms: DEFAULT_BUFFER_MS,
            idle_stop: DEFAULT_IDLE_STOP,
        }
    }
}

/// The renderer, shared so that a restarted or reopened stream keeps the same ring, position
/// and buffered audio. The device callback only ever `try_lock`s it (never blocks); the lock
/// is contended only while a stream is being swapped, when silence is the right output.
#[derive(Debug, Clone)]
struct SharedRenderer(Arc<Mutex<Renderer>>);

impl RenderFn for SharedRenderer {
    fn render(&mut self, out: &mut [f32]) {
        match self.0.try_lock() {
            Ok(mut r) => r.render(out),
            Err(_) => out.fill(0.0),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Sink(#[from] SinkError),
    #[error("unsupported output format: {0}")]
    Format(String),
    #[error("can't start the decode thread: {0}")]
    Thread(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Nothing loaded.
    Idle,
    Playing,
    Paused,
    /// Wants to play but has no audio yet (02: the clock doesn't advance).
    Buffering,
    /// Everything loaded has played to its end.
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Status {
    pub state: State,
    /// What is audible and where. `None` before anything has played.
    pub position: Option<Position>,
    pub speed: f32,
    pub underruns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    /// The item became audible.
    Started(SourceId),
    /// The item's last frame has played: it ended at its natural end.
    Ended(SourceId),
    /// The item stopped with an error (not an ending, 02).
    Failed { id: SourceId, error: String },
}

enum Command {
    /// The item, and the load's generation (see `Published::load_gen`).
    Load(Item, u64),
    QueueNext(Item),
    Seek {
        id: Option<SourceId>,
        ms: u64,
    },
    /// Applied from the first unheard frame (where the flush starts discarding).
    SetSpeed(f32),
    /// The device format changed: continue on a new ring, from `resume`.
    Reconfigure {
        feeder: Feeder,
        rate: u32,
        channels: u16,
        resume: Option<Position>,
    },
    Shutdown,
}

/// What the decode thread publishes for the handle.
#[derive(Debug)]
struct Published {
    clock: Clock,
    /// Items fully decoded: (id, ring frame just after their last frame), in order.
    ends: VecDeque<(SourceId, u64)>,
    /// Items that failed: (ring frame where their audio stops, id, error).
    failures: Vec<(u64, SourceId, String)>,
    /// Whether the pipeline has an item playing or queued.
    active: bool,
    /// Generation of the last load the decode thread has processed. Until it matches the
    /// handle's, `active` describes what was playing before.
    load_gen: u64,
}

fn lock(p: &Mutex<Published>) -> std::sync::MutexGuard<'_, Published> {
    p.lock().unwrap_or_else(PoisonError::into_inner)
}

/// See the module docs.
pub struct Engine {
    sink: Box<dyn Sink>,
    config: EngineConfig,
    info: SinkInfo,
    renderer: SharedRenderer,
    transport: Transport,
    timeline: Timeline,
    /// Rendered frames when the current stream started: a new stream counts presented frames
    /// from 0, the renderer (and the timeline) from when the ring was made.
    presented_offset: u64,
    /// The stream is stopped (idle, or waiting to be reopened after a failure).
    stopped: bool,
    paused_since: Option<Instant>,
    published: Arc<Mutex<Published>>,
    commands: SyncSender<Command>,
    thread: Option<JoinHandle<()>>,
    speed: f32,
    /// Number of loads requested; see `Published::load_gen`.
    load_gen: u64,
    /// Last audible ring frame seen by `update`, and the source playing there.
    last_audible: Option<u64>,
    last_source: Option<SourceId>,
    events: Vec<EngineEvent>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("info", &self.info)
            .field("speed", &self.speed)
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// Opens `sink`, starts it (silent and paused) and the decode thread.
    ///
    /// # Errors
    /// [`EngineError`] if the sink can't open or start, or its format is unusable.
    pub fn new(mut sink: Box<dyn Sink>, config: EngineConfig) -> Result<Self, EngineError> {
        let info = sink.open(config.sink)?;
        let pipeline = Pipeline::new(info.sample_rate, info.channels).ok_or_else(|| {
            EngineError::Format(format!("{} Hz × {}", info.sample_rate, info.channels))
        })?;
        let capacity = (u64::from(info.sample_rate) * u64::from(config.buffer_ms) / 1000).max(1);
        let RingEnds {
            feeder,
            renderer,
            transport,
            timeline,
        } = channel(
            usize::try_from(capacity).unwrap_or(usize::MAX),
            info.channels,
            info.sample_rate,
        );
        let published = Arc::new(Mutex::new(Published {
            clock: Clock::new(info.sample_rate),
            ends: VecDeque::new(),
            failures: Vec::new(),
            active: false,
            load_gen: 0,
        }));
        let (commands, rx) = mpsc::sync_channel(16);
        let renderer = SharedRenderer(Arc::new(Mutex::new(renderer)));
        sink.start(Box::new(renderer.clone()))?;
        let thread = {
            let published = Arc::clone(&published);
            let channels = usize::from(info.channels);
            thread::Builder::new()
                .name("podist-decode".into())
                .spawn(move || decode_loop(pipeline, feeder, &rx, &published, channels))
                .map_err(|e| EngineError::Thread(e.to_string()))?
        };
        Ok(Self {
            sink,
            config,
            info,
            renderer,
            transport,
            timeline,
            presented_offset: 0,
            stopped: false,
            paused_since: Some(Instant::now()),
            published,
            commands,
            thread: Some(thread),
            speed: 1.0,
            load_gen: 0,
            last_audible: None,
            last_source: None,
            events: Vec::new(),
        })
    }

    /// The device format the engine renders at.
    #[must_use]
    pub fn sink_info(&self) -> SinkInfo {
        self.info
    }

    /// Replaces whatever is playing with `item` (playback state is unchanged: call
    /// [`Engine::play`] to start).
    pub fn load(&mut self, item: Item) {
        self.load_gen += 1;
        self.send(Command::Load(item, self.load_gen));
    }

    /// Plays `item` right after the current item ends, with no gap (R2).
    pub fn queue_next(&self, item: Item) {
        self.send(Command::QueueNext(item));
    }

    pub fn play(&mut self) {
        self.paused_since = None;
        if self.stopped {
            self.restart();
        }
        self.transport.play();
    }

    pub fn pause(&mut self) {
        self.paused_since.get_or_insert_with(Instant::now);
        self.transport.pause();
    }

    /// Starts the stream again with the same renderer. On failure the stream stays stopped
    /// and `update` retries.
    fn restart(&mut self) {
        let offset = self.transport.rendered_frames();
        match self.sink.start(Box::new(self.renderer.clone())) {
            Ok(()) => {
                self.presented_offset = offset;
                self.stopped = false;
            }
            Err(SinkError::FormatChanged(_)) => self.reopen(),
            Err(_) => self.stopped = true,
        }
    }

    /// The stream died (route change) or must be reopened: open again with the same session
    /// (effects stay attached, R3). Same format: same renderer. New format: a new ring, and
    /// the decode thread continues from the audible position.
    fn reopen(&mut self) {
        let _ = self.sink.stop();
        self.stopped = true;
        let mut sink_config = self.config.sink;
        sink_config.session_id = self.sink.session_id().or(sink_config.session_id);
        let Ok(info) = self.sink.open(sink_config) else {
            return; // no device right now; `update` retries
        };
        if info.sample_rate != self.info.sample_rate || info.channels != self.info.channels {
            self.rebuild(info);
        }
        self.info = info;
        self.restart();
    }

    /// A new ring for a new device format; the decode thread resumes where the listener is.
    fn rebuild(&mut self, info: SinkInfo) {
        let resume = self.update_position();
        let capacity =
            (u64::from(info.sample_rate) * u64::from(self.config.buffer_ms) / 1000).max(1);
        let RingEnds {
            feeder,
            renderer,
            transport,
            timeline,
        } = channel(
            usize::try_from(capacity).unwrap_or(usize::MAX),
            info.channels,
            info.sample_rate,
        );
        if self.transport.is_playing() {
            transport.play();
        }
        self.renderer = SharedRenderer(Arc::new(Mutex::new(renderer)));
        self.transport = transport;
        self.timeline = timeline;
        self.presented_offset = 0;
        self.last_audible = None;
        {
            let mut p = lock(&self.published);
            p.clock = Clock::new(info.sample_rate);
            p.ends.clear();
            p.failures.clear();
        }
        self.send(Command::Reconfigure {
            feeder,
            rate: info.sample_rate,
            channels: info.channels,
            resume,
        });
    }

    /// The audible position, without collecting events.
    fn update_position(&mut self) -> Option<Position> {
        let audible = self.timeline.audible_ring_frame(self.presented());
        audible.and_then(|f| lock(&self.published).clock.position(f))
    }

    /// Device frames heard, in the renderer's count.
    fn presented(&self) -> u64 {
        self.sink.presented_frames().map_or_else(
            || self.transport.rendered_frames(),
            |(frames, _)| (self.presented_offset + frames).min(self.transport.rendered_frames()),
        )
    }

    /// Stream housekeeping, from `update`: reopen a dead stream, stop an idle one.
    fn housekeeping(&mut self) {
        if self.stopped {
            if self.paused_since.is_none() {
                self.restart(); // play was pressed while it couldn't start; keep trying
            }
        } else if self.sink.is_disconnected() {
            self.reopen();
        } else if self
            .paused_since
            .is_some_and(|since| since.elapsed() >= self.config.idle_stop)
        {
            let _ = self.sink.stop();
            self.stopped = true;
        }
    }

    /// Moves the audible item to `ms`, discarding buffered audio (click-free, 02). Near the
    /// end of an item the next one may already be decoding; the seek still applies to the
    /// one being heard.
    pub fn seek(&mut self, ms: u64) {
        let id = self.update().position.map(|p| p.source);
        self.send(Command::Seek { id, ms });
    }

    /// Changes speed (0.5–3.0x, pitch preserved). Takes effect at once: buffered audio is
    /// replaced from the current position at the new speed.
    pub fn set_speed(&mut self, speed: f32) {
        self.speed = clamp_speed(speed);
        self.send(Command::SetSpeed(speed));
    }

    /// Current status; also collects events for [`Engine::take_events`]. Call regularly
    /// (e.g. 4 Hz while playing, 02).
    pub fn update(&mut self) -> Status {
        self.housekeeping();
        let presented = self.presented();
        let audible = self.timeline.audible_ring_frame(presented);
        let mut published = lock(&self.published);
        let position = audible.and_then(|f| published.clock.position(f));

        // Everything that became audible since the last update, in time order: items starting
        // (a segment of a new source), ending (their last frame heard) and failing (all their
        // audio heard). Several can happen between two updates.
        let mut timed: Vec<(u64, EngineEvent)> = Vec::new();
        // A failure is due once everything before it has been heard.
        let first_unheard = audible.map_or(0, |a| a + 1);
        let failures = std::mem::take(&mut published.failures);
        for (frame, id, error) in failures {
            if frame <= first_unheard {
                timed.push((frame, EngineEvent::Failed { id, error }));
            } else {
                published.failures.push((frame, id, error));
            }
        }
        if let Some(audible) = audible {
            let mut source = self.last_source;
            for seg in published.clock.segments() {
                if seg.ring_frame > audible {
                    break;
                }
                if source != Some(seg.source) {
                    source = Some(seg.source);
                    if self.last_audible.is_none_or(|last| seg.ring_frame > last) {
                        timed.push((seg.ring_frame, EngineEvent::Started(seg.source)));
                    }
                }
            }
            while let Some(&(id, end)) = published.ends.front() {
                if audible + 1 < end {
                    break;
                }
                published.ends.pop_front();
                timed.push((end.saturating_sub(1), EngineEvent::Ended(id)));
            }
            self.last_source = position.map(|p| p.source).or(source);
            self.last_audible = Some(audible);
            published.clock.prune(audible);
        }
        timed.sort_by_key(|(frame, _)| *frame);
        self.events.extend(timed.into_iter().map(|(_, e)| e));

        let caught_up = published.load_gen == self.load_gen;
        let state = if self.load_gen == 0 {
            State::Idle
        } else if caught_up
            && !published.active
            && published.ends.is_empty()
            && self.transport.is_starved()
        {
            State::Ended
        } else if self.transport.is_starved() {
            State::Buffering
        } else if self.transport.is_playing() {
            State::Playing
        } else {
            State::Paused
        };
        Status {
            state,
            position,
            speed: self.speed,
            underruns: self.transport.underruns(),
        }
    }

    /// Events since the last call, in order. Call [`Engine::update`] first.
    pub fn take_events(&mut self) -> Vec<EngineEvent> {
        std::mem::take(&mut self.events)
    }

    fn send(&self, command: Command) {
        // Only fails if the decode thread is gone, i.e. the engine is shutting down.
        let _ = self.commands.send(command);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.send(Command::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = self.sink.stop();
    }
}

/// How long the decode thread waits for a command when it has nothing else to do.
const IDLE_WAIT: Duration = Duration::from_millis(5);

fn decode_loop(
    mut pipeline: Pipeline,
    mut feeder: Feeder,
    rx: &Receiver<Command>,
    published: &Mutex<Published>,
    mut channels: usize,
) {
    let mut pending: Vec<f32> = Vec::new();
    let mut offset = 0; // samples of `pending` already pushed
    let mut events = Vec::new();
    // Frames the pipeline produced that never reached the ring (discarded by a flush). The
    // pipeline counts them, the ring doesn't; segment and end positions are shifted back.
    let mut skipped: u64 = 0;
    loop {
        let has_pending = offset < pending.len();
        let command = if !has_pending && !pipeline.is_active() {
            rx.recv().map_err(|_| TryRecvError::Disconnected)
        } else if has_pending && feeder.free_frames() == 0 {
            rx.recv_timeout(IDLE_WAIT).map_err(|e| match e {
                RecvTimeoutError::Timeout => TryRecvError::Empty,
                RecvTimeoutError::Disconnected => TryRecvError::Disconnected,
            })
        } else {
            rx.try_recv()
        };
        match command {
            Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => return,
            Ok(command) => {
                let discard = matches!(
                    command,
                    Command::Load(..) | Command::Seek { .. } | Command::SetSpeed(_)
                );
                let mut resume = None;
                if discard {
                    let from = flush(&mut feeder);
                    skipped += ((pending.len() - offset) / channels) as u64;
                    pending.clear();
                    offset = 0;
                    // Nothing from `from` on was heard: forget its segments, ends and
                    // failures. Where it would have been is where a speed change resumes.
                    let mut p = lock(published);
                    resume = p.clock.position(from);
                    p.clock.truncate(from);
                    p.ends.retain(|&(_, end)| end <= from);
                    p.failures.retain(|&(frame, ..)| frame <= from);
                }
                let mut load_gen = None;
                match command {
                    Command::Load(item, generation) => {
                        pipeline.load(item, &mut events);
                        load_gen = Some(generation);
                    }
                    Command::QueueNext(item) => pipeline.queue_next(item),
                    Command::Seek { id, ms } => pipeline.seek(id, ms, &mut events),
                    Command::SetSpeed(speed) => {
                        pipeline.set_speed(speed);
                        if let Some(pos) = resume {
                            pipeline.seek(Some(pos.source), pos.ms, &mut events);
                        }
                    }
                    Command::Reconfigure {
                        feeder: new_feeder,
                        rate,
                        channels: new_channels,
                        resume,
                    } => {
                        // A new ring: nothing pending carries over, frame counts restart.
                        feeder = new_feeder;
                        channels = usize::from(new_channels);
                        pending.clear();
                        offset = 0;
                        skipped = 0;
                        if pipeline.reconfigure(rate, new_channels, &mut events)
                            && let Some(pos) = resume
                        {
                            pipeline.seek(Some(pos.source), pos.ms, &mut events);
                        }
                    }
                    Command::Shutdown => return,
                }
                publish(published, &mut events, &pipeline, skipped, load_gen);
                continue;
            }
            Err(TryRecvError::Empty) => {}
        }
        if has_pending {
            let frames = feeder.push(&pending[offset..]);
            offset += frames * channels;
        } else if pipeline.is_active() {
            pipeline.next_block(&mut pending, &mut events);
            offset = 0;
            publish(published, &mut events, &pipeline, skipped, None);
        }
    }
}

/// How long a flush waits for the renderer. A running device acknowledges within one
/// callback; past this, the device is stalled and waiting longer would hang the engine.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Has the renderer discard everything pushed so far, waits for it (bounded), and returns
/// the first ring frame that won't be heard.
fn flush(feeder: &mut Feeder) -> u64 {
    let unheard = feeder.written_frames() - feeder.buffered_frames() as u64;
    if feeder.buffered_frames() == 0 {
        return unheard; // nothing to discard
    }
    let seq = feeder.request_flush();
    let start = std::time::Instant::now();
    while !feeder.flush_done(seq) {
        if start.elapsed() >= FLUSH_TIMEOUT {
            // Stalled device: it will discard these frames when it resumes (and only these:
            // audio pushed from now on is kept). Until then nothing more is heard.
            return feeder.written_frames() - feeder.buffered_frames() as u64;
        }
        thread::sleep(Duration::from_millis(1));
    }
    feeder.discarded_from()
}

fn publish(
    published: &Mutex<Published>,
    events: &mut Vec<Event>,
    pipeline: &Pipeline,
    skipped: u64,
    load_gen: Option<u64>,
) {
    let mut p = lock(published);
    // Under the same lock as `active`, so `update` never sees the new generation with the
    // previous item's state.
    if let Some(generation) = load_gen {
        p.load_gen = generation;
    }
    for event in events.drain(..) {
        match event {
            Event::Segment(s) => {
                p.clock.push(Segment {
                    ring_frame: s.ring_frame - skipped,
                    ..s
                });
            }
            Event::ItemEnded { id, end_frame } => p.ends.push_back((id, end_frame - skipped)),
            Event::ItemFailed {
                id,
                error,
                at_frame,
            } => p.failures.push((at_frame - skipped, id, error)),
        }
    }
    p.active = pipeline.is_active();
}
