# 02 — Audio engine

Covers R1, R2, R3, R6, R10, R15 and lessons L1, L4.

## Pipeline
```
Source ──► Demux/Decode ──► f32 frames @ source rate
(file or progressive HTTP)   (symphonia; MediaCodec for HE-AAC/Opus)
   ──► Resample to device rate (rubato) ──► Time-stretch (wsola, bypass at 1.0x)
   ──► SPSC ring (≥2 s) ──► Renderer: fade (click-free pause, seek) ──► Sink (AAudio)
```

## Stream policy
- One AAudio output stream for the whole session, reused across episodes.
  Reopening between episodes causes gaps and changes the EQ session.
- Open without a sample rate, read back the device rate and channel count, convert
  everything to that. Source rate changes between episodes are invisible.
- Settings: performance mode PowerSaving (verify vs None on test devices), sharing Shared,
  usage Media, content type Speech, format f32, data callback (not blocking writes).
- Session ID: allocated on first open, reused whenever the stream is reopened.
  Exposed via `audio_session_id()`.
- After 60 s paused, stop the stream to save power; reopen with the same session ID on play.

## AAudio sink (`audio-aaudio`)
- Opens without a rate (device native, f32, data callback), usage Media, content Speech,
  performance/sharing from `SinkConfig` (`ndk` with `api-level-28`). `open` opens a probe
  stream to learn the format and allocate the session ID, then closes it; `start` opens the
  real stream and refuses one whose format differs from what `open` reported.
- The stream lives on its own thread (AAudio streams aren't `Send`). Presented frames come
  from `AAudioStream_getTimestamp`, sampled every 100 ms by the stream's owner thread (not in
  the callback: it can take locks) and extrapolated to now, capped at frames rendered. The
  callback's buffer is written as f32 only after the stream's format is verified to be f32.
  Any error callback marks the stream dead (`Sink::is_disconnected`); the engine reopens on a
  normal thread (below).
- Only verifiable on a device or emulator; the code is linted for all three ABIs in the gates.

## Real-time callback rules
No allocation, locks, syscalls, logging, or panics. Pop frames from the ring; on shortfall,
fill silence and set an atomic `underrun` flag. The `ndk` crate aborts on panic in callbacks.

## Renderer, pause and seek (`audio-engine::render`)
- The fade lives on the render side (after the ring), so pause and seek take effect at once
  rather than after the 2–4 s of buffered audio. 10 ms linear fade in and out.
- Pause: fade out, then hold; nothing is consumed while paused, so position stays put.
- Seek = flush handshake, run by the decode thread (`Feeder::request_flush`): it stops
  feeding; the renderer fades out, discards what was written before the request (audio
  pushed later survives a late flush) and reports the first ring frame it discarded; the
  decode thread then feeds from the new position and records a clock segment. If the sink
  stopped (renderer dropped), the flush counts as done.
- Running dry while playing = state `Buffering`; the next audio fades in. It counts as an
  underrun only if audio had played since the last start or seek.
- Position: every callback records which device frames carried which ring frames. `Timeline`
  maps the sink's presented device frame to the ring frame being heard (silence and flushed
  audio never map), and `Clock` maps that ring frame to (source, ms). Exact across seeks and
  pauses. Without a presented count from the sink, use the rendered count (no latency).
- `Sink` lifecycle: `open()` reports the device format; `start(renderer)` installs a renderer
  built for that format; `stop()` drops it. Restarting (after a long pause or a route change)
  builds a new ring at the current position.

## Buffering and the clock (L1, R2, R6)
- Decode thread keeps ≥2 s decoded audio in the ring (target 4 s on streams).
- Underrun = state `Buffering`. While buffering, the position clock does not advance.
- Position: stream timestamp (frames presented + time). The decode thread pushes a segment
  map `(output_frame_start, source_ms_start, rate)` whenever speed, seek or episode changes.
  Position = presented output frame mapped back through segments; correct with resampling
  and time-stretch.
