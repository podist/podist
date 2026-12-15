// SPDX-License-Identifier: MIT
//! The engine: a sink, a decode thread driving the [`Pipeline`] into the ring, and a
//! handle for control and status (02, 01 threads).
//!
//! The interface is resource-like (02, D52): the caller sets the current entry and the one
//! after it, and the play state; every request returns a revision, and [`Engine::update`]
//! reports a consistent [`Status`] with the revision it reflects. Requests that change what
//! is decoded (current, next, seek, speed) go to the decode thread over a bounded channel.
//! Play and pause act on the renderer directly. Status and events
//! are computed on demand from the [`Timeline`] (which ring frame is audible) and the
//! [`Clock`] (where that frame is in its source). The control logic, stream housekeeping
//! included (idle stop, reopen after a route change, D35), runs on the caller's thread in
//! [`Engine::update`]; no separate control thread is needed.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::clock::{Clock, Position, Segment, SourceId};
use crate::pipeline::{Event, Item, Pipeline, clamp_speed};
use crate::render::{Feeder, RingEnds, Timeline, Transport, channel};
use crate::sink::{Sink, SinkConfig, SinkError, SinkInfo};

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
    /// Every request up to this revision is applied, and nothing a later one changes in
    /// what's decoded (current, next, position after a seek, speed) shows. Play and pause
    /// apply at once: the play state is always the latest.
    pub revision: u64,
    pub state: State,
    /// What is audible and where. `None` before anything has played.
    pub position: Option<Position>,
    /// The current entry: the one heard, or one set and not yet heard.
    pub current: Option<SourceId>,
    /// The entry the engine holds after the current one: it follows without a gap.
    pub next: Option<SourceId>,
    pub speed: f32,
    /// Times playback ran dry while audio was still to come: a late decoder, or a stream
    /// waiting for its download. Not the end of the queue.
    pub underruns: u64,
    /// Times the device ran dry because the audio callback came late (the sink's xruns).
    pub xruns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    /// The item became audible.
    Started(SourceId),
    /// The item's last frame has played: it ended at its natural end.
    Ended(SourceId),
    /// The item stopped with an error (not an ending, 02). `read`: reading its source
    /// failed (e.g. the network), so trying again may work.
    Failed {
        id: SourceId,
        error: String,
        read: bool,
    },
}

/// A request for the decode thread, with its revision.
struct Request {
    revision: u64,
    command: Command,
}

enum Command {
    /// The item, and the load's generation (see `Published::load_gen`).
    Load(Item, u64),
    /// What follows entry `after` (see `Engine::set_next`).
    SetNext {
        after: SourceId,
        item: Option<Item>,
    },
    Seek {
        id: Option<SourceId>,
        ms: u64,
        /// Matches `Published::seek` to this seek.
        generation: u64,
    },
    /// Applied from the first unheard frame (where the flush starts discarding).
    SetSpeed(f32),
    /// A new stream: continue on a new ring, from the first frame the old one didn't play.
    Reconfigure {
        feeder: Feeder,
        rate: u32,
        channels: u16,
    },
    Shutdown,
}

/// A position reported in place of the audible one; see `Engine::hint`.
#[derive(Debug, Clone, Copy)]
struct Hint {
    position: Position,
    until: HintUntil,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HintUntil {
    /// A new timeline (stream restart): until it plays anything.
    Audible,
    /// A seek: until audio from where it landed plays (see `Published::seek`).
    Seek(u64),
}

/// Where a seek landed, as the decode thread saw it.
#[derive(Debug, Clone, Copy)]
struct Landing {
    generation: u64,
    /// First ring frame of the audio from the landing point.
    ring_frame: u64,
    /// `None`: the seek did nothing (failed, or its item was gone).
    position: Option<Position>,
}

/// What the decode thread publishes for the handle.
#[derive(Debug)]
struct Published {
    clock: Clock,
    /// Items fully decoded: (id, ring frame just after their last frame), in order.
    ends: VecDeque<(SourceId, u64)>,
    /// Items that failed: (ring frame where their audio stops, id, error).
    failures: Vec<(u64, SourceId, String, bool)>,
    /// Whether the pipeline has an item playing or queued.
    active: bool,
    /// Generation of the last load the decode thread has processed. Until it matches the
    /// handle's, `active` describes what was playing before.
    load_gen: u64,
    /// The latest seek the decode thread carried out.
    seek: Option<Landing>,
    /// The latest load: its generation and the ring frame where its audio starts.
    load_start: Option<(u64, u64)>,
    /// The ring frames the last flush discarded: from the first unheard one to the end of
    /// what had been written.
    discarded: Option<(u64, u64)>,
    /// The revision of the last request the decode thread carried out.
    applied: u64,
    /// The entries the pipeline holds, in play order (see `Pipeline::lineup`).
    lineup: Vec<SourceId>,
}

fn lock(p: &Mutex<Published>) -> std::sync::MutexGuard<'_, Published> {
    p.lock().unwrap_or_else(PoisonError::into_inner)
}

