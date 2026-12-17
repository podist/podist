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
use podist_core::skip::{Direction, Press, Silence, SkipSettings, Tap, TapCounter, resolve_skip};
use podist_core::stream::Cancel;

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
    /// Times playback ran dry while audio was still to come, since the player started: a
    /// late decoder, or a stream waiting for its download (08: none in an 8 h run of
    /// downloaded episodes). The end of the queue isn't one.
    pub underruns: u64,
    /// Times the device ran dry because the audio callback came late (AAudio xruns).
    pub xruns: u64,
    /// Whether a single tap goes to a silence for the item heard (its podcast's setting, else
    /// the app's; D98): the skip buttons then show no fixed step. `None` with nothing heard.
    pub smart_single_tap: Option<bool>,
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
        underruns: 0,
        xruns: 0,
        smart_single_tap: None,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SkipDirection {
    Back,
    Forward,
}

impl From<SkipDirection> for Direction {
    fn from(d: SkipDirection) -> Self {
        match d {
            SkipDirection::Back => Self::Back,
            SkipDirection::Forward => Self::Forward,
        }
    }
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
    /// A skip landed on a silence (10): Kotlin gives a light haptic tick.
    fn smart_skip_landed(&self);
    /// The library changed (a subscription, a refresh, a played mark): browsers (Android
    /// Auto) reload its lists, and the episodes of `podcasts` (05).
    fn library_changed(&self, podcasts: Vec<i64>);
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
    /// A skip press was handled (10: the jump log for tuning, O15).
    Jump(Jump),
}

/// A skip press, for the jump log (10, O15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Jump {
    pub item: u64,
    pub direction: SkipDirection,
    pub double: bool,
    pub from_ms: u64,
    pub to_ms: u64,
    /// Whether a silence was looked for (a double tap, or smart single tap on).
    pub smart: bool,
    /// The length of the silence it landed on; `None` for a fixed step.
    pub silence_ms: Option<u64>,
    /// A back press within 10 s of a jump forward to a silence: likely an over-skip.
    pub likely_over_skip: bool,
}

/// What smart skip needs from the app (10).
#[derive(Clone)]
pub struct SmartSkip {
    /// The silences found so far in an item. Called on the player's thread: never waits.
    pub silences: Arc<dyn Fn(u64) -> Option<Arc<[Silence]>> + Send + Sync>,
    /// An item's skip settings (a library read: called on a thread of its own).
    pub settings: Arc<dyn Fn(u64) -> Option<SkipSettings> + Send + Sync>,
}

/// A back press this soon after a jump forward to a silence is logged as a likely
/// over-skip (10).
const OVER_SKIP_WITHIN: Duration = Duration::from_secs(10);

pub type ReportListener = Box<dyn Fn(Report) + Send>;

/// Opens item `item` at a start (`None`: where its podcast's rules say); may wait.
pub type OpenItem = Arc<dyn Fn(u64, Option<u64>, Cancel) -> Result<Opened, String> + Send + Sync>;

/// What plays after a library item (R5). Both run on threads of their own.
#[derive(Clone)]
pub struct NextProvider {
    /// Which item follows `item` (the next-episode policy; a quick library read). `None`
    /// to stop after it.
    pub which: Arc<dyn Fn(u64) -> Option<u64> + Send + Sync>,
    /// Opens an item, like any (it may wait for a stream until cancelled): at `start_ms`, or
    /// where its podcast's rules say (`None`). Also reopens an item after a read failure.
    pub open: OpenItem,
}

/// How long before the end of an item the next one is opened and queued (02).
const QUEUE_BEFORE_END_MS: u64 = 30_000;
/// How often, while an item nears its end, what follows it is checked again: settings and
/// played marks may change, and a failed open is tried again.
const NEXT_RECHECK: Duration = Duration::from_secs(5);

/// After a read failure (a dropped network) the episode is reopened where it was heard, after
/// each of these waits in turn; then playback stops with the error (D53).
const RETRY_AFTER: [Duration; 3] = if cfg!(test) {
    [
        Duration::from_millis(50),
        Duration::from_millis(100),
        Duration::from_millis(150),
    ]
} else {
    [
        Duration::from_secs(2),
        Duration::from_secs(5),
        Duration::from_secs(15),
    ]
};
/// A reopened episode playing this long has recovered: a later failure starts afresh.
const RECOVERED_AFTER: Duration = Duration::from_secs(30);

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
    /// Its skip settings (10); the defaults if `None`.
    pub skip: Option<SkipSettings>,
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
    /// An item reopened after a read failure, or not (its thread): the reopen `token`.
    Reopened {
        token: u64,
        result: Result<Opened, String>,
    },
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
    SmartSkip(SmartSkip),
    /// The skip settings changed: read again for the entries held.
    RefreshSkip,
    /// An item's skip settings, read again (its thread).
    SkipSettingsFor {
        item: u64,
        settings: SkipSettings,
    },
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
        let control = Control::new(
            commands.clone(),
            make_sink,
            events,
            report,
            next,
            Arc::clone(&state),
            Arc::clone(&library_item),
        );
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
    /// Counted into single and double taps here (D22, D76) and resolved by smart skip (10).
    pub fn skip_input(&self, direction: SkipDirection) -> u64 {
        self.send(Command::Skip(direction))
    }

    /// Sets where smart skip gets silences and settings from. Not a control call: it
    /// takes no number.
    pub fn set_smart_skip(&self, smart: SmartSkip) {
        self.send_internal(Command::SmartSkip(smart));
    }

    /// The skip settings changed: the items held read theirs again (not a control call).
    pub fn skip_settings_changed(&self) {
        self.send_internal(Command::RefreshSkip);
    }

    fn send_internal(&self, command: Command) {
        let guard = self.commands.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = guard.1.send((INTERNAL, command));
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
pub(crate) fn notify(callback: impl FnOnce()) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback));
}

