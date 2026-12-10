// SPDX-License-Identifier: GPL-3.0-or-later
//! Playback for the app: the audio engine behind `App`, its state for Kotlin, and the skip
//! inputs (05).
//!
//! A control thread owns the engine (01 threads). Calls from Kotlin only queue a command
//! and read the last published state, so they never block the caller (often the main
//! thread) on a stream open, a route-change restart or a flush. The thread creates the
//! engine on first playback (so `App` works without an audio device), opens files, runs the
//! engine's housekeeping, and publishes state after every command and on every tick.

use std::collections::HashMap;
use std::fs::File;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use audio_engine::decode::{Decoder, SymphoniaDecoder};
use audio_engine::engine::{Engine, EngineConfig, EngineEvent, State, Status};
use audio_engine::pipeline::{Item, clamp_speed};
use audio_engine::sink::Sink;
use podist_core::stream::Cancel;

/// Fixed skip steps until smart skip (M8, 10): back 15 s, forward 30 s.
pub const BACK_MS: i64 = 15_000;
pub const FORWARD_MS: i64 = 30_000;

/// Ticks: ~4 Hz while playing or buffering (02), 1 Hz otherwise (the engine's housekeeping
/// still needs it).
const TICK_ACTIVE: Duration = Duration::from_millis(250);
const TICK_IDLE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum PlaybackState {
    Idle,
    Playing,
    Paused,
    Buffering,
    Ended,
}

impl From<State> for PlaybackState {
    fn from(s: State) -> Self {
        match s {
            State::Idle => Self::Idle,
            State::Playing => Self::Playing,
            State::Paused => Self::Paused,
            State::Buffering => Self::Buffering,
            State::Ended => Self::Ended,
        }
    }
}

/// What Kotlin shows and hands to Media3 (05: `RustPlayer` state).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PlayerState {
    pub state: PlaybackState,
    /// The item being heard; `None` before anything has played.
    pub item_id: Option<u64>,
    pub position_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    pub speed: f32,
    /// The AAudio session, for the system EQ broadcast (R3, 05); `None` before the first
    /// playback and on the host.
    pub audio_session_id: Option<i32>,
    /// Where an intro was skipped to, while the UI should offer "from start" (06: the first
    /// 10 s after it); `None` otherwise.
    pub skipped_intro_ms: Option<u64>,
    /// The number of the last control call handled (each returns its number): this state
    /// already reflects it. `RustPlayer` holds Media3's expected state until then.
    pub last_command: u64,
}