/// See the module docs.
pub struct Engine {
    sink: Box<dyn Sink>,
    config: EngineConfig,
    info: SinkInfo,
    transport: Transport,
    timeline: Timeline,
    published: Arc<Mutex<Published>>,
    commands: SyncSender<Request>,
    thread: Option<JoinHandle<()>>,
    speed: f32,
    /// Number of loads requested; see `Published::load_gen`.
    load_gen: u64,
    /// Last audible ring frame seen by `update`, and the source playing there.
    last_audible: Option<u64>,
    last_source: Option<SourceId>,
    events: Vec<EngineEvent>,
    /// The stream is stopped: idle, or dead and not yet reopened.
    stopped: bool,
    /// Since when nothing has been playing (paused, ended, idle): the idle-stop timer.
    idle_since: Option<Instant>,
    /// A position to report until audio past it is heard: after a seek (the target, while
    /// paused or refilling) or a stream restart (where playback stood). See [`Hint`].
    hint: Option<Hint>,
    /// Underruns counted by earlier streams' rings.
    underruns_before: u64,
    /// The latest loaded item hasn't been heard yet: a seek targets it, not what was heard.
    load_unheard: bool,
    last_loaded: Option<SourceId>,
    last_loaded_start: u64,
    seek_gen: u64,
    /// The last revision given out, and the last one sent to the decode thread (the others
    /// apply at once).
    revision: u64,
    decoder_revision: u64,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("info", &self.info)
            .field("speed", &self.speed)
            .finish_non_exhaustive()
    }
}

/// Whether the engine can render `info`'s format.
fn usable(info: SinkInfo) -> Result<(), EngineError> {
    match Pipeline::new(info.sample_rate, info.channels) {
        Some(_) if info.sample_rate > 0 && info.channels > 0 => Ok(()),
        _ => Err(EngineError::Format(format!(
            "{} Hz × {}",
            info.sample_rate, info.channels
        ))),
    }
}

/// A ring for `info`'s format, holding `buffer_ms`.
fn ring(info: SinkInfo, buffer_ms: u32) -> RingEnds {
    let capacity = (u64::from(info.sample_rate) * u64::from(buffer_ms) / 1000).max(1);
    channel(
        usize::try_from(capacity).unwrap_or(usize::MAX),
        info.channels,
        info.sample_rate,
    )
}

