// SPDX-License-Identifier: MIT
//! Decoder tests against the synthetic fixtures (scripts/gen-audio-fixtures.sh).
#![expect(
    clippy::unwrap_used,
    clippy::cast_precision_loss,
    reason = "test helpers outside #[test] fns; signal math on small counts"
)]

use std::fs::File;
use std::io::Cursor;
use std::path::PathBuf;

use audio_engine::decode::{DecodeError, Decoder, Format, SymphoniaDecoder};

/// `AUDIO_FIXTURES` points elsewhere when the tests run on a device (the platform decoder,
/// 02), where the source tree isn't.
fn fixture(name: &str) -> PathBuf {
    std::env::var_os("AUDIO_FIXTURES")
        .map_or_else(
            || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"),
            PathBuf::from,
        )
        .join(name)
}

fn open(name: &str) -> SymphoniaDecoder {
    #[cfg(target_os = "android")]
    binder_threads();
    SymphoniaDecoder::open(Box::new(File::open(fixture(name)).unwrap())).unwrap()
}

/// A bare test executable has no binder threads, which the platform decoder (`MediaCodec`)
/// needs to get its buffers back; an app always has them. Started once.
#[cfg(target_os = "android")]
fn binder_threads() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // Not in the NDK's public stubs: looked up at run time.
        unsafe extern "C" {
            fn dlopen(name: *const std::ffi::c_char, flags: i32) -> *mut std::ffi::c_void;
            fn dlsym(
                lib: *mut std::ffi::c_void,
                name: *const std::ffi::c_char,
            ) -> *mut std::ffi::c_void;
        }
        // SAFETY: plain C strings; the symbol, if found, is
        // `void ABinderProcess_startThreadPool()`, called once per process.
        unsafe {
            let lib = dlopen(c"libbinder_ndk.so".as_ptr(), 2);
            assert!(!lib.is_null(), "libbinder_ndk");
            let start = dlsym(lib, c"ABinderProcess_startThreadPool".as_ptr());
            assert!(!start.is_null(), "ABinderProcess_startThreadPool");
            let start: extern "C" fn() = std::mem::transmute(start);
            start();
        }
    });
}

/// Decodes everything; returns interleaved samples.
fn decode_all(d: &mut impl Decoder) -> Vec<f32> {
    let mut all = Vec::new();
    let mut chunk = Vec::new();
    while d.next_chunk(&mut chunk).unwrap() {
        all.extend_from_slice(&chunk);
    }
    assert!(chunk.is_empty(), "the end leaves the chunk empty");
    all
}

/// Frequency of one channel by counting rising zero crossings, skipping the edges.
fn frequency(samples: &[f32], channels: usize, channel: usize, rate: u32) -> f64 {
    let ch: Vec<f32> = samples
        .iter()
        .skip(channel)
        .step_by(channels)
        .copied()
        .collect();
    let edge = ch.len() / 10;
    let mid = &ch[edge..ch.len() - edge];
    let crossings = mid.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
    crossings as f64 * f64::from(rate) / mid.len() as f64
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |m, s| m.max(s.abs()))
}

const STEREO: Format = Format {
    sample_rate: 44_100,
    channels: 2,
};

/// Lossless and gapless formats: exactly the 44 100 encoded frames, delay and padding trimmed.
#[test]
fn gapless_formats_decode_to_the_exact_length() {
    for name in ["tone_44k_stereo.flac", "tone_44k_stereo.mp3"] {
        let mut d = open(name);
        assert_eq!(d.format(), STEREO, "{name}");
        let pcm = decode_all(&mut d);
        assert_eq!(pcm.len() / 2, 44_100, "{name}: frames");
        let l = frequency(&pcm, 2, 0, 44_100);
        let r = frequency(&pcm, 2, 1, 44_100);
        assert!((l - 440.0).abs() < 5.0, "{name}: left {l} Hz");
        assert!((r - 660.0).abs() < 5.0, "{name}: right {r} Hz");
        assert!(
            (peak(&pcm) - 0.5).abs() < 0.05,
            "{name}: peak {}",
            peak(&pcm)
        );
    }
}

