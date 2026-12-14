// SPDX-License-Identifier: MIT
//! The platform decoder on Android (02): NDK `AMediaCodec` decoding packets symphonia
//! demuxed, for HE-AAC and Opus (`platform` says which). It hands audio back a few packets
//! late; [`Packets`] carries each output's own start time, and `finish` drains it.

use std::time::Duration;

use ndk::media::media_codec::{
    DequeuedInputBufferResult, DequeuedOutputBufferInfoResult, MediaCodec, MediaCodecDirection,
};
use ndk::media::media_format::MediaFormat;
use symphonia::core::packet::Packet;

use crate::decode::{DecodeError, Decoded, Format, PacketError, Packets};
use crate::platform::PlatformCodec;

/// `MediaCodec.BUFFER_FLAG_END_OF_STREAM`.
const END_OF_STREAM: u32 = 4;
/// `AudioFormat.ENCODING_PCM_FLOAT`; 16-bit PCM (2) is the default.
const PCM_FLOAT: i32 = 4;
/// How long to wait for the codec to take a packet or give audio back.
const WAIT: Duration = Duration::from_millis(10);
/// Waits before giving up on the codec (2 s).
const MAX_WAITS: u32 = 200;

/// `MediaCodec` behind [`Packets`].
pub(crate) struct MediaCodecPackets {
    codec: MediaCodec,
    /// Kept to start over after the end of stream (see `reset`).
    setup: PlatformCodec,
    format: Format,
    float: bool,
    eos_sent: bool,
    /// The codec gave its end of stream: nothing more comes until a reset.
    eos_received: bool,
    /// The packet carrying end padding (the container says how much): from its start time
    /// (µs), only this many frames are real. Applied to its output whenever that comes.
    trim: Option<(u64, usize)>,
}

// SAFETY: an `AMediaCodec` may be used from any thread, one at a time (the NDK's
// synchronous API has no thread affinity); `MediaCodecPackets` is owned by one decoder
// and used only through `&mut self`.
unsafe impl Send for MediaCodecPackets {}

fn failed(what: &str, e: impl std::fmt::Display) -> PacketError {
    PacketError::Fatal(DecodeError::Damaged(format!(
        "platform decoder: {what}: {e}"
    )))
}

/// Audio collected from the codec for one [`Decoded`]: one format throughout.
#[derive(Debug, Default, Clone, Copy)]
struct Batch {
    start: Option<f64>,
    format: Option<Format>,
}

impl MediaCodecPackets {
    /// A started decoder for `setup`.
    ///
    /// # Errors
    /// If the device has no decoder for it or it won't start.
    pub(crate) fn new(setup: &PlatformCodec) -> Result<Self, String> {
        let codec = MediaCodec::from_decoder_type(setup.mime)
            .ok_or_else(|| format!("no decoder for {}", setup.mime))?;
        let mut format = MediaFormat::new();
        format.set_str("mime", setup.mime);
        format.set_i32(
            "sample-rate",
            i32::try_from(setup.sample_rate).unwrap_or(48_000),
        );
        format.set_i32("channel-count", i32::from(setup.channels));
        format.set_i32("pcm-encoding", PCM_FLOAT);
        for (i, csd) in setup.csd.iter().enumerate() {
            format.set_buffer(&format!("csd-{i}"), csd);
        }
        codec
            .configure(&format, None, MediaCodecDirection::Decoder)
            .map_err(|e| e.to_string())?;
        codec.start().map_err(|e| e.to_string())?;
        Ok(Self {
            codec,
            setup: setup.clone(),
            format: Format {
                sample_rate: setup.sample_rate,
                channels: setup.channels,
            },
            float: true,
            eos_sent: false,
            eos_received: false,
            trim: None,
        })
    }

    /// Queues `data` at `time_us` (an empty end-of-stream buffer with `flags`), collecting
    /// audio while it waits for room. A packet bigger than the codec's buffer is skipped (its
    /// buffer goes back empty).
    fn queue(
        &mut self,
        data: &[u8],
        time_us: u64,
        flags: u32,
        out: &mut Vec<f32>,
        batch: &mut Batch,
    ) -> Result<(), PacketError> {
        for _ in 0..MAX_WAITS {
            match self.codec.dequeue_input_buffer(WAIT) {
                Ok(DequeuedInputBufferResult::Buffer(mut buffer)) => {
                    let room = buffer.buffer_mut();
                    let size = if data.len() > room.len() {
                        0 // damaged or oversized: skipped, the buffer returned
                    } else {
                        for (dst, src) in room.iter_mut().zip(data) {
                            dst.write(*src);
                        }
                        data.len()
                    };
                    return self
                        .codec
                        .queue_input_buffer(buffer, 0, size, time_us, flags)
                        .map_err(|e| failed("queue", e));
                }
                Ok(DequeuedInputBufferResult::TryAgainLater) => {
                    self.collect(Duration::ZERO, out, batch)?;
                }
                Err(e) => return Err(failed("input", e)),
            }
        }
        Err(failed("input", "the codec stopped taking packets"))
    }

