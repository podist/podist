// SPDX-License-Identifier: MIT
//! A [`Sink`] without a device: renders on its own thread at real-time pace and discards the
//! output. For tests and headless runs (CI has no audio hardware).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::sink::{RenderFn, Sink, SinkConfig, SinkError, SinkInfo};

/// Callback period: 10 ms buffers.
const PERIOD: Duration = Duration::from_millis(10);

/// See the module docs.
#[derive(Debug)]
pub struct NullSink {
    info: SinkInfo,
    rendered: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl NullSink {
    /// A device that claims `sample_rate` × `channels`.
    #[must_use]
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        Self {
            info: SinkInfo {
                sample_rate,
                channels,
                session_id: None,
            },
            rendered: Arc::new(AtomicU64::new(0)),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }
}

impl Sink for NullSink {
    fn open(&mut self, _config: SinkConfig) -> Result<SinkInfo, SinkError> {
        Ok(self.info)
    }

    fn start(&mut self, mut render: Box<dyn RenderFn>) -> Result<(), SinkError> {
        self.stop()?;
        self.stop = Arc::new(AtomicBool::new(false));
        self.rendered = Arc::new(AtomicU64::new(0));
        let (stop, rendered) = (Arc::clone(&self.stop), Arc::clone(&self.rendered));
        let frames = (u64::from(self.info.sample_rate) * 10 / 1000).max(1);
        let mut buf =
            vec![0.0f32; usize::try_from(frames).unwrap_or(1) * usize::from(self.info.channels)];
        let thread = thread::Builder::new()
            .name("podist-null-sink".into())
            .spawn(move || {
                let start = Instant::now();
                let mut ticks = 0u32;
                while !stop.load(Ordering::Acquire) {
                    render.render(&mut buf);
                    rendered.fetch_add(frames, Ordering::AcqRel);
                    ticks += 1;
                    // Keep real-time pace without drifting.
                    let due = start + PERIOD * ticks;
                    thread::sleep(due.saturating_duration_since(Instant::now()));
                }
            })
            .map_err(|e| SinkError::Backend(e.to_string()))?;
        self.thread = Some(thread);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), SinkError> {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            t.join()
                .map_err(|_| SinkError::Backend("null sink thread panicked".into()))?;
        }
        Ok(())
    }

    fn presented_frames(&self) -> Option<(u64, Instant)> {
        self.thread.as_ref()?;
        Some((self.rendered.load(Ordering::Acquire), Instant::now()))
    }

    fn session_id(&self) -> Option<i32> {
        None
    }
}

impl Drop for NullSink {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Count(Arc<AtomicU64>);

    impl RenderFn for Count {
        fn render(&mut self, out: &mut [f32]) {
            self.0.fetch_add(out.len() as u64, Ordering::Relaxed);
        }
    }

    #[test]
    fn renders_in_real_time_until_stopped() {
        let mut sink = NullSink::new(48_000, 2);
        assert_eq!(
            sink.open(SinkConfig::default()).unwrap().sample_rate,
            48_000
        );
        assert_eq!(sink.presented_frames(), None);
        let samples = Arc::new(AtomicU64::new(0));
        sink.start(Box::new(Count(Arc::clone(&samples)))).unwrap();
        thread::sleep(Duration::from_millis(100));
        let (frames, _) = sink.presented_frames().unwrap();
        assert!(
            (2_400..=7_200).contains(&frames),
            "about 100 ms at 48 kHz: {frames}"
        );
        assert_eq!(
            samples.load(Ordering::Relaxed),
            frames * 2,
            "stereo samples"
        );
        sink.stop().unwrap();
        assert_eq!(sink.presented_frames(), None);
        assert_eq!(sink.session_id(), None);
    }
}
