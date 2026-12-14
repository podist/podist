// SPDX-License-Identifier: MIT
//! Decoding to interleaved `f32` at the source's own rate and channel count (02).
//!
//! [`SymphoniaDecoder`] probes by content, never by file extension or MIME type (02), and
//! trims encoder delay and padding where the container signals it (MP3 LAME/Xing, Ogg,
//! FLAC, WAV). AAC in MP4 is not trimmed by symphonia (accepted, 02). symphonia demuxes
//! every track; its packets are decoded by symphonia's own decoders, or on Android by the
//! platform's (`MediaCodec`) for HE-AAC and Opus (02, `platform`).

use std::io;
use std::sync::{Arc, Mutex};

use symphonia::core::audio::Channels;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::{Error as SymError, SeekErrorKind};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Time, TimeBase, Timestamp};

/// Damaged packets in a row before giving up on the stream.
const MAX_BAD_PACKETS: u32 = 100;

/// The decoded stream's native format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// Not audio we can decode: unknown container, no audio track, unsupported codec.
    #[error("unsupported audio: {0}")]
    Unsupported(String),
    /// Reading the source failed (for a stream, a network error; not an ending, 02).
    #[error("read error: {0}")]
    Io(#[from] io::Error),
    /// Too much damaged data in a row to keep going.
    #[error("damaged audio: {0}")]
    Damaged(String),
    #[error("seek failed: {0}")]
    Seek(String),
}

/// A source of decoded audio.
pub trait Decoder: Send {
    /// The format of the chunks. It can change between chunks (rare: a chained stream, or a
    /// codec whose real rate only shows once decoding starts), so check it after each one.
    fn format(&self) -> Format;

    /// Playable duration, if the container says.
    fn duration_ms(&self) -> Option<u64>;

    /// Replaces `out` with the next chunk of interleaved samples. Returns `false` at the end
    /// of the stream (and leaves `out` empty).
    ///
    /// # Errors
    /// [`DecodeError::Io`] if the source fails (never reported as the end);
    /// [`DecodeError::Damaged`] after too much damaged data in a row. Isolated damaged
    /// packets are skipped.
    fn next_chunk(&mut self, out: &mut Vec<f32>) -> Result<bool, DecodeError>;

    /// Moves so the next chunk starts at `ms` (sample-accurate). Returns where it landed:
    /// `ms`, or the end of the stream if `ms` is past it (the next chunk then reports the end).
    ///
    /// # Errors
    /// [`DecodeError::Seek`] if the source can't seek.
    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError>;
}

/// Audio decoded from packets: its format and when it starts, in seconds (if known).
pub(crate) struct Decoded {
    pub format: Format,
    pub start: Option<f64>,
}

/// Why a packet couldn't be decoded.
pub(crate) enum PacketError {
    /// This packet is damaged: skip it, within reason.
    Damaged(String),
    /// The stream can't go on.
    Fatal(DecodeError),
}

/// Turns a track's packets into samples (02): symphonia's decoder, or on Android the
/// platform's, which may hand audio back a few packets late.
pub(crate) trait Packets: Send {
    /// The format announced before any audio is decoded.
    ///
    /// # Errors
    /// [`DecodeError::Unsupported`] if it isn't known.
    fn format(&self) -> Result<Format, DecodeError>;

    /// Feeds `packet`, spanning `(start, end)` seconds (if known), and replaces `out` with
    /// the audio ready now, if any.
    fn decode(
        &mut self,
        packet: &Packet,
        span: Option<(f64, f64)>,
        out: &mut Vec<f32>,
    ) -> Result<Option<Decoded>, PacketError>;

    /// At the end of the stream: replaces `out` with audio still held back, if any. Called
    /// until it returns `None`.
    fn finish(&mut self, out: &mut Vec<f32>) -> Result<Option<Decoded>, PacketError>;

    /// After a seek: forgets what it holds.
    fn reset(&mut self);
}

/// symphonia's own decoder.
struct SymphoniaPackets(Box<dyn AudioDecoder>);

