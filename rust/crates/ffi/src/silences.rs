// SPDX-License-Identifier: GPL-3.0-or-later
//! Silence analysis for smart skip (10): one low-priority thread decodes each episode's
//! download file, or follows its `.part` while it streams (D26), and finds its silences.
//! What it has found so far is kept in memory for the player (it never waits on this); a
//! whole file's silences are stored in the library.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use podist_core::skip::{self, Silence};
use podist_core::stream::Cancel;
use tonearm::decode::Decoder;
use tonearm::silence::{LevelMeter, SilenceRules, find_silences};

/// What counts as silence (10). Runs from 300 ms are kept, the shortest minimum the
/// settings offer; `resolve_skip` passes over those shorter than the setting.
pub const RULES: SilenceRules = SilenceRules {
    below_reference_db: skip::SILENCE_BELOW_REFERENCE_DB,
    floor_dbfs: skip::SILENCE_FLOOR_DBFS,
    min_ms: skip::SILENCE_KEPT_MS,
};

/// How much newly analysed audio is published at a time while a file is analysed.
const PUBLISH_EVERY_MS: u64 = 30_000;

/// Episodes whose silences stay in memory: recent ones, and always the player's.
const KEEP: usize = 4;

/// The player's episodes (the one playing, the one after it): never dropped from memory.
const HELD: usize = 2;

/// Where the analysis gets episodes from, and keeps what it found (the library).
pub trait Store: Send + Sync {
    /// The silences already stored for the episode's current file, if any.
    fn stored(&self, episode: i64) -> Option<Vec<Silence>>;
    /// A decoder over the episode's file, or following its download (stopped by `cancel`).
    ///
    /// # Errors
    /// If it can't be opened.
    fn open(&self, episode: i64, cancel: Cancel) -> Result<Box<dyn Decoder>, String>;
    /// Stores all of a file's silences.
    fn store(&self, episode: i64, silences: &[Silence]);
}

/// An episode's silences as far as analysed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Analysis {
    pub silences: Arc<[Silence]>,
    pub analysed_ms: u64,
    /// The whole file was analysed.
    pub complete: bool,
}

#[derive(Default)]
struct State {
    /// Episodes to analyse, first first.
    queue: VecDeque<i64>,
    /// The episode being analysed, and what stops it.
    running: Option<(i64, Cancel)>,
    /// What is known, most recently published last.
    known: VecDeque<(i64, Arc<Analysis>)>,
    /// The player's episodes, most recent last.
    held: VecDeque<i64>,
    stopped: bool,
}

impl State {
    fn known(&self, episode: i64) -> Option<&Arc<Analysis>> {
        self.known
            .iter()
            .find(|(e, _)| *e == episode)
            .map(|(_, a)| a)
    }

    fn busy_with(&self, episode: i64) -> bool {
        self.running.as_ref().is_some_and(|(e, _)| *e == episode) || self.queue.contains(&episode)
    }

    fn hold(&mut self, episode: i64) {
        self.held.retain(|e| *e != episode);
        self.held.push_back(episode);
        while self.held.len() > HELD {
            self.held.pop_front();
        }
    }

    /// Whether `episode` is wholly known, for its current file: a whole analysis in memory
    /// that the store no longer has (`stored` false) was of a file since replaced or
    /// deleted, and is dropped.
    fn complete(&mut self, episode: i64, stored: bool) -> bool {
        if !self.known(episode).is_some_and(|a| a.complete) {
            return false;
        }
        if !stored {
            self.known.retain(|(e, _)| *e != episode);
        }
        stored
    }
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, episode: i64, analysis: Analysis) {
        let mut s = self.lock();
        // A whole file is the analysis's end: not running from here, in the same step, or
        // a `want`/`queue` that finds it stale in between would take it for still running
        // and skip it.
        if analysis.complete && s.running.as_ref().is_some_and(|(e, _)| *e == episode) {
            s.running = None;
        }
        s.known.retain(|(e, _)| *e != episode);
        s.known.push_back((episode, Arc::new(analysis)));
        // The oldest go, but never the player's.
        while s.known.len() > KEEP {
            let held = s.held.clone();
            let Some(i) = s.known.iter().position(|(e, _)| !held.contains(e)) else {
                break;
            };
            s.known.remove(i);
        }
        drop(s);
        self.changed.notify_all();
    }
}