impl Engine {
    /// Opens `sink`, starts it (silent and paused) and the decode thread.
    ///
    /// # Errors
    /// [`EngineError`] if the sink can't open or start, or its format is unusable.
    pub fn new(mut sink: Box<dyn Sink>, config: EngineConfig) -> Result<Self, EngineError> {
        let info = sink.open(config.sink)?;
        usable(info)?;
        let Some(pipeline) = Pipeline::new(info.sample_rate, info.channels) else {
            return Err(EngineError::Format(format!(
                "{} Hz × {}",
                info.sample_rate, info.channels
            )));
        };
        let RingEnds {
            feeder,
            renderer,
            transport,
            timeline,
        } = ring(info, config.buffer_ms);
        let published = Arc::new(Mutex::new(Published {
            clock: Clock::new(info.sample_rate),
            ends: VecDeque::new(),
            failures: Vec::new(),
            active: false,
            load_gen: 0,
            seek: None,
            load_start: None,
            discarded: None,
            applied: 0,
            lineup: Vec::new(),
        }));
        let (commands, rx) = mpsc::sync_channel(16);
        // A route change between open and start: start stopped; the first play/load restarts
        // through the usual path (D35).
        let stopped = match sink.start(Box::new(renderer)) {
            Ok(()) => false,
            Err(SinkError::FormatChanged(_)) => true,
            Err(e) => return Err(e.into()),
        };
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
            transport,
            timeline,
            published,
            commands,
            thread: Some(thread),
            speed: 1.0,
            load_gen: 0,
            last_audible: None,
            last_source: None,
            events: Vec::new(),
            stopped,
            idle_since: Some(Instant::now()),
            hint: None,
            underruns_before: 0,
            load_unheard: false,
            last_loaded: None,
            last_loaded_start: 0,
            seek_gen: 0,
            revision: 0,
            decoder_revision: 0,
        })
    }

    /// The device format the engine renders at.
    #[must_use]
    pub fn sink_info(&self) -> SinkInfo {
        self.info
    }

    /// Sets the current entry, replacing everything (what follows it too). Playback state
    /// is unchanged: [`Engine::play`] starts it. Keys must be unique per entry.
    pub fn set_current(&mut self, item: Item) -> u64 {
        self.wake();
        self.hint = None;
        self.load_unheard = true;
        self.last_loaded = Some(item.id);
        self.last_loaded_start = item.start_ms;
        self.load_gen += 1;
        self.send(Command::Load(item, self.load_gen))
    }

    /// Sets what follows entry `after`: `item` without a gap (R2), or `None` to stop after
    /// it. Conditional on `after` (02, D52): while it decodes, the queue is replaced; if
    /// decoding moved past it while it's still heard, the unheard audio is discarded and its
    /// rest decoded again; if it has ended, `item` plays right after it. Too late, nothing
    /// changes: once audio after `after` has gone to the device (up to the output latency
    /// before it's audible), it can't be recalled. [`Status::next`] shows the outcome.
    pub fn set_next(&mut self, after: SourceId, item: Option<Item>) -> u64 {
        self.wake();
        self.send(Command::SetNext { after, item })
    }

    pub fn play(&mut self) -> u64 {
        self.wake();
        self.transport.play();
        self.applied_now()
    }

    pub fn pause(&mut self) -> u64 {
        self.idle_since.get_or_insert_with(Instant::now);
        self.transport.pause();
        self.applied_now()
    }

    /// A request carried out on this thread, at once.
    fn applied_now(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }

    /// Moves the audible item to `ms`, discarding buffered audio (click-free, 02). Near the
    /// end of an item the next one may already be decoding; the seek still applies to the
    /// one being heard.
    pub fn seek(&mut self, ms: u64) -> u64 {
        self.wake();
        let heard = self.update().position.map(|p| p.source);
        // Right after a load, nothing of the new item has been heard: seek in it.
        let id = if self.load_unheard { None } else { heard };
        self.seek_gen += 1;
        if let Some(source) = id.or(self.last_loaded) {
            self.hint = Some(Hint {
                position: Position { source, ms },
                until: HintUntil::Seek(self.seek_gen),
            });
        }
        self.send(Command::Seek {
            id,
            ms,
            generation: self.seek_gen,
        })
    }

    /// Skips `delta_ms` from where playback is (back if negative); see
    /// [`Engine::skip_from`].
    pub fn skip_by(&mut self, delta_ms: i64) -> u64 {
        match self.skip_from() {
            Some(ms) => self.seek(ms.saturating_add_signed(delta_ms)),
            None => self.applied_now(),
        }
    }

    /// Where a skip goes from: where playback is, or right after a load, the new item's
    /// start (a seek since the load counts, so repeated presses add up), not what was heard
    /// before it. `None` with nothing loaded.
    pub fn skip_from(&mut self) -> Option<u64> {
        if self.load_unheard {
            Some(self.hint.map_or(self.last_loaded_start, |h| h.position.ms))
        } else {
            self.update().position.map(|p| p.ms)
        }
    }

    /// Changes speed (0.5–3.0x, pitch preserved). Takes effect at once: buffered audio is
    /// replaced from the current position at the new speed.
    pub fn set_speed(&mut self, speed: f32) -> u64 {
        self.wake();
        self.speed = clamp_speed(speed);
        self.send(Command::SetSpeed(speed))
    }

    /// Something is about to change what plays: make sure a stream is running.
    fn wake(&mut self) {
        self.idle_since = None;
        if self.stopped {
            self.restart();
        }
    }

    /// The audible position, without collecting events.
    fn position_now(&mut self) -> Option<Position> {
        let audible = self.timeline.audible_ring_frame(self.presented());
        self.hint
            .map(|h| h.position)
            .or_else(|| audible.and_then(|f| lock(&self.published).clock.position(f)))
    }

    /// Device frames heard on the current stream (same count as the current renderer's).
    fn presented(&self) -> u64 {
        let rendered = self.transport.rendered_frames();
        self.sink
            .presented_frames()
            .map_or(rendered, |(frames, _)| frames.min(rendered))
    }

    /// (Re)starts the stream: stops it, opens again (same session ID: effects stay attached,
    /// R3; the device may have changed), and starts it on a fresh ring that the decode thread
    /// refills from where the listener was. Every start goes this way, so a restart after an
    /// idle stop, a reopen after a route change and a new device format all behave alike, and
    /// each new stream fades in. On failure the stream stays stopped; `update` retries.
    fn restart(&mut self) {
        let hint = self.position_now();
        let _ = self.sink.stop();
        self.stopped = true;
        // One retry if the format changes between open and start (a route in flux).
        for _ in 0..2 {
            let mut sink_config = self.config.sink;
            sink_config.session_id = self.sink.session_id().or(sink_config.session_id);
            let Ok(info) = self.sink.open(sink_config) else {
                return; // no device right now
            };
            if usable(info).is_err() {
                return;
            }
            let RingEnds {
                feeder,
                renderer,
                transport,
                timeline,
            } = ring(info, self.config.buffer_ms);
            if self.transport.is_playing() {
                transport.play();
            }
            self.send(Command::Reconfigure {
                feeder,
                rate: info.sample_rate,
                channels: info.channels,
            });
            self.underruns_before += self.transport.underruns();
            self.transport = transport;
            self.timeline = timeline;
            self.info = info;
            self.last_audible = None;
            // A new timeline: the hint stands until the new ring plays anything.
            self.hint = hint.map(|position| Hint {
                position,
                until: HintUntil::Audible,
            });
            match self.sink.start(Box::new(renderer)) {
                Ok(()) => {
                    self.stopped = false;
                    return;
                }
                Err(SinkError::FormatChanged(_)) => {}
                Err(_) => return,
            }
        }
    }

    /// Stream housekeeping, after `update` has collected events: reopen a dead stream (or
    /// one that couldn't start), stop an idle one.
    fn housekeeping(&mut self) {
        if self.stopped {
            if self.idle_since.is_none() {
                self.restart(); // wanted running but couldn't start: keep trying
            }
        } else if self.sink.is_disconnected() {
            self.restart();
        } else if self
            .idle_since
            .is_some_and(|since| since.elapsed() >= self.config.idle_stop)
        {
            let _ = self.sink.stop();
            self.stopped = true;
        }
    }

    /// Current status; also collects events for [`Engine::take_events`], and does the stream
    /// housekeeping (idle stop, reopening a dead stream). Call it regularly in every state,
    /// paused and ended included: e.g. 4 Hz while playing, 1 Hz otherwise (02).
    pub fn update(&mut self) -> Status {
        let presented = self.presented();
        let audible = self.timeline.audible_ring_frame(presented);
        let mut published = lock(&self.published);
        self.hint = next_hint(self.hint, audible, published.seek);
        let position = match self.hint {
            Some(hint) => Some(hint.position),
            None => audible.and_then(|f| published.clock.position(f)),
        };

        // Everything that became audible since the last update, in time order: items starting
        // (a segment of a new source), ending (their last frame heard) and failing (all their
        // audio heard). Several can happen between two updates.
        let mut timed: Vec<(u64, EngineEvent)> = Vec::new();
        // A frame is reached once every frame before it has been heard. The frames the last
        // flush discarded are never heard: a frame among them (e.g. the end after a seek past
        // the end) is reached once the audio before the flush has been.
        let discarded = published.discarded;
        let reached = move |f: u64| {
            let f = match discarded {
                Some((from, upto)) if (from..=upto).contains(&f) => from,
                _ => f,
            };
            audible.map_or(f == 0, |a| a + 1 >= f)
        };
        let failures = std::mem::take(&mut published.failures);
        for (frame, id, error, read) in failures {
            if reached(frame) {
                timed.push((frame, EngineEvent::Failed { id, error, read }));
            } else {
                published.failures.push((frame, id, error, read));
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
            // A load of the item already playing (same id) starts no new source: its start
            // is known from where the load's audio begins.
            if self.load_unheard
                && let (Some(id), Some((generation, frame))) =
                    (self.last_loaded, published.load_start)
                && generation == self.load_gen
                && frame <= audible
                && !timed
                    .iter()
                    .any(|(_, e)| matches!(e, EngineEvent::Started(s) if *s == id))
            {
                timed.push((frame, EngineEvent::Started(id)));
            }
            self.last_source = position.map(|p| p.source).or(source);
            self.last_audible = Some(audible);
            published.clock.prune(audible);
        }
        // Also with nothing heard on this stream yet (e.g. a start past the end).
        while let Some(&(id, end)) = published.ends.front() {
            if !reached(end) {
                break;
            }
            published.ends.pop_front();
            timed.push((end.saturating_sub(1), EngineEvent::Ended(id)));
        }
        timed.sort_by_key(|(frame, _)| *frame);
        if timed
            .iter()
            .any(|(_, e)| matches!(e, EngineEvent::Started(id) if Some(*id) == self.last_loaded))
        {
            self.load_unheard = false;
        }
        self.events.extend(timed.into_iter().map(|(_, e)| e));

        // The decode thread has carried out every request (until then, what it published
        // describes playback before them).
        let caught_up = published.applied == self.decoder_revision;
        let revision = if caught_up {
            self.revision
        } else {
            published.applied
        };
        let (current, next) = self.current_and_next(position, &published.lineup);
        // Nothing more is coming: the ring running dry is the end, not an underrun.
        self.transport.set_finished(caught_up && !published.active);
        let state = self.state(caught_up && !published.active && published.ends.is_empty());
        drop(published);
        // Nothing playing (paused, ended, nothing loaded): run the idle-stop timer.
        if matches!(state, State::Paused | State::Ended | State::Idle) {
            self.idle_since.get_or_insert_with(Instant::now);
        } else {
            self.idle_since = None;
        }
        self.housekeeping();
        Status {
            revision,
            state,
            position,
            current,
            next,
            speed: self.speed,
            underruns: self.underruns_before + self.transport.underruns(),
            xruns: self.sink.xruns(),
        }
    }

    /// The play state. `all_done`: every request is carried out and everything decoded has
    /// been heard to its end.
    fn state(&self, all_done: bool) -> State {
        if self.load_gen == 0 {
            State::Idle
        } else if all_done && self.transport.is_starved() {
            State::Ended
        } else if self.transport.is_starved() {
            State::Buffering
        } else if self.transport.is_playing() {
            State::Playing
        } else {
            State::Paused
        }
    }

    /// The current entry (one set and not yet heard, else the one heard) and the one the
    /// pipeline holds after it.
    fn current_and_next(
        &self,
        position: Option<Position>,
        lineup: &[SourceId],
    ) -> (Option<SourceId>, Option<SourceId>) {
        let current = if self.load_unheard {
            self.last_loaded
        } else {
            position.map(|p| p.source)
        };
        let next = current.and_then(|c| {
            lineup
                .iter()
                .position(|&id| id == c)
                .and_then(|at| lineup.get(at + 1).copied())
        });
        (current, next)
    }

    /// Events since the last call, in order. Call [`Engine::update`] first.
    pub fn take_events(&mut self) -> Vec<EngineEvent> {
        std::mem::take(&mut self.events)
    }

    /// Sends a request to the decode thread; returns its revision.
    fn send(&mut self, command: Command) -> u64 {
        self.revision += 1;
        self.decoder_revision = self.revision;
        // Only fails if the decode thread is gone, i.e. the engine is shutting down.
        let _ = self.commands.send(Request {
            revision: self.revision,
            command,
        });
        self.revision
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.commands.send(Request {
            revision: self.revision,
            command: Command::Shutdown,
        });
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = self.sink.stop();
    }
}

