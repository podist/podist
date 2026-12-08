# CLAUDE.md

podist: minimalist Android podcast player. Rust core, thin Kotlin shell, Zune HD–inspired UI.
GPL-3.0-or-later (audio crates MIT). Distributed only through F-Droid.
Repo: https://github.com/podist/podist · Package ID: `io.github.podist.app` (never change it).

## Read before working
Plan lives in `docs/plan/`. Read in order when starting a milestone:

1. `00-vision.md` — goals, requirement IDs (R*), lessons (L*), non-goals
2. `01-architecture.md` — crates, licenses, threading, FFI, build
3. `02-audio-engine.md` — decode → resample → stretch → AAudio pipeline
4. `03-library-feeds-search.md` — SQLite schema, feeds, rules, search, artwork
5. `04-downloads.md` — download integrity, smart download, cleanup
6. `05-android-shell.md` — Media3 service, notification, focus, EQ, backup, Android Auto
7. `06-ui-design.md` — design tokens, components, screens, help copy
8. `07-milestones.md` — ordered task list with acceptance criteria
9. `08-testing.md` — test strategy and device checklists
10. `09-decisions.md` — decision log and open questions
11. `10-smart-skip.md` — tap-driven skip to silence

## Ground rules
- Logic lives in Rust. Kotlin only does what only the JVM can do (list in 05).
- All Rust↔Kotlin calls go through UniFFI in `rust/crates/ffi`. The single exception is
  `AndroidInit` (one JNI function, `rust/crates/ffi/src/android_init.rs` +
  `android/bindings/.../NativeInit.kt`) that hands the application `Context` to Rust
  for TLS. Do not add other JNI.
- Audio callback thread: no allocation, no locks, no logging, no I/O, no panics.
- `audio-engine`, `audio-aaudio`, `audio-cpal` are MIT, must not depend on `core`, `ffi`,
  any GPL crate, Android UI, or podcast concepts. They are reused by future audio projects.
- The app and `core`, `ffi`, `cli` are GPL-3.0-or-later. Every source file has an SPDX header.
  `cargo deny check licenses` enforces the split in CI.
- 100% free software. No proprietary dependencies, services, analytics, or crash reporters.
  Every build must work from a clean checkout on F-Droid's build servers.
- Local-first: no accounts, no sync, no server of our own.
- All user-visible text lives in `strings.xml` (Compose `stringResource`), never hard-coded.
- Work milestone by milestone (07). Tick checkboxes when a task lands. Record any design
  decision in 09 before or with the code.
- Before calling a task done: `cargo test --workspace`, `cargo clippy --workspace -- -D warnings`,
  `cargo deny check`, and `./gradlew testDebugUnitTest`.
- If the plan and the code disagree, stop and update the plan (or ask) rather than drift.

## Repo layout (created in M0)
```
rust/
  Cargo.toml                 workspace
  rust-toolchain.toml        pinned Rust version
  deny.toml                  license and advisory policy
  crates/
    audio-engine/   (MIT)    sources, decode, resample, stretch, ring, silence analysis, Sink trait
    audio-aaudio/   (MIT)    AAudio Sink (android only)
    audio-cpal/     (MIT)    host Sink for desktop dev/testing
    core/           (GPL)    library, feeds, db, search, artwork, downloads, policies, smart skip
    ffi/            (GPL)    UniFFI surface + AndroidInit shim; the only crate Kotlin sees
    cli/            (GPL)    desktop dev tool
android/
  app/                       Compose UI, Application init
  playback/                  PlaybackService (MediaLibraryService), RustPlayer
  work/                      WorkManager workers, UIDT job
  bindings/                  generated UniFFI Kotlin (build output) + NativeInit
fastlane/metadata/android/   F-Droid listing text and changelogs
docs/plan/                   this plan
```

## Commands (wired up in M0)
- `cargo test --workspace`
- `cargo run -p cli -- play <path-or-url> [--speed 1.4]`
- `cargo run -p cli -- import <feed-url>`
- `cargo run -p cli -- silences <file>` (smart-skip tuning, see 10)
- `./gradlew :app:installDebug` (Gradle invokes cargo-ndk and uniffi-bindgen)