/// The fixed step for a press (when smart skip doesn't apply: while opening or reopening).
fn skip_step(direction: SkipDirection, settings: &SkipSettings) -> i64 {
    let ms = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
    match direction {
        SkipDirection::Back => -ms(settings.back_ms),
        SkipDirection::Forward => ms(settings.forward_ms),
    }
}

fn tick(active: bool) -> Duration {
    if active { TICK_ACTIVE } else { TICK_IDLE }
}

/// The engine's key for an entry (D52): unique per entry, minted by the control thread.
type Key = u64;

/// What an engine entry is to the app.
struct Entry {
    /// The app's item (an episode id for library items, or a debug file's id).
    item: u64,
    /// A library episode: its speed and position are reported.
    library: bool,
    /// Stops its source's waits (a stalled stream) when it's replaced.
    cancel: Cancel,
    duration_ms: Option<u64>,
    start_ms: u64,
    /// Its start skipped the intro (R15): "from start" is offered.
    skipped_intro: bool,
    skip: SkipSettings,
}

/// A load waiting for its opener.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is a separate thing the user asked for while it opened"
)]
struct Pending {
    token: u64,
    item_id: u64,
    library: bool,
    /// Where it starts; seeks and skips made while it opens move this.
    start_ms: u64,
    /// Whether it should play once open; play/pause while it opens set this.
    play: bool,
    /// A speed was set while it opened: that, not the opener's stored one, applies.
    speed_set: bool,
    /// The start is settled (asked for, or a seek while it opened): the opener's saved
    /// position doesn't apply.
    start_set: bool,
    /// Skips pressed while it opened, in order: fixed steps from wherever it starts, once
    /// its settings are known.
    skips: Vec<SkipDirection>,
    cancel: Cancel,
}

/// What should follow the current entry (R5), and where getting it stands. One at a time:
/// it's about `after`, and a new current entry starts a new one.
#[derive(Default)]
struct Want {
    after: Option<Key>,
    /// When the policy was last asked, and the number of that ask (only the latest counts).
    asked: Option<Instant>,
    ask: u64,
    /// Whether the policy has answered, and its answer (`None`: nothing follows).
    answered: bool,
    answer: Option<u64>,
    /// The item opening for it, and what stops its wait.
    opening: Option<(u64, Cancel)>,
    /// The revision of the last `set_next` for it: acted on again only once applied.
    request: u64,
    /// The entry set to follow (kept until the engine is done with it).
    key: Option<Key>,
    /// Paused while waiting at the boundary: nothing follows after all.
    given_up: bool,
}

/// Reopening an episode after a read failure (D53).
struct Retry {
    item: u64,
    /// Where it was heard (a seek or skip meanwhile moves this).
    ms: u64,
    duration_ms: Option<u64>,
    skip: SkipSettings,
    /// Attempts so far, and when the next is due (`None`: paused, until play).
    attempt: usize,
    due: Option<Instant>,
    /// The reopen running: its token, and what stops it.
    opening: Option<(u64, Cancel)>,
    error: String,
}