/// Ogg Vorbis decodes to the length its granule positions declare. ffmpeg's built-in Vorbis
/// encoder (used for the fixture) doesn't signal end padding, so that is 44 160, not 44 100;
/// ffmpeg's own decoder agrees.
#[test]
fn ogg_decodes_to_the_declared_length() {
    let mut d = open("tone_44k_stereo.ogg");
    assert_eq!(d.format(), STEREO);
    let pcm = decode_all(&mut d);
    assert_eq!(pcm.len() / 2, 44_160);
    assert!((frequency(&pcm, 2, 0, 44_100) - 440.0).abs() < 5.0);
}

/// AAC in MP4 isn't trimmed by symphonia (02, accepted): the encoder priming remains.
#[test]
fn aac_decodes_with_priming_left_in() {
    let mut d = open("tone_44k_stereo.m4a");
    assert_eq!(d.format(), STEREO);
    let frames = decode_all(&mut d).len() / 2;
    assert!(
        (44_100..=44_100 + 3 * 1024).contains(&frames),
        "{frames} frames"
    );
}

#[test]
fn mono_48k_wav() {
    let mut d = open("tone_48k_mono.wav");
    assert_eq!(
        d.format(),
        Format {
            sample_rate: 48_000,
            channels: 1
        }
    );
    assert_eq!(d.duration_ms(), Some(500));
    let pcm = decode_all(&mut d);
    assert_eq!(pcm.len(), 24_000);
    assert!((frequency(&pcm, 1, 0, 48_000) - 1000.0).abs() < 5.0);
}

#[test]
fn duration_is_known_for_gapless_formats() {
    for name in ["tone_44k_stereo.flac", "tone_44k_stereo.mp3"] {
        assert_eq!(open(name).duration_ms(), Some(1000), "{name}");
    }
}

/// After a seek, the next frame is the one at the target: sample-accurate (02).
#[test]
fn seek_is_sample_accurate() {
    for name in [
        "tone_44k_stereo.flac",
        "tone_44k_stereo.mp3",
        "tone_44k_stereo.ogg",
        "tone_48k_mono.wav",
    ] {
        let mut d = open(name);
        let rate = d.format().sample_rate;
        let ch = usize::from(d.format().channels);
        let full = decode_all(&mut open(name));
        let total = full.len() / ch;

        let landed = d.seek(250).unwrap();
        assert_eq!(landed, 250, "{name}");
        let rest = decode_all(&mut d);
        let expected = total - (rate as usize / 4);
        let got = rest.len() / ch;
        assert!(
            got.abs_diff(expected) <= 1,
            "{name}: {got} frames after seeking, expected {expected}"
        );
        // Same samples as the unseeked decode at that offset (lossy codecs can differ
        // slightly after a decoder reset, so compare loosely after a short settle).
        let offset = full.len() - rest.len();
        let settle = 2048 * ch;
        let diff = rest[settle..settle + 1000]
            .iter()
            .zip(&full[offset + settle..])
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(diff < 0.05, "{name}: max diff {diff}");
    }
}

#[test]
fn seek_back_to_the_start_replays_everything() {
    let mut d = open("tone_44k_stereo.flac");
    decode_all(&mut d);
    d.seek(0).unwrap();
    assert_eq!(decode_all(&mut d).len() / 2, 44_100);
}

#[test]
fn non_audio_is_unsupported() {
    let err = SymphoniaDecoder::open(Box::new(Cursor::new(vec![0x42u8; 4096]))).unwrap_err();
    assert!(matches!(err, DecodeError::Unsupported(_)), "{err:?}");
    assert!(err.to_string().starts_with("unsupported audio: "));
}