impl PlayerState {
    pub(crate) const IDLE: Self = Self {
        state: PlaybackState::Idle,
        item_id: None,
        position_ms: None,
        duration_ms: None,
        speed: 1.0,
        audio_session_id: None,
        skipped_intro_ms: None,
        last_command: 0,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SkipDirection {
    Back,
    Forward,
}

/// Callbacks into Kotlin. They arrive on a Rust thread: Kotlin hops to the main looper
/// before touching Media3 or UI (01).
#[uniffi::export(with_foreign)]
pub trait AppEvents: Send + Sync {
    /// Right after every control call, ~4 Hz while playing or buffering, and on any change
    /// otherwise.
    fn player_state(&self, state: PlayerState);
    /// The player moved on to the next episode by itself (auto-play next, R5), starting at
    /// `start_ms`: Kotlin shows it as the current item, unless it has asked for another
    /// since command `after_command` (the last one handled before the move).
    fn item_advanced(&self, item_id: u64, start_ms: u64, after_command: u64);
    /// Playback failed: a file that can't be read or played, an item that stopped with an
    /// error (not an ending: 02), or no audio output. `item_id` is `None` when no item is
    /// to blame.
    fn playback_error(&self, item_id: Option<u64>, message: String);
}

pub type SinkFactory = Box<dyn Fn() -> Box<dyn Sink> + Send>;

/// What the player tells the library about its library item (an episode), in order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Report {
    /// The speed changed while it was the item (D39).
    Speed { item: u64, speed: f32 },
    /// Where listening stands (02: every 5 s while playing; on pause, seek, switch,
    /// shutdown). `stopped` when playback stopped there (pause, switch, shutdown): the
    /// played rule's tail applies then (03).
    Position {
        item: u64,
        ms: u64,
        stopped: bool,
        duration_ms: Option<u64>,
    },
    /// It played to its end (03: the played rule's first case).
    Finished { item: u64 },
    /// It opened and is now the item: the one playback resumption restores (05).
    Played { item: u64 },
}

pub type ReportListener = Box<dyn Fn(Report) + Send>;

/// What plays after a library item (R5). Both run on threads of their own.
#[derive(Clone)]
pub struct NextProvider {
    /// Which item follows `item` (the next-episode policy; a quick library read). `None`
    /// to stop after it.
    pub which: Arc<dyn Fn(u64) -> Option<u64> + Send + Sync>,
    /// Opens that item, like any (it may wait for a stream until cancelled).
    pub open: Arc<dyn Fn(u64, Cancel) -> Result<Opened, String> + Send + Sync>,
}

/// How long before the end of an item the next one is opened and queued (02).
const QUEUE_BEFORE_END_MS: u64 = 30_000;
/// How often, while an item nears its end, what follows it is checked again: settings and
/// played marks may change, and a failed open is tried again.
const NEXT_RECHECK: Duration = Duration::from_secs(5);

/// How long after a skipped intro starts playing "from start" is offered (06).
const FROM_START_FOR: Duration = Duration::from_secs(10);

/// How often a playing item's position is saved (02).
const SAVE_EVERY: Duration = Duration::from_secs(5);

/// An opened item: its decoder, and the speed it plays at if it has its own (a podcast's,
/// D39).
pub struct Opened {
    pub decoder: Box<dyn Decoder>,
    pub speed: Option<f32>,
    /// Where it starts if the load didn't say (a saved position, or skip at start).
    pub start_ms: Option<u64>,
    /// That start skips the intro (R15): the UI offers "from start" for a while.
    pub skipped_intro: bool,
}

/// Opens an item; may wait (a stream's first bytes), so it runs on its own thread.
pub type Opener = Box<dyn FnOnce() -> Result<Opened, String> + Send>;

/// Command number for the control thread's own messages: they answer no caller.
const INTERNAL: u64 = 0;

enum Command {
    LoadFile {
        path: String,
        item_id: u64,
        start_ms: u64,
    },
    /// Load what `open` opens; `cancel` stops its source's waits. A `library` item (an
    /// episode) has its speed and position reported.
    LoadWith {
        item_id: u64,
        start_ms: Option<u64>,
        open: Opener,
        cancel: Cancel,
        library: bool,
    },
    /// An opener finished (from its thread).
    Opened {
        token: u64,
        result: Result<Opened, String>,
    },
    /// `Player` was dropped. (Openers hold senders too, so the queue alone never closes.)
    Shutdown,
    /// What follows may have changed (a setting, a played mark): check again now.
    RecheckNext,
    /// What follows `after`, per the next-episode policy (its thread).
    NextIs {
        after: u64,
        next: Option<u64>,
        check: u64,
    },
    /// The next item opened, or not (its thread).
    NextOpened {
        after: u64,
        item: u64,
        result: Result<Opened, String>,
    },
    Play,
    Pause,
    SeekTo(u64),
    Skip(SkipDirection),
    SetSpeed(f32),
}

/// The handle `App` holds. Dropping it stops the control thread without waiting for it.
pub struct Player {
    /// The queue and the last number given out, under one lock so numbers follow queue order.
    commands: Mutex<(u64, Sender<(u64, Command)>)>,
    state: Arc<Mutex<PlayerState>>,
    /// The control thread's `library_item`, for readers off it.
    library_item: Arc<Mutex<Option<u64>>>,
}

impl Player {
    /// Starts the control thread.
    ///
    /// # Errors
    /// If the thread can't be spawned.
    pub fn start(
        make_sink: SinkFactory,
        events: Arc<dyn AppEvents>,
        report: ReportListener,
        next: NextProvider,
    ) -> std::io::Result<Self> {
        let (commands, rx) = mpsc::channel();
        let state = Arc::new(Mutex::new(PlayerState::IDLE));
        let library_item = Arc::new(Mutex::new(None));
        let control = Control {
            commands: commands.clone(),
            next_token: 0,
            pending: None,
            current_cancel: None,
            muted: None,
            report,
            library_item: None,
            heard: None,
            last_saved: Instant::now(),
            finished: None,
            skipped_intro: None,
            next,
            next_checked: None,
            next_check: 0,
            end_check: None,
            opening: None,
            queued: None,
            stopped: None,
            shared_item: Arc::clone(&library_item),
            engine: None,
            make_sink,
            durations: HashMap::new(),
            loaded: None,
            events,
            state: Arc::clone(&state),
            last_sent: None,
            last_command: 0,
            speed: 1.0,
        };
        thread::Builder::new()
            .name("podist-player".into())
            .spawn(move || control.run(&rx))?;
        Ok(Self {
            commands: Mutex::new((0, commands)),
            state,
            library_item,
        })
    }

