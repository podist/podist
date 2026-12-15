// SPDX-License-Identifier: GPL-3.0-or-later
//! Streaming an episode while it downloads (02 Sources, D23): the downloader publishes how
//! far its `.part` file is written ([`Frontier`]), and [`PartFileSource`] reads behind that,
//! waiting when it catches up. The download is the only writer; the reader never fetches.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

/// What decoders read from; [`crate::library::Library::source`] returns one.
pub use symphonia_core::io::MediaSource;

/// How a download ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Complete,
    /// The message is safe to show to the user.
    Failed(String),
}

/// What a reader can know about a download at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrontierState {
    /// Changes whenever the file starts over from byte 0 (a different response, L1).
    pub generation: u64,
    /// Bytes on disk, readable now.
    pub written: u64,
    pub total: Option<u64>,
    pub end: Option<End>,
    /// Each open reader's position (its next byte), for pacing the download (D27);
    /// `None` until it first reads or seeks.
    reads: std::collections::BTreeMap<u64, Option<u64>>,
    next_reader: u64,
}

impl FrontierState {
    /// Readers open on the download.
    #[must_use]
    pub fn readers(&self) -> usize {
        self.reads.len()
    }

    /// The furthest position any reader has reached (`None` if none has read or sought).
    #[must_use]
    pub fn furthest_read(&self) -> Option<u64> {
        self.reads.values().flatten().max().copied()
    }
}

/// A download's progress, shared with readers.
#[derive(Debug, Default)]
pub struct Frontier {
    state: Mutex<FrontierState>,
    changed: Condvar,
}

/// How long a waiting read sleeps before checking for cancellation.
const WAIT_SLICE: Duration = Duration::from_millis(200);

impl Frontier {
    fn update(&self, f: impl FnOnce(&mut FrontierState)) {
        f(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner));
        self.changed.notify_all();
    }

    /// The file starts over from byte 0.
    pub fn restart(&self, total: Option<u64>) {
        self.update(|s| {
            s.generation += 1;
            s.written = 0;
            s.total = total;
            s.end = None;
        });
    }

    /// A download (re)starts: a previous one's ending no longer applies.
    pub fn begin(&self) {
        self.update(|s| s.end = None);
    }

    /// `written` bytes are on disk.
    pub fn progress(&self, written: u64) {
        self.update(|s| s.written = written);
    }

    /// The total length, once known (a resume learns it from the stored response).
    pub fn set_total(&self, total: Option<u64>) {
        self.update(|s| s.total = total.or(s.total));
    }

    fn with_state<T>(&self, f: impl FnOnce(&mut FrontierState) -> T) -> T {
        f(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// A reader opens; returns its id.
    fn open_reader(&self) -> u64 {
        self.with_state(|s| {
            let id = s.next_reader;
            s.next_reader += 1;
            s.reads.insert(id, None);
            id
        })
    }

    /// Reader `id` is at `pos`. Not `update`: waiting readers needn't wake for it.
    fn read_at(&self, id: u64, pos: u64) {
        self.with_state(|s| {
            if let Some(p) = s.reads.get_mut(&id) {
                *p = Some(pos);
            }
        });
    }

    fn close_reader(&self, id: u64) {
        self.with_state(|s| s.reads.remove(&id));
    }

    pub fn finish(&self, end: End) {
        self.update(|s| s.end = Some(end));
    }

    #[must_use]
    pub fn snapshot(&self) -> FrontierState {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The state once `ready` holds, or after `WAIT_SLICE` either way.
    fn wait(&self, ready: impl Fn(&FrontierState) -> bool) -> FrontierState {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (guard, _) = self
            .changed
            .wait_timeout_while(guard, WAIT_SLICE, |s| !ready(s))
            .unwrap_or_else(PoisonError::into_inner);
        guard.clone()
    }
}

/// Stops a [`PartFileSource`]'s waiting reads (the player moved on to another item).
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Reads an episode's `.part` file behind its download's [`Frontier`]. Reads wait while
/// the download catches up (the player shows that as buffering). A read fails if the
/// download fails, if the file starts over after this reader read from it (two responses
/// must never be mixed, L1), or if it's cancelled.
pub struct PartFileSource {
    part: PathBuf,
    /// The finished file, opened if the download completed before the first read.
    complete: PathBuf,
    file: Option<File>,
    frontier: Arc<Frontier>,
    /// The generation read from; adopted until the first byte is read.
    generation: Option<u64>,
    pos: u64,
    cancel: Cancel,
    /// Its id with the frontier, which tracks where each reader is (D27); `None` for a
    /// follower.
    reader: Option<u64>,
}

impl std::fmt::Debug for PartFileSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PartFileSource")
            .field("part", &self.part)
            .field("pos", &self.pos)
            .finish_non_exhaustive()
    }
}

impl PartFileSource {
    #[must_use]
    pub fn new(part: PathBuf, complete: PathBuf, frontier: Arc<Frontier>, cancel: Cancel) -> Self {
        let reader = Some(frontier.open_reader());
        Self {
            part,
            complete,
            file: None,
            frontier,
            generation: None,
            pos: 0,
            cancel,
            reader,
        }
    }

