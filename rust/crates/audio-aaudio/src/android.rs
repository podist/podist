// SPDX-License-Identifier: MIT
//! The Android implementation; see the crate docs.

use std::num::NonZeroI32;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audio_engine::sink::{
    PerformanceMode, RenderFn, SharingMode, Sink, SinkConfig, SinkError, SinkInfo,
};
use ndk::audio::{
    AudioCallbackResult, AudioContentType, AudioDirection, AudioFormat, AudioPerformanceMode,
    AudioSharingMode, AudioStream, AudioStreamBuilder, AudioUsage, Clockid, SessionId,
};

/// How often the stream's owner thread samples AAudio's timestamp (outside the callback:
/// `AAudioStream_getTimestamp` can take locks on the legacy path).
const TIMESTAMP_EVERY: Duration = Duration::from_millis(100);

/// `Shared::origin` before the first timestamp sample.
const NO_SAMPLE: i64 = i64::MIN;

fn backend(e: impl std::fmt::Display) -> SinkError {
    SinkError::Backend(e.to_string())
}

/// `CLOCK_MONOTONIC` now, in ns: the clock AAudio timestamps use.
fn monotonic_ns() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec; CLOCK_MONOTONIC always exists on Android.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts) };
    #[cfg_attr(
        target_pointer_width = "64",
        expect(
            clippy::useless_conversion,
            reason = "timespec fields are i32 on 32-bit ABIs"
        )
    )]
    let ns = i64::from(ts.tv_sec) * 1_000_000_000 + i64::from(ts.tv_nsec);
    ns
}

/// Closes a stream. The `ndk` crate unwraps the close result in `Drop`; a failed close
/// (e.g. after a disconnect) must not take the thread down.
fn close(stream: AudioStream) {
    let _ = catch_unwind(AssertUnwindSafe(|| drop(stream)));
}

#[derive(Debug, Default)]
struct Shared {
    /// Frames handed to the device so far (the callback counts them).
    rendered: AtomicU64,
    /// The latest timestamp sample as one value, so a reader can't mix two samples: the frame
    /// position extrapolated back to `epoch` (can be negative). `NO_SAMPLE` until the first.
    origin: AtomicI64,
    /// The highest value `presented_frames` has returned: it never goes backwards.
    reported: AtomicU64,
    /// Any error callback: the stream is dead and must be reopened.
    dead: AtomicBool,
    /// 0 until the first stream allocates one; then reused.
    session_id: AtomicI32,
    /// Xruns of the streams already closed, and of the running one (sampled with the
    /// timestamp).
    xruns_closed: AtomicU64,
    xruns_now: AtomicU64,
}

struct Running {
    stop: mpsc::Sender<()>,
    thread: JoinHandle<()>,
    epoch: Instant,
    rate: u32,
}

/// See the crate docs.
#[derive(Default)]
pub struct AAudioSink {
    config: SinkConfig,
    info: Option<SinkInfo>,
    shared: Arc<Shared>,
    running: Option<Running>,
}

impl std::fmt::Debug for AAudioSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AAudioSink")
            .field("info", &self.info)
            .field("running", &self.running.is_some())
            .finish_non_exhaustive()
    }
}

impl AAudioSink {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn builder(config: SinkConfig, session: Option<i32>) -> Result<AudioStreamBuilder, SinkError> {
        let performance = match config.performance {
            PerformanceMode::PowerSaving => AudioPerformanceMode::PowerSaving,
            PerformanceMode::None => AudioPerformanceMode::None,
            PerformanceMode::LowLatency => AudioPerformanceMode::LowLatency,
        };
        let sharing = match config.sharing {
            SharingMode::Shared => AudioSharingMode::Shared,
            SharingMode::Exclusive => AudioSharingMode::Exclusive,
        };
        // `None` allocates a session; an existing one is reused (R3: effects stay attached).
        let session = session.and_then(NonZeroI32::new).map(SessionId::Allocated);
        Ok(AudioStreamBuilder::new()
            .map_err(backend)?
            .direction(AudioDirection::Output)
            .format(AudioFormat::PCM_Float)
            .usage(AudioUsage::Media)
            .content_type(AudioContentType::Speech)
            .performance_mode(performance)
            .sharing_mode(sharing)
            .session_id(session))
    }

