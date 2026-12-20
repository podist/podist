<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# podist

A minimalist Android podcast player: a Rust core, a thin Kotlin shell, a Zune HD–inspired
UI. Free software (GPL-3.0-or-later; the audio crates are MIT), local-first, distributed
only through F-Droid.

This README is for developers. The design, its decisions and the milestone plan live in
[`docs/plan/`](docs/plan/) (start with `00-vision.md`; what's known to be wrong or left to do is in
[`11-known-issues.md`](docs/plan/11-known-issues.md)); working rules for this repo are
in [`CLAUDE.md`](CLAUDE.md).

## Layout

```
rust/crates/
  audio-engine/   (MIT)  decode → resample → stretch → sink, silence analysis
  audio-aaudio/   (MIT)  the Android audio sink
  audio-cpal/     (MIT)  a desktop sink, for the CLI and tests
  core/           (GPL)  library, feeds, SQLite, search, artwork, downloads, policies
  ffi/            (GPL)  the UniFFI surface Kotlin sees (and one JNI init shim)
  cli/            (GPL)  a desktop dev tool
android/
  app/        Compose UI        playback/  Media3 service, the Rust player
  work/       WorkManager jobs  bindings/  generated UniFFI Kotlin
docs/plan/    the plan          scripts/   gates and helpers
```

Logic lives in Rust; Kotlin does only what needs the JVM. The audio crates may not depend
on the GPL crates (`scripts/check-deps.sh` and `cargo deny` enforce it).

## Setup

- Rust via [rustup](https://rustup.rs): the toolchain and Android targets are pinned in
  `rust/rust-toolchain.toml` and install on first use.
- JDK 21 and the Android SDK; Gradle finds the SDK and the NDK it needs.
- `cargo install cargo-ndk cargo-deny cargo-llvm-cov` (the gates use them).
- [`just`](https://just.systems) for the commands below (optional: each is a one-liner).
- To run `cargo ndk`, `adb` or `sdkmanager` by hand, copy `.env.example` to `.env` and
  fill in your paths (direnv loads it; `just` does too). It's never committed.

## Commands

```
just              list everything
just install      build and install the debug app on a device or emulator
just run          …and start it
just logcat       the app's log
just test         Rust tests          just lint    clippy, Android Lint, ktlint
just fmt          format Rust/Kotlin  just gates   every close-out gate
just apk          an arm64 release APK, debug-signed, for testing on a phone
just play f.mp3   play files on the desktop
just import URL   subscribe with the desktop CLI
just silences F   a file's silences and where smart skip lands
just device-tests decoder tests on the device (MediaCodec)
just fdroid       build like F-Droid does (Docker, ~25 min)
```

## Contributing

Work happens on a branch per task. Before merging, `just gates` must pass. It runs fmt,
clippy (host and the three Android ABIs), tests, `cargo deny`, coverage, the SPDX and
dependency checks, and Android Lint with ktlint, and it stops at the first failure. Every
source file carries an SPDX header; user-visible text lives in `strings.xml`; no
proprietary dependencies or services.
