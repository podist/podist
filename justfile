# SPDX-License-Identifier: GPL-3.0-or-later
# Common developer commands. `just` lists them. Needs https://just.systems (`brew install
# just`, `cargo install just`). The recipes are thin: the scripts and tools do the work.

set dotenv-load := true

# List the recipes.
default:
    @just --list

# Every branch close-out gate (CLAUDE.md); stops at the first failure.
gates:
    ./scripts/gates.sh

# Rust tests.
test *args:
    cd rust && cargo test --workspace {{args}}

# Format Rust and Kotlin.
fmt:
    cd rust && cargo fmt --all
    cd android && ./gradlew ktlintFormat

# Lint: clippy (host) and Android Lint + ktlint.
lint:
    cd rust && cargo clippy --workspace --all-targets --locked -- -D warnings
    cd android && ./gradlew ktlintCheck lintDebug

# Build and install the debug app on the connected device or emulator.
install:
    cd android && ./gradlew :app:installDebug

# Start the app on the device.
run: install
    adb shell am start -n io.github.podist.app/.MainActivity

# The app's log (its process only).
logcat:
    adb logcat --pid=$(adb shell pidof io.github.podist.app)

# A release APK for arm64 phones, signed with the debug key, for testing on a phone
# (not for distribution: F-Droid builds and signs releases). Output: build/apk/.
apk:
    #!/bin/sh
    set -eu
    (cd android && ./gradlew :app:assembleRelease)
    bt=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
    out=build/apk; mkdir -p "$out"
    name=podist-$(git rev-parse --short HEAD)-arm64.apk
    cp android/app/build/outputs/apk/release/app-release-unsigned.apk "$out/unsigned.apk"
    zip -q -d "$out/unsigned.apk" 'lib/x86_64/*' 'lib/armeabi-v7a/*'
    "$bt/zipalign" -f -p 4 "$out/unsigned.apk" "$out/aligned.apk"
    "$bt/apksigner" sign --ks ~/.android/debug.keystore --ks-pass pass:android \
        --key-pass pass:android --ks-key-alias androiddebugkey --out "$out/$name" "$out/aligned.apk"
    rm "$out/unsigned.apk" "$out/aligned.apk"
    echo "$out/$name"

# Play audio files on the desktop (keys: space, ←/→, [/], n, q).
play *files:
    cd rust && cargo run -p podist-cli -- play {{files}}

# Subscribe to a feed with the desktop CLI (library in rust/podist-data).
import url:
    cd rust && cargo run -p podist-cli -- import {{url}}

# A file's silences and where smart skip lands from every minute (tuning, 10).
silences file:
    cd rust && cargo run -p podist-cli -- silences {{file}}

# audio-engine's decoder tests on the connected device (MediaCodec exists only there).
device-tests:
    ./scripts/device-decode-tests.sh

# Build a commit the way F-Droid does, in Docker (~25 min). Output: build/fdroid/.
fdroid ref="HEAD":
    ./scripts/fdroid-build.sh {{ref}}