/// The control thread's state.
struct Control {
    /// For openers to send their result back.
    commands: Sender<(u64, Command)>,
    next_token: u64,
    pending: Option<Pending>,
    report: ReportListener,
    next: NextProvider,
    engine: Option<Engine>,
    make_sink: SinkFactory,
    /// Every entry the engine may still hold, by key.
    entries: HashMap<Key, Entry>,
    next_key: Key,
    /// The entry set as current by a load (its start isn't an auto-advance).
    loaded: Option<Key>,
    /// The engine's current entry as last seen.
    current: Option<Key>,
    /// The episode (loaded or opening) whose speed and position are reported, if any.
    library_item: Option<u64>,
    shared_item: Arc<Mutex<Option<u64>>>,
    want: Want,
    /// The latest position heard, and when a position was last reported.
    heard: Option<audio_engine::clock::Position>,
    last_saved: Instant,
    /// An entry that played to its end: its position stays saved at 0 (D50).
    finished: Option<Key>,
    /// The entry whose intro was skipped, to where, and since when it plays (06: "from
    /// start" for the first 10 s).
    skipped_intro: Option<(Key, u64, Option<Instant>)>,
    events: Arc<dyn AppEvents>,
    state: Arc<Mutex<PlayerState>>,
    last_sent: Option<PlayerState>,
    last_command: u64,
    /// Reopening the current episode after a read failure.
    retry: Option<Retry>,
    /// A reopened entry, the attempts that led to it, and since when it has been playing:
    /// a failure of it continues the count until it has played on a while.
    reopened: Option<(Key, usize, Option<Instant>)>,
    /// The speed asked for, kept for an engine created later.
    speed: f32,
    smart: Option<SmartSkip>,
    taps: TapCounter,
    /// When a skip last jumped forward to a silence (for the jump log).
    jumped: Option<Instant>,
}

impl Control {
    fn new(
        commands: Sender<(u64, Command)>,
        make_sink: SinkFactory,
        events: Arc<dyn AppEvents>,
        report: ReportListener,
        next: NextProvider,
        state: Arc<Mutex<PlayerState>>,
        shared_item: Arc<Mutex<Option<u64>>>,
    ) -> Self {
        Self {
            commands,
            next_token: 0,
            pending: None,
            report,
            next,
            engine: None,
            make_sink,
            entries: HashMap::new(),
            next_key: 0,
            loaded: None,
            current: None,
            library_item: None,
            shared_item,
            want: Want::default(),
            heard: None,
            last_saved: Instant::now(),
            finished: None,
            skipped_intro: None,
            events,
            state,
            last_sent: None,
            last_command: 0,
            speed: 1.0,
            retry: None,
            reopened: None,
            smart: None,
            taps: TapCounter::new(),
            jumped: None,
        }
    }

    fn run(mut self, rx: &Receiver<(u64, Command)>) {
        let mut next_tick = Instant::now();
        loop {
            let wait = next_tick.saturating_duration_since(Instant::now());
            match rx.recv_timeout(wait) {
                Ok((_, Command::Shutdown)) | Err(RecvTimeoutError::Disconnected) => {
                    // The engine stops here, off the caller's thread; waiting sources end.
                    self.save_position(true);
                    self.replace_all();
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
                self.replace_all();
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
                        .filter(|h| self.item_of(h.source) == Some(item_id))
                        .filter(|h| self.finished != Some(h.source))
                    {
                        Some(h) => (h.ms, true),
                        None => (0, false),
                    },
                };
                self.forget_heard();
                self.set_library_item(library.then_some(item_id));
                self.load_with(item_id, library, start, start_set, open, cancel);
            }
            Command::Opened { token, result } => self.opened(token, result),
            Command::NextIs { after, next, check } => self.next_is(after, next, check),
            Command::Reopened { token, result } => self.reopened(token, result),
            Command::NextOpened {
                after,
                item,
                result,
            } => self.next_opened(after, item, result),
            Command::Shutdown => {}
            Command::RecheckNext => self.want.asked = None,
            Command::SmartSkip(smart) => self.smart = Some(smart),
            Command::RefreshSkip => self.refresh_skip(),
            Command::SkipSettingsFor { item, settings } => {
                for entry in self.entries.values_mut().filter(|e| e.item == item) {
                    entry.skip = settings;
                }
            }
            // While an item opens, the controls are for it, not for the paused one before.
            Command::Play if self.pending.is_some() => self.with_pending(|p| p.play = true),
            Command::Pause if self.pending.is_some() => self.with_pending(|p| p.play = false),
            Command::SeekTo(ms) if self.pending.is_some() => self.with_pending(|p| {
                p.start_ms = ms;
                p.start_set = true;
                p.skips.clear();
            }),
            // Relative to wherever it will start (a resume point not known yet included).
            Command::Skip(direction) if self.pending.is_some() => {
                self.with_pending(|p| p.skips.push(direction));
            }
            Command::Play
            | Command::Pause
            | Command::SeekTo(_)
            | Command::Skip(_)
            | Command::SetSpeed(_) => self.control(&command),
        }
    }

    /// Play, pause, seek, skip and speed, with nothing opening: on the engine.
    fn control(&mut self, command: &Command) {
        if self.retry.is_some() {
            return self.control_retry(command);
        }
        match command {
            Command::Play => {
                if let Some(e) = self.engine(None) {
                    e.play();
                }
            }
            Command::Pause => {
                // Paused at the boundary: what follows doesn't start by itself after all.
                if self.waiting_at_end() {
                    self.want.given_up = true;
                    if let Some((_, cancel)) = self.want.opening.take() {
                        cancel.cancel();
                    }
                }
                self.with_engine(|e| {
                    e.pause();
                });
            }
            // A seek or skip moves on from the skipped intro: "from start" goes.
            &Command::SeekTo(ms) => {
                self.finished = None;
                self.skipped_intro = None;
                self.taps.reset();
                self.with_engine(|e| {
                    e.seek(ms);
                });
            }
            &Command::Skip(direction) => {
                self.finished = None;
                self.skipped_intro = None;
                self.smart_skip(direction);
            }
            &Command::SetSpeed(speed) => {
                self.speed = clamp_speed(speed);
                self.with_engine(|e| {
                    e.set_speed(speed);
                });
                self.with_pending(|p| p.speed_set = true);
                if let Some(item) = self.library_item {
                    (self.report)(Report::Speed {
                        item,
                        speed: self.speed,
                    });
                }
            }
            _ => {}
        }
    }