/// The analysis thread's handle. Dropping it stops the thread.
pub struct Silences {
    shared: Arc<Shared>,
    store: Arc<dyn Store>,
}

impl Silences {
    /// Starts the analysis thread.
    ///
    /// # Errors
    /// If the thread can't be spawned.
    pub fn start(store: Arc<dyn Store>) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        let reader = Arc::clone(&store);
        thread::Builder::new()
            .name("podist-silence".into())
            .spawn(move || run(&worker, reader.as_ref()))?;
        Ok(Self { shared, store })
    }

    /// Whether the store has `episode`'s silences for its current file (a library read).
    fn stored(&self, episode: i64) -> bool {
        self.store.stored(episode).is_some()
    }

    /// The player opens `episode` to play it now: kept in memory while it's the player's,
    /// and analysed first, before anything queued and ahead of one running (which is
    /// queued again).
    pub fn want(&self, episode: i64) {
        let stored = self.stored(episode);
        let mut s = self.shared.lock();
        s.hold(episode);
        if s.complete(episode, stored) {
            return;
        }
        if s.running.as_ref().is_some_and(|(e, _)| *e == episode) {
            return;
        }
        s.queue.retain(|e| *e != episode);
        s.queue.push_front(episode);
        if let Some((other, cancel)) = s.running.clone() {
            cancel.cancel();
            if !s.queue.contains(&other) {
                s.queue.push_back(other);
            }
        }
        drop(s);
        self.shared.changed.notify_all();
    }

    /// The player opens `episode` to play next: kept in memory while it's the player's, and
    /// analysed when the thread is free (the one playing goes on first).
    pub fn prefetch(&self, episode: i64) {
        self.shared.lock().hold(episode);
        self.queue(episode);
    }

    /// `episode` has a file (a download finished): analysed when the thread is free, unless
    /// that file is already.
    pub fn queue(&self, episode: i64) {
        let stored = self.stored(episode);
        let mut s = self.shared.lock();
        if s.complete(episode, stored) || s.busy_with(episode) {
            return;
        }
        s.queue.push_back(episode);
        drop(s);
        self.shared.changed.notify_all();
    }

    /// What is known of `episode` now. Never waits.
    pub fn get(&self, episode: i64) -> Option<Arc<Analysis>> {
        self.shared.lock().known(episode).cloned()
    }

    /// Waits (up to `timeout`, or until `cancel`) until `episode` is analysed up to `ms`,
    /// or wholly, or its analysis stops; returns what is known then.
    pub fn wait_for(
        &self,
        episode: i64,
        ms: u64,
        timeout: Duration,
        cancel: &Cancel,
    ) -> Option<Arc<Analysis>> {
        let deadline = Instant::now() + timeout;
        let mut s = self.shared.lock();
        loop {
            let known = s.known(episode).cloned();
            let done = known
                .as_ref()
                .is_some_and(|a| a.complete || a.analysed_ms >= ms);
            let now = Instant::now();
            if done || !s.busy_with(episode) || cancel.is_cancelled() || now >= deadline {
                return known;
            }
            let slice = (deadline - now).min(Duration::from_millis(100));
            s = self
                .shared
                .changed
                .wait_timeout(s, slice)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for Silences {
    fn drop(&mut self) {
        let mut s = self.shared.lock();
        s.stopped = true;
        if let Some((_, cancel)) = &s.running {
            cancel.cancel();
        }
        drop(s);
        self.shared.changed.notify_all();
    }
}

fn run(shared: &Shared, store: &dyn Store) {
    lower_priority();
    loop {
        let (episode, cancel) = {
            let mut s = shared.lock();
            loop {
                if s.stopped {
                    return;
                }
                if let Some(e) = s.queue.pop_front() {
                    let cancel = Cancel::default();
                    s.running = Some((e, cancel.clone()));
                    break (e, cancel);
                }
                s = shared
                    .changed
                    .wait(s)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        analyse(shared, store, episode, &cancel);
        let mut s = shared.lock();
        s.running = None;
        drop(s);
        shared.changed.notify_all();
    }
}

/// The analysis yields to playback and the UI (10: a low-priority thread): nice 10 on
/// Android. Elsewhere (tests, the bindings build) it runs as it is.
fn lower_priority() {
    #[cfg(target_os = "android")]
    // SAFETY: plain syscalls on this thread's own id; a failure leaves the priority as is.
    unsafe {
        let _ = libc::setpriority(libc::PRIO_PROCESS, libc::gettid().cast_unsigned(), 10);
    }
}

fn to_silences(levels: &[i8], complete: bool) -> Arc<[Silence]> {
    find_silences(levels, &RULES, complete)
        .into_iter()
        .map(|s| Silence {
            start_ms: s.start_ms,
            end_ms: s.end_ms,
        })
        .collect()
}

/// Analyses one episode, publishing as it goes. A failure (or being stopped) keeps what was
/// found so far in memory; only a whole file is stored.
fn analyse(shared: &Shared, store: &dyn Store, episode: i64, cancel: &Cancel) {
    if let Some(silences) = store.stored(episode) {
        let analysis = Analysis {
            silences: silences.into(),
            analysed_ms: u64::MAX,
            complete: true,
        };
        return shared.publish(episode, analysis);
    }
    let Ok(mut decoder) = store.open(episode, cancel.clone()) else {
        return;
    };
    let mut meter = LevelMeter::new();
    let mut chunk = Vec::new();
    let mut published = 0;
    loop {
        if cancel.is_cancelled() {
            return;
        }
        match decoder.next_chunk(&mut chunk) {
            Ok(true) => meter.push(decoder.format(), &chunk),
            Ok(false) => break,
            Err(_) => return,
        }
        if meter.measured_ms() >= published + PUBLISH_EVERY_MS {
            published = meter.measured_ms();
            let analysis = Analysis {
                silences: to_silences(meter.levels(), false),
                analysed_ms: published,
                complete: false,
            };
            shared.publish(episode, analysis);
        }
    }
    let silences = to_silences(meter.levels(), true);
    store.store(episode, &silences);
    let analysis = Analysis {
        silences,
        analysed_ms: meter.measured_ms(),
        complete: true,
    };
    shared.publish(episode, analysis);
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use tonearm::decode::{DecodeError, Format};

    use super::*;

    /// A decoder of 10 ms frames of levels: speech (0.1) or silence (0.0), as given; it can
    /// wait at a frame until released, like a stream at its download's frontier.
    /// Opens (`true`) to let a waiting decoder go on.
    type Gate = Arc<(Mutex<bool>, Condvar)>;

    struct Frames {
        speech: Vec<bool>,
        at: usize,
        gate: Option<(usize, Gate)>,
        cancel: Cancel,
    }

    impl Decoder for Frames {
        fn format(&self) -> Format {
            Format {
                sample_rate: 8_000,
                channels: 1,
            }
        }
        fn duration_ms(&self) -> Option<u64> {
            None
        }
        fn next_chunk(&mut self, out: &mut Vec<f32>) -> Result<bool, DecodeError> {
            if let Some((at, gate)) = &self.gate
                && *at == self.at
            {
                let (open, cv) = &**gate;
                let mut g = open.lock().unwrap();
                while !*g {
                    if self.cancel.is_cancelled() {
                        return Err(DecodeError::Io(std::io::Error::other("stopped")));
                    }
                    g = cv.wait_timeout(g, Duration::from_millis(10)).unwrap().0;
                }
            }
            out.clear();
            let Some(&speech) = self.speech.get(self.at) else {
                return Ok(false);
            };
            self.at += 1;
            out.resize(80, if speech { 0.1 } else { 0.0 });
            Ok(true)
        }
        fn seek(&mut self, _: u64) -> Result<u64, DecodeError> {
            unreachable!()
        }
    }

    #[derive(Default)]
    struct Fake {
        files: HashMap<i64, Vec<bool>>,
        stored: Mutex<HashMap<i64, Vec<Silence>>>,
        opened: Mutex<Vec<i64>>,
        gate: Option<(i64, usize, Gate)>,
    }

    impl Store for Fake {
        fn stored(&self, episode: i64) -> Option<Vec<Silence>> {
            self.stored.lock().unwrap().get(&episode).cloned()
        }
        fn open(&self, episode: i64, cancel: Cancel) -> Result<Box<dyn Decoder>, String> {
            self.opened.lock().unwrap().push(episode);
            let speech = self.files.get(&episode).ok_or("no file")?.clone();
            let gate = self
                .gate
                .as_ref()
                .filter(|(e, ..)| *e == episode)
                .map(|(_, at, g)| (*at, Arc::clone(g)));
            Ok(Box::new(Frames {
                speech,
                at: 0,
                gate,
                cancel,
            }))
        }
        fn store(&self, episode: i64, silences: &[Silence]) {
            self.stored
                .lock()
                .unwrap()
                .insert(episode, silences.to_vec());
        }
    }

    /// Speech and silence runs, in seconds.
    fn file(runs: &[(bool, u64)]) -> Vec<bool> {
        runs.iter()
            .flat_map(|&(speech, s)| std::iter::repeat_n(speech, usize::try_from(s * 100).unwrap()))
            .collect()
    }

    const LONG: Duration = Duration::from_secs(5);

    #[test]
    fn a_wanted_episode_is_analysed_stored_and_kept() {
        let mut fake = Fake::default();
        fake.files
            .insert(1, file(&[(true, 10), (false, 1), (true, 10)]));
        let fake = Arc::new(fake);
        let s = Silences::start(Arc::clone(&fake) as Arc<dyn Store>).unwrap();
        s.want(1);
        let a = s.wait_for(1, u64::MAX, LONG, &Cancel::default()).unwrap();
        let found = [Silence {
            start_ms: 10_000,
            end_ms: 11_000,
        }];
        assert!(a.complete);
        assert_eq!(&*a.silences, &found);
        assert_eq!(fake.stored(1).as_deref(), Some(&found[..]));
        // Wanted again: known, not analysed again.
        s.want(1);
        s.queue(1);
        assert_eq!(s.get(1), Some(a));
        assert_eq!(*fake.opened.lock().unwrap(), [1]);
        // Stored already: read, not analysed.
        fake.store(2, &found);
        s.queue(2);
        assert!(s.wait_for(2, 0, LONG, &Cancel::default()).unwrap().complete);
        assert_eq!(*fake.opened.lock().unwrap(), [1]);
        // Can't be opened: nothing known, and waiting for it ends.
        s.want(3);
        assert_eq!(s.wait_for(3, 0, LONG, &Cancel::default()), None);
    }

    #[test]
    fn a_stream_publishes_as_it_goes_and_gives_way_to_the_player() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let mut fake = Fake {
            gate: Some((1, 6_100, Arc::clone(&gate))),
            ..Fake::default()
        };
        // Episode 1 waits at 61 s (its frontier) after a silence at 20 s.
        fake.files
            .insert(1, file(&[(true, 20), (false, 1), (true, 60)]));
        fake.files
            .insert(2, file(&[(true, 5), (false, 2), (true, 5)]));
        let fake = Arc::new(fake);
        let s = Silences::start(Arc::clone(&fake) as Arc<dyn Store>).unwrap();
        s.want(1);
        let part = s.wait_for(1, 60_000, LONG, &Cancel::default()).unwrap();
        assert!(!part.complete);
        assert_eq!(part.analysed_ms, 60_000);
        assert_eq!(part.silences.len(), 1);
        // Not there yet: waiting gives up at the timeout, or when cancelled.
        let short = Duration::from_millis(50);
        assert!(
            !s.wait_for(1, 90_000, short, &Cancel::default())
                .unwrap()
                .complete
        );
        let cancel = Cancel::default();
        cancel.cancel();
        assert!(s.wait_for(1, 90_000, LONG, &cancel).is_some());
        // The player wants another: it goes first; the one stopped goes back in the queue.
        s.want(2);
        assert!(
            s.wait_for(2, u64::MAX, LONG, &Cancel::default())
                .unwrap()
                .complete
        );
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        let whole = s.wait_for(1, u64::MAX, LONG, &Cancel::default()).unwrap();
        assert!(whole.complete);
        assert_eq!(*fake.opened.lock().unwrap(), [1, 2, 1]);
        assert!(fake.stored(1).is_some());
    }

    #[test]
    fn only_a_few_episodes_stay_in_memory_but_always_the_players() {
        let mut fake = Fake::default();
        for e in 0..8 {
            fake.files.insert(e, file(&[(true, 1)]));
        }
        let s = Silences::start(Arc::new(fake)).unwrap();
        // The player's two: playing (0) and next (1).
        s.want(0);
        s.prefetch(1);
        for e in 2..8 {
            s.queue(e);
        }
        assert!(s.wait_for(7, u64::MAX, LONG, &Cancel::default()).is_some());
        assert!(s.get(0).is_some() && s.get(1).is_some(), "held");
        assert!((2..6).all(|e| s.get(e).is_none()));
        assert!((6..8).all(|e| s.get(e).is_some()));
        drop(s);
    }

    #[test]
    fn a_replaced_file_is_analysed_again() {
        let mut fake = Fake::default();
        fake.files
            .insert(1, file(&[(true, 2), (false, 1), (true, 2)]));
        let fake = Arc::new(fake);
        let s = Silences::start(Arc::clone(&fake) as Arc<dyn Store>).unwrap();
        s.want(1);
        assert!(
            s.wait_for(1, u64::MAX, LONG, &Cancel::default())
                .unwrap()
                .complete
        );
        // Its download replaced (the store's silences are stale): opened again, analysed again.
        fake.stored.lock().unwrap().clear();
        s.want(1);
        assert!(
            s.wait_for(1, u64::MAX, LONG, &Cancel::default())
                .unwrap()
                .complete
        );
        fake.stored.lock().unwrap().clear();
        s.queue(1);
        assert!(
            s.wait_for(1, u64::MAX, LONG, &Cancel::default())
                .unwrap()
                .complete
        );
        assert_eq!(*fake.opened.lock().unwrap(), [1, 1, 1]);
    }

    #[test]
    fn the_next_episode_waits_for_the_one_playing() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let mut fake = Fake {
            gate: Some((1, 100, Arc::clone(&gate))),
            ..Fake::default()
        };
        fake.files.insert(1, file(&[(true, 2)]));
        fake.files.insert(2, file(&[(true, 1)]));
        let fake = Arc::new(fake);
        let s = Silences::start(Arc::clone(&fake) as Arc<dyn Store>).unwrap();
        s.want(1);
        s.prefetch(2);
        std::thread::sleep(Duration::from_millis(100));
        assert!(s.get(2).is_none(), "queued behind");
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        assert!(
            s.wait_for(2, u64::MAX, LONG, &Cancel::default())
                .unwrap()
                .complete
        );
        assert_eq!(*fake.opened.lock().unwrap(), [1, 2], "1 wasn't stopped");
    }
}
