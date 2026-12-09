// SPDX-License-Identifier: MIT
//! Audio pipeline: decode, resample, time-stretch, ring buffer and the `Sink` trait.
//!
//! Must not depend on `podist-core`, `podist-ffi`, any GPL crate, or podcast concepts.

pub mod clock;
pub mod decode;
pub mod engine;
pub mod null;
pub mod pipeline;
pub mod render;
pub mod resample;
pub mod sink;