    /// A skip press with the current entry playing (10): counted into taps, and resolved
    /// to a silence or a fixed step. A double tap re-aims the single one before it (D76).
    fn smart_skip(&mut self, direction: SkipDirection) {
        let Some(e) = self.engine.as_mut() else {
            return;
        };
        let Some(pos) = e.skip_from() else {
            return;
        };
        let entry = e.update().current.and_then(|k| self.entries.get(&k));
        let item = entry.map(|e| e.item);
        let settings = entry.map_or_else(SkipSettings::default, |e| e.skip);
        let duration = entry.and_then(|e| e.duration_ms);
        let silences = item
            .zip(self.smart.as_ref())
            .and_then(|(item, smart)| (smart.silences)(item));
        let now = Instant::now();
        let (tap, from, single) = match self.taps.press(direction.into(), now, pos) {
            Press::Single => (Tap::Single, pos, None),
            Press::Double {
                origin_ms,
                single_ms,
            } => (Tap::Double, origin_ms, Some(single_ms)),
            Press::Ignored => return,
        };
        let landing = resolve_skip(
            from,
            direction.into(),
            tap,
            &settings,
            silences.as_deref().unwrap_or_default(),
            duration,
        );
        if tap == Tap::Single {
            self.taps.landed(landing.ms);
        }
        // A double tap landing where the single one did needn't seek again.
        if single != Some(landing.ms) {
            e.seek(landing.ms);
        }
        // Counted once: the back press right after the jump.
        let likely_over_skip = direction == SkipDirection::Back
            && self
                .jumped
                .take()
                .is_some_and(|at| now - at <= OVER_SKIP_WITHIN);
        if landing.silence.is_some() {
            notify(|| self.events.smart_skip_landed());
            if direction == SkipDirection::Forward {
                self.jumped = Some(now);
            }
        }
        if let Some(item) = item {
            (self.report)(Report::Jump(Jump {
                item,
                direction,
                double: tap == Tap::Double,
                from_ms: from,
                to_ms: landing.ms,
                smart: tap == Tap::Double || settings.smart_single,
                silence_ms: landing.silence.map(|s| s.end_ms - s.start_ms),
                likely_over_skip,
            }));
        }
    }

    /// Reads the skip settings again for every item held, each on a thread of its own.
    fn refresh_skip(&self) {
        let Some(smart) = &self.smart else {
            return;
        };
        let mut items: Vec<u64> = self.entries.values().map(|e| e.item).collect();
        items.sort_unstable();
        items.dedup();
        for item in items {
            let settings = Arc::clone(&smart.settings);
            let commands = self.commands.clone();
            // Not spawned: they stay as they were until the item opens again.
            let _ = thread::Builder::new()
                .name("podist-skip".into())
                .spawn(move || {
                    if let Some(settings) = settings(item) {
                        let _ =
                            commands.send((INTERNAL, Command::SkipSettingsFor { item, settings }));
                    }
                });
        }
    }

    fn item_of(&self, key: Key) -> Option<u64> {
        self.entries.get(&key).map(|e| e.item)
    }

    fn mint_key(&mut self) -> Key {
        self.next_key += 1;
        self.next_key
    }