- Persist position every 5 s while playing, and on pause, seek, episode change, service destroy.
- The engine reports `EndOfStream { full_length_consumed: bool }`. A network short read is
  an error, not an ending. The played rule itself lives in core (03).

## Episode transitions (R2, R5, L4)
- When the current episode has <30 s left, core resolves the next episode (03); the engine
  opens its source and decoder, positioned at its skip-at-start point.
- At end-of-stream the decode thread switches sources with no stream reopen and no added silence.
- Trim encoder delay/padding when the container reports it (MP3 LAME/Xing, iTunSMPB in MP4).
  AAC-LC gapless is not supported by symphonia; accepted.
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
- Fallback if speech quality isn't good enough: Signalsmith Stretch via `signalsmith-stretch`
  or `ssstretch` (C++ build). Decided in M6 (O6).

## Decoding (`audio-engine::decode`)
- symphonia 0.6 features: `mp3`, `aac`, `isomp4`, `ogg`, `vorbis`, `flac`, `wav`, `pcm`.
- `Decoder` trait: native format, duration, `next_chunk` (interleaved f32), sample-accurate
  `seek`. After a seek, output before the target is dropped per packet using the packet's own
  timestamps (decoders differ in what they emit right after a reset; Vorbis emits nothing for
  the first packet). Seeking past the end lands at the end.
- The format comes from the decoder, not the container, and follows the decoded buffers
  (callers check it after each chunk): an HE-AAC file whose container says 44.1 kHz but whose
  core runs at 22.05 kHz must never be played at the wrong speed. Duration uses the
  container's duration in its own time base (MP4 timescales differ from the sample rate).
- Gapless trim verified: MP3 (LAME/Xing) and FLAC decode to exactly the encoded length. Ogg
  follows its granule positions. AAC in MP4/ADTS keeps its priming (accepted).
- Errors: a read failure is `Io`, never `Unsupported` and never the end. symphonia hides read
  errors while probing and some readers turn them into an ordinary end, so the decoder watches
  its source's latest read. Damaged packets and container pages are skipped; more than 100 in
  a row is `Damaged`. A seekable Ogg file with a damaged page fails at open (symphonia scans
  pages to find the end): `Unsupported` (the platform decoder doesn't try it: symphonia
  still demuxes, D60).
- HE-AAC and Opus → NDK `AMediaCodec` (`ndk` `media` feature), Android only. symphonia
  still demuxes (probing, seeking, read errors and trimming stay one code path); only the
  packets go to the platform decoder (`audio-engine::mediacodec`, chosen in `platform`):
  Opus (no symphonia decoder; `csd-0..2` from the `OpusHead`, no platform seek pre-roll,
  the decoder trims by output time instead; the last page's end padding is cut from that
  packet's output), and AAC whose AudioSpecificConfig signals SBR or PS, or whose AAC-LC
  core is 24 kHz or less (implicit SBR; symphonia decodes only the half-rate core; raw ADTS
  gets a config built from its header). It answers a few packets late: each output carries
  its own start time for seek trimming, and the end drains it. Only each buffer's valid
  bytes are read; a format change never mixes into one chunk. Opus through the platform
  isn't sample-exact after a seek (within 30 ms, emulator); AAC is. A device without a decoder falls back to
  symphonia (Opus: unsupported; HE-AAC: the core only). Past its end of stream it's
  rebuilt for a seek (the platform AAC decoder decodes nothing more after a flush there).
- A seek after the reader reached its end reopens the reader on the same source from 0:
  symphonia 0.6.1's MP4 reader can't seek once at its end ("no atom pending read"), which
  made a seek back in a finished M4A episode play nothing.
- Probe by content, not file extension or MIME type.

## Resampling and channels (`audio-engine::resample`)
- rubato's FFT resampler (fixed ratio; rubato's highest-quality mode, and fast). Equal rates
  bypass it: samples pass through bit-identical (R1).
- Startup delay trimmed, tail flushed at end of stream: `n` input frames give exactly
  `round(n × out/in)` output frames, so no silence is added at episode boundaries (R2).