/// How long the decode thread waits for a command when it has nothing else to do.
const IDLE_WAIT: Duration = Duration::from_millis(5);

fn decode_loop(
    pipeline: Pipeline,
    feeder: Feeder,
    rx: &Receiver<Request>,
    published: &Mutex<Published>,
    channels: usize,
) {
    let mut thread = DecodeThread {
        pipeline,
        feeder,
        published,
        channels,
        pending: Vec::new(),
        offset: 0,
        events: Vec::new(),
        skipped: 0,
        landing: None,
        ended: Vec::new(),
        dead_until: 0,
    };
    loop {
        match thread.next_command(rx) {
            Ok(Request { revision, command }) => {
                if !thread.handle(command, revision) {
                    return;
                }
            }
            Err(TryRecvError::Disconnected) => return,
            Err(TryRecvError::Empty) => thread.step(),
        }
    }
}

/// The decode thread's state: the pipeline, the ring it feeds, and the bookkeeping that ties
/// pipeline frame counts to ring frames.
struct DecodeThread<'a> {
    pipeline: Pipeline,
    feeder: Feeder,
    published: &'a Mutex<Published>,
    channels: usize,
    pending: Vec<f32>,
    /// Samples of `pending` already pushed.
    offset: usize,
    events: Vec<Event>,
    /// Frames the pipeline produced that never reached the ring (discarded by a flush). The
    /// pipeline counts them, the ring doesn't; segment and end positions are shifted back.
    skipped: u64,
    /// The seek just carried out, published with its events (see `publish`).
    landing: Option<Landing>,
    /// Items that decoded to their end on the current ring: (id, ring frame after their last).
    ended: Vec<(SourceId, u64)>,
    /// A discard while the ring's renderer is gone can't remove anything, but nothing written
    /// before it will ever play: a restart resumes after this frame.
    dead_until: u64,
}

