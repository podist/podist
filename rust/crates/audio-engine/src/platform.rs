// SPDX-License-Identifier: MIT
//! Which tracks the platform decoder takes, and how it's set up (02: Android `MediaCodec`
//! for HE-AAC and Opus). Pure, so it's tested on every host; only Android has the decoder.

use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_OPUS};

/// A platform decoder's setup for a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlatformCodec {
    pub mime: &'static str,
    /// Codec-specific data, `csd-0`, `csd-1`, … in order.
    pub csd: Vec<Vec<u8>>,
    /// The output's rate and channels as far as the setup says (the decoder's own output
    /// format wins once it reports one).
    pub sample_rate: u32,
    pub channels: u16,
}

/// The platform decoder's setup for `params`, if it should take the track: Opus (symphonia
/// has no decoder) and AAC that uses SBR (symphonia decodes only the core, at half rate:
/// dull). `None` leaves the track to symphonia.
pub(crate) fn platform_codec(params: &AudioCodecParameters) -> Option<PlatformCodec> {
    let channels = params
        .channels
        .as_ref()
        .and_then(|c| u16::try_from(c.count()).ok());
    if params.codec == CODEC_ID_OPUS {
        opus(params.extra_data.as_deref()?)
    } else if params.codec == CODEC_ID_AAC {
        match params.extra_data.as_deref() {
            Some(asc) => aac(asc, channels),
            // Raw ADTS comes without a config: an AAC-LC one from its header's rate and
            // channels, so implicitly signalled HE-AAC (a low LC core) is still caught.
            None => aac(&lc_config(params.sample_rate?, channels?)?, channels),
        }
    } else {
        None
    }
}

/// A 2-byte AAC-LC `AudioSpecificConfig` for `rate` and `channels` (1–6, or 8 as 7).
fn lc_config(rate: u32, channels: u16) -> Option<Vec<u8>> {
    let index = u16::try_from(RATES.iter().position(|&r| r == rate)?).ok()?;
    let config = match channels {
        1..=6 => channels,
        8 => 7,
        _ => return None,
    };
    // object type 2 (5 bits), rate index (4), channel config (4), three zero flags.
    let bits = (2 << 11) | (index << 7) | (config << 3);
    Some(bits.to_be_bytes().to_vec())
}

/// Opus from its `OpusHead` (RFC 7845): `csd-0` the header, `csd-1` the pre-skip and
/// `csd-2` the seek pre-roll, both in nanoseconds (`MediaCodec`'s Opus setup). The pre-roll
/// is 0: the platform would drop that much after every seek, and the decoder already drops
/// what comes before a seek's target by the output's own time.
fn opus(head: &[u8]) -> Option<PlatformCodec> {
    if head.len() < 19 || !head.starts_with(b"OpusHead") {
        return None;
    }
    let channels = u16::from(head[9]);
    let pre_skip = u64::from(u16::from_le_bytes([head[10], head[11]]));
    let ns = |n: u64| i64::try_from(n).unwrap_or(i64::MAX).to_le_bytes().to_vec();
    Some(PlatformCodec {
        mime: "audio/opus",
        csd: vec![head.to_vec(), ns(pre_skip * 1_000_000_000 / 48_000), ns(0)],
        sample_rate: 48_000,
        channels: channels.max(1),
    })
}

/// AAC from its `AudioSpecificConfig` (ISO 14496-3): taken when it signals SBR (HE-AAC,
/// object type 5) or PS (HE-AAC v2, 29), or when an AAC-LC core runs at 24 kHz or less,
/// which is how implicitly signalled HE-AAC looks.
fn aac(asc: &[u8], container_channels: Option<u16>) -> Option<PlatformCodec> {
    let mut bits = Bits::new(asc);
    let object_type = object_type(&mut bits)?;
    let core_rate = rate(&mut bits)?;
    let channel_config = u16::try_from(bits.take(4)?).ok()?;
    let (sample_rate, channels) = match object_type {
        5 | 29 => {
            let rate = rate(&mut bits)?;
            // PS makes stereo out of a mono core.
            let ch = if object_type == 29 { 2 } else { channel_config };
            (rate, ch)
        }
        2 if core_rate <= 24_000 => (core_rate * 2, channel_config),
        _ => return None,
    };
    let channels = if channels == 0 {
        container_channels.unwrap_or(2)
    } else {
        channels
    };
    Some(PlatformCodec {
        mime: "audio/mp4a-latm",
        csd: vec![asc.to_vec()],
        sample_rate,
        channels,
    })
}

