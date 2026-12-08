// SPDX-License-Identifier: MIT
//! The Android implementation; see the crate docs.

use std::num::NonZeroI32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use audio_engine::sink::{
    PerformanceMode, RenderFn, SharingMode, Sink, SinkConfig, SinkError, SinkInfo,
};
use ndk::audio::{
    AudioCallbackResult, AudioContentType, AudioDirection, AudioError, AudioFormat,
    AudioPerformanceMode, AudioSharingMode, AudioStream, AudioStreamBuilder, AudioUsage, Clockid,
    SessionId,
};

fn backend(e: impl std::fmt::Display) -> SinkError {
    SinkError::Backend(e.to_string())
}

#[derive(Debug, Default)]
struct Shared {
    presented: AtomicU64,
    disconnected: AtomicBool,
    /// 0 until the first stream allocates one; then reused.
    session_id: AtomicI32,
}

struct Running {
    stop: mpsc::Sender<()>,
    thread: JoinHandle<()>,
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

    fn info_of(stream: &AudioStream) -> Result<SinkInfo, SinkError> {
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

impl Sink for AAudioSink {
    fn open(&mut self, config: SinkConfig) -> Result<SinkInfo, SinkError> {
        if let Some(id) = config.session_id {
            self.shared.session_id.store(id, Ordering::Release);
        }
        // Open a stream just to learn the device format (and allocate the session), then
        // close it; `start` opens the real one with the callback.
        let stream = Self::builder(config, self.session())?
            .open_stream()
            .map_err(backend)?;
        let info = Self::info_of(&stream)?;
        if let Some(id) = info.session_id {
            self.shared.session_id.store(id, Ordering::Release);
        }
        drop(stream);
        self.config = config;
        self.info = Some(info);
        Ok(info)
    }

    fn start(&mut self, mut render: Box<dyn RenderFn>) -> Result<(), SinkError> {
        let info = self.info.ok_or_else(|| backend("start before open"))?;
        self.stop()?;
        self.shared.presented.store(0, Ordering::Release);
        self.shared.disconnected.store(false, Ordering::Release);
        let shared = Arc::clone(&self.shared);
        let config = self.config;
        let session = self.session();
        let (stop, stopped) = mpsc::channel::<()>();
        let (ready, started) = mpsc::channel::<Result<(), SinkError>>();
        let thread = thread::Builder::new()
            .name("podist-aaudio".into())
            .spawn(move || {
                let channels = usize::from(info.channels);
                let on_data = Arc::clone(&shared);
                let on_error = Arc::clone(&shared);
                let stream = Self::builder(config, session).and_then(|b| {
                    b.data_callback(Box::new(move |stream, data, frames| {
                        let Ok(frames) = usize::try_from(frames) else {
                            return AudioCallbackResult::Continue;
                        };
                        // SAFETY: AAudio hands us a buffer of `frames` frames in the format
                        // we asked for (f32, `channels` per frame), valid for this call.
                        let out = unsafe {
                            std::slice::from_raw_parts_mut(data.cast::<f32>(), frames * channels)
                        };
                        render.render(out);
                        if let Ok(ts) = stream.timestamp(Clockid::Monotonic)
                            && let Ok(frame) = u64::try_from(ts.frame_position)
                        {
                            on_data.presented.fetch_max(frame, Ordering::AcqRel);
                        }
                        AudioCallbackResult::Continue
                    }))
                    .error_callback(Box::new(move |_stream, error| {
                        // Never reopen here (02): flag it for the engine's control side.
                        if matches!(error, AudioError::Disconnected) {
                            on_error.disconnected.store(true, Ordering::Release);
                        }
                    }))
                    .open_stream()
                    .map_err(backend)
                });
                let stream = stream.and_then(|s| {
                    // The real stream must match what `open` reported, or the renderer
                    // (built for that format) would misread the buffer.
                    match Self::info_of(&s) {
                        Ok(got)
                            if got.sample_rate == info.sample_rate
                                && got.channels == info.channels => {}
                        Ok(got) => return Err(backend(format!("format changed: {got:?}"))),
                        Err(e) => return Err(e),
                    }
                    s.request_start().map(|()| s).map_err(backend)
                });
                match stream {
                    Ok(stream) => {
                        let _ = ready.send(Ok(()));
                        let _ = stopped.recv();
                        let _ = stream.request_stop();
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = ready.send(Err(e));
                    }
                }
            })
            .map_err(backend)?;
        started
            .recv()
            .map_err(|_| backend("audio thread exited"))??;
        self.running = Some(Running { stop, thread });
        Ok(())
    }

    fn stop(&mut self) -> Result<(), SinkError> {
        if let Some(Running { stop, thread }) = self.running.take() {
            let _ = stop.send(());
            thread
                .join()
                .map_err(|_| backend("audio thread panicked"))?;
        }
        Ok(())
    }

    fn presented_frames(&self) -> Option<(u64, Instant)> {
        self.running.as_ref()?;
        Some((
            self.shared.presented.load(Ordering::Acquire),
            Instant::now(),
        ))
    }

    fn session_id(&self) -> Option<i32> {
        self.session()
    }

    fn is_disconnected(&self) -> bool {
        self.shared.disconnected.load(Ordering::Acquire)
    }
}

impl Drop for AAudioSink {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