impl Packets for SymphoniaPackets {
    fn format(&self) -> Result<Format, DecodeError> {
        let dp = self.0.codec_params();
        format_of(dp.sample_rate, dp.channels.as_ref())
    }

    fn decode(
        &mut self,
        packet: &Packet,
        span: Option<(f64, f64)>,
        out: &mut Vec<f32>,
    ) -> Result<Option<Decoded>, PacketError> {
        let buf = match self.0.decode(packet) {
            Ok(buf) => buf,
            Err(SymError::DecodeError(m)) => return Err(PacketError::Damaged(m.to_string())),
            Err(e) => return Err(PacketError::Fatal(DecodeError::Damaged(e.to_string()))),
        };
        let spec = buf.spec();
        let format =
            format_of(Some(spec.rate()), Some(spec.channels())).map_err(PacketError::Fatal)?;
        buf.copy_to_vec_interleaved(out);
        // The decoded frames are the last of the packet's span.
        #[expect(clippy::cast_precision_loss, reason = "packet sizes are small")]
        let frames = (out.len() / usize::from(format.channels)) as f64;
        let start = span.map(|(_, e)| e - frames / f64::from(format.sample_rate));
        Ok(Some(Decoded { format, start }))
    }

    fn finish(&mut self, _out: &mut Vec<f32>) -> Result<Option<Decoded>, PacketError> {
        Ok(None)
    }

    fn reset(&mut self) {
        self.0.reset();
    }
}

/// The platform decoder for a track `platform::platform_codec` hands it (Android only).
#[cfg(target_os = "android")]
fn platform_packets(params: &AudioCodecParameters) -> Option<Box<dyn Packets>> {
    let setup = crate::platform::platform_codec(params)?;
    crate::mediacodec::MediaCodecPackets::new(&setup)
        .ok()
        .map(|p| Box::new(p) as Box<dyn Packets>)
}

#[cfg(not(target_os = "android"))]
fn platform_packets(params: &AudioCodecParameters) -> Option<Box<dyn Packets>> {
    // Worked out on every host so it's tested; only Android has the decoder.
    let _ = crate::platform::platform_codec(params)?;
    None
}

/// symphonia-backed [`Decoder`].
pub struct SymphoniaDecoder {
    /// Always there, except after a failed reopen (see `reopen`).
    reader: Option<Box<dyn FormatReader>>,
    packets: Box<dyn Packets>,
    track_id: u32,
    time_base: Option<TimeBase>,
    format: Format,
    duration_ms: Option<u64>,
    /// After a seek: the target, in seconds. Output before it is dropped. Worked out per
    /// packet from its own timestamps, because decoders differ in how much they emit right
    /// after a reset (Vorbis emits nothing for the first packet, for example).
    seek_target: Option<f64>,
    /// Set by a seek past the end, or once the end was reached and drained: the next chunk
    /// reports the end.
    at_end: bool,
    /// The packets ran out: what the decoder still holds comes out before the end.
    draining: bool,
    /// The reader reached the end of its stream: it's reopened before a seek (see `reopen`).
    reader_ended: bool,
    /// The source's latest read/seek error (cleared by a later success); see [`Watched`].
    source_error: Arc<Mutex<Option<io::Error>>>,
}

impl std::fmt::Debug for SymphoniaDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SymphoniaDecoder")
            .field("track_id", &self.track_id)
            .field("format", &self.format)
            .field("duration_ms", &self.duration_ms)
            .finish_non_exhaustive()
    }
}

fn unsupported(e: &SymError) -> DecodeError {
    DecodeError::Unsupported(e.to_string())
}

/// Wraps a source and remembers whether its latest read or seek failed. symphonia turns read
/// errors into "no suitable format reader" while probing, and some readers report a failed
/// read as an unexpected end; with this the decoder can tell a dropped connection from a
/// broken file or a real ending. Only the latest result counts, so errors symphonia recovered
/// from don't linger.
struct Watched {
    inner: Box<dyn MediaSource>,
    error: Arc<Mutex<Option<io::Error>>>,
}