- Channel mapping: same count copies; mono to every channel; more channels downmix to stereo
  per ITU-R BS.775 (centre and rear at -3 dB, LFE dropped, scaled so it can't clip), keeping
  the centre channel where speech is; to mono averages that stereo.
- `process`/`finish` return errors instead of silently producing short output.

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

## Engine interface and who owns what (D52)
The engine is driven like a small REST resource, not by remote procedure calls: the caller
sets what it wants and reads back what is, and every change is answered.
- **Engine** (MIT, knows no podcasts) owns what is in the audio path: the current entry,
  the entry after it, the transition between them, positions. It is the only truth for
  what plays and what follows; it never decides what should.
- **Player** (`ffi`) owns library meaning: which episode should follow (the policy),
  opening sources, positions and played marks, retries. It never mirrors the engine's
  queue or infers what a request did: it reads the engine's status.
- **`RustPlayer`** (Kotlin) maps the player's state to Media3; no playback logic.

Resources and requests:
- An *entry* is a decoder, a start position and a *key* chosen by the caller, unique per
  entry for the engine's lifetime (an episode played twice is two entries).
- `set_current(entry)`: replaces everything, current and next.
- `set_next(after, Some(entry) | None)`: what follows entry `after` (`None`: stop after it).
  Conditional on `after`, like `If-Match`: while `after` decodes, the queue is replaced;
  if decoding moved past it but `after` is still heard, the unheard audio is discarded and
  `after`'s rest decoded again; if `after` has ended (or its tail is all that's left), the
  entry plays right after it; once `after` isn't heard any more, the request does nothing.
- `seek`, `skip_by`, `set_speed`, `play`, `pause` change the same state.
- Every request returns a *revision*. `Engine::update` returns a consistent `Status`:
  `revision` (every request up to it is applied, nothing later shows), `current` (the key
  heard, or set and not yet heard), `next` (the key the engine holds after it), play state,
  position, speed; events (started, ended, failed) carry keys.

## Pipeline and engine (`audio-engine::pipeline`, `audio-engine::engine`)
- `Pipeline` (synchronous, testable offline): items (decoder + opaque id + start ms) → channel
  map → resample → stretch → device-format blocks, plus events keyed by ring frame: clock
  segment starts, item ends, item failures. At an item's end the resampler and stretcher are
  flushed and the queued item continues in the same output stream; that next item is started
  in the same step, so after an `ItemEnded` event `queue_next` lines up the one after it. A
  failure is never an end: it drops the queued (and rewound) items, so nothing plays on
  after it.
- Recently ended items (up to 4) stay seekable: their audio may still be in the ring while
  later items decode ahead, and a seek targets the audible item. The items after it go back to
  the front of the queue, rewound to their starts, ahead of anything queued with
  `queue_next`. A seek naming an unknown item does nothing.
- `Engine`: opens the sink, runs the decode thread (pipeline → ring), and gives the caller
  `set_current` / `set_next` / `play` / `pause` / `seek` / `skip_by` / `set_speed` (each
  returning its revision, D52) plus `update()` (revision, state, position, current and next
  entries, speed, underruns) and events: `Started`, `Ended` (last frame heard), `Failed`. Events come from the
  segment boundaries and item ends crossed since the last update, in time order, so nothing is
  missed between polls. States: Idle, Playing, Paused, Buffering, Ended.
- Every discard (load, seek, speed) truncates what the decode thread had published at the
  renderer's reported discard point: clock segments, item ends and failures for unheard audio
  are dropped, so no event refers to audio that never played. A speed change resumes from the
  position at that point (so it also works before anything has played).
- Failures carry the ring frame where their item's audio stops and are reported once
  everything before it has been heard, in time order with `Started`/`Ended`.
- Flushes skip when nothing is buffered and wait at most 1 s for the renderer (a stalled device
  must not hang the engine). Frames discarded before reaching the ring are subtracted from
  segment positions.
- Dependencies are built optimized even in dev/test builds: unoptimized DSP runs near real time.

