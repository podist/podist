// SPDX-License-Identifier: GPL-3.0-or-later
//! `podist-cli play`: plays files through the engine on the default output device, with
//! keys for the things M1 tests by ear (02, 07: pause, seek, speed, next).

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use audio_cpal::CpalSink;
use audio_engine::decode::{Decoder, SymphoniaDecoder};
use audio_engine::engine::{Engine, EngineConfig, EngineEvent, State, Status};
use audio_engine::pipeline::Item;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal;

/// Fixed skip steps (10: single tap back 15 s, forward 30 s).
const BACK_MS: u64 = 15_000;
const FORWARD_MS: u64 = 30_000;
const SPEED_STEP: f32 = 0.1;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    TogglePause,
    Back,
    Forward,
    Faster,
    Slower,
    Next,
    Quit,
}

pub const KEYS: &str = "space pause · ←/→ -15s/+30s · [/] or ↓/↑ speed · n next · q quit";

/// What a key press does, if anything.
#[must_use]
pub fn action_for(key: KeyEvent) -> Option<Action> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    match key.code {
        KeyCode::Char(' ') => Some(Action::TogglePause),
        KeyCode::Left => Some(Action::Back),
        KeyCode::Right => Some(Action::Forward),
        KeyCode::Up | KeyCode::Char(']') => Some(Action::Faster),
        KeyCode::Down | KeyCode::Char('[') => Some(Action::Slower),
        KeyCode::Char('n') => Some(Action::Next),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(Action::Quit),
        KeyCode::Char('q') | KeyCode::Esc => Some(Action::Quit),
        _ => None,
    }
}