impl Watched {
    fn note<T>(&self, result: io::Result<T>) -> io::Result<T> {
        if let Ok(mut slot) = self.error.lock() {
            *slot = result
                .as_ref()
                .err()
                .map(|e| io::Error::new(e.kind(), e.to_string()));
        }
        result
    }
}

impl io::Read for Watched {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let r = self.inner.read(buf);
        self.note(r)
    }
}

impl io::Seek for Watched {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        let r = self.inner.seek(pos);
        self.note(r)
    }
}

impl MediaSource for Watched {
    fn is_seekable(&self) -> bool {
        self.inner.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        self.inner.byte_len()
    }
}

fn format_of(rate: Option<u32>, channels: Option<&Channels>) -> Result<Format, DecodeError> {
    let sample_rate = rate
        .filter(|&r| r > 0)
        .ok_or_else(|| DecodeError::Unsupported("unknown sample rate".into()))?;
    let channels = channels
        .map(Channels::count)
        .and_then(|c| u16::try_from(c).ok())
        .filter(|&c| c > 0)
        .ok_or_else(|| DecodeError::Unsupported("unknown channel layout".into()))?;
    Ok(Format {
        sample_rate,
        channels,
    })
}

impl SymphoniaDecoder {
    /// Probes `source` by content and opens its first audio track.
    ///
    /// # Errors
    /// [`DecodeError::Unsupported`] if it isn't audio we can decode; [`DecodeError::Io`] if
    /// reading fails.
    pub fn open(source: Box<dyn MediaSource>) -> Result<Self, DecodeError> {
        let source_error = Arc::new(Mutex::new(None));
        let watched = Watched {
            inner: source,
            error: Arc::clone(&source_error),
        };
        let mss = MediaSourceStream::new(Box::new(watched), MediaSourceStreamOptions::default());
        let reader = probe(mss, &source_error)?;
        let track = reader
            .default_track(TrackType::Audio)
            .ok_or_else(|| DecodeError::Unsupported("no audio track".into()))?;
        let Some(CodecParameters::Audio(params)) = &track.codec_params else {
            return Err(DecodeError::Unsupported("no audio codec parameters".into()));
        };
        let packets = match platform_packets(params) {
            Some(p) => p,
            None => Box::new(SymphoniaPackets(
                symphonia::default::get_codecs()
                    .make_audio_decoder(params, &AudioDecoderOptions::default())
                    .map_err(|e| unsupported(&e))?,
            )),
        };
        // The decoder's parameters, not the container's: they can differ (an AAC
        // AudioSpecificConfig whose rate disagrees with the MP4 sample entry, for example).
        let format = packets.format()?;
        let time_base = track.time_base;
        // `duration` is in time-base units; `num_frames` only as a fallback (isomp4 leaves it
        // unset when the timescale isn't the sample rate).
        let duration_ms = match (track.duration, time_base, track.num_frames) {
            (Some(d), Some(tb), _) => tb
                .calc_duration(d)
                .and_then(|t| secs_to_ms(t.as_secs_f64())),
            #[expect(
                clippy::cast_precision_loss,
                reason = "frame counts stay far below 2^52"
            )]
            (_, _, Some(frames)) => secs_to_ms(frames as f64 / f64::from(format.sample_rate)),
            _ => None,
        };
        let track_id = track.id;
        Ok(Self {
            reader: Some(reader),
            packets,
            track_id,
            time_base,
            format,
            duration_ms,
            seek_target: None,
            at_end: false,
            draining: false,
            reader_ended: false,
            source_error,
        })
    }
}

impl SymphoniaDecoder {
    fn end_or_source_error(&self) -> Result<bool, DecodeError> {
        match take_error(&self.source_error) {
            Some(source) => Err(DecodeError::Io(source)),
            None => Ok(false),
        }
    }