    /// The stream's format. Refuses anything but f32: the callback writes f32 samples into
    /// the buffer AAudio hands it, and AAudio may grant a different format than requested.
    fn info_of(stream: &AudioStream) -> Result<SinkInfo, SinkError> {
        if stream.format() != AudioFormat::PCM_Float {
            return Err(backend(format!("got {:?}, not f32", stream.format())));
        }
        let rate = u32::try_from(stream.sample_rate()).map_err(backend)?;
        let channels = u16::try_from(stream.channel_count()).map_err(backend)?;
        let session_id = match stream.session_id() {
            SessionId::Allocated(id) => Some(id.get()),
            SessionId::None => None,
        };
        Ok(SinkInfo {
            sample_rate: rate,
            channels,
            session_id,
        })
    }

    fn session(&self) -> Option<i32> {
        Some(self.shared.session_id.load(Ordering::Acquire)).filter(|&id| id != 0)
    }
}

/// What the stream's thread needs to open it.
#[derive(Clone, Copy)]
struct StreamSetup {
    config: SinkConfig,
    session: Option<i32>,
    info: SinkInfo,
    epoch: Instant,
}

/// Runs on the stream's own thread: opens, starts, samples timestamps, stops on request.
fn own_stream(
    setup: StreamSetup,
    mut render: Box<dyn RenderFn>,
    shared: &Arc<Shared>,
    ready: &mpsc::Sender<Result<(), SinkError>>,
    stopped: &mpsc::Receiver<()>,
) {
    let StreamSetup {
        config,
        session,
        info,
        epoch,
    } = setup;
    let channels = usize::from(info.channels);
    let on_data = Arc::clone(shared);
    let on_error = Arc::clone(shared);
    let opened = AAudioSink::builder(config, session).and_then(|b| {
        b.data_callback(Box::new(move |_stream, data, frames| {
            let Ok(frames) = usize::try_from(frames) else {
                return AudioCallbackResult::Continue;
            };
            // SAFETY: AAudio hands us a buffer of `frames` frames in the stream's format,
            // valid for this call; `info_of` verified that format is f32 with `channels`
            // per frame before the stream was started.
            let out =
                unsafe { std::slice::from_raw_parts_mut(data.cast::<f32>(), frames * channels) };
            render.render(out);
            on_data.rendered.fetch_add(frames as u64, Ordering::AcqRel);
            AudioCallbackResult::Continue
        }))
        .error_callback(Box::new(move |_stream, _error| {
            // Any error here ends the stream. Never reopen from this callback (02): flag
            // it for the engine's control side.
            on_error.dead.store(true, Ordering::Release);
        }))
        .open_stream()
        .map_err(backend)
    });
    let started = opened.and_then(|stream| {
        // It must match what `open` reported: the renderer was built for that format.
        match AAudioSink::info_of(&stream) {
            Ok(got) if got.sample_rate == info.sample_rate && got.channels == info.channels => {}
            Ok(got) => {
                close(stream);
                return Err(SinkError::FormatChanged(got));
            }
            Err(e) => {
                close(stream);
                return Err(e);
            }
        }
        match stream.request_start() {
            Ok(()) => Ok(stream),
            Err(e) => {
                close(stream);
                Err(backend(e))
            }
        }
    });
    let stream = match started {
        Ok(stream) => stream,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    // Until stop is requested (or the sink is gone).
    let rate = i128::from(info.sample_rate);
    while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(TIMESTAMP_EVERY) {
        if let Ok(ts) = stream.timestamp(Clockid::Monotonic) {
            // "Frame F is presented at monotonic time T" (T can be in the future), expressed
            // as the frame that would be at `epoch`: F - (T - epoch) × rate. Signed throughout.
            let now_since_epoch = i128::try_from(epoch.elapsed().as_nanos()).unwrap_or(i128::MAX);
            let t_since_epoch =
                now_since_epoch + i128::from(ts.time_nanoseconds) - i128::from(monotonic_ns());
            let origin = i128::from(ts.frame_position) - t_since_epoch * rate / 1_000_000_000;
            shared.origin.store(
                i64::try_from(origin).unwrap_or(NO_SAMPLE),
                Ordering::Release,
            );
        }
        // Negative is an error code: nothing counted.
        let xruns = u64::try_from(stream.x_run_count()).unwrap_or(0);
        shared.xruns_now.store(xruns, Ordering::Release);
    }
    let _ = stream.request_stop();
    let xruns = u64::try_from(stream.x_run_count()).unwrap_or(0);
    shared.xruns_closed.fetch_add(xruns, Ordering::AcqRel);
    shared.xruns_now.store(0, Ordering::Release);
    close(stream);
}

impl Sink for AAudioSink {
    fn open(&mut self, config: SinkConfig) -> Result<SinkInfo, SinkError> {
        // A running (possibly dead) stream would hold the device while the probe opens.
        self.stop()?;
        if let Some(id) = config.session_id {
            self.shared.session_id.store(id, Ordering::Release);
        }
        // Open a probe stream to learn the device format (and allocate the session), then
        // close it; `start` opens the real one with the callback (D34).
        // The probe gets a (never-called) data callback too, so AAudio routes it the same way
        // as the real stream (low-latency paths are only granted to callback streams).
        let stream = Self::builder(config, self.session())?
            .data_callback(Box::new(|_, _, _| AudioCallbackResult::Stop))
            .open_stream()
            .map_err(backend)?;
        let info = Self::info_of(&stream);
        close(stream);
        let info = info?;
        if let Some(id) = info.session_id {
            self.shared.session_id.store(id, Ordering::Release);
        }
        self.config = config;
        self.info = Some(info);
        Ok(info)
    }

    fn start(&mut self, render: Box<dyn RenderFn>) -> Result<(), SinkError> {
        let info = self.info.ok_or_else(|| backend("start before open"))?;
        self.stop()?;
        self.shared.rendered.store(0, Ordering::Release);
        self.shared.reported.store(0, Ordering::Release);
        self.shared.origin.store(NO_SAMPLE, Ordering::Release);
        self.shared.dead.store(false, Ordering::Release);
        let shared = Arc::clone(&self.shared);
        let config = self.config;
        let session = self.session();
        let epoch = Instant::now();
        let (stop, stopped) = mpsc::channel::<()>();
        let (ready, started) = mpsc::channel::<Result<(), SinkError>>();
        let thread = thread::Builder::new()
            .name("podist-aaudio".into())
            .spawn(move || {
                let setup = StreamSetup {
                    config,
                    session,
                    info,
                    epoch,
                };
                own_stream(setup, render, &shared, &ready, &stopped);
            })
            .map_err(backend)?;
        started
            .recv()
            .map_err(|_| backend("audio thread exited"))??;
        self.running = Some(Running {
            stop,
            thread,
            epoch,
            rate: info.sample_rate,
        });
        Ok(())
    }

    fn stop(&mut self) -> Result<(), SinkError> {
        if let Some(Running { stop, thread, .. }) = self.running.take() {
            let _ = stop.send(());
            thread
                .join()
                .map_err(|_| backend("audio thread panicked"))?;
        }
        Ok(())
    }

    /// The latest timestamp sample extrapolated to now, within what was rendered, never
    /// lower than a value returned before. 0 until AAudio gives a first timestamp (it may
    /// refuse for the first few hundred ms): better late than ahead.
    fn presented_frames(&self) -> Option<(u64, Instant)> {
        let running = self.running.as_ref()?;
        let now = running.epoch.elapsed();
        let origin = self.shared.origin.load(Ordering::Acquire);
        let estimate = if origin == NO_SAMPLE {
            0
        } else {
            let since = i128::try_from(now.as_nanos()).unwrap_or(i128::MAX);
            let frame = i128::from(origin) + since * i128::from(running.rate) / 1_000_000_000;
            u64::try_from(frame.max(0)).unwrap_or(u64::MAX)
        };
        let capped = estimate.min(self.shared.rendered.load(Ordering::Acquire));
        let previous = self.shared.reported.fetch_max(capped, Ordering::AcqRel);
        Some((previous.max(capped), running.epoch + now))
    }

    fn session_id(&self) -> Option<i32> {
        self.session()
    }

    fn xruns(&self) -> u64 {
        self.shared.xruns_closed.load(Ordering::Acquire)
            + self.shared.xruns_now.load(Ordering::Acquire)
    }

    fn is_disconnected(&self) -> bool {
        self.shared.dead.load(Ordering::Acquire)
    }
}

impl Drop for AAudioSink {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
