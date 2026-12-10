// SPDX-License-Identifier: MIT
//! Decoding to interleaved `f32` at the source's own rate and channel count (02).
//!
//! [`SymphoniaDecoder`] probes by content, never by file extension or MIME type (02), and
//! trims encoder delay and padding where the container signals it (MP3 LAME/Xing, Ogg,
//! FLAC, WAV). AAC in MP4 is not trimmed by symphonia (accepted, 02). Other decoders (the
//! Android `MediaCodec` fallback) implement the same [`Decoder`] trait.

use std::io;
use std::sync::{Arc, Mutex};

use symphonia::core::audio::Channels;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::{Error as SymError, SeekErrorKind};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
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

/// symphonia-backed [`Decoder`].
pub struct SymphoniaDecoder {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    format: Format,
    duration_ms: Option<u64>,
    /// After a seek: the target, in seconds. Output before it is dropped. Worked out per
    /// packet from its own timestamps, because decoders differ in how much they emit right
    /// after a reset (Vorbis emits nothing for the first packet, for example).
    seek_target: Option<f64>,
    /// Set by a seek past the end: the next chunk reports the end.
    at_end: bool,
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
        let reader = symphonia::default::get_probe()
            .probe(
                &Hint::new(),
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| match take_error(&source_error) {
                Some(io) => DecodeError::Io(io),
                None => unsupported(&e),
            })?;
        let track = reader
            .default_track(TrackType::Audio)
            .ok_or_else(|| DecodeError::Unsupported("no audio track".into()))?;
        let Some(CodecParameters::Audio(params)) = &track.codec_params else {
            return Err(DecodeError::Unsupported("no audio codec parameters".into()));
        };
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| unsupported(&e))?;
        // The decoder's parameters, not the container's: they can differ (an AAC
        // AudioSpecificConfig whose rate disagrees with the MP4 sample entry, for example).
        let dp = decoder.codec_params();
        let format = format_of(dp.sample_rate, dp.channels.as_ref())?;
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
            reader,
            decoder,
            track_id,
            time_base,
            format,
            duration_ms,
            seek_target: None,
            at_end: false,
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
}

fn take_error(slot: &Arc<Mutex<Option<io::Error>>>) -> Option<io::Error> {
    slot.lock().ok().and_then(|mut s| s.take())
}

/// How many of a packet's `frames` decoded frames fall before `target` seconds. The decoded
/// frames are the last `frames` of the packet's span, which ends at `end` seconds.
fn frames_before(target: f64, end: f64, frames: usize, rate: u32) -> usize {
    #[expect(clippy::cast_precision_loss, reason = "packet sizes are small")]
    let start = end - frames as f64 / f64::from(rate);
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
            let packet = match self.reader.next_packet() {
                Ok(Some(p)) => p,
                // Readers report the end as no packet or as an unexpected EOF, and some turn
                // a failed source read into either. It's only an ending if the source's last
                // read succeeded (02: a short read is not an ending).
                Ok(None) => return self.end_or_source_error(),
                Err(SymError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    return self.end_or_source_error();
                }
                Err(SymError::IoError(e)) => return Err(DecodeError::Io(e)),
                // Damaged container data (a bad Ogg page, lost MP4 sync): skip, within reason.
                Err(SymError::DecodeError(_)) if bad < MAX_BAD_PACKETS => {
                    bad += 1;
                    continue;
                }
                Err(e) => return Err(DecodeError::Damaged(e.to_string())),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let buf = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                // A damaged packet: skip it, keep playing.
                Err(SymError::DecodeError(_)) if bad < MAX_BAD_PACKETS => {
                    bad += 1;
                    continue;
                }
                Err(e) => return Err(DecodeError::Damaged(e.to_string())),
            };
            bad = 0;
            // Follow the decoded audio's own format if it differs from what we announced.
            let spec = buf.spec();
            let format = format_of(Some(spec.rate()), Some(spec.channels()))?;
            self.format = format;
            buf.copy_to_vec_interleaved(out);
            let ch = usize::from(format.channels);
            let frames = out.len() / ch;
            if let (Some(target), Some(tb)) = (self.seek_target, self.time_base) {
                let end_ts = packet
                    .pts
                    .get()
                    .saturating_add(i64::try_from(packet.dur.get()).unwrap_or(i64::MAX));
                let end = tb
                    .calc_time(Timestamp::new(end_ts))
                    .map_or(target, |t| t.as_secs_f64());
                let drop = frames_before(target, end, frames, format.sample_rate);
                out.drain(..drop * ch);
                if drop < frames {
                    self.seek_target = None; // reached it
                }
            }
            if !out.is_empty() {
                return Ok(true);
            }
        }
    }

    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError> {
        self.seek_target = None;
        self.at_end = false;
        #[expect(clippy::cast_precision_loss, reason = "ms values stay far below 2^52")]
        let time = Time::try_from_secs_f64(ms as f64 / 1000.0)
            .ok_or_else(|| DecodeError::Seek(format!("bad position {ms} ms")))?;
        let seeked = match self.reader.seek(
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
        self.decoder.reset();
        // The reader may land before the target; next_chunk drops what comes before it.
        // Without a time base that trim isn't possible and the landing is approximate.
        let Some(tb) = self.time_base else {
            return Ok(ms);
        };
        self.seek_target = tb.calc_time(seeked.required_ts).map(|t| t.as_secs_f64());
        Ok(to_ms(tb, seeked.required_ts).unwrap_or(ms))
    }
}