    /// A fresh reader on the same source, from its start: symphonia's MP4 reader can't seek
    /// once it has reached its end ("no atom pending read", symphonia 0.6.1). If that fails
    /// the decoder is done; it says so as a read error (`reader_lost`).
    fn reopen(&mut self) -> Result<(), DecodeError> {
        let old = self.reader.take().ok_or_else(reader_lost)?;
        let mut mss = old.into_inner();
        io::Seek::seek(&mut mss, io::SeekFrom::Start(0)).map_err(DecodeError::Io)?;
        self.reader = Some(probe(mss, &self.source_error).map_err(|e| match e {
            DecodeError::Io(io) => DecodeError::Io(io),
            other => DecodeError::Io(io::Error::other(other.to_string())),
        })?);
        self.reader_ended = false;
        Ok(())
    }

    /// Takes decoded audio in `out`: follows its format, and after a seek drops what comes
    /// before the target. Whether any audio is left.
    fn take(&mut self, d: &Decoded, out: &mut Vec<f32>) -> bool {
        self.format = d.format;
        let ch = usize::from(d.format.channels);
        if let (Some(target), Some(start)) = (self.seek_target, d.start) {
            let frames = out.len() / ch;
            let drop = frames_before(target, start, frames, d.format.sample_rate);
            out.drain(..drop * ch);
            if drop < frames {
                self.seek_target = None; // reached it
            }
        }
        !out.is_empty()
    }
}

/// Probes `mss` by content for a format reader.
fn probe(
    mss: MediaSourceStream<'static>,
    source_error: &Arc<Mutex<Option<io::Error>>>,
) -> Result<Box<dyn FormatReader>, DecodeError> {
    symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| match take_error(source_error) {
            Some(io) => DecodeError::Io(io),
            None => unsupported(&e),
        })
}

/// The reader couldn't be reopened (see `reopen`): a read error, so the player's retry
/// (which opens the episode again) applies.
fn reader_lost() -> DecodeError {
    DecodeError::Io(io::Error::other("the stream couldn't be reopened"))
}

fn take_error(slot: &Arc<Mutex<Option<io::Error>>>) -> Option<io::Error> {
    slot.lock().ok().and_then(|mut s| s.take())
}

/// How many of `frames` decoded frames, starting at `start` seconds, fall before `target`.
fn frames_before(target: f64, start: f64, frames: usize, rate: u32) -> usize {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=frames"
    )]
    let before = ((target - start) * f64::from(rate)).round().max(0.0) as usize;
    before.min(frames)
}

fn secs_to_ms(secs: f64) -> Option<u64> {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to non-negative; media lengths are far below u64::MAX ms"
    )]
    secs.is_finite()
        .then(|| (secs * 1000.0).round().max(0.0) as u64)
}

fn to_ms(tb: TimeBase, ts: Timestamp) -> Option<u64> {
    secs_to_ms(tb.calc_time(ts)?.as_secs_f64())
}

impl Decoder for SymphoniaDecoder {
    fn format(&self) -> Format {
        self.format
    }

    fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }

    fn next_chunk(&mut self, out: &mut Vec<f32>) -> Result<bool, DecodeError> {
        out.clear();
        if self.at_end {
            return Ok(false);
        }
        let mut bad = 0;
        loop {
            let decoded = if self.draining {
                match self.packets.finish(out) {
                    Ok(None) => {
                        self.at_end = true;
                        return Ok(false);
                    }
                    Ok(d) => d,
                    Err(PacketError::Damaged(m)) => return Err(DecodeError::Damaged(m)),
                    Err(PacketError::Fatal(e)) => return Err(e),
                }
            } else {
                let reader = self.reader.as_mut().ok_or_else(reader_lost)?;
                let packet = match reader.next_packet() {
                    Ok(Some(p)) => p,
                    // Readers report the end as no packet or as an unexpected EOF, and some
                    // turn a failed source read into either. It's only an ending if the
                    // source's last read succeeded (02: a short read is not an ending).
                    Ok(None) => {
                        self.end_or_source_error()?;
                        self.draining = true;
                        self.reader_ended = true;
                        continue;
                    }
                    Err(SymError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                        self.end_or_source_error()?;
                        self.draining = true;
                        self.reader_ended = true;
                        continue;
                    }
                    Err(SymError::IoError(e)) => return Err(DecodeError::Io(e)),
                    // Damaged container data (a bad Ogg page, lost MP4 sync): skip, within
                    // reason.
                    Err(SymError::DecodeError(_)) if bad < MAX_BAD_PACKETS => {
                        bad += 1;
                        continue;
                    }
                    Err(e) => return Err(DecodeError::Damaged(e.to_string())),
                };
                if packet.track_id != self.track_id {
                    continue;
                }
                let span = self.time_base.and_then(|tb| {
                    let pts = packet.pts.get();
                    let end_ts =
                        pts.saturating_add(i64::try_from(packet.dur.get()).unwrap_or(i64::MAX));
                    let secs = |ts| tb.calc_time(Timestamp::new(ts)).map(|t| t.as_secs_f64());
                    Some((secs(pts)?, secs(end_ts)?))
                });
                match self.packets.decode(&packet, span, out) {
                    Ok(d) => {
                        bad = 0;
                        d
                    }
                    // A damaged packet: skip it, keep playing.
                    Err(PacketError::Damaged(_)) if bad < MAX_BAD_PACKETS => {
                        bad += 1;
                        continue;
                    }
                    Err(PacketError::Damaged(m)) => return Err(DecodeError::Damaged(m)),
                    Err(PacketError::Fatal(e)) => return Err(e),
                }
            };
            if let Some(d) = decoded
                && self.take(&d, out)
            {
                return Ok(true);
            }
        }
    }

    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError> {
        self.seek_target = None;
        self.at_end = false;
        self.draining = false;
        #[expect(clippy::cast_precision_loss, reason = "ms values stay far below 2^52")]
        let time = Time::try_from_secs_f64(ms as f64 / 1000.0)
            .ok_or_else(|| DecodeError::Seek(format!("bad position {ms} ms")))?;
        if self.reader_ended {
            self.reopen()?;
        }
        let reader = self.reader.as_mut().ok_or_else(reader_lost)?;
        let seeked = match reader.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time,
                track_id: Some(self.track_id),
            },
        ) {
            Ok(s) => s,
            // Past the end: land at the end (the next chunk reports it).
            Err(SymError::SeekError(SeekErrorKind::OutOfRange)) => {
                self.at_end = true;
                return Ok(self.duration_ms.map_or(ms, |d| d.min(ms)));
            }
            // A failed source read while seeking (the network) is a read error: trying again
            // may work.
            Err(SymError::IoError(e)) => return Err(DecodeError::Io(e)),
            Err(e) => {
                return Err(match take_error(&self.source_error) {
                    Some(source) => DecodeError::Io(source),
                    None => DecodeError::Seek(e.to_string()),
                });
            }
        };
        self.packets.reset();
        // The reader may land before the target; next_chunk drops what comes before it.
        // Without a time base that trim isn't possible and the landing is approximate.
        let Some(tb) = self.time_base else {
            return Ok(ms);
        };
        self.seek_target = tb.calc_time(seeked.required_ts).map(|t| t.as_secs_f64());
        Ok(to_ms(tb, seeked.required_ts).unwrap_or(ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::fs::File;

    /// Wraps a decoder, holding its output back `lag` packets, like `MediaCodec`.
    struct Late {
        inner: Box<dyn Packets>,
        held: VecDeque<(Vec<f32>, Decoded)>,
        lag: usize,
    }

    impl Packets for Late {
        fn format(&self) -> Result<Format, DecodeError> {
            self.inner.format()
        }

        fn decode(
            &mut self,
            packet: &Packet,
            span: Option<(f64, f64)>,
            out: &mut Vec<f32>,
        ) -> Result<Option<Decoded>, PacketError> {
            let mut now = Vec::new();
            if let Some(d) = self.inner.decode(packet, span, &mut now)? {
                self.held.push_back((now, d));
            }
            if self.held.len() <= self.lag {
                return Ok(None);
            }
            self.finish(out)
        }

        fn finish(&mut self, out: &mut Vec<f32>) -> Result<Option<Decoded>, PacketError> {
            Ok(self.held.pop_front().map(|(samples, d)| {
                *out = samples;
                d
            }))
        }

        fn reset(&mut self) {
            self.inner.reset();
            self.held.clear();
        }
    }

    /// A placeholder while the real decoder is moved into [`Late`].
    struct Nothing;

    impl Packets for Nothing {
        fn format(&self) -> Result<Format, DecodeError> {
            Ok(Format {
                sample_rate: 1,
                channels: 1,
            })
        }

        fn decode(
            &mut self,
            _: &Packet,
            _: Option<(f64, f64)>,
            _: &mut Vec<f32>,
        ) -> Result<Option<Decoded>, PacketError> {
            Ok(None)
        }

        fn finish(&mut self, _: &mut Vec<f32>) -> Result<Option<Decoded>, PacketError> {
            Ok(None)
        }

        fn reset(&mut self) {}
    }

    /// An MP3 behind an `ID3v2` tag larger than the probe's 1 MB scan (cover art; Darknet
    /// Diaries' is 1.36 MB): the tag is read and skipped, not scanned as junk.
    #[test]
    fn an_mp3_behind_a_large_id3_tag_opens() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/tone_44k_stereo.mp3");
        let audio = std::fs::read(path).unwrap();
        // ID3v2.3, no flags, 1.2 MB of padding (zeros), the size as a synchsafe integer.
        let size: u32 = 1_200_000;
        let mut file = b"ID3\x03\x00\x00".to_vec();
        file.extend(
            [
                (size >> 21) & 0x7f,
                (size >> 14) & 0x7f,
                (size >> 7) & 0x7f,
                size & 0x7f,
            ]
            .map(|b| u8::try_from(b).unwrap()),
        );
        file.extend(std::iter::repeat_n(0u8, size as usize));
        file.extend(audio);
        let mut d = SymphoniaDecoder::open(Box::new(std::io::Cursor::new(file))).unwrap();
        let mut out = Vec::new();
        assert!(d.next_chunk(&mut out).unwrap(), "it decodes");
        assert_ne!(out.len(), 0);
    }

    fn open(name: &str, lag: Option<usize>) -> SymphoniaDecoder {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        let mut d = SymphoniaDecoder::open(Box::new(File::open(path).unwrap())).unwrap();
        if let Some(lag) = lag {
            let inner = std::mem::replace(&mut d.packets, Box::new(Nothing));
            d.packets = Box::new(Late {
                inner,
                held: VecDeque::new(),
                lag,
            });
        }
        d
    }

    fn rest(d: &mut SymphoniaDecoder) -> Vec<f32> {
        let mut all = Vec::new();
        let mut chunk = Vec::new();
        while d.next_chunk(&mut chunk).unwrap() {
            all.extend_from_slice(&chunk);
        }
        assert!(!d.next_chunk(&mut chunk).unwrap(), "the end stays the end");
        all
    }

    #[test]
    fn a_decoder_that_answers_late_loses_nothing_and_seeks_exactly() {
        for name in [
            "tone_44k_stereo.flac",
            "tone_44k_stereo.mp3",
            "tone_44k_stereo.ogg",
        ] {
            let mut direct = open(name, None);
            let mut late = open(name, Some(3));
            // Everything, drained at the end.
            assert_eq!(rest(&mut late), rest(&mut direct), "{name}");
            // A seek: the audio before the target goes by the output's own start time.
            assert_eq!(
                late.seek(1234).unwrap(),
                direct.seek(1234).unwrap(),
                "{name}"
            );
            assert_eq!(rest(&mut late), rest(&mut direct), "{name} after a seek");
        }
    }
}