    /// Loads the item `open` opens, at `start_ms`, replacing whatever was loaded (like
    /// [`Player::load_file`]). `None` resumes: where it was just heard if it's the item
    /// being replaced, else where the opener says. `open` runs on its own thread, so a
    /// stream waiting for its first bytes never holds up the other controls; a newer load
    /// cancels it.
    pub fn load_with(
        &self,
        item_id: u64,
        start_ms: Option<u64>,
        cancel: Cancel,
        library: bool,
        open: Opener,
    ) -> u64 {
        self.send(Command::LoadWith {
            item_id,
            start_ms,
            open,
            cancel,
            library,
        })
    }

    /// Queues `command` and returns its number (see `PlayerState::last_command`).
    fn send(&self, command: Command) -> u64 {
        let mut guard = self.commands.lock().unwrap_or_else(PoisonError::into_inner);
        let (last, commands) = &mut *guard;
        *last += 1;
        // The thread only exits once this handle is gone.
        let _ = commands.send((*last, command));
        *last
    }

    /// Opens `path` and loads it at `start_ms`, replacing whatever was loaded; playback
    /// state is unchanged. Errors arrive through `AppEvents::playback_error`.
    pub fn load_file(&self, path: String, item_id: u64, start_ms: u64) -> u64 {
        self.send(Command::LoadFile {
            path,
            item_id,
            start_ms,
        })
    }

    pub fn play(&self) -> u64 {
        self.send(Command::Play)
    }

    /// What follows the playing episode may have changed (its podcast's settings or played
    /// marks): it's checked again at once, not at the next periodic check.
    pub fn recheck_next(&self) -> u64 {
        self.send(Command::RecheckNext)
    }

    pub fn pause(&self) -> u64 {
        self.send(Command::Pause)
    }

    pub fn seek_to(&self, ms: u64) -> u64 {
        self.send(Command::SeekTo(ms))
    }

    /// One press of back/forward from any source (app, notification, headset, car: 05).
    /// Fixed steps for now; tap counting and smart skip come in M8 (D22).
    pub fn skip_input(&self, direction: SkipDirection) -> u64 {
        self.send(Command::Skip(direction))
    }

    pub fn set_speed(&self, speed: f32) -> u64 {
        self.send(Command::SetSpeed(speed))
    }

    /// The library item (loaded or opening), as of the last command handled.
    pub fn library_item(&self) -> Option<u64> {
        *self
            .library_item
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The last published state.
    pub fn state(&self) -> PlayerState {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let guard = self.commands.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = guard.1.send((INTERNAL, Command::Shutdown));
    }
}

/// Calls into Kotlin. UniFFI turns an exception thrown by a callback without a `Result` into
/// a panic; caught here so a bug in a listener can't kill the player thread (and with it
/// every control).
fn notify(callback: impl FnOnce()) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback));
}

fn skip_step(direction: SkipDirection) -> i64 {
    match direction {
        SkipDirection::Back => -BACK_MS,
        SkipDirection::Forward => FORWARD_MS,
    }
}

fn tick(active: bool) -> Duration {
    if active { TICK_ACTIVE } else { TICK_IDLE }
}

/// A next item queued in the engine.
struct QueuedNext {
    item: u64,
    cancel: Cancel,
    duration_ms: Option<u64>,
    start_ms: u64,
    /// Where its skipped intro ends, if its start skipped one.
    skipped_intro: Option<u64>,
}

/// A load waiting for its opener.
struct Pending {
    token: u64,
    item_id: u64,
    /// Where it starts; seeks and skips made while it opens move this.
    start_ms: u64,
    /// Whether it should play once open; play/pause while it opens set this.
    play: bool,
    /// A speed was set while it opened: that, not the opener's stored one, applies.
    speed_set: bool,
    /// The start is settled (asked for, or a seek while it opened): the opener's saved
    /// position doesn't apply.
    start_set: bool,
    /// Skips pressed while it opened, added to wherever it starts.
    skip_ms: i64,
    cancel: Cancel,
}