    /// Appends the audio ready within `wait`, in the batch's format: a format change with
    /// audio already in the batch waits for the next one.
    fn collect(
        &mut self,
        wait: Duration,
        out: &mut Vec<f32>,
        batch: &mut Batch,
    ) -> Result<(), PacketError> {
        while !self.eos_received && batch.format.is_none_or(|f| f == self.format) {
            match self.codec.dequeue_output_buffer(wait) {
                Ok(DequeuedOutputBufferInfoResult::Buffer(buffer)) => {
                    let info = *buffer.info();
                    // Only the valid bytes: the buffer is the codec's whole slot.
                    let offset = usize::try_from(info.offset()).unwrap_or(0);
                    let size = usize::try_from(info.size()).unwrap_or(0);
                    let mut bytes = buffer.buffer().get(offset..offset + size).unwrap_or(&[]);
                    // The padded packet's output keeps only its real frames.
                    if let Some((at, keep)) = self.trim
                        && u64::try_from(info.presentation_time_us()).is_ok_and(|t| t >= at)
                    {
                        let frame =
                            usize::from(self.format.channels) * if self.float { 4 } else { 2 };
                        bytes = &bytes[..bytes.len().min(keep * frame)];
                        self.trim = None;
                    }
                    if !bytes.is_empty() {
                        if batch.start.is_none() {
                            #[expect(clippy::cast_precision_loss, reason = "µs values fit")]
                            let s = info.presentation_time_us() as f64 / 1e6;
                            batch.start = Some(s);
                        }
                        batch.format = Some(self.format);
                        if self.float {
                            out.extend(
                                bytes
                                    .as_chunks::<4>()
                                    .0
                                    .iter()
                                    .map(|b| f32::from_le_bytes(*b)),
                            );
                        } else {
                            out.extend(
                                bytes
                                    .as_chunks::<2>()
                                    .0
                                    .iter()
                                    .map(|b| f32::from(i16::from_le_bytes(*b)) / 32_768.0),
                            );
                        }
                    }
                    self.eos_received = info.flags() & END_OF_STREAM != 0;
                    self.codec
                        .release_output_buffer(buffer, false)
                        .map_err(|e| failed("release", e))?;
                }
                Ok(DequeuedOutputBufferInfoResult::OutputFormatChanged) => {
                    let f = self.codec.output_format();
                    let rate = f.i32("sample-rate").and_then(|r| u32::try_from(r).ok());
                    let channels = f.i32("channel-count").and_then(|c| u16::try_from(c).ok());
                    if let (Some(sample_rate), Some(channels)) = (rate, channels) {
                        self.format = Format {
                            sample_rate,
                            channels,
                        };
                    }
                    // Not every decoder can give floats: then it says 16-bit.
                    self.float = f.i32("pcm-encoding").unwrap_or(2) == PCM_FLOAT;
                }
                Ok(DequeuedOutputBufferInfoResult::OutputBuffersChanged) => {}
                Ok(DequeuedOutputBufferInfoResult::TryAgainLater) => return Ok(()),
                Err(e) => return Err(failed("output", e)),
            }
        }
        Ok(())
    }
}

/// Audio in `out` as a [`Decoded`], if there is any.
fn decoded(out: &[f32], batch: Batch, span_known: bool) -> Option<Decoded> {
    let format = batch.format?;
    (!out.is_empty()).then_some(Decoded {
        format,
        // Without the track's time base the start isn't known: no seek trimming.
        start: batch.start.filter(|_| span_known),
    })
}

impl Packets for MediaCodecPackets {
    fn format(&self) -> Result<Format, DecodeError> {
        Ok(self.format)
    }

    fn decode(
        &mut self,
        packet: &Packet,
        span: Option<(f64, f64)>,
        out: &mut Vec<f32>,
    ) -> Result<Option<Decoded>, PacketError> {
        out.clear();
        let mut batch = Batch::default();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to non-negative; media positions are far below u64::MAX µs"
        )]
        let time_us = span.map_or(0, |(s, _)| (s.max(0.0) * 1e6).round() as u64);
        // The container's end padding (the last Opus page): `dur` is what's real. Its output
        // is matched from half a packet before its start: the platform's Opus decoder may
        // label output up to its pre-skip early (6.5 ms, emulator API 37).
        if packet.trim_end.get() > 0 {
            let frames = packet.dur.get().saturating_add(packet.trim_end.get());
            let half_us = frames * 500_000 / u64::from(self.format.sample_rate.max(1));
            self.trim = Some((
                time_us.saturating_sub(half_us),
                usize::try_from(packet.dur.get()).unwrap_or(0),
            ));
        }
        self.queue(&packet.data, time_us, 0, out, &mut batch)?;
        self.collect(Duration::ZERO, out, &mut batch)?;
        Ok(decoded(out, batch, span.is_some()))
    }

    fn finish(&mut self, out: &mut Vec<f32>) -> Result<Option<Decoded>, PacketError> {
        out.clear();
        let mut batch = Batch::default();
        if !self.eos_sent {
            self.queue(&[], 0, END_OF_STREAM, out, &mut batch)?;
            self.eos_sent = true;
        }
        // Everything it held, up to its end of stream (or a change of format).
        for _ in 0..MAX_WAITS {
            self.collect(WAIT, out, &mut batch)?;
            if self.eos_received || batch.format.is_some_and(|f| f != self.format) {
                break;
            }
        }
        Ok(decoded(out, batch, true))
    }

    fn reset(&mut self) {
        // Past its end of stream a flush isn't enough for every decoder (the platform's AAC
        // decodes nothing more, emulator API 37): start a new one. It mustn't drop Opus's
        // pre-skip again, which only belongs at the stream's start.
        if self.eos_sent {
            let mut setup = self.setup.clone();
            if setup.mime == "audio/opus"
                && let Some(pre_skip) = setup.csd.get_mut(1)
            {
                *pre_skip = 0_i64.to_le_bytes().to_vec();
            }
            if let Ok(fresh) = Self::new(&setup) {
                let (format, original) = (self.format, self.setup.clone());
                *self = fresh;
                self.format = format;
                self.setup = original;
                return;
            }
        }
        let _ = self.codec.flush();
        self.eos_sent = false;
        self.eos_received = false;
        self.trim = None;
    }
}