/// Probing goes by content: a misleading file name changes nothing.
#[test]
fn probes_by_content_not_name() {
    let bytes = std::fs::read(fixture("tone_44k_stereo.mp3")).unwrap();
    let mut d = SymphoniaDecoder::open(Box::new(Cursor::new(bytes))).unwrap();
    assert_eq!(decode_all(&mut d).len() / 2, 44_100);
}

/// A truncated file decodes what's there and then ends; deciding whether that was the
/// whole episode is the caller's job (02: played rule lives in core).
#[test]
fn truncated_file_ends_early_without_error() {
    let bytes = std::fs::read(fixture("tone_44k_stereo.flac")).unwrap();
    let half = bytes[..bytes.len() / 2].to_vec();
    let mut d = SymphoniaDecoder::open(Box::new(Cursor::new(half))).unwrap();
    let frames = decode_all(&mut d).len() / 2;
    assert!(frames > 10_000 && frames < 44_100, "{frames}");
}

#[test]
fn debug_output_names_the_format() {
    let s = format!("{:?}", open("tone_48k_mono.wav"));
    assert!(s.contains("SymphoniaDecoder") && s.contains("48000"), "{s}");
}

/// Opus has no symphonia decoder (the Android MediaCodec fallback handles it, 02).
#[cfg(not(target_os = "android"))]
#[test]
fn opus_is_unsupported() {
    let err =
        SymphoniaDecoder::open(Box::new(File::open(fixture("opus.ogg")).unwrap())).unwrap_err();
    assert!(matches!(err, DecodeError::Unsupported(_)), "{err:?}");
}

/// On Android the platform decoder takes Opus and HE-AAC (02): the whole tone at the full
/// output rate (HE-AAC's SBR included, not just its half-rate core), 440 Hz left, 660 Hz right.
#[cfg(target_os = "android")]
#[test]
fn opus_and_he_aac_decode_on_the_platform() {
    for (name, rate, seconds) in [
        ("opus.ogg", 48_000, 0.2),
        ("he_aac.m4a", 44_100, 1.0),
        ("he_aac.aac", 44_100, 1.0),
    ] {
        let mut d = open(name);
        let pcm = decode_all(&mut d);
        let f = d.format();
        assert_eq!((f.sample_rate, f.channels), (rate, 2), "{name}");
        let secs = pcm.len() as f64 / 2.0 / f64::from(rate);
        if name == "opus.ogg" {
            // Opus: pre-skip and end padding both trimmed (from the container).
            assert!((secs - seconds).abs() < 0.005, "{name}: {secs} s");
        } else {
            // AAC keeps its priming and padding (02): longer, never shorter.
            assert!(
                secs > seconds - 0.02 && secs < seconds + 0.25,
                "{name}: {secs} s"
            );
        }
        let left = frequency(&pcm, 2, 0, rate);
        let right = frequency(&pcm, 2, 1, rate);
        assert!(
            (left - 440.0).abs() < 10.0 && (right - 660.0).abs() < 10.0,
            "{name}: {left}/{right} Hz"
        );
        // A seek, fresh and after the end, plays the rest from there.
        let rest = secs - 0.1;
        let mut fresh = open(name);
        assert_eq!(fresh.seek(100).unwrap(), 100, "{name}");
        let after = decode_all(&mut fresh).len() as f64 / 2.0 / f64::from(rate);
        assert_eq!(d.seek(100).unwrap(), 100, "{name}");
        let again = decode_all(&mut d).len() as f64 / 2.0 / f64::from(rate);
        assert!(
            (after - rest).abs() < 0.03,
            "{name}: {after} s after the seek, want {rest}"
        );
        // After the end the decoder starts over: it lands as a fresh one does. The platform's
        // Opus decoder isn't sample-exact after a seek (measured on the emulator: a fresh
        // seek leaves 0.1 or 0.1065 s, its pre-skip applied again or not; after the end
        // 0.12 s, one frame more), which is fine for a seek; AAC is exact.
        let exact = if name == "opus.ogg" { 0.03 } else { 0.001 };
        assert!(
            (again - after).abs() < exact,
            "{name}: {again} s, a fresh seek {after} s"
        );
    }
}