    /// Reports where the library item stands, if it's the one heard (and not finished);
    /// while it's being reopened, where it will reopen.
    fn save_position(&mut self, stopped: bool) {
        if let Some(r) = &self.retry {
            self.last_saved = Instant::now();
            (self.report)(Report::Position {
                item: r.item,
                ms: r.ms,
                stopped,
                duration_ms: r.duration_ms,
            });
            return;
        }
        let Some(p) = self.heard else {
            return;
        };
        let Some(entry) = self.entries.get(&p.source) else {
            return;
        };
        if entry.library && self.library_item == Some(entry.item) && self.finished != Some(p.source)
        {
            self.last_saved = Instant::now();
            (self.report)(Report::Position {
                item: entry.item,
                ms: p.ms,
                stopped,
                duration_ms: entry.duration_ms,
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

    /// A load replaces everything: the load still opening, every entry and what was wanted
    /// next. Their sources stop waiting (a stalled stream would otherwise keep the decode
    /// thread from the new item); their failures, as entries no longer current, aren't
    /// reported.
    fn replace_all(&mut self) {
        self.taps.reset();
        self.jumped = None;
        self.stop_retry();
        self.reopened = None;
        if let Some(p) = self.pending.take() {
            p.cancel.cancel();
        }
        for (_, entry) in self.entries.drain() {
            entry.cancel.cancel();
        }
        self.reset_want(None);
        self.loaded = None;
    }

    /// What follows is now about `after` (a new current entry, or none): what was opening
    /// for the one before stops.
    fn reset_want(&mut self, after: Option<Key>) {
        if let Some((_, cancel)) = self.want.opening.take() {
            cancel.cancel();
        }
        self.want = Want {
            after,
            // Asks already out answer for the entry before: ignored.
            ask: self.want.ask,
            ..Want::default()
        };
    }

    fn load_with(
        &mut self,
        item_id: u64,
        library: bool,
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
        // The old entry goes quiet, and nothing follows it: also if this load fails to open.
        let old = self.current;
        self.replace_all();
        self.with_engine(|e| {
            e.pause();
            if let Some(old) = old {
                e.set_next(old, None);
            }
        });
        self.next_token += 1;
        let token = self.next_token;
        self.pending = Some(Pending {
            token,
            item_id,
            library,
            start_ms,
            play,
            speed_set: false,
            start_set,
            skips: Vec::new(),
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

    /// An opener's result: set as the current entry if it's still the load wanted.
    fn opened(&mut self, token: u64, result: Result<Opened, String>) {
        let Some(p) = self.pending.take_if(|p| p.token == token) else {
            return;
        };
        match result {
            Err(message) => notify(|| self.events.playback_error(Some(p.item_id), message)),
            Ok(Opened {
                decoder,
                speed,
                start_ms,
                skipped_intro,
                skip,
            }) => {
                let base = start_ms.filter(|_| !p.start_set).unwrap_or(p.start_ms);
                let skipped_intro = skipped_intro && !p.start_set;
                let skip = skip.unwrap_or_default();
                let start = p
                    .skips
                    .iter()
                    .fold(base, |at, &d| at.saturating_add_signed(skip_step(d, &skip)));
                if let Some(speed) = speed.filter(|_| !p.speed_set) {
                    // Before the load, so its first sample already plays at it.
                    self.speed = clamp_speed(speed);
                    self.with_engine(|e| {
                        e.set_speed(speed);
                    });
                }
                let key = self.set_current(p.item_id, p.library, p.cancel, decoder, start, skip);
                if skipped_intro {
                    self.skipped_intro = Some((key, base, None));
                }
                if p.library {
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
        match decoder {
            Ok(d) => {
                let skip = SkipSettings::default();
                self.set_current(
                    item_id,
                    false,
                    Cancel::default(),
                    Box::new(d),
                    start_ms,
                    skip,
                );
            }
            Err(message) => notify(|| self.events.playback_error(Some(item_id), message)),
        }
    }

    /// Registers an entry for `item` and sets it as the engine's current one.
    fn set_current(
        &mut self,
        item: u64,
        library: bool,
        cancel: Cancel,
        decoder: Box<dyn Decoder>,
        start_ms: u64,
        skip: SkipSettings,
    ) -> Key {
        let key = self.mint_key();
        self.entries.insert(
            key,
            Entry {
                item,
                library,
                cancel,
                duration_ms: decoder.duration_ms(),
                start_ms,
                skipped_intro: false,
                skip,
            },
        );
        self.loaded = Some(key);
        if let Some(e) = self.engine(Some(item)) {
            e.set_current(Item {
                id: key,
                decoder,
                start_ms,
            });
        }
        key
    }

    /// The current entry is a library one (playing on, not opening or being reopened): its
    /// key and episode.
    fn library_current(&self) -> Option<(Key, u64)> {
        let key = self.current?;
        let entry = self.entries.get(&key)?;
        (entry.library && self.pending.is_none() && self.retry.is_none())
            .then_some((key, entry.item))
    }

    /// Asks the policy what follows once the current entry nears its end (02: 30 s
    /// before), so it opens in time to follow without a gap; again every few seconds, and
    /// at once when told something changed. An entry of unknown duration is asked about at
    /// its end.
    fn check_next(&mut self, status: &Status) {
        let Some((key, item)) = self.library_current() else {
            return;
        };
        if self.want.given_up {
            return;
        }
        let duration = self.entries.get(&key).and_then(|e| e.duration_ms);
        let ms = status.position.filter(|p| p.source == key).map(|p| p.ms);
        let due = self
            .want
            .asked
            .is_none_or(|at| at.elapsed() >= NEXT_RECHECK);
        let wanted = match (duration, ms) {
            (Some(d), Some(ms)) => {
                status.state == State::Playing && d.saturating_sub(ms) < QUEUE_BEFORE_END_MS
            }
            (None, _) => status.state == State::Ended && !self.want.answered,
            _ => false,
        };
        if !wanted || !due {
            return;
        }
        self.want.asked = Some(Instant::now());
        self.want.ask += 1;
        let check = self.want.ask;
        let which = Arc::clone(&self.next.which);
        let commands = self.commands.clone();
        // Not spawned: asked again at the next check.
        let _ = thread::Builder::new()
            .name("podist-next".into())
            .spawn(move || {
                let next = which(item);
                let _ = commands.send((
                    INTERNAL,
                    Command::NextIs {
                        after: key,
                        next,
                        check,
                    },
                ));
            });
    }

    /// The policy's answer: acted on if it changed (opening what's wanted, or telling the
    /// engine nothing follows).
    fn next_is(&mut self, after: Key, next: Option<u64>, check: u64) {
        if self.want.after != Some(after) || check != self.want.ask || self.want.given_up {
            return;
        }
        if self.want.answered && self.want.answer == next {
            return;
        }
        self.want.answered = true;
        self.want.answer = next;
        if let Some((_, cancel)) = self.want.opening.take() {
            cancel.cancel();
        }
        // The entry set before isn't wanted: its source stops waiting (a stalled stream
        // would otherwise hold the decode thread, and with it the request below), unless
        // it's already the current one.
        if let Some(key) = self.want.key.take().filter(|&k| self.current != Some(k))
            && let Some(entry) = self.entries.remove(&key)
        {
            entry.cancel.cancel();
        }
        let Some(item) = next else {
            // Nothing follows: if the engine holds something after `after`, it goes.
            if let Some(e) = self.engine.as_mut() {
                self.want.request = e.set_next(after, None);
            }
            return;
        };
        let cancel = Cancel::default();
        self.want.opening = Some((item, cancel.clone()));
        let open = Arc::clone(&self.next.open);
        let commands = self.commands.clone();
        let spawned = thread::Builder::new()
            .name("podist-next".into())
            .spawn(move || {
                let result = open(item, None, cancel);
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
            // Asked and opened again at the next check.
            self.want.opening = None;
            self.want.answered = false;
        }
    }

    /// The item wanted next opened: set as what follows `after`. A failure is tried again
    /// at the next check, or, at the boundary, ends playback with the error.
    fn next_opened(&mut self, after: Key, item: u64, result: Result<Opened, String>) {
        if self.want.after != Some(after)
            || self.want.opening.as_ref().is_none_or(|&(i, _)| i != item)
        {
            return; // replaced or dropped meanwhile (its source was cancelled then)
        }
        let waiting = self.waiting_at_end();
        let Some((_, cancel)) = self.want.opening.take() else {
            return;
        };
        let opened = match result {
            Ok(opened) => opened,
            Err(message) => {
                cancel.cancel();
                // Forget the answer, so the next check opens it again.
                self.want.answered = false;
                if waiting {
                    self.want.given_up = true;
                    let current = self.item_of(after);
                    notify(|| self.events.playback_error(current, message));
                }
                return;
            }
        };
        let start = opened.start_ms.unwrap_or(0);
        let key = self.mint_key();
        self.entries.insert(
            key,
            Entry {
                item,
                library: true,
                cancel,
                duration_ms: opened.decoder.duration_ms(),
                start_ms: start,
                skipped_intro: opened.skipped_intro,
                skip: opened.skip.unwrap_or_default(),
            },
        );
        self.want.key = Some(key);
        if let Some(e) = self.engine.as_mut() {
            self.want.request = e.set_next(
                after,
                Some(Item {
                    id: key,
                    decoder: opened.decoder,
                    start_ms: start,
                }),
            );
        }
    }

    /// The current entry ended while what follows it is still being found or opened:
    /// shown as buffering at the boundary until it plays (02).
    fn waiting_at_end(&self) -> bool {
        self.current.is_some_and(|key| {
            self.finished == Some(key)
                && self.want.after == Some(key)
                && !self.want.given_up
                && (self.want.opening.is_some()
                    || !self.want.answered
                        && self
                            .entries
                            .get(&key)
                            .is_some_and(|e| e.duration_ms.is_none()))
        })
    }

    /// The engine's current entry changed to `key`: a next entry playing by itself is the
    /// library item now (R5).
    fn became_current(&mut self, key: Option<Key>) {
        self.current = key;
        self.taps.reset();
        self.jumped = None;
        self.reset_want(key);
        let Some(key) = key else {
            return;
        };
        if self.loaded == Some(key) {
            return; // a load: set up when it opened
        }
        let Some(entry) = self.entries.get(&key) else {
            return;
        };
        let (item, start, skipped) = (entry.item, entry.start_ms, entry.skipped_intro);
        self.skipped_intro = skipped.then_some((key, start, None));
        self.set_library_item(Some(item));
        (self.report)(Report::Played { item });
        let command = self.last_command;
        notify(|| self.events.item_advanced(item, start, command));
    }

    /// Drops entries the engine no longer holds: not current, next, heard or wanted.
    fn prune(&mut self, status: &Status) {
        let keep = [
            status.current,
            status.next,
            status.position.map(|p| p.source),
            self.loaded,
            self.heard.map(|h| h.source),
            self.want.key,
        ];
        self.entries.retain(|k, _| keep.contains(&Some(*k)));
    }

    fn to_state(&self, status: Status, session: Option<i32>) -> PlayerState {
        // Reopening after a read failure: buffering where it was (paused, if paused).
        if let Some(r) = &self.retry {
            return PlayerState {
                state: if r.due.is_some() {
                    PlaybackState::Buffering
                } else {
                    PlaybackState::Paused
                },
                item_id: Some(r.item),
                position_ms: Some(r.ms),
                duration_ms: r.duration_ms,
                speed: status.speed,
                audio_session_id: session,
                skipped_intro_ms: None,
                last_command: self.last_command,
                underruns: status.underruns,
                xruns: status.xruns,
                smart_single_tap: self
                    .entries
                    .values()
                    .find(|e| e.item == r.item)
                    .map(|e| e.skip.smart_single),
            };
        }
        let key = status.position.map(|p| p.source);
        let entry = key.and_then(|k| self.entries.get(&k));
        // Ended while what follows opens: buffering at the boundary (02).
        let state = if status.state == State::Ended && self.waiting_at_end() {
            PlaybackState::Buffering
        } else {
            status.state.into()
        };
        PlayerState {
            state,
            item_id: entry.map(|e| e.item),
            position_ms: status.position.map(|p| p.ms),
            duration_ms: entry.and_then(|e| e.duration_ms),
            speed: status.speed,
            audio_session_id: session,
            skipped_intro_ms: self
                .skipped_intro
                .and_then(|(k, at, _)| (key == Some(k)).then_some(at)),
            last_command: self.last_command,
            underruns: status.underruns,
            xruns: status.xruns,
            smart_single_tap: entry.map(|e| e.skip.smart_single),
        }
    }

    /// The current entry failed. A read failure of an episode (the network) is retried
    /// where it was heard (D53); anything else, or too many tries, ends playback with the
    /// error (02: never an end; the engine plays nothing after a failure).
    fn current_failed(&mut self, key: Key, error: String, read: bool) {
        let Some(entry) = self.entries.get(&key) else {
            return;
        };
        let (item, library, duration_ms, skip) =
            (entry.item, entry.library, entry.duration_ms, entry.skip);
        let attempt = self
            .reopened
            .filter(|&(k, ..)| k == key)
            .map_or(0, |(_, attempts, _)| attempts);
        if read && library && attempt < RETRY_AFTER.len() {
            let ms = self
                .heard
                .filter(|h| h.source == key)
                .map_or(entry.start_ms, |h| h.ms);
            self.retry = Some(Retry {
                item,
                ms,
                duration_ms,
                skip,
                attempt,
                due: Some(Instant::now() + RETRY_AFTER[attempt]),
                opening: None,
                error,
            });
            return;
        }
        self.with_engine(|e| {
            e.pause();
        });
        notify(|| self.events.playback_error(Some(item), error));
    }

    /// Starts a reopen once one is due.
    fn retry_now(&mut self) {
        let Some(r) = self.retry.as_mut() else {
            return;
        };
        if r.opening.is_some() || r.due.is_none_or(|due| Instant::now() < due) {
            return;
        }
        self.next_token += 1;
        let token = self.next_token;
        let cancel = Cancel::default();
        r.opening = Some((token, cancel.clone()));
        let (item, ms) = (r.item, r.ms);
        let open = Arc::clone(&self.next.open);
        let commands = self.commands.clone();
        let spawned = thread::Builder::new()
            .name("podist-reopen".into())
            .spawn(move || {
                let result = open(item, Some(ms), cancel);
                let _ = commands.send((INTERNAL, Command::Reopened { token, result }));
            });
        if spawned.is_err() {
            self.reopened(token, Err("can't start a thread".into()));
        }
    }

    /// A reopen's result: the episode is current again, where it was; or the next attempt
    /// waits, or playback stops with the error.
    fn reopened(&mut self, token: u64, result: Result<Opened, String>) {
        let Some(r) = self
            .retry
            .take_if(|r| r.opening.as_ref().is_some_and(|&(t, _)| t == token))
        else {
            return; // cancelled meanwhile (a pause, a newer reopen, a load)
        };
        let Some((_, cancel)) = r.opening.clone() else {
            return;
        };
        let attempt = r.attempt;
        match result {
            Ok(opened) => {
                let skip = opened.skip.unwrap_or(r.skip);
                let key = self.set_current(r.item, true, cancel, opened.decoder, r.ms, skip);
                self.reopened = Some((key, attempt + 1, None));
                self.with_engine(|e| {
                    e.play();
                });
            }
            Err(_) if attempt + 1 < RETRY_AFTER.len() => {
                self.retry = Some(Retry {
                    attempt: attempt + 1,
                    due: Some(Instant::now() + RETRY_AFTER[attempt + 1]),
                    opening: None,
                    ..r
                });
            }
            Err(_) => {
                self.with_engine(|e| {
                    e.pause();
                });
                let (item, error) = (r.item, r.error);
                notify(|| self.events.playback_error(Some(item), error));
            }
        }
    }

    /// Controls while reopening: pause holds it; play, a seek or a skip (moving where it
    /// reopens) tries at once, replacing a reopen under way; a speed applies as usual.
    fn control_retry(&mut self, command: &Command) {
        let Some(r) = self.retry.as_mut() else {
            return;
        };
        if matches!(
            command,
            Command::Pause | Command::Play | Command::SeekTo(_) | Command::Skip(_)
        ) && let Some((_, cancel)) = r.opening.take()
        {
            cancel.cancel();
        }
        match *command {
            Command::Pause => {
                r.due = None;
                self.with_engine(|e| {
                    e.pause();
                });
            }
            Command::Play => r.due = Some(Instant::now()),
            Command::SeekTo(ms) => {
                r.ms = ms;
                r.due = Some(Instant::now());
            }
            Command::Skip(direction) => {
                r.ms = r.ms.saturating_add_signed(skip_step(direction, &r.skip));
                r.due = Some(Instant::now());
            }
            Command::SetSpeed(speed) => {
                self.speed = clamp_speed(speed);
                self.with_engine(|e| {
                    e.set_speed(speed);
                });
                if let Some(item) = self.library_item {
                    (self.report)(Report::Speed {
                        item,
                        speed: self.speed,
                    });
                }
            }
            _ => {}
        }
    }

    fn stop_retry(&mut self) {
        if let Some((_, cancel)) = self.retry.take().and_then(|r| r.opening) {
            cancel.cancel();
        }
    }

    /// Handles what the engine reports since the last update: entries starting, ending,
    /// failing.
    fn engine_events(&mut self, events: Vec<EngineEvent>, current: Option<Key>) {
        for event in events {
            match event {
                // Finished: it starts over next time (D50; the played rule decides more, 03).
                // Its end position is never saved over that 0, until a seek or a new load.
                EngineEvent::Ended(key) => {
                    self.finished = Some(key);
                    if let Some(entry) = self.entries.get(&key).filter(|e| e.library) {
                        self.last_saved = Instant::now();
                        (self.report)(Report::Finished { item: entry.item });
                    }
                }
                // The current entry failed: an error, never an end (02); nothing follows it
                // (the engine plays nothing after a failure).
                EngineEvent::Failed { id, error, read }
                    if (Some(id) == current || Some(id) == self.current)
                        && self.entries.contains_key(&id) =>
                {
                    self.current_failed(id, error, read);
                }
                // The entry set to follow failed as it started (after the current one
                // ended): that one just ends, and says why.
                EngineEvent::Failed { id, error, .. }
                    if self.entries.contains_key(&id) && Some(id) != self.loaded =>
                {
                    let item = self.current.and_then(|k| self.item_of(k));
                    notify(|| self.events.playback_error(item, error));
                }
                // Starts are read from the status (its current entry); an entry already
                // replaced failing (its source cancelled by a load) is expected.
                EngineEvent::Started(_) | EngineEvent::Failed { .. } => {}
            }
        }
    }

    /// Updates the engine (its housekeeping included), follows what it reports, and
    /// publishes the state: to `Player::state` always, to Kotlin when `force`d, while
    /// playing or buffering, or on a change. Returns whether playback is active (playing or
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
        let events = e.take_events();
        self.engine_events(events, status.current);
        if status.current != self.current {
            self.became_current(status.current);
        }
        if let Some(p) = status.position {
            self.heard = Some(p);
        }
        self.retry_now();
        // A reopened episode that has played on a while (time playing, not buffering or
        // paused), or isn't current any more, has recovered.
        if self.retry.is_none()
            && let Some((key, _, since)) = self.reopened.as_mut()
        {
            if status.current != Some(*key) {
                self.reopened = None;
            } else if status.state == State::Playing {
                if since.get_or_insert_with(Instant::now).elapsed() >= RECOVERED_AFTER {
                    self.reopened = None;
                }
            } else {
                *since = None;
            }
        }
        // Acts on what follows only once the engine has applied the last request for it.
        if status.revision >= self.want.request {
            self.check_next(&status);
        }
        self.prune(&status);
        // "From start" is offered for the first 10 s after the skipped intro starts playing.
        if let Some((key, _, since)) = self.skipped_intro.as_mut() {
            let heard = status.position.is_some_and(|p| p.source == *key);
            if heard && status.state == State::Playing && since.is_none() {
                *since = Some(Instant::now());
            }
            if since.is_some_and(|t| t.elapsed() >= FROM_START_FOR) {
                self.skipped_intro = None;
            }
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
