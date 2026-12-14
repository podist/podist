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
use audio_engine::pipeline::{Item, clamp_speed};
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

/// Opens every file once, so a bad path fails before any audio device is touched. Returns
/// each file's duration.
///
/// # Errors
/// The first file that can't be opened or decoded.
pub fn check_all(files: &[PathBuf]) -> Result<Vec<Option<u64>>, String> {
    files
        .iter()
        .map(|f| open(f).map(|d| d.duration_ms()))
        .collect()
}

/// What the player asks the engine to do with file `n` (an index into the list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Load(usize),
    /// File `n` follows file `after` (D52: the engine's keys are file indexes).
    Queue {
        after: usize,
        n: usize,
    },
}

/// Which file plays when. Pure, so it is tested without audio.
#[derive(Debug)]
pub struct Playlist {
    len: usize,
    current: usize,
    queued: Option<usize>,
}

impl Playlist {
    #[must_use]
    pub fn new(len: usize) -> Self {
        Self {
            len,
            current: 0,
            queued: None,
        }
    }

    #[must_use]
    pub fn current(&self) -> usize {
        self.current
    }

    fn queue(&mut self, after: usize, n: usize, steps: &mut Vec<Step>) {
        if n < self.len && self.queued != Some(n) {
            self.queued = Some(n);
            steps.push(Step::Queue { after, n });
        }
    }

    /// Load the first file, queue the second.
    pub fn start(&mut self) -> Vec<Step> {
        let mut steps = Vec::new();
        if self.len > 0 {
            steps.push(Step::Load(0));
            self.queue(0, 1, &mut steps);
        }
        steps
    }

    /// File `n` became audible: line up the one after it.
    pub fn started(&mut self, n: usize) -> Vec<Step> {
        self.current = n;
        let mut steps = Vec::new();
        self.queue(n, n + 1, &mut steps);
        steps
    }

    /// File `n` failed: the one after it must still play. The file playing failed: nothing
    /// follows a failure in the engine (02), so the next is loaded. A queued file failed to
    /// open: the next is queued after the one playing instead.
    pub fn failed(&mut self, n: usize) -> Vec<Step> {
        let mut steps = Vec::new();
        if n + 1 >= self.len {
            return steps;
        }
        if n == self.current {
            self.current = n + 1;
            self.queued = None;
            steps.push(Step::Load(n + 1));
            self.queue(n + 1, n + 2, &mut steps);
        } else {
            self.queue(self.current, n + 1, &mut steps);
        }
        steps
    }

    /// The user skipped to the next file.
    pub fn skip(&mut self) -> Vec<Step> {
        if self.current + 1 >= self.len {
            return Vec::new();
        }
        self.current += 1;
        self.queued = None;
        let mut steps = vec![Step::Load(self.current)];
        self.queue(self.current, self.current + 1, &mut steps);
        steps
    }
}

/// Restores the terminal however `run` exits.
struct RawMode;