    /// A reader that follows the others (silence analysis, 10): it doesn't count for
    /// pacing, and a read that would wait while no other reader is open fails, as nobody
    /// is listening to the stream any more.
    #[must_use]
    pub fn follower(
        part: PathBuf,
        complete: PathBuf,
        frontier: Arc<Frontier>,
        cancel: Cancel,
    ) -> Self {
        Self {
            part,
            complete,
            file: None,
            frontier,
            generation: None,
            pos: 0,
            cancel,
            reader: None,
        }
    }

    fn read_at(&self, pos: u64) {
        if let Some(id) = self.reader {
            self.frontier.read_at(id, pos);
        }
    }

    fn file(&mut self) -> io::Result<&mut File> {
        if self.file.is_none() {
            // The download may have finished (and renamed the file) already.
            let file = File::open(&self.part).or_else(|_| File::open(&self.complete))?;
            self.file = Some(file);
        }
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("no file"))
    }
}

impl Read for PartFileSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.cancel.is_cancelled() {
                // Not `Interrupted`: symphonia retries those forever.
                return Err(io::Error::other("stopped"));
            }
            let pos = self.pos;
            let generation = self.generation;
            let follower = self.reader.is_none();
            let state = self.frontier.wait(|s| {
                generation.is_some_and(|g| g != s.generation)
                    || s.written > pos
                    || s.end.is_some()
                    || follower && s.readers() == 0
            });
            match generation {
                Some(g) if g != state.generation => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "the episode changed on the server",
                    ));
                }
                // Nothing read yet: whichever response fills the file now is the one.
                None if state.written > pos => self.generation = Some(state.generation),
                _ => {}
            }
            if pos < state.written {
                let available = usize::try_from(state.written - pos).unwrap_or(usize::MAX);
                let want = buf.len().min(available);
                let file = self.file()?;
                file.seek(SeekFrom::Start(pos))?;
                let n = file.read(&mut buf[..want])?;
                if n == 0 {
                    // Below the published length the file must have bytes: it was emptied
                    // for a restart. Never an end of stream (that would end the episode).
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "the episode changed on the server",
                    ));
                }
                self.pos += n as u64;
                self.read_at(self.pos);
                return Ok(n);
            }
            match state.end {
                Some(End::Complete) => return Ok(0),
                Some(End::Failed(message)) => return Err(io::Error::other(message)),
                None if follower && state.readers() == 0 => {
                    return Err(io::Error::other("nobody is listening"));
                }
                None => {}
            }
        }
    }
}

impl Seek for PartFileSource {
    /// Moves the read position; reads past the frontier wait for the download.
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self
                .frontier
                .snapshot()
                .total
                .and_then(|t| t.checked_add_signed(d)),
        };
        let target =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad seek"))?;
        self.pos = target;
        self.read_at(target);
        Ok(target)
    }
}

impl Drop for PartFileSource {
    fn drop(&mut self) {
        if let Some(id) = self.reader {
            self.frontier.close_reader(id);
        }
    }
}

