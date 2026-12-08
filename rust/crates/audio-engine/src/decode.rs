// SPDX-License-Identifier: MIT
//! Decoding to interleaved `f32` at the source's own rate and channel count (02).
//!
//! [`SymphoniaDecoder`] probes by content, never by file extension or MIME type (02), and
//! trims encoder delay and padding where the container signals it (MP3 LAME/Xing, Ogg,
//! FLAC, WAV). AAC in MP4 is not trimmed by symphonia (accepted, 02). Other decoders (the
//! Android `MediaCodec` fallback) implement the same [`Decoder`] trait.

use std::io;
use std::sync::{Arc, Mutex};

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase, Timestamp};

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
    #[error("seek failed: {0}")]
    Seek(String),
}

/// A source of decoded audio.
pub trait Decoder: Send {
    fn format(&self) -> Format;

    /// Playable duration, if the container says.
    fn duration_ms(&self) -> Option<u64>;

    /// Replaces `out` with the next chunk of interleaved samples. Returns `false` at the end
    /// of the stream (and leaves `out` empty).
    ///
    /// # Errors
    /// [`DecodeError::Io`] if the source fails; undecodable packets are skipped.
    fn next_chunk(&mut self, out: &mut Vec<f32>) -> Result<bool, DecodeError>;

    /// Moves so the next chunk starts at `ms` (sample-accurate). Returns where it landed:
    /// `ms`, or the end if `ms` is past it.
    ///
    /// # Errors
    /// [`DecodeError::Seek`] if the source can't seek there.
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

/// Wraps a source and remembers its first read or seek error. symphonia's probe turns read
/// errors into "no suitable format reader", which would make a dropped connection look like
/// a broken file; with this, `open` reports it as the I/O error it was.
struct Watched {
    inner: Box<dyn MediaSource>,
    error: Arc<Mutex<Option<io::Error>>>,
}

impl Watched {
    fn note<T>(&self, result: io::Result<T>) -> io::Result<T> {
        if let (Err(e), Ok(mut slot)) = (&result, self.error.lock()) {
            slot.get_or_insert_with(|| io::Error::new(e.kind(), e.to_string()));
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

impl SymphoniaDecoder {
    /// Probes `source` by content and opens its first audio track.
    ///
    /// # Errors
    /// [`DecodeError::Unsupported`] if it isn't audio we can decode; [`DecodeError::Io`] if
    /// reading fails.
    pub fn open(source: Box<dyn MediaSource>) -> Result<Self, DecodeError> {
        let error = Arc::new(Mutex::new(None));
        let watched = Watched {
            inner: source,
            error: Arc::clone(&error),
        };
        let mss = MediaSourceStream::new(Box::new(watched), MediaSourceStreamOptions::default());
        let reader = symphonia::default::get_probe()
            .probe(
                &Hint::new(),
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(
                |e| match error.lock().ok().and_then(|mut slot| slot.take()) {
                    Some(io) => DecodeError::Io(io),
                    None => unsupported(&e),
                },
            )?;
        let track = reader
            .default_track(TrackType::Audio)
            .ok_or_else(|| DecodeError::Unsupported("no audio track".into()))?;
        let Some(CodecParameters::Audio(params)) = &track.codec_params else {
            return Err(DecodeError::Unsupported("no audio codec parameters".into()));
        };
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| unsupported(&e))?;
        let sample_rate = params
            .sample_rate
            .ok_or_else(|| DecodeError::Unsupported("unknown sample rate".into()))?;
        let channels = params
            .channels
            .as_ref()
            .map(symphonia::core::audio::Channels::count)
            .and_then(|c| u16::try_from(c).ok())
            .filter(|&c| c > 0)
            .ok_or_else(|| DecodeError::Unsupported("unknown channel layout".into()))?;
        let time_base = track.time_base;
        let duration_ms = match (track.num_frames, time_base) {
            (Some(frames), Some(tb)) => to_ms(
                tb,
                Timestamp::new(i64::try_from(frames).unwrap_or(i64::MAX)),
            ),
            _ => None,
        };
        let track_id = track.id;
        Ok(Self {
            reader,
            decoder,
            track_id,
            time_base,
            format: Format {
                sample_rate,
                channels,
            },
            duration_ms,
            seek_target: None,
        })
    }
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

fn to_ms(tb: TimeBase, ts: Timestamp) -> Option<u64> {
    let secs = tb.calc_time(ts)?.as_secs_f64();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to non-negative; media lengths are far below u64::MAX ms"
    )]
    Some((secs * 1000.0).round().max(0.0) as u64)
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
        loop {
            let packet = match self.reader.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(false),
                // Some readers signal the end as an unexpected EOF.
                Err(SymError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    return Ok(false);
                }
                Err(SymError::IoError(e)) => return Err(DecodeError::Io(e)),
                Err(e) => return Err(DecodeError::Unsupported(e.to_string())),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let buf = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                // A damaged packet: skip it, keep playing.
                Err(SymError::DecodeError(_)) => continue,
                Err(SymError::IoError(e)) => return Err(DecodeError::Io(e)),
                Err(e) => return Err(DecodeError::Unsupported(e.to_string())),
            };
            buf.copy_to_vec_interleaved(out);
            let ch = usize::from(self.format.channels);
            let frames = out.len() / ch;
            if let (Some(target), Some(tb)) = (self.seek_target, self.time_base) {
                let end_ts = packet
                    .pts
                    .get()
                    .saturating_add(i64::try_from(packet.dur.get()).unwrap_or(i64::MAX));
                let end = tb
                    .calc_time(Timestamp::new(end_ts))
                    .map_or(target, |t| t.as_secs_f64());
                let drop = frames_before(target, end, frames, self.format.sample_rate);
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
        #[expect(clippy::cast_precision_loss, reason = "ms values stay far below 2^52")]
        let time = Time::try_from_secs_f64(ms as f64 / 1000.0)
            .ok_or_else(|| DecodeError::Seek(format!("bad position {ms} ms")))?;
        let seeked = self
            .reader
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| DecodeError::Seek(e.to_string()))?;
        self.decoder.reset();
        // The reader may land before the target; next_chunk drops what comes before it.
        self.seek_target = self
            .time_base
            .and_then(|tb| tb.calc_time(seeked.required_ts))
            .map(|t| t.as_secs_f64());
        Ok(self
            .time_base
            .and_then(|tb| to_ms(tb, seeked.required_ts))
            .unwrap_or(ms))
    }
}