impl RawMode {
    fn enable() -> Result<Self, String> {
        terminal::enable_raw_mode().map_err(|e| {
            format!("can't read keys from this terminal ({e}); run it in a terminal")
        })?;
        Ok(Self)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

/// Carries out playlist steps, opening each file fresh (a file deleted since the check
/// counts as failed and is skipped).
fn apply(engine: &mut Engine, playlist: &mut Playlist, files: &[PathBuf], mut steps: Vec<Step>) {
    while let Some(step) = steps.pop() {
        let n = match step {
            Step::Load(n) | Step::Queue { n, .. } => n,
        };
        match open(&files[n]) {
            Ok(decoder) => {
                let item = Item {
                    id: n as u64,
                    decoder,
                    start_ms: 0,
                };
                match step {
                    Step::Load(_) => engine.set_current(item),
                    Step::Queue { after, .. } => engine.set_next(after as u64, Some(item)),
                };
            }
            Err(e) => {
                print!("\r\n{e}\r\n");
                // Popped from the end: in reverse, so they run in order.
                steps.extend(playlist.failed(n).into_iter().rev());
            }
        }
    }
}

/// Carries out a key's action. Returns `false` to quit.
fn handle(
    action: Action,
    status: &Status,
    engine: &mut Engine,
    playlist: &mut Playlist,
    files: &[PathBuf],
) -> bool {
    let position = status.position.map(|p| p.ms);
    match action {
        Action::TogglePause if status.state == State::Paused => {
            engine.play();
        }
        Action::TogglePause => {
            engine.pause();
        }
        // Seeking needs a known position (none while starting or right after a skip).
        Action::Back => {
            if let Some(ms) = position {
                engine.seek(ms.saturating_sub(BACK_MS));
            }
        }
        Action::Forward => {
            if let Some(ms) = position {
                engine.seek(ms + FORWARD_MS);
            }
        }
        Action::Faster | Action::Slower => {
            let step = if action == Action::Faster {
                SPEED_STEP
            } else {
                -SPEED_STEP
            };
            let speed = clamp_speed(status.speed + step);
            // At a limit nothing changes; don't flush and refill for nothing.
            if (speed - status.speed).abs() > f32::EPSILON {
                engine.set_speed(speed);
            }
        }
        Action::Next => {
            let steps = playlist.skip();
            apply(engine, playlist, files, steps.into_iter().rev().collect());
        }
        Action::Quit => return false,
    }
    true
}

/// Plays `files` until the last one ends or the user quits.
///
/// # Errors
/// A message if a file can't be opened, the terminal can't deliver keys, or there is no
/// usable audio output.
pub fn run(files: &[PathBuf], speed: f32) -> Result<(), String> {
    let durations = check_all(files)?;
    let names: Vec<String> = files
        .iter()
        .map(|f| {
            f.file_name().map_or_else(
                || f.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        })
        .collect();
    println!("{KEYS}");
    // Before any audio starts: without a terminal for keys, fail first.
    let _raw = RawMode::enable()?;
    let mut engine = Engine::new(Box::new(CpalSink::new()), EngineConfig::default())
        .map_err(|e| e.to_string())?;
    let mut playlist = Playlist::new(files.len());
    let steps = playlist.start();
    // Steps are applied last-first; keep the load ahead of the queue.
    apply(
        &mut engine,
        &mut playlist,
        files,
        steps.into_iter().rev().collect(),
    );
    engine.set_speed(speed);
    engine.play();

    let mut out = std::io::stdout();
    loop {
        let status = engine.update();
        for event in engine.take_events() {
            let steps = match event {
                EngineEvent::Started(id) => playlist.started(usize::try_from(id).unwrap_or(0)),
                EngineEvent::Failed { id, error, .. } => {
                    let n = usize::try_from(id).unwrap_or(0);
                    print!(
                        "\r\n{}: {error}\r\n",
                        names.get(n).map_or("?", String::as_str)
                    );
                    playlist.failed(n)
                }
                EngineEvent::Ended(_) => Vec::new(),
            };
            apply(
                &mut engine,
                &mut playlist,
                files,
                steps.into_iter().rev().collect(),
            );
        }
        if status.state == State::Ended {
            print!("\r\n");
            return Ok(());
        }
        let n = playlist.current();
        print!("\r{}\x1b[K", status_line(&status, &names[n], durations[n]));
        let _ = out.flush();

        if !event::poll(Duration::from_millis(250)).map_err(|e| e.to_string())? {
            continue;
        }
        let Event::Key(key) = event::read().map_err(|e| e.to_string())? else {
            continue;
        };
        let Some(action) = action_for(key) else {
            continue;
        };
        if !handle(action, &status, &mut engine, &mut playlist, files) {
            print!("\r\n");
            return Ok(());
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
            revision: 1,
            current: Some(0),
            next: None,
            state: State::Playing,
            position: Some(Position {
                source: 0,
                ms: 61_000,
            }),
            speed: 1.5,
            underruns: 0,
            xruns: 0,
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
        let err = check_all(&["/nonexistent/x.mp3".into()]).err().unwrap();
        assert!(err.contains("/nonexistent/x.mp3"), "{err}");
        let not_audio = std::env::temp_dir().join("podist-cli-not-audio.txt");
        std::fs::write(&not_audio, b"hello").unwrap();
        let err = check_all(&[not_audio]).err().unwrap();
        assert!(err.contains("unsupported audio"), "{err}");
        let wav = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../audio-engine/tests/fixtures/tone_48k_mono.wav");
        assert_eq!(check_all(&[wav]).unwrap(), [Some(500)]);
    }

    #[test]
    fn playlist_runs_through_in_order() {
        let mut p = Playlist::new(3);
        assert_eq!(p.start(), [Step::Load(0), Step::Queue { after: 0, n: 1 }]);
        assert_eq!(p.started(0), [], "1 is already queued");
        assert_eq!(p.started(1), [Step::Queue { after: 1, n: 2 }]);
        assert_eq!(p.current(), 1);
        assert_eq!(p.started(2), [], "nothing after the last");
    }

    #[test]
    fn skipping_loads_the_next_and_queues_the_one_after() {
        let mut p = Playlist::new(3);
        p.start();
        assert_eq!(p.skip(), [Step::Load(1), Step::Queue { after: 1, n: 2 }]);
        assert_eq!(p.skip(), [Step::Load(2)]);
        assert_eq!(p.skip(), [], "no next after the last");
        assert_eq!(p.current(), 2);
    }

    #[test]
    fn a_failed_file_does_not_stop_the_playlist() {
        let mut p = Playlist::new(3);
        p.start();
        // File 1, queued behind file 0, fails to open: file 2 is queued behind file 0.
        assert_eq!(p.failed(1), [Step::Queue { after: 0, n: 2 }]);
        assert_eq!(p.current(), 0);
        // File 0, playing, fails: file 1 is loaded (nothing follows a failure in the
        // engine), file 2 queued behind it; the last one failing ends the list.
        let mut p = Playlist::new(3);
        p.start();
        assert_eq!(p.failed(0), [Step::Load(1), Step::Queue { after: 1, n: 2 }]);
        assert_eq!(p.current(), 1);
        assert_eq!(p.failed(2), []);
        assert_eq!(Playlist::new(0).start(), []);
    }
}
