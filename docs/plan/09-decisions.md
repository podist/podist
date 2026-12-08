# 09 — Decisions

## Decided
- **D1 Rust core, Kotlin/Compose shell.** Background playback, focus and EQ broadcast are
  JVM-only; everything else is Rust. Compose chosen over Slint for accessibility and Media3.
- **D2 Custom Rust audio engine instead of ExoPlayer.** Needed for the Rust-first goal and
  future audio projects. Escape hatch: an ExoPlayer-backed player could implement the same
  command interface if M2 slips badly.
- **D3 Local-first, no accounts or sync.** Avoids L2 entirely.
- **D4 One AAudio stream per session**, reused across episodes, stable session ID.
- **D5 minSdk 28.**
- **D6 No home-screen widget.** Notification uses system media controls; collapsed slots are
  play/pause, back, forward.
- **D7 Smart skip is tap-driven and bounded.** Double tap = jump to silence, optional smart
  single taps, fixed-step fallback, no escalation, no automatic skipping.
- **D8 Free software, F-Droid only.** No proprietary deps or services; reproducible builds.
- **D9 Search via Podcast Index only**, read-only key in source, keyless fallback, no Apple endpoints.
- **D10 Auto Backup of the database only**, plus OPML import/export in v1.
- **D11 Default order from `itunes:type`** (serial → oldest first, otherwise newest first);
  order shown only on the podcast screen.
- **D12 Played rule:** true end, or stop within a per-podcast tail (default 30 s) on a
  verified download.
- **D13 No global queue.** Each podcast continues to its next episode.
- **D14 Headset/car next/previous = in-app forward/back**, same tap counting.
- **D15 Android Auto via MediaLibraryService from day one**; Auto UI and help in M10.
- **D16 TLS via rustls-platform-verifier** (system trust store) with a one-function JNI init shim.
- **D17 App license GPL-3.0-or-later** (`android/`, `core`, `ffi`, `cli`).
- **D18 Per-podcast skip at start**, fresh starts only, "from start" undo, optional snap to
  nearest silence. No skip at end.
- **D19 Name: podist** (lowercase wordmark).
- **D20 Audio crates are MIT** (`audio-engine`, `audio-aaudio`, `audio-cpal`); never depend on GPL code.
- **D21 Hosted at github.com/podist/podist (org `podist`); package ID `io.github.podist.app`.**
  Releases tagged `vX.Y.Z` for F-Droid builds.

## Open (decide at the listed milestone)
| ID | Question | Options | Decide by |
|----|----------|---------|-----------|
| O6 | Time-stretch engine | wsola / Signalsmith Stretch | M6 |
| O7 | Font and default accent | Selawik / alternative; magenta / other | M7 |
| O8 | Wake lock during playback | none / partial wake lock | M2 |
| O9 | Large-button custom notification | system media controls only / custom layout (spike S1) | M2 |
| O11 | Automatic skipping | opt-in per podcast / never | after M8 |
| O12 | Extra break sources: chapter edges, repeated-audio fingerprints, transcripts | add / skip | after M8 |
| O15 | Smart-skip thresholds (start: 2 min double, 60 s single, 600 ms / −30 dB silence, 350 ms tap window, 150 ms landing offset) | tune from jump logs | end of M8 |

## Log
Add entries as `YYYY-MM-DD — Dn — decision — reason`.