fn object_type(bits: &mut Bits<'_>) -> Option<u32> {
    match bits.take(5)? {
        31 => Some(32 + bits.take(6)?),
        t => Some(t),
    }
}

/// The AAC sampling frequency indexes.
const RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

fn rate(bits: &mut Bits<'_>) -> Option<u32> {
    match bits.take(4)? {
        15 => bits.take(24),
        i => RATES.get(usize::try_from(i).ok()?).copied(),
    }
}

/// Reads big-endian bit fields.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            let byte = self.data.get(self.pos / 8)?;
            let bit = (byte >> (7 - self.pos % 8)) & 1;
            v = (v << 1) | u32::from(bit);
            self.pos += 1;
        }
        Some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use symphonia::core::audio::Channels;
    use symphonia::core::codecs::audio::well_known::CODEC_ID_MP3;

    fn params(
        codec: symphonia::core::codecs::audio::AudioCodecId,
        extra: &[u8],
    ) -> AudioCodecParameters {
        let mut p = AudioCodecParameters::new();
        p.for_codec(codec).with_extra_data(Box::from(extra));
        p
    }

    #[test]
    fn opus_setup_from_its_header() {
        // OpusHead v1, 2 channels, pre-skip 312, 48 kHz input, gain 0, mapping family 0.
        let mut head = b"OpusHead".to_vec();
        head.extend_from_slice(&[1, 2, 0x38, 0x01, 0x80, 0xbb, 0, 0, 0, 0, 0]);
        let pc = platform_codec(&params(CODEC_ID_OPUS, &head)).unwrap();
        assert_eq!(
            (pc.mime, pc.sample_rate, pc.channels),
            ("audio/opus", 48_000, 2)
        );
        assert_eq!(pc.csd[0], head);
        assert_eq!(
            pc.csd[1],
            6_500_000_i64.to_le_bytes(),
            "312 samples at 48 kHz"
        );
        assert_eq!(
            pc.csd[2],
            0_i64.to_le_bytes(),
            "no pre-roll dropped by the platform"
        );
        assert_eq!(platform_codec(&params(CODEC_ID_OPUS, b"OpusTags")), None);
    }

    #[test]
    fn aac_with_sbr_or_a_low_core_goes_to_the_platform() {
        let aac = |asc: &[u8]| platform_codec(&params(CODEC_ID_AAC, asc));
        // HE-AAC: object type 5, core 22.05 kHz (7), stereo, extension 44.1 kHz (4).
        let he = aac(&[0b0010_1011, 0b1001_0010, 0b0000_0000]).unwrap();
        assert_eq!(
            (he.mime, he.sample_rate, he.channels),
            ("audio/mp4a-latm", 44_100, 2)
        );
        // HE-AAC v2: object type 29, mono core, PS makes stereo.
        let v2 = aac(&[0b1110_1011, 0b1000_1010, 0b0000_0000]).unwrap();
        assert_eq!((v2.sample_rate, v2.channels), (44_100, 2));
        // AAC-LC at 22.05 kHz: implicit SBR, doubled.
        let implicit = aac(&[0b0001_0011, 0b1001_0000]).unwrap();
        assert_eq!(implicit.sample_rate, 44_100);
        // AAC-LC at 44.1 kHz stays with symphonia.
        assert_eq!(aac(&[0b0001_0010, 0b0001_0000]), None);
        // An escaped object type, an explicit rate, a truncated config.
        assert_eq!(aac(&[0b1111_1000, 0, 0]), None);
        // An explicit 24-bit core rate of 12 kHz: implicit SBR, doubled.
        assert_eq!(
            aac(&[0x17, 0x80, 0x17, 0x70, 0x10]).unwrap().sample_rate,
            24_000
        );
        assert_eq!(aac(&[0b0010_1000]), None);
    }

    #[test]
    fn adts_without_a_config_gets_one_from_its_header() {
        let adts = |rate: u32, channels: usize| {
            let mut p = AudioCodecParameters::new();
            p.for_codec(CODEC_ID_AAC)
                .with_sample_rate(rate)
                .with_channels(Channels::Discrete(u16::try_from(channels).unwrap()));
            platform_codec(&p)
        };
        // A 22.05 kHz stereo LC core: implicit HE-AAC, to the platform at 44.1 kHz.
        let he = adts(22_050, 2).unwrap();
        assert_eq!(he.csd[0], [0b0001_0011, 0b1001_0000]);
        assert_eq!((he.sample_rate, he.channels), (44_100, 2));
        // 44.1 kHz LC stays; an odd rate or layout has no config.
        assert_eq!(adts(44_100, 2), None);
        assert_eq!(adts(22_000, 2), None);
        assert_eq!(adts(22_050, 7), None);
        assert_eq!(lc_config(22_050, 8).unwrap(), [0b0001_0011, 0b1011_1000]);
    }

    #[test]
    fn channel_config_zero_uses_the_container() {
        let mut p = params(CODEC_ID_AAC, &[0b0010_1011, 0b1000_0010, 0b0000_0000]);
        p.with_channels(Channels::Discrete(6));
        assert_eq!(platform_codec(&p).unwrap().channels, 6);
    }

    /// The fixtures' own setups: Opus and HE-AAC go to the platform, AAC-LC stays.
    #[test]
    fn the_fixtures_route_as_expected() {
        use symphonia::core::codecs::CodecParameters;
        use symphonia::core::formats::probe::Hint;
        use symphonia::core::formats::{FormatOptions, TrackType};
        use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
        use symphonia::core::meta::MetadataOptions;
        let setup = |name: &str| {
            let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name);
            let mss = MediaSourceStream::new(
                Box::new(std::fs::File::open(path).unwrap()),
                MediaSourceStreamOptions::default(),
            );
            let reader = symphonia::default::get_probe()
                .probe(
                    &Hint::new(),
                    mss,
                    FormatOptions::default(),
                    MetadataOptions::default(),
                )
                .unwrap();
            let track = reader.default_track(TrackType::Audio).unwrap();
            let Some(CodecParameters::Audio(params)) = &track.codec_params else {
                panic!("{name}: no audio parameters");
            };
            platform_codec(params)
        };
        let opus = setup("opus.ogg").unwrap();
        assert_eq!(
            (opus.mime, opus.sample_rate, opus.channels),
            ("audio/opus", 48_000, 2)
        );
        let he = setup("he_aac.m4a").unwrap();
        assert_eq!(
            (he.mime, he.sample_rate, he.channels),
            ("audio/mp4a-latm", 44_100, 2)
        );
        let adts = setup("he_aac.aac").unwrap();
        assert_eq!(
            (adts.sample_rate, adts.channels),
            (44_100, 2),
            "implicit SBR in ADTS"
        );
        assert_eq!(setup("adts.aac"), None);
        assert_eq!(setup("tone_44k_stereo.m4a"), None);
        assert_eq!(setup("tone_44k_stereo.mp3"), None);
    }

    #[test]
    fn other_codecs_and_missing_setup_stay_with_symphonia() {
        assert_eq!(platform_codec(&params(CODEC_ID_MP3, &[1, 2, 3])), None);
        let mut p = AudioCodecParameters::new();
        p.for_codec(CODEC_ID_AAC);
        assert_eq!(platform_codec(&p), None);
    }
}