#[test]
fn video_without_audio_is_unsupported() {
    let err = SymphoniaDecoder::open(Box::new(File::open(fixture("video_only.mp4")).unwrap()))
        .unwrap_err();
    assert!(
        matches!(&err, DecodeError::Unsupported(m) if m.contains("no audio track")),
        "{err:?}"
    );
}

/// Raw ADTS AAC (no container) plays; its duration is an estimate.
#[test]
fn adts_aac_decodes() {
    let mut d = open("adts.aac");
    assert_eq!(d.format(), STEREO);
    assert!(d.duration_ms().is_some_and(|ms| ms.abs_diff(500) < 100));
    let frames = decode_all(&mut d).len() / 2;
    assert!((22_050..=22_050 + 3 * 1024).contains(&frames), "{frames}");
}

/// With two audio tracks, only the default (first) one is decoded.
#[test]
fn only_the_default_track_is_decoded() {
    let mut d = open("two_tracks.m4a");
    assert_eq!(
        d.format().channels,
        1,
        "the first track is the mono 1 kHz one"
    );
    let pcm = decode_all(&mut d);
    let frames = pcm.len();
    assert!((13_230..=13_230 + 3 * 1024).contains(&frames), "{frames}");
    assert!((frequency(&pcm, 1, 0, 44_100) - 1000.0).abs() < 10.0);
}

/// A source whose reads fail once past `limit` bytes, like a dropped network stream.
struct FailAfter {
    inner: Cursor<Vec<u8>>,
    limit: u64,
}

impl std::io::Read for FailAfter {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.inner.position() >= self.limit {
            return Err(std::io::Error::other("connection reset"));
        }
        let room = usize::try_from(self.limit - self.inner.position()).unwrap();
        let n = buf.len().min(room);
        self.inner.read(&mut buf[..n])
    }
}

impl std::io::Seek for FailAfter {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl symphonia::core::io::MediaSource for FailAfter {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.inner.get_ref().len() as u64)
    }
}

fn failing(name: &str, limit: u64) -> FailAfter {
    FailAfter {
        inner: Cursor::new(std::fs::read(fixture(name)).unwrap()),
        limit,
    }
}

#[test]
fn read_error_while_opening_is_an_io_error() {
    let err = SymphoniaDecoder::open(Box::new(failing("tone_44k_stereo.mp3", 0))).unwrap_err();
    assert!(matches!(err, DecodeError::Io(_)), "{err:?}");
}

/// A read failure mid-stream is an error, not the end (02: a short read is not an ending).
#[test]
fn read_error_while_decoding_is_an_io_error() {
    let mut d = SymphoniaDecoder::open(Box::new(failing("tone_44k_stereo.mp3", 8_000))).unwrap();
    let mut chunk = Vec::new();
    let err = loop {
        match d.next_chunk(&mut chunk) {
            Ok(true) => {}
            Ok(false) => panic!("a failed read must not look like the end"),
            Err(e) => break e,
        }
    };
    assert!(
        matches!(&err, DecodeError::Io(e) if e.to_string() == "connection reset"),
        "{err:?}"
    );
}

/// A read failure while seeking (a dropped stream) is a read error too.
#[test]
fn read_error_while_seeking_is_an_io_error() {
    let mut d = SymphoniaDecoder::open(Box::new(failing("tone_44k_stereo.mp3", 8_000))).unwrap();
    let err = d.seek(900).unwrap_err();
    assert!(matches!(err, DecodeError::Io(_)), "{err:?}");
}

/// A source that works until `broken` is set, then fails every read and seek.
struct Breakable {
    inner: Cursor<Vec<u8>>,
    broken: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Breakable {
    fn check(&self) -> std::io::Result<()> {
        if self.broken.load(std::sync::atomic::Ordering::Relaxed) {
            Err(std::io::Error::other("connection reset"))
        } else {
            Ok(())
        }
    }
}

impl std::io::Read for Breakable {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.check()?;
        self.inner.read(buf)
    }
}

