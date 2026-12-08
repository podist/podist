# 08 — Testing

## Rust (host, CI)
- Policies (table-driven; add a case for every bug found): next episode, download plan,
  cleanup, played rule, order default, skip at start, `resolve_skip`.
- Feed parsing fixtures in `rust/crates/core/tests/feeds/`, including broken real-world feeds.
- Engine golden tests: decode → resample → compare against reference PCM within tolerance.
- Gap detector: render a playlist offline through the full pipeline with a null sink; assert
  no run of zero samples longer than 10 ms that isn't in the source, and output length matches
  expected within 1 frame per transition.
- Clock: at 1.0x and 1.5x, reported position after N output frames equals expected ±20 ms.
- DAI test server (L1): local HTTP server returning a different body and length on every
  request, honouring or ignoring `If-Range` at random. Assert: no spliced file, no early
  played, streaming restarts cleanly.
- Played rule: verified download + stop within tail → played; stream short read → not played;
  tail 0 → only true end counts.
- Order default: serial / episodic / missing `itunes:type`; user override survives refresh.
- Skip at start: applied on fresh start and auto-play next; not on resume, user seek to 0, or
  "from start"; ignored for episodes shorter than skip + 10 s; snap picks the nearest silence
  within ±5 s, else the plain value; no intro audio emitted before the seek.
- Smart skip: `resolve_skip` min/max distance, fallback, episode-end clamp, back direction;
  tap counter (300 ms apart = double, 400 ms = two singles); silence detector fixtures with
  inserted gaps of 300 ms, 600 ms, 2 s (only ≥600 ms reported; reference level adapts);
  new `file_etag` clears silences.

## Android (instrumented)
- `RustPlayer` command/state mapping with a fake `App`.
- Process death: `adb shell am kill <pkg>` mid-episode → reopen → position within 5 s.

## Device checklist (manual, each release)
A. Playback
- [ ] Wired headset button, Bluetooth headset play/pause/skip, lock screen controls
- [ ] Resume from notification after 10 min paused (L3)
- [ ] Unplug headphones → pauses
- [ ] Phone call / navigation prompt → pauses and resumes
- [ ] Route switch Bluetooth ↔ speaker mid-episode without glitch
- [ ] Screen off 30 min: no stalls
- [ ] Collapsed notification shows exactly play/pause, back, forward (Android 13+ and minSdk)
- [ ] Lock-screen media controls show the same three buttons
- [ ] Now-playing controls usable one-handed at 200% font scale; targets match 06
- [ ] Double tap forward from notification and from a wired headset lands on a pause
- [ ] Single tap acts after ~350 ms and no input feels unresponsive

B. System integration
- [ ] A system EQ app attaches and audibly changes output
- [ ] Doze: `adb shell dumpsys deviceidle force-idle`, playback continues
- [ ] Reboot → media button resumes last episode

C. Downloads
- [ ] Auto-downloads appear after periodic refresh on Wi-Fi only
- [ ] Storage cap respected; cleanup report matches policy
- [ ] User download completes with app in background (UIDT on 34+)

D. Backup and Android Auto
- [ ] `adb shell bmgr backupnow io.github.podist.app`, uninstall, reinstall, restore →
      podcasts, positions and settings return; no audio files restored
- [ ] Headset next/previous behave exactly like in-app forward/back (single and double)
- [ ] (M10) Android Auto in DHU shows the browse tree after enabling Unknown sources
- [ ] (M10) In-app Android Auto help matches the screens on a Pixel and a Samsung

## Devices
At least one recent Pixel and one Samsung mid-range; one device on minSdk.

## Performance targets
Cold start to library <600 ms; CPU while playing at 1.0x <3% on mid-range;
no underruns in an 8 h run.

## CI
In CI now (`.github/workflows/ci.yml`): `cargo test`, `clippy -D warnings`, `cargo deny check`,
coverage, the repo checks, the Android target checks and the Gradle gates.
Not in CI yet (manual until we push; add when we do): the F-Droid build and a reproducibility
check (build the release APK twice from clean checkouts and compare). Reproducibility only
holds on the same host platform (01), so that CI check must run on Linux x86_64 like F-Droid. `scripts/fdroid-build.sh` is the local F-Droid build (~25 min on Apple silicon,
emulated); run it at each milestone end and before every release.