impl MediaSource for PartFileSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.frontier.snapshot().total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("podist-stream-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A source over `dir/x.part`, with the frontier for a test "download" to drive.
    fn source(d: &std::path::Path) -> (PartFileSource, Arc<Frontier>, Cancel) {
        let frontier = Arc::new(Frontier::default());
        let cancel = Cancel::default();
        let src = PartFileSource::new(
            d.join("x.part"),
            d.join("x.mp3"),
            Arc::clone(&frontier),
            cancel.clone(),
        );
        (src, frontier, cancel)
    }

    #[test]
    fn pacing_follows_the_furthest_reader() {
        let d = dir("readers");
        let (mut a, frontier, _) = source(&d);
        std::fs::write(d.join("x.part"), b"abcd").unwrap();
        frontier.progress(4);
        assert_eq!(frontier.snapshot().furthest_read(), None, "not read yet");
        let mut buf = [0; 3];
        a.read_exact(&mut buf).unwrap();
        // A second reader opens behind it: it doesn't pull the pacing back to 0.
        let b = PartFileSource::new(
            d.join("x.part"),
            d.join("x.mp3"),
            Arc::clone(&frontier),
            Cancel::default(),
        );
        let state = frontier.snapshot();
        assert_eq!((state.readers(), state.furthest_read()), (2, Some(3)));
        drop(a);
        let state = frontier.snapshot();
        assert_eq!((state.readers(), state.furthest_read()), (1, None));
        drop(b);
        assert_eq!(frontier.snapshot().readers(), 0);
    }

    #[test]
    fn a_follower_isnt_paced_for_and_stops_when_nobody_listens() {
        let d = dir("follower");
        let (mut player, frontier, _) = source(&d);
        let mut follower = PartFileSource::follower(
            d.join("x.part"),
            d.join("x.mp3"),
            Arc::clone(&frontier),
            Cancel::default(),
        );
        std::fs::write(d.join("x.part"), b"abcd").unwrap();
        frontier.progress(4);
        let mut buf = [0; 4];
        follower.read_exact(&mut buf).unwrap();
        follower.seek(SeekFrom::Start(4)).unwrap();
        let state = frontier.snapshot();
        assert_eq!(
            (state.readers(), state.furthest_read()),
            (1, None),
            "not counted"
        );
        player.read_exact(&mut buf[..1]).unwrap();
        // At the frontier with the player still open: it waits, like any reader.
        let waiting = std::thread::spawn(move || {
            let mut b = [0; 1];
            follower.read(&mut b).map_err(|e| e.to_string())
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished());
        drop(player);
        assert_eq!(waiting.join().unwrap(), Err("nobody is listening".into()));
        drop(follower_after_end(&d, &frontier));
    }

    /// A follower of a finished download reads to its end.
    fn follower_after_end(d: &std::path::Path, frontier: &Arc<Frontier>) -> PartFileSource {
        frontier.finish(End::Complete);
        let mut f = PartFileSource::follower(
            d.join("x.part"),
            d.join("x.mp3"),
            Arc::clone(frontier),
            Cancel::default(),
        );
        let mut all = Vec::new();
        f.read_to_end(&mut all).unwrap();
        assert_eq!(all, b"abcd");
        f
    }

    #[test]
    fn reads_behind_the_frontier_and_waits_at_it() {
        let d = dir("behind");
        let (mut src, frontier, _) = source(&d);
        let part = d.join("x.part");
        let writer = {
            let frontier = Arc::clone(&frontier);
            std::thread::spawn(move || {
                frontier.restart(Some(11));
                std::fs::write(&part, b"hello").unwrap();
                frontier.progress(5);
                std::thread::sleep(Duration::from_millis(50));
                std::fs::write(&part, b"hello world").unwrap();
                frontier.progress(11);
                frontier.finish(End::Complete);
            })
        };
        let mut out = Vec::new();
        src.read_to_end(&mut out).unwrap();
        writer.join().unwrap();
        assert_eq!(out, b"hello world");
        assert_eq!(src.byte_len(), Some(11));
        assert!(src.is_seekable());
    }

    #[test]
    fn a_restart_after_reading_is_an_error_not_a_splice() {
        let d = dir("restart");
        let (mut src, frontier, _) = source(&d);
        frontier.restart(None);
        std::fs::write(d.join("x.part"), b"old!").unwrap();
        frontier.progress(4);
        let mut buf = [0u8; 2];
        assert_eq!(src.read(&mut buf).unwrap(), 2);
        frontier.restart(None); // a different response now fills the file
        let err = src.read(&mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_file_emptied_under_the_frontier_is_an_error_not_an_end() {
        let d = dir("emptied");
        let (mut src, frontier, _) = source(&d);
        frontier.restart(None);
        std::fs::write(d.join("x.part"), b"").unwrap(); // emptied before readers heard
        frontier.progress(4);
        let err = src.read(&mut [0u8; 4]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_restart_before_the_first_read_is_adopted() {
        let d = dir("adopt");
        let (mut src, frontier, _) = source(&d);
        frontier.restart(None);
        frontier.restart(Some(3));
        std::fs::write(d.join("x.part"), b"new").unwrap();
        frontier.progress(3);
        frontier.finish(End::Complete);
        let mut out = Vec::new();
        src.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"new");
    }

    #[test]
    fn failure_and_cancel_end_waiting_reads() {
        let d = dir("fail");
        let (mut src, frontier, cancel) = source(&d);
        frontier.finish(End::Failed("network error".into()));
        let err = src.read(&mut [0u8; 4]).unwrap_err();
        assert_eq!(err.to_string(), "network error");

        let (mut src, _frontier, cancel2) = source(&d);
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            cancel2.cancel();
        });
        let err = src.read(&mut [0u8; 4]).unwrap_err();
        stopper.join().unwrap();
        assert_eq!(err.to_string(), "stopped");
        drop(cancel);
    }

    #[test]
    fn seeks_and_the_finished_file() {
        let d = dir("seek");
        let (mut src, frontier, _) = source(&d);
        // Finished and renamed before the reader opened anything.
        std::fs::write(d.join("x.mp3"), b"0123456789").unwrap();
        frontier.restart(Some(10));
        frontier.progress(10);
        frontier.finish(End::Complete);
        assert_eq!(src.seek(SeekFrom::End(-3)).unwrap(), 7);
        let mut buf = [0u8; 8];
        let n = src.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"789");
        assert_eq!(src.seek(SeekFrom::Current(-5)).unwrap(), 5);
        assert_eq!(src.seek(SeekFrom::Start(2)).unwrap(), 2);
        assert!(src.seek(SeekFrom::Current(-9)).is_err());
        assert_eq!(src.read(&mut []).unwrap(), 0);
        assert!(format!("{src:?}").contains("PartFileSource"));
    }

    #[test]
    fn a_seek_from_the_end_needs_the_total() {
        let d = dir("nototal");
        let (mut src, frontier, _) = source(&d);
        frontier.set_total(None);
        assert!(src.seek(SeekFrom::End(0)).is_err());
        frontier.set_total(Some(4));
        assert_eq!(src.seek(SeekFrom::End(0)).unwrap(), 4);
    }
}