impl std::io::Seek for Breakable {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        self.check()?;
        self.inner.seek(pos)
    }
}

impl symphonia::core::io::MediaSource for Breakable {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.inner.get_ref().len() as u64)
    }
}

/// A seek after the end that can't reopen the reader (the connection dropped) is a read
/// error, not a broken decoder: the player's retry then opens the episode again.
#[test]
fn a_failed_reopen_is_a_read_error() {
    let broken = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let source = Breakable {
        inner: Cursor::new(std::fs::read(fixture("tone_44k_stereo.m4a")).unwrap()),
        broken: std::sync::Arc::clone(&broken),
    };
    let mut d = SymphoniaDecoder::open(Box::new(source)).unwrap();
    decode_all(&mut d);
    broken.store(true, std::sync::atomic::Ordering::Relaxed);
    for _ in 0..2 {
        let err = d.seek(300).unwrap_err();
        assert!(matches!(err, DecodeError::Io(_)), "{err:?}");
    }
}

/// Damaged packets are skipped; decoding carries on.
#[test]
fn corrupt_packets_are_skipped() {
    let mut bytes = std::fs::read(fixture("tone_44k_stereo.mp3")).unwrap();
    let mid = bytes.len() / 2;
    for b in &mut bytes[mid..mid + 600] {
        *b = 0xFF;
    }
    let mut d = SymphoniaDecoder::open(Box::new(Cursor::new(bytes))).unwrap();
    let frames = decode_all(&mut d).len() / 2;
    assert!(frames > 30_000, "{frames}");
}

#[test]
fn seeking_past_the_end_lands_at_the_end() {
    let mut d = open("tone_44k_stereo.flac");
    assert_eq!(d.seek(60_000).unwrap(), 1000);
    let mut chunk = vec![1.0];
    assert!(!d.next_chunk(&mut chunk).unwrap(), "then the end");
    assert_eq!(chunk.len(), 0);
    // And a later seek back works normally.
    assert_eq!(d.seek(500).unwrap(), 500);
    assert_eq!(decode_all(&mut d).len() / 2, 22_050);
}

/// HE-AAC: the container says 44.1 kHz, the AAC core runs at 22.05 kHz with SBR on top.
/// Whatever symphonia does with it, the reported format must match the samples (otherwise it
/// plays at the wrong speed), or it must be refused so the MediaCodec fallback takes it.
#[test]
fn he_aac_is_never_mislabelled() {
    match SymphoniaDecoder::open(Box::new(File::open(fixture("he_aac.m4a")).unwrap())) {
        Ok(mut d) => {
            let pcm = decode_all(&mut d);
            let f = d.format();
            let hz = frequency(&pcm, usize::from(f.channels), 0, f.sample_rate);
            assert!(
                (hz - 440.0).abs() < 10.0,
                "{hz} Hz at the reported {} Hz",
                f.sample_rate
            );
        }
        Err(e) => assert!(matches!(e, DecodeError::Unsupported(_)), "{e:?}"),
    }
}

/// MP4 gives the duration in its own timescale; it must still come out in ms.
#[test]
fn m4a_duration_is_known() {
    let ms = open("tone_44k_stereo.m4a").duration_ms().unwrap();
    assert!((1000..=1100).contains(&ms), "{ms}");
}

