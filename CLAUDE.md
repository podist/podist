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
12. `11-known-issues.md` — known issues, fixes awaiting confirmation, to-dos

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
  `cargo deny check licenses` enforces the split; `scripts/check-deps.sh` enforces which
  crate may depend on which (01).
- 100% free software. No proprietary dependencies, services, analytics, or crash reporters.
  Every build must work from a clean checkout on F-Droid's build servers.
- Local-first: no accounts, no sync, no server of our own.
- All user-visible text lives in `strings.xml` (Compose `stringResource`), never hard-coded.
- Work milestone by milestone (07). Tick checkboxes when a task lands. Record any design
  decision in 09 before or with the code.
- Before merging any branch: run the full branch close-out below.
- If the plan and the code disagree, stop and update the plan (or ask) rather than drift.

## Working process
- **Branches.** One branch per M0 step or milestone task group (e.g. `m0-rust-workspace`).
  Never commit to `main` directly. Small commits, one per task where possible; the commit
  that completes a task ticks its box in 07 and adds a 09 entry if a decision was made.
  Plan docs change in the same branch as the code that changes them.
- **Pushing.** `main` is on GitHub (public, since 2026-12-20). Push only when the user asks;
  no PRs. `main` changes only by merging a closed-out branch.
- **Known issues.** Keep `docs/plan/11-known-issues.md` current: add what's found, move a
  fix to "waiting for confirmation", remove it once confirmed (with its 07 box).
- **Stop and ask; don't decide alone:**
  - anything that changes how a feature from 00 (R1–R15) behaves for the user: smart skip,
    skip at start, playback, gapless transitions, speed, downloads, cleanup, played rule,
    episode order, search, artwork, notification controls, and so on
  - the plan and the code disagree, or a crate/API doesn't behave as the plan assumes
  - anything that would add a decision to 09
  Small, reversible implementation choices: make them and list them in the close-out summary.
- **Devices.** Claude drives the emulator and adb (install, logcat, `am kill`, screenshots).
  The user runs the physical-device and car checks in 08 from a short checklist Claude provides.

## Branch close-out (before every merge)
1. **Gates.** All must pass; no merging with a failure. Run them with `./scripts/gates.sh`,
   which stops at the first failure and prints test counts, coverage and uncovered lines.
   Run it as its own command, unpiped (its output is already short), and merge only in a
   later command after it has passed. Never `./scripts/gates.sh | grep … && git merge …`: the
   pipe's exit status hides failures. This let a clippy failure reach `main` twice.
   Same list as `.github/workflows/ci.yml`:
   - `./scripts/check-spdx.sh`, `./scripts/check-deps.sh`, `./scripts/check-vendored.sh`,
     `./scripts/check-ndk.sh`
   - in `rust/`: `cargo fmt --all --check`
   - `cargo clippy --workspace --all-targets --locked -- -D warnings` (lint policy below)
   - `cargo test --workspace --locked`
   - `cargo deny check`
   - `cargo llvm-cov --workspace --locked` (coverage report)
   - `cargo ndk -t <abi> --platform 28 clippy --workspace --locked -- -D warnings` for
     arm64-v8a, armeabi-v7a, x86_64 (Android-only code is only linted here; needs the NDK C
     compiler: aws-lc-sys builds C)
   - in `android/`: `./gradlew ktlintCheck lintDebug testDebugUnitTest` (Android Lint, warnings as errors)
2. **Coverage.** Aim for near 100% line coverage. Every uncovered region is either tested
   or listed in the summary with its reason (e.g. AAudio callback glue, JNI shim, code only
   reachable on a device). Pure policy functions have no exceptions.
3. **Code review.** Run `/code-review high` on the branch diff against `main`, plus a full
   read-through of the diff. Fix confirmed findings, then re-run the gates.
4. **Plan in sync.** 07 boxes ticked, 09 updated, 11 current, docs match the code.
5. **Summary to the user:** what landed; gate results with numbers (test count, coverage %);
   review findings and how each was handled; choices made; anything surprising.
   If nothing in it needs the user's input, merge (`git merge --no-ff`), delete the branch
   and continue with the next one. If it holds a question or a decision for the user (see
   "Stop and ask"), wait for their answer before merging.

## Lint policy
- `[workspace.lints]` in `rust/Cargo.toml`; every crate sets `lints.workspace = true`.
- clippy `all` + `pedantic` at warn (denied by `-D warnings`).
- `unwrap_used`, `expect_used`, `panic` denied outside tests (`clippy.toml`:
  `allow-unwrap-in-tests`, `allow-expect-in-tests`).
- Suppress only with `#[expect(lint, reason = "...")]`, never a bare `#[allow]` (enforced by
  `allow_attributes` and `allow_attributes_without_reason`).
- Product names that pedantic `doc_markdown` flags go in `clippy.toml` `doc-valid-idents`.
- Kotlin: Android Lint with warnings as errors, plus ktlint (D31). Vendored code is excluded
  from ktlint and SPDX checks but not from Android Lint.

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
    core/           (GPL)    package podist-core;    library, feeds, db, search, artwork, downloads, policies, smart skip
    ffi/            (GPL)    package podist-ffi;    UniFFI surface + AndroidInit shim; the only crate Kotlin sees
    cli/            (GPL)    package podist-cli;    desktop dev tool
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
- `cargo run -p podist-cli -- play <file>... [--speed 1.4]` (keys: space, ←/→, [/], n, q; URLs from M5)
- `cargo run -p podist-cli -- import <feed-url>`
- `cargo run -p podist-cli -- silences <file>` (smart-skip tuning, see 10)
- `./gradlew :app:installDebug` from `android/` (Gradle invokes cargo-ndk and uniffi-bindgen;
  needs no env vars: JDK 21, SDK and NDK are found by Gradle, cargo via PATH or ~/.cargo/bin)
- `.env` (via direnv) is only for running `cargo ndk`, `adb` and `sdkmanager` by hand
- `scripts/device-decode-tests.sh`: audio-engine decoder tests on the connected device
  (the platform decoder, MediaCodec, exists only there; 08)
- `scripts/fdroid-build.sh [ref]`: F-Droid build of a commit in Docker (~25 min); at each
  milestone end and before releases
