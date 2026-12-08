# 10 — Smart skip

Covers R14 and the snap option of R15. Goal: get past ad breaks and segments with fewer
presses, without ever skipping more than the user meant to. Builds on 02, 03, 04, 05.

## Gestures
| Input | Default behaviour | With "smart single tap" on |
|-------|-------------------|----------------------------|
| Single tap forward | +30 s | Next silence within 60 s, else +30 s |
| Single tap back | −15 s | Previous silence within 60 s, else −15 s |
| Double tap forward | Next silence within 2 min, else +30 s | same |
| Double tap back | Previous silence within 2 min, else −15 s | same |

- Double tap = second tap within 350 ms of the first. A single tap acts once the 350 ms
  window passes (this delay applies to all inputs).
- Three or more taps count as one double tap. No escalation.
- Same logic for app buttons, notification, Bluetooth, headset next/previous and car
  controls; tap timing lives in core (D22).
- Fixed steps (15/30 s), smart single tap and distances are global settings; smart single
  tap can be overridden per podcast.

## Over-skipping guards
- Minimum distance: ignore silences starting less than 5 s ahead (forward) or ending less
  than 5 s behind (back).
- Maximum distance: 2 min for double taps, 60 s for smart single taps (settings).
- No qualifying silence → fixed step. Never jump into unanalysed audio beyond the buffered region.
- Never cross an episode boundary; forward past the end clamps to the end.

## Landing point
Seek to `silence.end_ms − 150 ms`, so playback resumes just before speech returns.
A 10 ms fade (02) prevents clicks.

## What counts as silence
- Analysis: mono downmix, 10 ms frames, short-term level.
- Reference level: median level of voiced frames across the episode (or the analysed region
  so far, for streams).
- Silence: a run of frames ≥30 dB below the reference (floor −60 dBFS) lasting ≥600 ms.
  Threshold and minimum duration are advanced settings.
- Stored in the `silence` table (03) as `(start_ms, end_ms)`.

## When analysis runs
- One path for downloads and streams (D26): the analysis thread reads the download file as
  it grows (the `.part` behind the frontier, then the complete file), on a low-priority
  thread, never the playback decode thread. No charging requirement: it takes seconds per
  episode, and waiting would leave fresh downloads without smart skip (D24).
- Audio past the analysed region has no silence data, so skips there use the fixed step.
  This covers `RangeSource` playback (02), which only happens after a long seek or a
  mid-file resume with no file on disk. It heals itself: once the download passes the
  playback position, the next skip lands in analysed audio and moves playback onto the file.
- The reference level comes from everything analysed so far.
- Results are tied to the exact file version (`file_etag` + byte length, L1). A new fetch
  invalidates them and re-runs analysis.

## Core API
- `fn resolve_skip(pos_ms, direction, tap: Single|Double, settings, silences) -> target_ms`:
  pure, table-tested.
- Skip at start with snap (R15) uses the same silence data: nearest silence end within
  ±5 s of `skip_start_s`, else the plain value. On a stream, playback briefly waits for the
  download to cover that region (02).
- Core's tap counter receives every `skip_input`, waits out the 350 ms window on a tokio
  timer, calls `resolve_skip`, sends the engine a plain seek, and emits `smart_skip_landed`
  when the target came from a silence. The engine never sees taps or silences (D22).

## UI (06)
- No markers on the progress line.
- Light haptic tick when a jump lands on a silence; none for a fixed-step fallback.
- Settings: smart single tap toggle, max distance for double and single taps, minimum
  silence length.

## Tuning (O15)
All thresholds are starting values: 2 min / 60 s max distance, 5 s min distance,
600 ms / −30 dB silence, 350 ms double-tap window, 150 ms landing offset.
- Debug builds log each smart jump locally: input, tap type, distance, silence length,
  fallback used, and whether a back-skip followed within 10 s (likely over-skip).
- `cli silences <file>` prints detected silences and where each gesture would land, for
  tuning on desktop.
- Record final values in 09 when changed.

## Later (see 09)
Automatic skipping (O11); chapter edges, repeated-audio fingerprints and transcripts as
extra break sources (O12).