/// The control thread's state.
struct Control {
    /// For openers to send their result back.
    commands: Sender<(u64, Command)>,
    next_token: u64,
    pending: Option<Pending>,
    /// The loaded item's id and what stops its source's waits when it's replaced.
    current_cancel: Option<(u64, Cancel)>,
    /// An item whose source was cancelled: its failure is expected, not reported.
    muted: Option<u64>,
    report: ReportListener,
    /// The episode (loaded or opening) whose speed and position are reported, if any.
    library_item: Option<u64>,
    /// The latest position heard, and when a position was last reported.
    heard: Option<audio_engine::clock::Position>,
    last_saved: Instant,
    /// An item that played to its end: its position stays saved at 0 (D50).
    finished: Option<u64>,
    /// The item whose intro was skipped, to where, and since when it plays (06: "from
    /// start" for the first 10 s).
    skipped_intro: Option<(u64, u64, Option<Instant>)>,
    next: NextProvider,
    /// The item what follows was last checked for, and when.
    next_checked: Option<(u64, Instant)>,
    /// Numbers the checks: only the latest one's answer counts.
    next_check: u64,
    /// An item of unknown duration that ended: what follows is checked then (and waited
    /// for at the boundary).
    end_check: Option<u64>,
    /// The next item opening: after which item, which one, and what stops its wait.
    opening: Option<(u64, u64, Cancel)>,
    /// The next item, queued in the engine to follow without a gap (R2).
    queued: Option<QueuedNext>,
    /// A next item no longer wanted: the engine was asked to stop before it. Adopted if it
    /// was already heard (too late), released when anything else plays or playback ends.
    stopped: Option<QueuedNext>,
    shared_item: Arc<Mutex<Option<u64>>>,
    engine: Option<Engine>,
    make_sink: SinkFactory,
    /// Durations of the items heard (the current one and, briefly, the one before).
    durations: HashMap<u64, u64>,
    /// The last loaded item's id and duration, applied once it is heard: until then the
    /// state describes the item before it, which may have the same id.
    loaded: Option<(u64, Option<u64>)>,
    events: Arc<dyn AppEvents>,
    state: Arc<Mutex<PlayerState>>,
    last_sent: Option<PlayerState>,
    last_command: u64,
    /// The speed asked for, kept for an engine created later.
    speed: f32,
}

impl Control {
    fn run(mut self, rx: &Receiver<(u64, Command)>) {
        let mut next_tick = Instant::now();
        loop {
            let wait = next_tick.saturating_duration_since(Instant::now());
            match rx.recv_timeout(wait) {
                Ok((_, Command::Shutdown)) | Err(RecvTimeoutError::Disconnected) => {
                    // The engine stops here, off the caller's thread; waiting sources end.
                    self.save_position(true);
                    self.replace_current();
                    return;
                }
                Ok((number, command)) => {
                    // Saved after these; a pause is where playback stopped.
                    let saves = match command {
                        Command::Pause => Some(true),
                        Command::SeekTo(_) | Command::Skip(_) => Some(false),
                        _ => None,
                    };
                    self.handle(command);
                    if number != INTERNAL {
                        self.last_command = number;
                    }
                    // Every call gets an answer at once (e.g. Playing right after play), and
                    // the tick rate follows the new state.
                    let active = self.publish(true);
                    if let Some(stopped) = saves {
                        self.save_position(stopped);
                    }
                    next_tick = next_tick.min(Instant::now() + tick(active));
                }
                Err(RecvTimeoutError::Timeout) => {
                    let active = self.publish(false);
                    next_tick = Instant::now() + tick(active);
                }
            }
        }
    }