## Stream lifecycle (`Engine::update` housekeeping, D35)
- Every stream start (first open, restart after an idle stop, reopen after a route change, a
  new device format) goes one way: stop, `open` again with the same session ID (R3), build a
  fresh ring for the reported format, and have the decode thread refill it from the first frame
  the old ring didn't play. The decode thread decides: its clock already reflects every load
  and seek (also those made while the stream was stopped), and it never resumes into an item
  whose end already played.
  Decoding is far faster than real time, so the refill is near-instant, and each new stream
  fades in. No lock or shared renderer is needed in the callback.
- Paused, ended or idle for `idle_stop` (60 s): the stream stops. `play`, `load`, `seek` and
  `set_speed` start it again first.
- Dead stream (`is_disconnected`) or a start that failed: restarted from `update`, retried on
  each update while no device is available; one retry if the format changes between open
  and start.
- The decode thread drops the old ring's clock, ends and failures when it reconfigures, and
  `update` collects due events before any restart, so no event is lost or misplaced.
- Position hint: after a seek, `update` reports the target at once (also while paused),
  then where the decode thread says it landed (a seek past the end lands at the end), until
  audio from the landing point plays; a seek that did nothing drops it. After a restart, the
  position from before it until the new ring plays. Cleared by load.
- `skip_by(delta)` skips from the current position; right after a load, from the new item's
  start (what was heard before belongs to the previous item).
- An item's end (or failure) is reached once every frame before it has been heard. Frames a
  flush discarded are never heard, so an end among them (a seek past the end discards the
  tail) is reached once the audio before the flush has been; consecutive flushes with
  nothing heard between them count as one discarded stretch. This holds with nothing heard
  yet on the stream (a start past the end). `Ended` waits for the decode thread to have
  handled the last load and seek.
- A load of the item already playing (same id) is a new start: the decode thread records
  where the load's audio begins, and `Started` fires when it is heard.
- `update` must be called in every state, paused and ended included (it does the
  housekeeping); `Status.underruns` totals across restarts.
- Up to the device latency of audio may replay or be skipped around a restart (frames handed
  to the device but not yet played).

## Analysis hooks
- No analysis on the playback decode thread. Silence analysis reads the download file
  (complete or `.part` behind the frontier) with its own decoder on a separate low-priority
  thread (10, D26).

## Route changes and errors
AAudio error callback (headphones out, Bluetooth switch) → signal the control thread →
reopen on a normal thread with the same session ID → resume from the clock position.
Never reopen from inside the callback.

A read failure of the playing episode (a dropped network; `EngineEvent::Failed { read }`) is
retried (D53): the player shows `Buffering` and reopens the episode where it was heard after
2 s, 5 s and 15 s; once one has played 30 s (playing, not buffering or paused), a later
failure starts the count afresh. A failed seek on a dropped stream counts as a read failure.
Failing all three, playback stops with the error. A pause holds the retry; play, a seek or a
skip tries at once (from the new position), replacing a reopen under way, and the position
saved is where it will reopen. Nothing about what follows is checked meanwhile. Damaged
audio isn't retried, nor a next episode failing as it starts (that one just ends, with its
error), and nothing else ever plays after a failure.

## Sink trait (reused by future projects)
```rust
pub trait Sink: Send {
    fn open(&mut self, cfg: SinkConfig) -> Result<SinkInfo, SinkError>;      // device format
    fn start(&mut self, render: Box<dyn RenderFn>) -> Result<(), SinkError>; // renderer for it
    fn stop(&mut self) -> Result<(), SinkError>;                            // drops the renderer
    fn presented_frames(&self) -> Option<(u64, Instant)>;
    fn session_id(&self) -> Option<i32>;
    fn is_disconnected(&self) -> bool { false }  // stream died: reopen (route change)
}
// SinkError::FormatChanged(SinkInfo): start found a different format than open; re-open.
```
`SinkConfig` includes performance mode and sharing mode, so a future project can request
LowLatency + Exclusive (MMAP) through the same crate.
