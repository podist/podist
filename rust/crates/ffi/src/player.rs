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
    /// Playback failed: a file that can't be read or played, an item that stopped with an
    /// error (not an ending: 02), or no audio output. `item_id` is `None` when no item is
    /// to blame.
    fn playback_error(&self, item_id: Option<u64>, message: String);
}

pub type SinkFactory = Box<dyn Fn() -> Box<dyn Sink> + Send>;

enum Command {
    LoadFile {
        path: String,
        item_id: u64,
        start_ms: u64,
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
}

impl Player {
    /// Starts the control thread.
    ///
    /// # Errors
    /// If the thread can't be spawned.
    pub fn start(make_sink: SinkFactory, events: Arc<dyn AppEvents>) -> std::io::Result<Self> {
        let (commands, rx) = mpsc::channel();
        let state = Arc::new(Mutex::new(PlayerState::IDLE));
        let control = Control {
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

    /// The last published state.
    pub fn state(&self) -> PlayerState {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Calls into Kotlin. UniFFI turns an exception thrown by a callback without a `Result` into
/// a panic; caught here so a bug in a listener can't kill the player thread (and with it
/// every control).
fn notify(callback: impl FnOnce()) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback));
}

fn tick(active: bool) -> Duration {
    if active { TICK_ACTIVE } else { TICK_IDLE }
}

/// The control thread's state.
struct Control {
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
                Ok((number, command)) => {
                    self.handle(command);
                    self.last_command = number;
                    // Every call gets an answer at once (e.g. Playing right after play), and
                    // the tick rate follows the new state.
                    let active = self.publish(true);
                    next_tick = next_tick.min(Instant::now() + tick(active));
                }
                Err(RecvTimeoutError::Timeout) => {
                    let active = self.publish(false);
                    next_tick = Instant::now() + tick(active);
                }
                // `Player` dropped: the engine stops here, off the caller's thread.
                Err(RecvTimeoutError::Disconnected) => return,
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
            } => self.load_file(&path, item_id, start_ms),
            Command::Play => {
                if let Some(e) = self.engine(None) {
                    e.play();
                }
            }
            // The rest act only on an engine that exists: before the first playback there
            // is nothing to pause, seek or skip (a speed is kept for later).
            Command::Pause => self.with_engine(Engine::pause),
            Command::SeekTo(ms) => self.with_engine(|e| e.seek(ms)),
            Command::Skip(direction) => self.with_engine(|e| {
                e.skip_by(match direction {
                    SkipDirection::Back => -BACK_MS,
                    SkipDirection::Forward => FORWARD_MS,
                });
            }),
            Command::SetSpeed(speed) => {
                self.speed = clamp_speed(speed);
                self.with_engine(|e| e.set_speed(speed));
            }
        }
    }

    fn with_engine(&mut self, f: impl FnOnce(&mut Engine)) {
        if let Some(e) = self.engine.as_mut() {
            f(e);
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
        PlayerState {
            state: status.state.into(),
            item_id,
            position_ms: status.position.map(|p| p.ms),
            duration_ms: item_id.and_then(|id| self.durations.get(&id).copied()),
            speed: status.speed,
            audio_session_id: session,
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
        for event in e.take_events() {
            match event {
                EngineEvent::Started(id) => {
                    if let Some((loaded, duration)) = self.loaded.filter(|&(l, _)| l == id) {
                        self.loaded = None;
                        self.durations.clear();
                        if let Some(ms) = duration {
                            self.durations.insert(loaded, ms);
                        }
                    }
                }
                EngineEvent::Failed { id, error } => {
                    notify(|| self.events.playback_error(Some(id), error));
                }
                EngineEvent::Ended(_) => {}
            }
        }
        let state = self.to_state(status, session);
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