impl DecodeThread<'_> {
    fn has_pending(&self) -> bool {
        self.offset < self.pending.len()
    }

    /// The next command: waits when there is nothing to do, briefly when the ring is full.
    fn next_command(&self, rx: &Receiver<Request>) -> Result<Request, TryRecvError> {
        if !self.has_pending() && !self.pipeline.is_active() {
            rx.recv().map_err(|_| TryRecvError::Disconnected)
        } else if self.has_pending() && self.feeder.free_frames() == 0 {
            rx.recv_timeout(IDLE_WAIT).map_err(|e| match e {
                RecvTimeoutError::Timeout => TryRecvError::Empty,
                RecvTimeoutError::Disconnected => TryRecvError::Disconnected,
            })
        } else {
            rx.try_recv()
        }
    }

    /// Pushes pending output into the ring, or produces the next block.
    fn step(&mut self) {
        if self.has_pending() {
            let frames = self.feeder.push(&self.pending[self.offset..]);
            self.offset += frames * self.channels;
        } else if self.pipeline.is_active() {
            self.pipeline
                .next_block(&mut self.pending, &mut self.events);
            self.offset = 0;
            self.publish(None, None);
        }
    }

    /// Carries out a request, published as `revision`. `false` on shutdown.
    fn handle(&mut self, command: Command, revision: u64) -> bool {
        let discard = matches!(
            command,
            Command::Load(..) | Command::Seek { .. } | Command::SetSpeed(_)
        );
        let resume = if discard { self.discard() } else { None };
        let mut load_gen = None;
        match command {
            Command::Load(item, generation) => {
                let before = self.events.len();
                self.pipeline.load(item, &mut self.events);
                load_gen = Some(generation);
                if let Some(seg) = first_segment(&self.events[before..]) {
                    lock(self.published).load_start =
                        Some((generation, seg.ring_frame - self.skipped));
                }
            }
            Command::SetNext { after, item } => self.set_next(after, item),
            Command::Seek { id, ms, generation } => {
                let before = self.events.len();
                self.pipeline.seek(id, ms, &mut self.events);
                // The seek's own segment, if it made one, says where it landed.
                let landed = first_segment(&self.events[before..]);
                self.landing = Some(Landing {
                    generation,
                    ring_frame: landed.map_or(0, |seg| seg.ring_frame - self.skipped),
                    position: landed.map(|seg| Position {
                        source: seg.source,
                        #[expect(
                            clippy::cast_possible_truncation,
                            clippy::cast_sign_loss,
                            reason = "segment positions are non-negative ms"
                        )]
                        ms: seg.source_ms.round() as u64,
                    }),
                });
            }
            Command::SetSpeed(speed) => {
                self.pipeline.set_speed(speed);
                if let Some(pos) = resume {
                    self.pipeline
                        .seek(Some(pos.source), pos.ms, &mut self.events);
                }
            }
            Command::Reconfigure {
                feeder,
                rate,
                channels,
            } => self.reconfigure(feeder, rate, channels),
            Command::Shutdown => return false,
        }
        self.publish(load_gen, Some(revision));
        true
    }

    /// What follows entry `after` (02, D52), conditional on where `after` is.
    fn set_next(&mut self, after: SourceId, item: Option<Item>) {
        let queue = |pipeline: &mut Pipeline, item: Option<Item>| {
            pipeline.drop_queued();
            if let Some(item) = item {
                pipeline.queue_next(item);
            }
        };
        // Still decoding `after`: replace what waits behind it.
        if self.pipeline.current_id() == Some(after) {
            return queue(&mut self.pipeline, item);
        }
        let unheard = self.feeder.written_frames() - self.feeder.buffered_frames() as u64;
        let heard = lock(self.published)
            .clock
            .position(unheard)
            .map(|p| p.source);
        // `after` decoded to its end and nothing follows (its tail may still be in the ring):
        // the item continues right after it, or starts at once if it's all heard.
        if !self.pipeline.is_active()
            && self.pipeline.last_ended() == Some(after)
            && heard.is_none_or(|h| h == after)
        {
            return queue(&mut self.pipeline, item);
        }
        // Decoding moved past `after`, still heard (and still held, so it can be returned to):
        // discard what's unheard and decode its rest again, then what follows.
        if heard == Some(after) && self.pipeline.holds(after) {
            match self.discard() {
                Some(pos) if pos.source == after => {
                    self.pipeline.return_to(after, pos.ms, &mut self.events);
                    queue(&mut self.pipeline, item);
                }
                // Hearing moved on meanwhile: that item plays on from there.
                Some(pos) => self
                    .pipeline
                    .seek(Some(pos.source), pos.ms, &mut self.events),
                None => {}
            }
        }
        // Otherwise `after` isn't heard any more: too late, nothing changes.
    }

    /// Discards everything not yet heard. Nothing from the discard point on was heard: its
    /// segments, ends and failures are forgotten. Returns the position at that point (where
    /// a speed change resumes).
    fn discard(&mut self) -> Option<Position> {
        let from = flush(&mut self.feeder);
        if self.feeder.renderer_gone() {
            self.dead_until = self.feeder.written_frames();
        }
        self.skipped += ((self.pending.len() - self.offset) / self.channels) as u64;
        self.pending.clear();
        self.offset = 0;
        self.ended.retain(|&(_, end)| end <= from);
        let mut p = lock(self.published);
        // Nothing heard since the previous flush (it starts at or before that one's end):
        // both discarded ranges are one unheard stretch.
        let start = match p.discarded {
            Some((prev_from, prev_upto)) if from <= prev_upto => prev_from.min(from),
            _ => from,
        };
        p.discarded = Some((start, self.feeder.written_frames()));
        let resume = p.clock.position(from);
        p.clock.truncate(from);
        p.ends.retain(|&(_, end)| end <= from);
        p.failures.retain(|&(frame, ..)| frame <= from);
        resume
    }

    /// Moves to a new ring (a new stream). Continues from the first frame the old ring
    /// didn't play: its clock already reflects every load and seek. Not into an item whose
    /// end was already played (that would replay its tail). The old ring's state is dropped
    /// under the lock, so nothing keyed to its frames is published after.
    fn reconfigure(&mut self, feeder: Feeder, rate: u32, channels: u16) {
        let unheard = (self.feeder.written_frames() - self.feeder.buffered_frames() as u64)
            .max(self.dead_until);
        self.dead_until = 0;
        let target = {
            let mut p = lock(self.published);
            let target = p.clock.position(unheard).filter(|pos| {
                !self
                    .ended
                    .iter()
                    .any(|&(id, end)| id == pos.source && end <= unheard)
            });
            p.clock = Clock::new(rate);
            p.ends.clear();
            p.failures.clear();
            p.discarded = None;
            p.load_start = None;
            target
        };
        self.ended.clear();
        if self.pipeline.reconfigure(rate, channels, &mut self.events) {
            self.feeder = feeder;
            self.channels = usize::from(channels);
            self.pending.clear();
            self.offset = 0;
            self.skipped = 0;
            if let Some(pos) = target {
                self.pipeline
                    .seek(Some(pos.source), pos.ms, &mut self.events);
            }
        }
    }

    /// Hands pipeline events to the control side, in ring frames.
    /// `applied`: the request just carried out, published with its results (so `update`
    /// never sees it applied without them).
    fn publish(&mut self, load_gen: Option<u64>, applied: Option<u64>) {
        let mut p = lock(self.published);
        if let Some(revision) = applied {
            p.applied = revision;
        }
        // Under the same lock as `active`, so `update` never sees the new generation with the
        // previous item's state.
        if let Some(generation) = load_gen {
            p.load_gen = generation;
        }
        // Likewise a seek is published together with its events: seen handled before them,
        // `update` could report Ended (the old end discarded, the new one not yet there).
        if let Some(landing) = self.landing.take() {
            p.seek = Some(landing);
        }
        for event in self.events.drain(..) {
            match event {
                Event::Segment(seg) => p.clock.push(Segment {
                    ring_frame: seg.ring_frame - self.skipped,
                    ..seg
                }),
                Event::ItemEnded { id, end_frame } => {
                    p.ends.push_back((id, end_frame - self.skipped));
                    self.ended.push((id, end_frame - self.skipped));
                }
                Event::ItemFailed {
                    id,
                    error,
                    read,
                    at_frame,
                } => p.failures.push((at_frame - self.skipped, id, error, read)),
            }
        }
        p.active = self.pipeline.is_active();
        p.lineup = self.pipeline.lineup();
    }
}