    /// The engine, created first if needed. A failure is reported and `None` returned.
    fn engine(&mut self, item_id: Option<u64>) -> Option<&mut Engine> {
        if self.engine.is_none() {
            match Engine::new((self.make_sink)(), EngineConfig::default()) {
                Ok(mut engine) => {
                    engine.set_speed(self.speed);
                    self.engine = Some(engine);
                }
                Err(e) => {
                    notify(|| {
                        self.events
                            .playback_error(item_id, format!("audio output: {e}"));
                    });
                    return None;
                }
            }
        }
        self.engine.as_mut()
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::LoadFile {
                path,
                item_id,
                start_ms,
            } => {
                // Replacing an item still opening keeps what was wanted for it (play).
                let play = self.pending.as_ref().is_some_and(|p| p.play);
                self.save_position(true);
                self.forget_heard();
                self.set_library_item(None);
                self.replace_current();
                self.load_file(&path, item_id, start_ms);
                if play && let Some(e) = self.engine(Some(item_id)) {
                    e.play();
                }
            }
            Command::LoadWith {
                item_id,
                start_ms,
                open,
                cancel,
                library,
            } => {
                // Reloading the item playing isn't a stop (the played rule's tail is for stops).
                self.save_position(self.library_item != Some(item_id));
                // Resuming the item being replaced: from where it was just heard, newer than
                // anything saved.
                let (start, start_set) = match start_ms {
                    Some(ms) => (ms, true),
                    None => match self
                        .heard
                        .filter(|h| h.source == item_id && self.finished != Some(item_id))
                    {
                        Some(h) => (h.ms, true),
                        None => (0, false),
                    },
                };
                self.forget_heard();
                self.set_library_item(library.then_some(item_id));
                self.load_with(item_id, start, start_set, open, cancel);
            }
            Command::Opened { token, result } => self.opened(token, result),
            Command::NextIs { after, next, check } => {
                if check == self.next_check {
                    self.next_is(after, next);
                }
            }
            Command::NextOpened {
                after,
                item,
                result,
            } => self.next_opened(after, item, result),
            Command::Shutdown => {}
            Command::RecheckNext => self.next_checked = None,
            // While an item opens, the controls are for it, not for the paused one before.
            Command::Play if self.pending.is_some() => self.with_pending(|p| p.play = true),
            Command::Pause if self.pending.is_some() => self.with_pending(|p| p.play = false),
            // Paused at the boundary: what follows doesn't start by itself after all.
            Command::Pause if self.waiting_at_end() => {
                self.end_check = None;
                self.discard_next();
                self.with_engine(Engine::pause);
            }
            Command::SeekTo(ms) if self.pending.is_some() => self.with_pending(|p| {
                p.start_ms = ms;
                p.start_set = true;
                p.skip_ms = 0;
            }),
            // Relative to wherever it will start (a resume point not known yet included).
            Command::Skip(direction) if self.pending.is_some() => {
                self.with_pending(|p| p.skip_ms += skip_step(direction));
            }
            Command::Play => {
                if let Some(e) = self.engine(None) {
                    e.play();
                }
            }
            // The rest act only on an engine that exists: before the first playback there
            // is nothing to pause, seek or skip (a speed is kept for later).
            Command::Pause => self.with_engine(Engine::pause),
            // A seek or skip moves on from the skipped intro: "from start" goes.
            Command::SeekTo(ms) => {
                self.finished = None;
                self.skipped_intro = None;
                self.with_engine(|e| e.seek(ms));
            }
            Command::Skip(direction) => {
                self.finished = None;
                self.skipped_intro = None;
                self.with_engine(|e| e.skip_by(skip_step(direction)));
            }
            Command::SetSpeed(speed) => {
                self.speed = clamp_speed(speed);
                self.with_engine(|e| e.set_speed(speed));
                self.with_pending(|p| p.speed_set = true);
                if let Some(item) = self.library_item {
                    (self.report)(Report::Speed {
                        item,
                        speed: self.speed,
                    });
                }
            }
        }
    }

    /// Reports where the library item stands, if it's the one heard (and not finished).
    fn save_position(&mut self, stopped: bool) {
        if let (Some(item), Some(p)) = (self.library_item, self.heard)
            && p.source == item
            && self.finished != Some(item)
        {
            self.last_saved = Instant::now();
            (self.report)(Report::Position {
                item,
                ms: p.ms,
                stopped,
                duration_ms: self.durations.get(&item).copied(),
            });
        }
    }

    /// After a load: what was heard belongs to the item before, not to this one.
    fn forget_heard(&mut self) {
        self.heard = None;
        self.finished = None;
        self.skipped_intro = None;
    }

    fn set_library_item(&mut self, owner: Option<u64>) {
        self.library_item = owner;
        *self
            .shared_item
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = owner;
    }

    fn with_pending(&mut self, f: impl FnOnce(&mut Pending)) {
        if let Some(p) = self.pending.as_mut() {
            f(p);
        }
    }

    fn with_engine(&mut self, f: impl FnOnce(&mut Engine)) {
        if let Some(e) = self.engine.as_mut() {
            f(e);
        }
    }

    /// A new load replaces the playing item and any load still opening: their sources stop
    /// waiting (a stalled stream would otherwise keep the decode thread from the new item).
    fn replace_current(&mut self) {
        if let Some(p) = self.pending.take() {
            p.cancel.cancel();
        }
        // Nothing queued plays after the current item, also if this load fails to open; the
        // sources of the next items stop waiting.
        self.discard_next();
        self.with_engine(|e| e.clear_queued());
        self.next_checked = None;
        self.end_check = None;
        // The item whose source is cancelled fails as expected; nothing older is muted.
        self.muted = self.current_cancel.take().map(|(id, c)| {
            c.cancel();
            id
        });
    }

    fn load_with(
        &mut self,
        item_id: u64,
        start_ms: u64,
        start_set: bool,
        open: Opener,
        cancel: Cancel,
    ) {
        // Playback state carries over to the new item; the old one goes quiet meanwhile.
        let play = self.pending.as_ref().map_or_else(
            || {
                self.engine
                    .as_mut()
                    .is_some_and(|e| matches!(e.update().state, State::Playing | State::Buffering))
            },
            |p| p.play,
        );
        self.replace_current();
        self.with_engine(Engine::pause);
        self.next_token += 1;
        let token = self.next_token;
        self.pending = Some(Pending {
            token,
            item_id,
            start_ms,
            play,
            speed_set: false,
            start_set,
            skip_ms: 0,
            cancel,
        });
        let commands = self.commands.clone();
        let spawned = thread::Builder::new()
            .name("podist-open".into())
            .spawn(move || {
                let result = open();
                let _ = commands.send((INTERNAL, Command::Opened { token, result }));
            });
        if let Err(e) = spawned {
            self.pending = None;
            notify(|| {
                self.events
                    .playback_error(Some(item_id), format!("can't open: {e}"));
            });
        }
    }

    /// Checks what follows the library item once it nears its end (02: 30 s before), so
    /// it opens in time to follow without a gap; and again every few seconds until the end.
    fn check_next(&mut self, status: &Status) {
        let (Some(item), Some(p)) = (self.library_item, status.position) else {
            return;
        };
        let near_end = self
            .durations
            .get(&item)
            .is_some_and(|&d| d.saturating_sub(p.ms) < QUEUE_BEFORE_END_MS);
        let due = self
            .next_checked
            .is_none_or(|(i, at)| i != item || at.elapsed() >= NEXT_RECHECK);
        if p.source != item
            || status.state != State::Playing
            || !near_end
            || !due
            || self.pending.is_some()
        {
            return;
        }
        self.next_checked = Some((item, Instant::now()));
        self.ask_which(item);
    }

    /// Asks the policy what follows `item`, on a thread; a newer ask makes this one's
    /// answer moot. Not spawned: asked again at the next check.
    fn ask_which(&mut self, item: u64) {
        self.next_check += 1;
        let check = self.next_check;
        let which = Arc::clone(&self.next.which);
        let commands = self.commands.clone();
        let _ = thread::Builder::new()
            .name("podist-next".into())
            .spawn(move || {
                let next = which(item);
                let _ = commands.send((
                    INTERNAL,
                    Command::NextIs {
                        after: item,
                        next,
                        check,
                    },
                ));
            });
    }

    /// What follows `after` now: opened (once), replaced, or dropped to match.
    fn next_is(&mut self, after: u64, next: Option<u64>) {
        let at_end = self.end_check.take_if(|&mut e| e == after).is_some();
        if self.library_item != Some(after)
            || self.pending.is_some()
            || (self.finished == Some(after) && !at_end)
        {
            return;
        }
        let target = self
            .queued
            .as_ref()
            .map(|q| q.item)
            .or(self.opening.as_ref().map(|&(_, item, _)| item));
        if target == next {
            return;
        }
        // Not wanted any more (auto-play off, played, another order): the engine stops after
        // `after`, even if the next one is already decoding; what's wanted instead (if
        // anything) opens and queues behind `after` as usual.
        self.stop_next(after);
        let Some(item) = next else {
            return;
        };
        let cancel = Cancel::default();
        self.opening = Some((after, item, cancel.clone()));
        let open = Arc::clone(&self.next.open);
        let commands = self.commands.clone();
        let spawned = thread::Builder::new()
            .name("podist-next".into())
            .spawn(move || {
                let result = open(item, cancel);
                let _ = commands.send((
                    INTERNAL,
                    Command::NextOpened {
                        after,
                        item,
                        result,
                    },
                ));
            });
        if spawned.is_err() {
            // Tried again at the next check.
            self.opening = None;
        }
    }

    /// Forgets the next items, opening, queued or stopped (a load or a failure drops them
    /// from the engine); their sources stop waiting.
    fn discard_next(&mut self) {
        if let Some((_, _, cancel)) = self.opening.take() {
            cancel.cancel();
        }
        for q in [self.queued.take(), self.stopped.take()]
            .into_iter()
            .flatten()
        {
            q.cancel.cancel();
        }
    }

    /// The next item isn't wanted: one opening is dropped; a queued one is stopped in the
    /// engine (playback ends after `after`) and set aside, in case it was too late.
    fn stop_next(&mut self, after: u64) {
        if let Some((_, _, cancel)) = self.opening.take() {
            cancel.cancel();
        }
        if let Some(q) = self.queued.take() {
            self.with_engine(|e| e.stop_after(after));
            if let Some(old) = self.stopped.replace(q) {
                old.cancel.cancel();
            }
        }
    }

    /// The library item ended while what follows it is still being found or opened:
    /// shown as buffering at the boundary until it loads (02).
    fn waiting_at_end(&self) -> bool {
        self.library_item.is_some_and(|item| {
            self.finished == Some(item)
                && (self.end_check == Some(item)
                    || self.opening.as_ref().is_some_and(|o| o.0 == item))
        })
    }

    /// The next item opened: queued behind its item, or played at once if that item has
    /// ended meanwhile. A failure is tried again at the next check, or, at the end, stops.
    fn next_opened(&mut self, after: u64, item: u64, result: Result<Opened, String>) {
        let waiting = self.waiting_at_end();
        let Some((_, _, cancel)) = self.opening.take_if(|o| o.0 == after && o.1 == item) else {
            // Replaced or dropped meanwhile (its source was cancelled then).
            return;
        };
        let opened = match result {
            Ok(opened) => opened,
            Err(message) => {
                cancel.cancel();
                if waiting {
                    notify(|| self.events.playback_error(Some(after), message));
                }
                return;
            }
        };
        let start = opened.start_ms.unwrap_or(0);
        let duration_ms = opened.decoder.duration_ms();
        let queued = QueuedNext {
            item,
            cancel,
            duration_ms,
            start_ms: start,
            skipped_intro: opened.skipped_intro.then_some(start),
        };
        let next = Item {
            id: item,
            decoder: opened.decoder,
            start_ms: start,
        };
        if waiting {
            // Late: it's the item now, loaded and playing like one Kotlin asked for.
            self.advanced(queued);
            self.loaded = Some((item, duration_ms));
            self.with_engine(|e| {
                e.load(next);
                e.play();
            });
        } else {
            self.queued = Some(queued);
            self.with_engine(|e| e.queue_next(next));
        }
    }

    /// The queued item is heard: it's the library item now (R5).
    fn advanced(&mut self, q: QueuedNext) {
        self.durations.clear();
        if let Some(d) = q.duration_ms {
            self.durations.insert(q.item, d);
        }
        self.current_cancel = Some((q.item, q.cancel));
        self.skipped_intro = q.skipped_intro.map(|at| (q.item, at, None));
        self.next_checked = None;
        self.set_library_item(Some(q.item));
        (self.report)(Report::Played { item: q.item });
        let (command, start) = (self.last_command, q.start_ms);
        notify(|| self.events.item_advanced(q.item, start, command));
    }

    /// Item `id` is heard: a next item becomes the library item, a load's duration applies.
    fn started(&mut self, id: u64) {
        self.muted = None;
        if let Some(q) = self.queued.take_if(|q| q.item == id) {
            self.advanced(q);
        } else if let Some(q) = self.stopped.take_if(|q| q.item == id) {
            // Stopped too late: it's playing, so it's the item now.
            self.advanced(q);
        }
        // Anything else playing: a stopped next item won't any more.
        if let Some(q) = self.stopped.take() {
            q.cancel.cancel();
        }
        if let Some((loaded, duration)) = self.loaded.filter(|&(l, _)| l == id) {
            self.loaded = None;
            self.durations.clear();
            if let Some(ms) = duration {
                self.durations.insert(loaded, ms);
            }
        }
    }

    /// An opener's result: loaded if it's still the load wanted, dropped otherwise.
    fn opened(&mut self, token: u64, result: Result<Opened, String>) {
        let Some(p) = self.pending.take_if(|p| p.token == token) else {
            return;
        };
        match result {
            Err(message) => {
                // The cancelled item had its chance to fail; later failures are real.
                self.muted = None;
                notify(|| self.events.playback_error(Some(p.item_id), message));
            }
            Ok(Opened {
                decoder,
                speed,
                start_ms,
                skipped_intro,
            }) => {
                let base = start_ms.filter(|_| !p.start_set).unwrap_or(p.start_ms);
                self.skipped_intro =
                    (skipped_intro && !p.start_set).then_some((p.item_id, base, None));
                let start = base.saturating_add_signed(p.skip_ms);
                self.current_cancel = Some((p.item_id, p.cancel));
                if let Some(speed) = speed.filter(|_| !p.speed_set) {
                    // Before the load, so its first sample already plays at it.
                    self.speed = clamp_speed(speed);
                    self.with_engine(|e| e.set_speed(speed));
                }
                self.load_decoder(p.item_id, decoder, start);
                if self.library_item == Some(p.item_id) {
                    (self.report)(Report::Played { item: p.item_id });
                }
                if p.play
                    && let Some(e) = self.engine(Some(p.item_id))
                {
                    e.play();
                }
            }
        }
    }

    fn load_file(&mut self, path: &str, item_id: u64, start_ms: u64) {
        let decoder = match File::open(path) {
            Err(e) => Err(format!("{path}: {e}")),
            Ok(file) => SymphoniaDecoder::open(Box::new(file)).map_err(|e| e.to_string()),
        };
        let decoder: Box<dyn Decoder> = match decoder {
            Ok(d) => Box::new(d),
            Err(message) => {
                return notify(|| self.events.playback_error(Some(item_id), message));
            }
        };
        self.load_decoder(item_id, decoder, start_ms);
    }

    fn load_decoder(&mut self, item_id: u64, decoder: Box<dyn Decoder>, start_ms: u64) {
        self.loaded = Some((item_id, decoder.duration_ms()));
        if let Some(e) = self.engine(Some(item_id)) {
            e.load(Item {
                id: item_id,
                decoder,
                start_ms,
            });
        }
    }

    fn to_state(&self, status: Status, session: Option<i32>) -> PlayerState {
        let item_id = status.position.map(|p| p.source);
        // Ended while what follows opens: buffering at the boundary (02).
        let state = if status.state == State::Ended && self.waiting_at_end() {
            PlaybackState::Buffering
        } else {
            status.state.into()
        };
        PlayerState {
            state,
            item_id,
            position_ms: status.position.map(|p| p.ms),
            duration_ms: item_id.and_then(|id| self.durations.get(&id).copied()),
            speed: status.speed,
            audio_session_id: session,
            skipped_intro_ms: self
                .skipped_intro
                .and_then(|(id, at, _)| status.position.filter(|p| p.source == id).map(|_| at)),
            last_command: self.last_command,
        }
    }

    /// Updates the engine (its housekeeping included), reports failures, and publishes the
    /// state: to `Player::state` always, to Kotlin when `force`d, while playing or
    /// buffering, or on a change. Returns whether playback is active (playing or
    /// buffering), so ticks can slow down when it isn't.
    fn publish(&mut self, force: bool) -> bool {
        let Some(e) = self.engine.as_mut() else {
            // No engine yet: nothing to report but the speed and which commands are done.
            let state = PlayerState {
                speed: self.speed,
                last_command: self.last_command,
                ..PlayerState::IDLE
            };
            *self.state.lock().unwrap_or_else(PoisonError::into_inner) = state.clone();
            if force {
                notify(|| self.events.player_state(state));
            }
            return false;
        };
        let status = e.update();
        let session = e.sink_info().session_id;
        let mut ask_end = None;
        for event in e.take_events() {
            match event {
                EngineEvent::Started(id) => self.started(id),
                // The next item failed as it started (after its item ended): that one just
                // ends, and says why.
                EngineEvent::Failed { id, error }
                    if self.queued.as_ref().is_some_and(|q| q.item == id) =>
                {
                    if let Some(q) = self.queued.take() {
                        q.cancel.cancel();
                    }
                    let after = self.library_item;
                    notify(|| self.events.playback_error(after, error));
                }
                EngineEvent::Failed { id, error } => {
                    // A failed stream is an error, never an end (02): nothing follows it.
                    if self.library_item == Some(id) {
                        self.discard_next();
                        self.with_engine(Engine::pause);
                    }
                    if self.muted.take_if(|&mut m| m == id).is_none() {
                        notify(|| self.events.playback_error(Some(id), error));
                    }
                }
                // Finished: it starts over next time (D50; the played rule decides more, 03).
                // Its end position is never saved over that 0, until a seek or a new load.
                EngineEvent::Ended(id) => {
                    self.finished = Some(id);
                    if self.library_item == Some(id) {
                        self.last_saved = Instant::now();
                        (self.report)(Report::Finished { item: id });
                        // Unknown duration: what follows wasn't checked before the end.
                        if !self.durations.contains_key(&id)
                            && self.opening.is_none()
                            && self.queued.is_none()
                        {
                            self.end_check = Some(id);
                            ask_end = Some(id);
                        }
                    }
                }
            }
        }
        if let Some(p) = status.position {
            self.heard = Some(p);
        }
        if let Some(item) = ask_end {
            self.ask_which(item);
        }
        self.check_next(&status);
        // "From start" is offered for the first 10 s after the skipped intro starts playing.
        if let Some((id, _, since)) = self.skipped_intro.as_mut() {
            let heard = status.position.is_some_and(|p| p.source == *id);
            if heard && status.state == State::Playing && since.is_none() {
                *since = Some(Instant::now());
            }
            if since.is_some_and(|t| t.elapsed() >= FROM_START_FOR) {
                self.skipped_intro = None;
            }
        }
        // Playback ended before the stopped next item: it's done with.
        if status.state == State::Ended
            && let Some(q) = self.stopped.take()
        {
            q.cancel.cancel();
        }
        let playing = status.state == State::Playing;
        let state = self.to_state(status, session);
        if playing && self.last_saved.elapsed() >= SAVE_EVERY {
            self.save_position(false);
        }
        let active = matches!(
            state.state,
            PlaybackState::Playing | PlaybackState::Buffering
        );
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = state.clone();
        if force || active || self.last_sent.as_ref() != Some(&state) {
            self.last_sent = Some(state.clone());
            notify(|| self.events.player_state(state));
        }
        active
    }
}
