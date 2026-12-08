// SPDX-License-Identifier: MIT
//! AAudio `Sink` for `audio-engine` (02). Android only; empty on other targets.
//!
//! - Opens without a sample rate and reads back the device's rate and channel count; output
//!   is `f32` through a data callback (not blocking writes).
//! - Usage Media, content type Speech, performance and sharing mode from `SinkConfig`.
//! - The session ID is allocated on the first open and reused on every reopen, so audio
//!   effects (system EQ, R3) stay attached.
//! - An AAudio stream isn't `Send`, so it lives on its own thread while it runs.
//! - Presented frames come from AAudio's own timestamp, sampled every 100 ms by the stream's
//!   owner thread (not the callback) and extrapolated to now.
//! - A disconnect (route change) is flagged for the engine, which reopens on a normal thread.

#[cfg(target_os = "android")]
mod android;

#[cfg(target_os = "android")]
pub use android::AAudioSink;
