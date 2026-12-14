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
    /// `start` got a different format than `open` reported (e.g. the route changed in
    /// between). Call `open` again and build a renderer for the new format.
    #[error("output format changed to {} Hz × {}", .0.sample_rate, .0.channels)]
    FormatChanged(SinkInfo),
}

/// An audio output stream. One per session; reopened only on route changes or after a
/// long pause (02).
///
/// Lifecycle: [`Sink::open`] picks the device and reports its format, so the caller can
/// build a renderer for it; [`Sink::start`] installs that renderer and starts the stream;
/// [`Sink::stop`] stops it and drops the renderer. Starting again takes a new renderer,
/// built for the format the latest `open` reported (a route change can change it).
pub trait Sink: Send {
    /// Selects the output device and reports its native format. Nothing plays yet.
    ///
    /// # Errors
    /// [`SinkError`] if no device is available or the backend refuses the stream.
    fn open(&mut self, config: SinkConfig) -> Result<SinkInfo, SinkError>;

    /// Starts the stream, calling `render` from the device's real-time thread.
    ///
    /// # Errors
    /// [`SinkError::Backend`] if the stream can't start, or `open` wasn't called.
    fn start(&mut self, render: Box<dyn RenderFn>) -> Result<(), SinkError>;

    /// Stops the stream and drops the renderer.
    ///
    /// # Errors
    /// [`SinkError::Backend`] if the stream can't stop.
    fn stop(&mut self) -> Result<(), SinkError>;

    /// Device frames presented to the listener since the last [`Sink::start`], and when,
    /// if the backend knows. Same units as the renderer's rendered-frame count, so the
    /// difference is the output latency; `render::Timeline` maps it to the audible frame.
    fn presented_frames(&self) -> Option<(u64, Instant)>;

    fn session_id(&self) -> Option<i32>;

    /// Times the device's own buffer ran dry because a callback came late (xruns), over
    /// every stream this sink has run; 0 if the backend doesn't say.
    fn xruns(&self) -> u64 {
        0
    }

    /// Whether the stream died underneath us (headphones unplugged, Bluetooth switch): the
    /// engine then reopens it on a normal thread (02, never from the callback).
    fn is_disconnected(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_change_names_the_new_format() {
        let e = SinkError::FormatChanged(SinkInfo {
            sample_rate: 44_100,
            channels: 2,
            session_id: None,
        });
        assert_eq!(e.to_string(), "output format changed to 44100 Hz × 2");
    }
}
