#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Runs audio-engine's decoder tests on the connected device or emulator (08): the platform
# decoder (MediaCodec, for HE-AAC and Opus, 02) exists only there. Builds the test binary
# for the device's ABI, pushes it with the fixtures, runs it and fails if any test fails.
# Needs `cargo ndk` and `adb` (`.env` sets them up).
set -eu
cd "$(dirname "$0")/../rust"

abi=$(adb shell getprop ro.product.cpu.abi | tr -d '\r')
case "$abi" in
  arm64-v8a) triple=aarch64-linux-android ;;
  x86_64) triple=x86_64-linux-android ;;
  armeabi-v7a) triple=armv7-linux-androideabi ;;
  *) echo "unsupported device ABI: $abi"; exit 1 ;;
esac

cargo ndk -t "$abi" --platform 28 test -p audio-engine --test decode --locked --no-run
# The newest decode test binary for that target.
bin=$(find "target/$triple/debug" -name 'decode-*' -type f -perm -u+x -exec ls -t {} + | head -1)
[ -n "$bin" ] || { echo "no test binary for $triple"; exit 1; }

dir=/data/local/tmp/podist-decode
adb shell "rm -rf $dir && mkdir -p $dir/fixtures"
adb push "$bin" "$dir/decode" >/dev/null
adb push crates/audio-engine/tests/fixtures/. "$dir/fixtures/" >/dev/null
# adb shell's exit status is the command's: a failed test fails this script.
adb shell "cd $dir && chmod 755 decode && AUDIO_FIXTURES=$dir/fixtures ./decode --test-threads 1"
