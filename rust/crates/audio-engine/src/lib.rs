// SPDX-License-Identifier: MIT
//! Audio pipeline: decode, resample, time-stretch, ring buffer, silence detection and the
//! `Sink` trait.
//!
//! Must not depend on `podist-core`, `podist-ffi`, any GPL crate, or podcast concepts.

pub mod clock;
pub mod decode;
pub mod engine;
#[cfg(target_os = "android")]
mod mediacodec;
pub mod null;
pub mod pipeline;
mod platform;
pub mod render;
pub mod resample;
pub mod silence;
pub mod sink;
