# 02 — Audio engine

Covers R1, R2, R3, R6, R10, R15 and lessons L1, L4.

The engine is **tonearm** (MIT, https://github.com/podist/tonearm, shared with groovist;
D102): decode, resample, stretch, ring, renderer, sinks, the clock, gapless switching and
the stream lifecycle. Its design is tonearm's `docs/design.md`. This doc keeps what podist
builds on it: the podcast policy and how the app uses the engine.

## What podist asks of the engine
- One output stream reused across episodes; content type Speech, performance mode
  PowerSaving (tonearm's AAudio sink settings).
- Position persisted every 5 s while playing, and on pause, seek, episode change and service
  destroy. The played rule lives in core (03); the engine reports
  `EndOfStream { full_length_consumed }`.

## Who owns what (D52)
The engine is driven like a small REST resource, not by remote procedure calls: the caller
sets what it wants and reads back what is, and every change is answered.
- **Engine** (MIT, knows no podcasts) owns what is in the audio path: the current entry,
  the entry after it, the transition between them, positions. It is the only truth for
  what plays and what follows; it never decides what should.
- **Player** (`ffi`) owns library meaning: which episode should follow (the policy),
  opening sources, positions and played marks, retries. It never mirrors the engine's
  queue or infers what a request did: it reads the engine's status.
- **`RustPlayer`** (Kotlin) maps the player's state to Media3; no playback logic.

## Episode transitions (R2, R5, L4)
- When the current episode has <30 s left, core resolves the next episode (03); the engine
  opens its source and decoder, positioned at its skip-at-start point.
- If the next episode is not downloaded and not buffered enough, pause at the boundary with
  state `Buffering` rather than playing a partial start.
  Implementation (D52): the player asks the policy what follows the current entry 30 s
  before its end, again every 5 s, and at once when auto-play, a played mark or the order
  changes. When the answer changes it opens that episode and sets it as the engine's next
  entry (`set_next(current, entry)`), or sets none; the engine reports what it holds. A
  change takes effect up to the boundary (the engine discards a next entry's unheard
  audio if needed); once the next entry is heard it's too late, and the status shows it as
  current (its download may carry on; that's fine). A load also sets "nothing follows" for
  the entry it replaces, so a load that fails to open leaves nothing to follow. If the next
  entry hasn't opened by the end, the player shows `Buffering` there and it plays once it
  opens (`set_next` on an ended entry); a pause before then gives it up, and a failed open
  ends playback with the error. An episode of unknown duration has its next one asked for
  at its end. A next entry that opened but is short of data buffers like any stream. A
  failed current entry is never followed (the engine plays nothing after a failure).

## Skip at start (R15)
- Applies only when an episode starts at position 0: play on an unplayed episode, auto-play
  next, or a start from the notification or Android Auto.
- Never applies when resuming, or when the user seeks to the start or uses "from start".
- Otherwise always applies, also with the duration unknown; only an episode no longer than
  `skip_start_s` plays from 0 (D42).
- The seek happens before any audio is output; no fragment of the intro is heard.
  For streams, a target past the download frontier waits for the download (D55).
- With `skip_start_snap`, the target moves to the end of the nearest silence within ±5 s of
  `skip_start_s` when silence data covers that region; otherwise the plain value (10).
  On an episode that isn't downloaded, its download already runs from byte 0 (D23):
  playback shows `Buffering` until the frontier passes `skip_start_s` + 5 s (at most ~3 s),
  core analyses the audio downloaded so far, then snaps. If the frontier doesn't get there
  in time, use the plain value.
- Emits `PlayerState.skipped_intro_ms` so the UI can offer "from start".

## Speed (R10)
- `wsola` crate, range 0.5–3.0x (the app offers common speeds, D68; the notification cycles
  presets, D44). Exactly 1.0x bypasses the stretcher (R1).
- A speed change takes effect at once (D33): buffered audio is discarded and refilled from the
  audible position at the new speed, with the usual 10 ms fade, and a new clock segment
  starts there. (A glide on audio already in the ring would only be heard 2–4 s later.)
- `wsola` is young (0.3.0 at M0, MIT, pure Rust, developed inside another podcast app's repo), so
  M1 includes a quick speech listening check rather than waiting for M6.
- Signalsmith Stretch was the fallback; the M6 listen kept wsola, clearly better on speech at
  every speed (D92).

## Sources
- `FileSource`: downloaded episode (preferred).
- Streaming (implemented in core on the engine's `Source` trait; audio-engine has no HTTP), D23:
  - The downloader (04) is the only writer of `<episode_id>.part` and always fills it in
    order from byte 0. Playing an episode that isn't downloaded starts its download at top priority.
  - `PartFileSource` reads the `.part` file behind the download frontier, so a streamed
    episode becomes a download as it plays. Catching up with the frontier = `Buffering`.
  - Built (core `stream`): the downloader publishes a `Frontier` (bytes on disk, a
    generation that changes when the file starts over, how it ended) after each flushed
    chunk; `PartFileSource` reads behind it and waits at it. A reader that has read from one
    generation fails if the file starts over (L1). Opening runs on its own thread
    (`Player::load_with`), and a newer load cancels a waiting source, so a stalled stream
    never holds up the next item. A read past the frontier waits for the download (D55):
    MP3 probes from the start (plays at once), but M4A with its index at the end and Ogg
    (whose reader seeks to the end for the duration) wait for the whole file.
  - A resume or seek past the frontier waits for the download (D55): the position is
    exact, and the player shows how far the download has got (`App::download_progress`)
    and where playback starts. A `RangeSource` (a separate, unsaved range request) is set
    aside: ad-inserting hosts serve a different file per request, so a validated range
    request never applies to them.
- Range requests send `If-Range` with the ETag (or Last-Modified). A `200` instead of `206`,
  or a changed `Content-Length`, means the file changed (dynamic ads): discard the partial
  file, restart, seek by time. Never splice (L1).

## Analysis hooks
- No analysis on the playback decode thread. Silence analysis reads the download file
  (complete or `.part` behind the frontier) with its own decoder on a separate low-priority
  thread (10, D26).

## Read failures and retries
A read failure of the playing episode (a dropped network; `EngineEvent::Failed { read }`) is
retried (D53): the player shows `Buffering` and reopens the episode where it was heard after
2 s, 5 s and 15 s; once one has played 30 s (playing, not buffering or paused), a later
failure starts the count afresh. A failed seek on a dropped stream counts as a read failure.
Failing all three, playback stops with the error. A pause holds the retry; play, a seek or a
skip tries at once (from the new position), replacing a reopen under way, and the position
saved is where it will reopen. Nothing about what follows is checked meanwhile. Damaged
audio isn't retried, nor a next episode failing as it starts (that one just ends, with its
error), and nothing else ever plays after a failure.