/// The hint after this update. A restart's hint stands until the new ring plays anything; a
/// seek's until audio from its landing point plays. Meanwhile a seek reports where it
/// actually landed (past the end, that is the end), and one that did nothing reports nothing.
fn next_hint(hint: Option<Hint>, audible: Option<u64>, seek: Option<Landing>) -> Option<Hint> {
    let hint = hint?;
    match hint.until {
        HintUntil::Audible if audible.is_some() => None,
        HintUntil::Audible => Some(hint),
        HintUntil::Seek(generation) => match seek.filter(|l| l.generation == generation) {
            None => Some(hint), // not carried out yet
            Some(l) => match l.position {
                None => None,
                Some(_) if audible.is_some_and(|a| a >= l.ring_frame) => None,
                Some(position) => Some(Hint { position, ..hint }),
            },
        },
    }
}

fn first_segment(events: &[Event]) -> Option<Segment> {
    events.iter().find_map(|e| match e {
        Event::Segment(seg) => Some(*seg),
        _ => None,
    })
}

/// How long a flush waits for the renderer. A running device acknowledges within one
/// callback; past this, the device is stalled and waiting longer would hang the engine.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Has the renderer discard everything pushed so far, waits for it (bounded), and returns
/// the first ring frame that won't be heard.
fn flush(feeder: &mut Feeder) -> u64 {
    let unheard = feeder.written_frames() - feeder.buffered_frames() as u64;
    if feeder.buffered_frames() == 0 || feeder.renderer_gone() {
        return unheard; // nothing to discard, or nobody left to discard it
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
    if feeder.renderer_gone() {
        // The stream stopped while we waited: nothing was discarded.
        return feeder.written_frames() - feeder.buffered_frames() as u64;
    }
    feeder.discarded_from()
}
