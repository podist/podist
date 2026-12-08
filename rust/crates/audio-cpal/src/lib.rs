// SPDX-License-Identifier: MIT
//! cpal `Sink` for `audio-engine`, for desktop development and testing.
//!
//! Opens the default output device in its native format, as `f32` (devices without an f32
//! format aren't supported yet). A `cpal::Stream` isn't `Send` on every platform, so the
//! stream lives on its own thread for as long as it runs. The callback reports output latency
//! from cpal's playback timestamps, which gives the presented-frame count the engine's
//! timeline needs.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use audio_engine::sink::{RenderFn, Sink, SinkConfig, SinkError, SinkInfo};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};

/// The default output device and its stream config, as `f32`.
fn pick_device() -> Result<(cpal::Device, StreamConfig), SinkError> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or(SinkError::NoDevice)?;
    let config = pick_config(&device)?;
    Ok((device, config))
}

fn pick_config(device: &cpal::Device) -> Result<StreamConfig, SinkError> {
    let default = device
        .default_output_config()
        .map_err(|e| SinkError::Backend(e.to_string()))?;
    if default.sample_format() == SampleFormat::F32 {
        return Ok(default.config());
    }
    // Not f32 by default: look for an f32 config at the same rate and channel count.
    let rate = default.sample_rate();
    device
        .supported_output_configs()
        .map_err(|e| SinkError::Backend(e.to_string()))?
        .find(|c| {
            c.sample_format() == SampleFormat::F32
                && c.channels() == default.channels()
                && c.min_sample_rate() <= rate
                && rate <= c.max_sample_rate()
        })
        .map(|c| c.with_sample_rate(rate).config())
        .ok_or_else(|| SinkError::Backend("device has no f32 output format".into()))
}

/// Frames of `latency` at `rate`.
fn latency_frames(latency: std::time::Duration, rate: u32) -> u64 {
    let nanos = latency.as_nanos() * u128::from(rate) / 1_000_000_000;
    u64::try_from(nanos).unwrap_or(u64::MAX)
}

#[derive(Debug, Default)]
struct Counters {
    rendered: AtomicU64,
    /// Device frames heard so far. Only ever increases: a latency jump (a route change,
    /// timestamp jitter) must not move it back, or the engine's timeline loses its place.
    presented: AtomicU64,
}

struct Running {
    stop: mpsc::Sender<()>,
    thread: JoinHandle<()>,
}

/// See the crate docs.
#[derive(Default)]
pub struct CpalSink {
    /// The device and format `open` chose; `start` uses the same ones.
    device: Option<(cpal::Device, StreamConfig)>,
    counters: Arc<Counters>,
    running: Option<Running>,
}

impl std::fmt::Debug for CpalSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CpalSink")
            .field("config", &self.device.as_ref().map(|(_, c)| c))
            .field("running", &self.running.is_some())
            .finish_non_exhaustive()
    }
}

impl CpalSink {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl Sink for CpalSink {
    fn open(&mut self, _config: SinkConfig) -> Result<SinkInfo, SinkError> {
        let (device, config) = pick_device()?;
        let info = SinkInfo {
            sample_rate: config.sample_rate,
            channels: config.channels,
            session_id: None,
        };
        self.device = Some((device, config));
        Ok(info)
    }

    fn start(&mut self, mut render: Box<dyn RenderFn>) -> Result<(), SinkError> {
        let (device, config) = self
            .device
            .clone()
            .ok_or_else(|| SinkError::Backend("start before open".into()))?;
        self.stop()?;
        self.counters = Arc::new(Counters::default());
        let counters = Arc::clone(&self.counters);
        let (stop, stopped) = mpsc::channel::<()>();
        let (ready, started) = mpsc::channel::<Result<(), SinkError>>();
        let thread = thread::Builder::new()
            .name("podist-cpal".into())
            .spawn(move || {
                let channels = u64::from(config.channels);
                let rate = config.sample_rate;
                let stream = device
                    .build_output_stream(
                        config,
                        move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                            render.render(data);
                            // Frames before this buffer, minus the time until this buffer
                            // starts playing, have been heard.
                            let before = counters
                                .rendered
                                .fetch_add(data.len() as u64 / channels, Ordering::AcqRel);
                            let ts = info.timestamp();
                            let latency =
                                latency_frames(ts.playback.duration_since(ts.callback), rate);
                            counters
                                .presented
                                .fetch_max(before.saturating_sub(latency), Ordering::AcqRel);
                        },
                        // Route changes and device loss surface here; M2's AAudio sink handles
                        // them. On desktop, playback just stops.
                        |_err| {},
                        None,
                    )
                    .map_err(|e| SinkError::Backend(e.to_string()))
                    .and_then(|stream| {
                        stream
                            .play()
                            .map(|()| stream)
                            .map_err(|e| SinkError::Backend(e.to_string()))
                    });
                match stream {
                    Ok(stream) => {
                        let _ = ready.send(Ok(()));
                        let _ = stopped.recv(); // until stop() or the sink is dropped
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = ready.send(Err(e));
                    }
                }
            })
            .map_err(|e| SinkError::Backend(e.to_string()))?;
        started
            .recv()
            .map_err(|_| SinkError::Backend("audio thread exited".into()))??;
        self.running = Some(Running { stop, thread });
        Ok(())
    }

    fn stop(&mut self) -> Result<(), SinkError> {
        if let Some(Running { stop, thread }) = self.running.take() {
            let _ = stop.send(());
            thread
                .join()
                .map_err(|_| SinkError::Backend("audio thread panicked".into()))?;
        }
        Ok(())
    }

    fn presented_frames(&self) -> Option<(u64, Instant)> {
        self.running.as_ref()?;
        Some((
            self.counters.presented.load(Ordering::Acquire),
            Instant::now(),
        ))
    }

    fn session_id(&self) -> Option<i32> {
        None
    }
}

impl Drop for CpalSink {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn latency_in_frames() {
        assert_eq!(latency_frames(Duration::from_millis(10), 48_000), 480);
        assert_eq!(latency_frames(Duration::ZERO, 44_100), 0);
    }

    #[test]
    fn start_before_open_is_an_error() {
        struct Silent;
        impl RenderFn for Silent {
            fn render(&mut self, out: &mut [f32]) {
                out.fill(0.0);
            }
        }
        let mut sink = CpalSink::new();
        assert!(matches!(
            sink.start(Box::new(Silent)),
            Err(SinkError::Backend(_))
        ));
        assert_eq!(sink.presented_frames(), None);
        assert_eq!(sink.session_id(), None);
        assert!(sink.stop().is_ok());
        assert!(format!("{sink:?}").contains("CpalSink"));
    }
}
