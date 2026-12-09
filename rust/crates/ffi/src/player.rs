// SPDX-License-Identifier: GPL-3.0-or-later
//! Playback for the app: the audio engine behind `App`, its state for Kotlin, and the skip
//! inputs (05). The engine is created on first use, so `App` works without an audio device.

use std::collections::HashMap;
use std::fs::File;
use std::sync::{Arc, Mutex, PoisonError};

use audio_engine::decode::{Decoder, SymphoniaDecoder};
use audio_engine::engine::{Engine, EngineConfig, EngineEvent, State, Status};
use audio_engine::pipeline::Item;
use audio_engine::sink::Sink;

use crate::AppError;

/// Fixed skip steps until smart skip (M8, 10): back 15 s, forward 30 s.
pub const BACK_MS: u64 = 15_000;
pub const FORWARD_MS: u64 = 30_000;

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SkipDirection {
    Back,
    Forward,
}

/// Callbacks into Kotlin. They arrive on Rust threads: Kotlin hops to the main looper
/// before touching Media3 or UI (01).
#[uniffi::export(with_foreign)]
pub trait AppEvents: Send + Sync {
    /// About 4 Hz while playing, and whenever the state changes otherwise.
    fn player_state(&self, state: PlayerState);
    /// An item stopped with an error (not an ending: 02).
    fn playback_error(&self, item_id: u64, message: String);
}

type SinkFactory = Box<dyn Fn() -> Box<dyn Sink> + Send + Sync>;

/// The engine, created on first use, plus what `PlayerState` needs beyond engine status.
pub struct Player {
    engine: Mutex<Option<Engine>>,
    make_sink: SinkFactory,
    durations: Mutex<HashMap<u64, u64>>,
    events: Arc<dyn AppEvents>,
    last_sent: Mutex<Option<PlayerState>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Player {
    pub fn new(make_sink: SinkFactory, events: Arc<dyn AppEvents>) -> Self {
        Self {
            engine: Mutex::new(None),
            make_sink,
            durations: Mutex::new(HashMap::new()),
            events,
            last_sent: Mutex::new(None),
        }
    }

    /// Runs `f` on the engine, creating it first if needed.
    fn with_engine<T>(&self, f: impl FnOnce(&mut Engine) -> T) -> Result<T, AppError> {
        let mut slot = lock(&self.engine);
        if slot.is_none() {
            let engine = Engine::new((self.make_sink)(), EngineConfig::default())
                .map_err(|e| AppError::Audio(e.to_string()))?;
            *slot = Some(engine);
        }
        // Just ensured above.
        slot.as_mut()
            .map(f)
            .ok_or_else(|| AppError::Internal("no engine".into()))
    }

    /// Opens `path` and plays it from `start_ms`, replacing whatever was playing.
    pub fn play_file(&self, path: &str, item_id: u64, start_ms: u64) -> Result<(), AppError> {
        let file = File::open(path).map_err(|e| AppError::Storage(format!("{path}: {e}")))?;
        let decoder: Box<dyn Decoder> = Box::new(
            SymphoniaDecoder::open(Box::new(file))
                .map_err(|e| AppError::Unsupported(e.to_string()))?,
        );
        if let Some(ms) = decoder.duration_ms() {
            lock(&self.durations).insert(item_id, ms);
        }
        self.with_engine(|e| {
            e.load(Item {
                id: item_id,
                decoder,
                start_ms,
            });
            e.play();
        })
    }

    pub fn play(&self) -> Result<(), AppError> {
        self.with_engine(Engine::play)
    }

    pub fn pause(&self) {
        if let Some(e) = lock(&self.engine).as_mut() {
            e.pause();
        }
    }

    pub fn seek_to(&self, ms: u64) {
        if let Some(e) = lock(&self.engine).as_mut() {
            e.seek(ms);
        }
    }

    /// One press of back/forward from any source (app, notification, headset, car: 05).
    /// Fixed steps for now; tap counting and smart skip come in M8 (D22).
    pub fn skip_input(&self, direction: SkipDirection) {
        if let Some(e) = lock(&self.engine).as_mut()
            && let Some(pos) = e.update().position
        {
            let target = match direction {
                SkipDirection::Back => pos.ms.saturating_sub(BACK_MS),
                SkipDirection::Forward => pos.ms.saturating_add(FORWARD_MS),
            };
            e.seek(target);
        }
    }

    pub fn set_speed(&self, speed: f32) {
        if let Some(e) = lock(&self.engine).as_mut() {
            e.set_speed(speed);
        }
    }

    /// The AAudio session, for the system EQ broadcast (R3, 05).
    pub fn audio_session_id(&self) -> Option<i32> {
        lock(&self.engine)
            .as_ref()
            .and_then(|e| e.sink_info().session_id)
    }

    /// Current state, without callbacks.
    pub fn state(&self) -> PlayerState {
        let status = lock(&self.engine).as_mut().map(Engine::update);
        self.to_state(status)
    }

    fn to_state(&self, status: Option<Status>) -> PlayerState {
        let Some(s) = status else {
            return PlayerState {
                state: PlaybackState::Idle,
                item_id: None,
                position_ms: None,
                duration_ms: None,
                speed: 1.0,
            };
        };
        let item_id = s.position.map(|p| p.source);
        PlayerState {
            state: s.state.into(),
            item_id,
            position_ms: s.position.map(|p| p.ms),
            duration_ms: item_id.and_then(|id| lock(&self.durations).get(&id).copied()),
            speed: s.speed,
        }
    }

    /// One tick of the ticker: engine housekeeping, events, and the state callback (every
    /// tick while playing, on change otherwise). Returns whether audio is playing, so the
    /// ticker can slow down when it isn't.
    pub fn tick(&self) -> bool {
        let (status, events) = {
            let mut slot = lock(&self.engine);
            let Some(e) = slot.as_mut() else {
                return false;
            };
            (e.update(), e.take_events())
        };
        for event in events {
            if let EngineEvent::Failed { id, error } = event {
                self.events.playback_error(id, error);
            }
        }
        let state = self.to_state(Some(status));
        let playing = state.state == PlaybackState::Playing;
        let mut last = lock(&self.last_sent);
        if playing || last.as_ref() != Some(&state) {
            *last = Some(state.clone());
            drop(last);
            self.events.player_state(state);
        }
        playing
    }
}
