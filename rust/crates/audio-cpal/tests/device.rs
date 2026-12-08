// SPDX-License-Identifier: MIT
//! Runs the cpal sink on the real default device, rendering silence (nothing audible).
//! Skips on machines without an output device (CI).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use audio_cpal::CpalSink;
use audio_engine::sink::{RenderFn, Sink, SinkConfig, SinkError};

struct Silence(Arc<AtomicU64>);

impl RenderFn for Silence {
    fn render(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn renders_on_the_default_device() {
    // CI runners have no sound card, but ALSA still reports a default device that then fails
    // to open; only run this where there is real audio hardware.
    if std::env::var_os("CI").is_some() {
        return;
    }
    let mut sink = CpalSink::new();
    let info = match sink.open(SinkConfig::default()) {
        Ok(info) => info,
        Err(SinkError::NoDevice) => return, // no audio hardware here
        Err(e) => panic!("{e}"),
    };
    assert!(info.sample_rate >= 8_000 && info.channels >= 1, "{info:?}");
    let callbacks = Arc::new(AtomicU64::new(0));
    sink.start(Box::new(Silence(Arc::clone(&callbacks))))
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let (presented, _) = sink.presented_frames().unwrap();
    assert!(callbacks.load(Ordering::Relaxed) > 0, "the callback ran");
    assert!(presented > 0, "frames reached the device");
    sink.stop().unwrap();
    assert_eq!(sink.presented_frames(), None);
    // Starting again needs no new open.
    sink.start(Box::new(Silence(Arc::new(AtomicU64::new(0)))))
        .unwrap();
    drop(sink);
}
