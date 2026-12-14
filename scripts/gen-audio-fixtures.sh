#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Regenerates the synthetic audio fixtures for audio-engine tests (tones, no third-party
# content). Needs ffmpeg and lame. The outputs are committed; rerun only to change them.
#
#   tone_44k_stereo.*  1.000 s (44 100 frames), 440 Hz left / 660 Hz right, amplitude 0.5
#   tone_48k_mono.wav  0.500 s (24 000 frames), 1 kHz, amplitude 0.5
#   opus.ogg, video_only.mp4, adts.aac, two_tracks.m4a, he_aac.m4a, he_aac.aac: edge cases,
#   see below
# (ffmpeg's sine source has amplitude 1/8, hence volume=4.)
set -eu
cd "$(dirname "$0")/../rust/crates/audio-engine/tests/fixtures"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
ff() { ffmpeg -hide_banner -loglevel error -y "$@"; }

ff -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=1" \
   -f lavfi -i "sine=frequency=660:sample_rate=44100:duration=1" \
   -filter_complex "[0][1]amerge=inputs=2,volume=4" -c:a pcm_s16le "$tmp/stereo.wav"

# lame writes the LAME/Xing header with encoder delay and padding (gapless, 02).
lame --quiet --noreplaygain -b 128 --resample 44.1 "$tmp/stereo.wav" tone_44k_stereo.mp3
ff -i "$tmp/stereo.wav" -c:a aac -b:a 64k -map_metadata -1 -fflags +bitexact tone_44k_stereo.m4a
ff -i "$tmp/stereo.wav" -c:a vorbis -strict experimental -map_metadata -1 -fflags +bitexact tone_44k_stereo.ogg
ff -i "$tmp/stereo.wav" -c:a flac -map_metadata -1 -fflags +bitexact tone_44k_stereo.flac
ff -f lavfi -i "sine=frequency=1000:sample_rate=48000:duration=0.5" -af volume=4 \
   -c:a pcm_s16le -map_metadata -1 -fflags +bitexact tone_48k_mono.wav

# Edge cases: Opus (no symphonia decoder: the MediaCodec fallback case), a video-only MP4
# (no audio track), raw ADTS AAC (no declared duration), an M4A with two audio tracks.
ff -i "$tmp/stereo.wav" -t 0.2 -c:a libopus -b:a 32k -map_metadata -1 -fflags +bitexact opus.ogg
ff -f lavfi -i "color=c=black:s=16x16:d=0.1" -c:v mpeg4 -map_metadata -1 -fflags +bitexact video_only.mp4
ff -i "$tmp/stereo.wav" -t 0.5 -c:a aac -b:a 64k -map_metadata -1 -fflags +bitexact -f adts adts.aac
ff -i "$tmp/stereo.wav" -f lavfi -i "sine=frequency=1000:sample_rate=44100:duration=0.3" \
   -map 1:a -map 0:a -t 0.3 -c:a aac -b:a 48k -map_metadata -1 -fflags +bitexact two_tracks.m4a
# HE-AAC (SBR): container says 44.1 kHz, the AAC core runs at 22.05 kHz. Needs macOS's
# AudioToolbox encoder (aac_at, profile 4 = HE-AAC).
ff -i "$tmp/stereo.wav" -c:a aac_at -profile:a 4 -b:a 32k -map_metadata -1 -fflags +bitexact he_aac.m4a
# The same as raw ADTS: no config, the header says AAC-LC at 22.05 kHz (implicit SBR).
ff -i "$tmp/stereo.wav" -c:a aac_at -profile:a 4 -b:a 32k -map_metadata -1 -fflags +bitexact -f adts he_aac.aac
ls -l
