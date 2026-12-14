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
/// Waits for an input buffer before giving up on the codec.
const MAX_WAITS: u32 = 200;

/// `MediaCodec` behind [`Packets`].
pub(crate) struct MediaCodecPackets {
    codec: MediaCodec,
    /// Kept to start over after the end of stream (see `reset`).
    setup: PlatformCodec,
    format: Format,
    float: bool,
    eos_sent: bool,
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
        })
    }

    /// Queues `data` at `time_us` (an empty end-of-stream buffer with `flags`), collecting
    /// audio while it waits for room.
    fn queue(
        &mut self,
        data: &[u8],
        time_us: u64,
        flags: u32,
        out: &mut Vec<f32>,
        start: &mut Option<f64>,
    ) -> Result<(), PacketError> {
        for _ in 0..MAX_WAITS {
            match self.codec.dequeue_input_buffer(WAIT) {
                Ok(DequeuedInputBufferResult::Buffer(mut buffer)) => {
                    let room = buffer.buffer_mut();
                    if data.len() > room.len() {
                        return Err(PacketError::Damaged(
                            "packet larger than the codec's buffer".into(),
                        ));
                    }
                    for (dst, src) in room.iter_mut().zip(data) {
                        dst.write(*src);
                    }
                    return self
                        .codec
                        .queue_input_buffer(buffer, 0, data.len(), time_us, flags)
                        .map_err(|e| failed("queue", e));
                }
                Ok(DequeuedInputBufferResult::TryAgainLater) => {
                    self.collect(Duration::ZERO, out, start)?;
                }
                Err(e) => return Err(failed("input", e)),
            }
        }
        Err(failed("input", "the codec stopped taking packets"))
    }

    /// Appends the audio ready within `wait`. Returns true at the codec's end of stream.
    fn collect(
        &mut self,
        wait: Duration,
        out: &mut Vec<f32>,
        start: &mut Option<f64>,
    ) -> Result<bool, PacketError> {
        loop {
            match self.codec.dequeue_output_buffer(wait) {
                Ok(DequeuedOutputBufferInfoResult::Buffer(buffer)) => {
                    let info = *buffer.info();
                    let eos = info.flags() & END_OF_STREAM != 0;
                    let bytes = buffer.buffer();
                    if !bytes.is_empty() {
                        if start.is_none() {
                            #[expect(clippy::cast_precision_loss, reason = "µs values fit")]
                            let s = info.presentation_time_us() as f64 / 1e6;
                            *start = Some(s);
                        }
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
                    self.codec
                        .release_output_buffer(buffer, false)
                        .map_err(|e| failed("release", e))?;
                    if eos {
                        return Ok(true);
                    }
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
                Ok(DequeuedOutputBufferInfoResult::TryAgainLater) => return Ok(false),
                Err(e) => return Err(failed("output", e)),
            }
        }
    }

    fn decoded(&self, out: &[f32], start: Option<f64>) -> Option<Decoded> {
        (!out.is_empty()).then_some(Decoded {
            format: self.format,
            start,
        })
    }
}

impl Packets for MediaCodecPackets {
    fn format(&self) -> Format {
        self.format
    }

    fn decode(
        &mut self,
        packet: &Packet,
        span: Option<(f64, f64)>,
        out: &mut Vec<f32>,
    ) -> Result<Option<Decoded>, PacketError> {
        out.clear();
        let mut start = None;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to non-negative; media positions are far below u64::MAX µs"
        )]
        let time_us = span.map_or(0, |(s, _)| (s.max(0.0) * 1e6).round() as u64);
        self.queue(&packet.data, time_us, 0, out, &mut start)?;
        self.collect(Duration::ZERO, out, &mut start)?;
        // Without the track's time base the start isn't known: no seek trimming.
        let start = start.filter(|_| span.is_some());
        Ok(self.decoded(out, start))
    }

    fn finish(&mut self, out: &mut Vec<f32>) -> Result<Option<Decoded>, PacketError> {
        out.clear();
        let mut start = None;
        if !self.eos_sent {
            self.queue(&[], 0, END_OF_STREAM, out, &mut start)?;
            self.eos_sent = true;
        }
        // Until the codec's own end: everything it held comes out.
        for _ in 0..MAX_WAITS {
            if self.collect(WAIT, out, &mut start)? || !out.is_empty() {
                break;
            }
        }
        Ok(self.decoded(out, start))
    }

    fn reset(&mut self) {
        // Past its end of stream a flush isn't enough for every decoder (the platform's AAC
        // decodes nothing more, emulator API 37): start a new one, which keeps the format
        // found so far until the new one reports its own.
        if self.eos_sent {
            if let Ok(fresh) = Self::new(&self.setup) {
                let format = self.format;
                *self = fresh;
                self.format = format;
                return;
            }
        }
        let _ = self.codec.flush();
        self.eos_sent = false;
    }
}