/// A damaged Ogg page (bad checksum) in a stream is skipped; the rest still plays. (A seekable
/// file with a damaged page fails at open instead: symphonia scans its pages to find the end.
/// That is `Unsupported`, which hands the file to the MediaCodec fallback.)
#[test]
fn damaged_ogg_page_in_a_stream_is_skipped() {
    let mut bytes = std::fs::read(fixture("tone_44k_stereo.ogg")).unwrap();
    // This small file has one big audio page and a short last one: damage the last page's
    // payload. The big page plays; the damaged one is skipped; it ends without an error.
    let last_page = bytes.windows(4).rposition(|w| w == b"OggS").unwrap();
    for b in &mut bytes[last_page + 40..last_page + 60] {
        *b ^= 0x5A;
    }
    let stream = symphonia::core::io::ReadOnlySource::new(Cursor::new(bytes));
    let mut d = SymphoniaDecoder::open(Box::new(stream)).unwrap();
    let frames = decode_all(&mut d).len() / 2;
    assert!((40_000..44_160).contains(&frames), "{frames}");
}

/// A source that fails with an "unexpected EOF" error (as HTTP readers do when a connection
/// closes early) is a read error, not the end of the episode (02).
#[test]
fn source_eof_error_is_not_the_end() {
    struct EofAfter(Cursor<Vec<u8>>, u64);
    impl std::io::Read for EofAfter {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.position() >= self.1 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            let n = buf
                .len()
                .min(usize::try_from(self.1 - self.0.position()).unwrap());
            self.0.read(&mut buf[..n])
        }
    }
    impl std::io::Seek for EofAfter {
        fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
            self.0.seek(pos)
        }
    }
    impl symphonia::core::io::MediaSource for EofAfter {
        fn is_seekable(&self) -> bool {
            false
        }
        fn byte_len(&self) -> Option<u64> {
            None
        }
    }
    let bytes = std::fs::read(fixture("tone_44k_stereo.mp3")).unwrap();
    let mut d = SymphoniaDecoder::open(Box::new(EofAfter(Cursor::new(bytes), 8_000))).unwrap();
    let mut chunk = Vec::new();
    let err = loop {
        match d.next_chunk(&mut chunk) {
            Ok(true) => {}
            Ok(false) => panic!("a failed read must not look like the end"),
            Err(e) => break e,
        }
    };
    assert!(matches!(err, DecodeError::Io(_)), "{err:?}");
}

/// An unseekable stream of unknown length (HTTP without Content-Length) has no duration.
#[test]
fn unseekable_stream_has_no_duration() {
    let bytes = std::fs::read(fixture("adts.aac")).unwrap();
    let source = symphonia::core::io::ReadOnlySource::new(Cursor::new(bytes));
    let mut d = SymphoniaDecoder::open(Box::new(source)).unwrap();
    assert_eq!(d.duration_ms(), None);
    assert!(decode_all(&mut d).len() / 2 >= 22_050);
}

/// A seek after playing to the end plays again, as from a fresh start (symphonia's MP4
/// reader can't seek once at its end; the decoder reopens it).
#[test]
fn a_seek_after_the_end_plays_again() {
    for name in [
        "tone_44k_stereo.m4a",
        "tone_44k_stereo.mp3",
        "tone_44k_stereo.flac",
        "tone_44k_stereo.ogg",
        "tone_48k_mono.wav",
        "adts.aac",
    ] {
        let mut d = open(name);
        decode_all(&mut d);
        let landed = d.seek(300).unwrap();
        let again = decode_all(&mut d);
        let mut fresh = open(name);
        assert_eq!(fresh.seek(300).unwrap(), landed, "{name}");
        let want = decode_all(&mut fresh);
        assert!(!want.is_empty(), "{name}");
        if name.contains("aac") || name.contains(".m4a") {
            // symphonia's AAC decoder keeps some state through a reset (not traced: perhaps its
            // noise-substitution generator), so the audio differs slightly from a fresh decoder
            // throughout (measured: at most 0.0025, under -50 dBFS). Same length, same audio.
            assert_eq!(again.len(), want.len(), "{name}");
            let worst = again
                .iter()
                .zip(&want)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f32, f32::max);
            assert!(worst < 0.005, "{name}: {worst}");
            continue;
        }
        assert_eq!(again, want, "{name}");
    }
}