/// `mm:ss`, or `h:mm:ss` from an hour.
#[must_use]
pub fn clock(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// One status line: state, position / duration, speed, file name.
#[must_use]
pub fn status_line(status: &Status, name: &str, duration_ms: Option<u64>) -> String {
    let state = match status.state {
        State::Idle => "…",
        State::Playing => "▶",
        State::Paused => "⏸",
        State::Buffering => "⋯",
        State::Ended => "■",
    };
    let pos = status
        .position
        .map_or_else(|| "--:--".into(), |p| clock(p.ms));
    let dur = duration_ms.map_or_else(|| "--:--".into(), clock);
    format!("{state} {pos} / {dur}  {:.1}x  {name}", status.speed)
}

fn open(path: &Path) -> Result<Box<dyn Decoder>, String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    SymphoniaDecoder::open(Box::new(file))
        .map(|d| Box::new(d) as Box<dyn Decoder>)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Opens every file first, so a bad path fails before any audio device is touched.
///
/// # Errors
/// The first file that can't be opened or decoded.
pub fn open_all(files: &[PathBuf]) -> Result<Vec<Box<dyn Decoder>>, String> {
    files.iter().map(|f| open(f)).collect()
}

/// Restores the terminal however `run` exits.
struct RawMode;

impl RawMode {
    fn enable() -> Result<Self, String> {
        terminal::enable_raw_mode().map_err(|e| e.to_string())?;
        Ok(Self)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

/// Plays `files` until the last one ends or the user quits.
///
/// # Errors
/// A message if a file can't be opened or there is no usable audio output.
pub fn run(files: &[PathBuf], speed: f32) -> Result<(), String> {
    let mut decoders: Vec<Option<Box<dyn Decoder>>> =
        open_all(files)?.into_iter().map(Some).collect();
    let durations: Vec<Option<u64>> = decoders
        .iter()
        .map(|d| d.as_ref().and_then(|d| d.duration_ms()))
        .collect();
    let names: Vec<String> = files
        .iter()
        .map(|f| {
            f.file_name().map_or_else(
                || f.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let mut engine = Engine::new(Box::new(CpalSink::new()), EngineConfig::default())
        .map_err(|e| e.to_string())?;
    let mut take = |i: usize| -> Option<Item> {
        let decoder = decoders.get_mut(i)?.take()?;
        Some(Item {
            id: i as u64,
            decoder,
            start_ms: 0,
        })
    };
    if let Some(first) = take(0) {
        engine.load(first);
    }
    if let Some(second) = take(1) {
        engine.queue_next(second);
    }
    engine.set_speed(speed);
    engine.play();

    println!("{KEYS}");
    let _raw = RawMode::enable()?;
    let mut current = 0usize;
    let mut out = std::io::stdout();
    loop {
        let status = engine.update();
        for event in engine.take_events() {
            match event {
                EngineEvent::Started(id) => {
                    current = usize::try_from(id).unwrap_or(0);
                    if let Some(next) = take(current + 1) {
                        engine.queue_next(next);
                    }
                }
                EngineEvent::Failed { id, error } => {
                    let name = usize::try_from(id).ok().and_then(|i| names.get(i));
                    print!("\r\n{}: {error}\r\n", name.map_or("?", String::as_str));
                }
                EngineEvent::Ended(_) => {}
            }
        }
        if status.state == State::Ended {
            print!("\r\n");
            return Ok(());
        }
        let line = status_line(&status, &names[current], durations[current]);
        print!("\r{line}\x1b[K");
        let _ = out.flush();

        if !event::poll(Duration::from_millis(250)).map_err(|e| e.to_string())? {
            continue;
        }
        let Event::Key(key) = event::read().map_err(|e| e.to_string())? else {
            continue;
        };
        let position = status.position.map_or(0, |p| p.ms);
        match action_for(key) {
            Some(Action::TogglePause) if status.state == State::Paused => engine.play(),
            Some(Action::TogglePause) => engine.pause(),
            Some(Action::Back) => engine.seek(position.saturating_sub(BACK_MS)),
            Some(Action::Forward) => engine.seek(position + FORWARD_MS),
            Some(Action::Faster) => engine.set_speed(status.speed + SPEED_STEP),
            Some(Action::Slower) => engine.set_speed(status.speed - SPEED_STEP),
            Some(Action::Next) => {
                if let Some(next) = take(current + 1) {
                    engine.load(next);
                    if let Some(after) = take(current + 2) {
                        engine.queue_next(after);
                    }
                }
            }
            Some(Action::Quit) => {
                print!("\r\n");
                return Ok(());
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use audio_engine::clock::Position;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn keys_map_to_actions() {
        assert_eq!(
            action_for(key(KeyCode::Char(' '))),
            Some(Action::TogglePause)
        );
        assert_eq!(action_for(key(KeyCode::Left)), Some(Action::Back));
        assert_eq!(action_for(key(KeyCode::Right)), Some(Action::Forward));
        assert_eq!(action_for(key(KeyCode::Char(']'))), Some(Action::Faster));
        assert_eq!(action_for(key(KeyCode::Up)), Some(Action::Faster));
        assert_eq!(action_for(key(KeyCode::Char('['))), Some(Action::Slower));
        assert_eq!(action_for(key(KeyCode::Down)), Some(Action::Slower));
        assert_eq!(action_for(key(KeyCode::Char('n'))), Some(Action::Next));
        assert_eq!(action_for(key(KeyCode::Char('q'))), Some(Action::Quit));
        assert_eq!(action_for(key(KeyCode::Esc)), Some(Action::Quit));
        assert_eq!(
            action_for(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some(Action::Quit)
        );
        assert_eq!(action_for(key(KeyCode::Char('x'))), None);
        let mut release = key(KeyCode::Char(' '));
        release.kind = KeyEventKind::Release;
        assert_eq!(action_for(release), None, "only presses act");
    }

    #[test]
    fn clock_formats() {
        assert_eq!(clock(0), "00:00");
        assert_eq!(clock(83_999), "01:23");
        assert_eq!(clock(3_725_000), "1:02:05");
    }

    #[test]
    fn status_lines() {
        let mut s = Status {
            state: State::Playing,
            position: Some(Position {
                source: 0,
                ms: 61_000,
            }),
            speed: 1.5,
            underruns: 0,
        };
        assert_eq!(
            status_line(&s, "ep.mp3", Some(3_600_000)),
            "▶ 01:01 / 1:00:00  1.5x  ep.mp3"
        );
        for (state, glyph) in [
            (State::Idle, "…"),
            (State::Paused, "⏸"),
            (State::Buffering, "⋯"),
            (State::Ended, "■"),
        ] {
            s.state = state;
            s.position = None;
            assert!(status_line(&s, "x", None).starts_with(&format!("{glyph} --:-- / --:--")));
        }
    }

    #[test]
    fn bad_files_fail_before_touching_audio() {
        let err = open_all(&["/nonexistent/x.mp3".into()]).err().unwrap();
        assert!(err.contains("/nonexistent/x.mp3"), "{err}");
        let not_audio = std::env::temp_dir().join("podist-cli-not-audio.txt");
        std::fs::write(&not_audio, b"hello").unwrap();
        let err = open_all(&[not_audio]).err().unwrap();
        assert!(err.contains("unsupported audio"), "{err}");
    }
}
