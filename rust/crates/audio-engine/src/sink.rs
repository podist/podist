// SPDX-License-Identifier: MIT
//! The output side: a [`Sink`] owns a device stream and calls a [`RenderFn`] from its
//! real-time callback. Implemented by `audio-aaudio` (Android) and `audio-cpal` (desktop).

use std::time::Instant;

/// Called from the sink's real-time thread to fill `out` with interleaved samples
/// (`channels` per frame, as reported in [`SinkInfo`]).
///
/// Real-time rules apply: no allocation, locks, syscalls, logging or panics.
pub trait RenderFn: Send {
    fn render(&mut self, out: &mut [f32]);
}

/// How the stream should trade latency against power.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PerformanceMode {
    /// Large buffers, lowest power. The default for podcast playback.
    #[default]
    PowerSaving,
    /// Platform default.
    None,
    /// Small buffers, for interactive audio.
    LowLatency,
}

/// Whether the stream may share the device with other apps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SharingMode {
    #[default]
    Shared,
    /// Exclusive (e.g. AAudio MMAP), if the platform grants it.
    Exclusive,
}

/// What to ask for when opening. The sample rate and channel count are not requested:
/// the sink opens at the device's native format and reports it in [`SinkInfo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SinkConfig {
    pub performance: PerformanceMode,
    pub sharing: SharingMode,
    /// Reuse this audio session (Android), so effects stay attached across reopens.
    pub session_id: Option<i32>,
}

/// What the device actually gave us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SinkInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub session_id: Option<i32>,
}

#[derive(Debug, thiserror::Error)]
pub enum SinkError {
    #[error("no audio output device available")]
    NoDevice,
    #[error("audio backend error: {0}")]
    Backend(String),
}

/// An audio output stream. One per session; reopened only on route changes or after a
/// long pause (02).
pub trait Sink: Send {
    /// Opens the stream with `render` as its callback. Does not start it.
    ///
    /// # Errors
    /// [`SinkError`] if no device is available or the backend refuses the stream.
    fn open(
        &mut self,
        config: SinkConfig,
        render: Box<dyn RenderFn>,
    ) -> Result<SinkInfo, SinkError>;

    /// # Errors
    /// [`SinkError::Backend`] if the stream can't start.
    fn start(&mut self) -> Result<(), SinkError>;

    /// # Errors
    /// [`SinkError::Backend`] if the stream can't stop.
    fn stop(&mut self) -> Result<(), SinkError>;

    /// Device frames actually presented to the listener, and when, if the backend knows.
    /// Compared with the frames the renderer has produced, this gives the output latency.
    fn presented_frames(&self) -> Option<(u64, Instant)>;

    fn session_id(&self) -> Option<i32>;
}
