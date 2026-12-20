# 04 — Downloads, smart download, cleanup

Covers R11, R12, L1, L4.

## Downloader (Rust)
- `reqwest` + `tokio`, files in the app-specific downloads dir from `AppConfig`.
- Write to `<episode_id>.part`; on completion verify length against the response's own
  total (Content-Length, or Content-Range on a resume), fsync, rename, record `file_etag`.
  Not against the feed's `enclosure_length`: with dynamic ads every request's file differs
  in length (one Serial episode: 36.0 MB and 35.97 MB a minute apart), so it would reject
  good files. A `.part` already as long as its recorded total completes without a request.
  One writer per episode, enforced in core.
- Resume with `Range` + `If-Range`. `200` instead of `206` → file changed: truncate and
  restart. Never splice responses (L1). A `206` must start at the file's length, report
  the same total as the response that began the file, and carry the same validator of the
  same kind (strong `ETag` or `Last-Modified`), else restart (D59). The validator is a
  strong `ETag`, else `Last-Modified`; without one a partial file restarts from 0. It and the
  total are stored (`file_etag`, `file_bytes`) before the first byte is written, so a resume
  after a crash is checked against the right response. Seen on a real DAI host (Serial via
  podtrac/simplecast): no ETag and a `Last-Modified` of "now", so resumes restart; the file
  stays one intact response.
- A web page (`text/html`, XHTML) is never an episode: the download fails (`NotAudio`) at
  once, without writing anything or trying again, rather than recording a page as the file.
- Max 2 concurrent downloads; one waiting for a slot is `queued` (reset to `none` on
  start, as nothing waits after a restart) and doesn't hold its episode's writer lock, so
  playing the episode isn't held up. Exponential backoff, 3 attempts, then `failed`.
- Downloads started by playback (streaming) on a metered network run at full speed until
  5 min of audio past the playback position, then stay 5 min ahead (D27). Unmetered: full speed.
  Built (D58): measured in bytes from the furthest point a player reader has reached, at
  the file's bitrate (size ÷ the feed's duration, 64–320 kbit/s; 128 without them). The
  download stops reading 5 min ahead and reads on at 4 min, on the same connection: asking
  the server again could bring a different file (D55). Socket buffers take in a little
  more. Reads are timed only while waited on (no false stall after a pause). With no reader
  for 5 s while waiting, it ends, its `.part` kept. A tapped or automatic download of the
  same episode lifts the pacing. Losing the network keeps the last metered state.
- The downloader is the only writer of the `.part` file, always in order from byte 0.
  Streaming reads behind the frontier; a seek past it waits for the download, showing its
  progress (02, D55).
- Silence analysis (10) follows the download as it grows, at low priority.

## Scheduling (Kotlin decides when, Rust decides what)
| Trigger | Mechanism | Calls |
|---------|-----------|-------|
| Periodic refresh (every 6 h, network connected) | WorkManager periodic (`RefreshWorker`) | `refresh_all()`, then `planned_downloads()`: if > 0, starts the automatic downloads |
| Automatic downloads | WorkManager one-time (`DownloadWorker`), one episode per run, the next run queued while more are planned; constraints: network connected, battery not low, storage not low (metered is the plan's rule, D57) | `run_download_plan(max = 1)` |
| User taps download | UIDT job on API 34+; expedited work below 34 | `download_now()` |
| Episode finished / app opened | Rust runs it (the saver; `App` start) | `run_cleanup()` |

Long batches use a WorkManager foreground worker (`dataSync`). Android 15 added time limits
to `dataSync` services, so keep each batch bounded and resumable. Android 12+ often refuses
the foreground promotion from the background; the run then continues as plain work (about
10 min), which one episode fits, and a stopped run is retried with the `.part` resuming.

## Smart download policy v1 (pure function)
`fn plan(state: &LibraryState, now, settings) -> Vec<Action>`
- Active podcast: a `listen_session` in the last 21 days, or subscribed in the last 7 days.
- Wanted set, in priority order:
  1. The episode auto-play would pick after the current one.
  2. In-progress episodes listened to in the last 7 days.
  3. For each active podcast with `auto_download`: the next `keep_downloaded` unplayed
     episodes in its order. For `newest_first` podcasts, only those published in the last 14 days.
- Inactive podcasts get nothing automatically.
- Budget: total download size ≤ cap (default 2 GB) and device free space ≥ 1 GB.
  Fill the wanted set in priority order until the budget is reached.
- Metered network: only priority 1, and only if the user allows mobile data.

v2 ideas (not in v1): day-of-week listening patterns, completion ratio per podcast.

Built in `core::plan` (pure) and `Library::{run_download_plan, run_cleanup}` (D56).
"Listened to" reads `episode_state.last_listened_at` (the same fact as a `listen_session`,
which nothing writes yet). "Current" is the episode played last, protected while unplayed
(a finished one isn't); the player's open episode is always protected. Played downloads
don't count against the budget: the plan deletes them first to make room. A stale download
is untouched since the later of its last listen and its download. A failed download is
retried automatically a day later (`downloaded_at` holds when it failed). An unknown size
counts as 0. Newest-first episodes without a publish date aren't "fresh". Deletion removes
the file first and clears the row only once it's gone; a download being written is left
alone. Cleanup runs when the app starts and when an episode plays to its end (from Rust);
the download plan runs from WorkManager (D57). Settings: cap (default 2 GB) and mobile
data (on, D58: only the next episode), in `setting`, and how many episodes new
subscriptions keep (2; D84); each podcast's own auto-download and keep N are in
`subscription`.

## Cleanup policy v1 (pure function)
Delete a downloaded file when any of:
- Played more than 24 h ago, or immediately when over budget.
- Unplayed, not in the wanted set, and untouched for 30 days.
- Over budget: evict lowest priority not in the wanted set first, oldest first.

The user deletes downloads from the downloads page (D71): each is marked `declined` and
never downloaded automatically again (not as the next episode either; the podcast's next
one takes its place); a download the user asks for clears it. The playing one is kept.

Unfinished downloads (a stopped or failed `.part`, mostly left by streaming) go by the
first two rules, timed from when they were last written; they don't count against the cap,
so none goes to make room. One being read (the player's) or asked for and waiting is left
alone. The user can delete one, or download it again, from the
downloads page (D101).

Never delete: the current episode, the next episode, `kept` episodes, in-progress episodes
listened to in the last 7 days. Deleting a file sets `download_state = 'none'`; listening
state and silence data for other files are untouched.

## Reporting
`PlanReport` lists what a run downloaded, what failed and what it skipped (with reason);
cleanup returns what it deleted and why. Settings › downloads › download status (D91) shows
why something was or wasn't downloaded, worked out when opened from the plan as it stands
(free space and network now; again when the network comes or goes), not a stored report: what's downloaded and why it's held
(plays next, in progress, upcoming, kept, played, not needed), what will download, and
what's wanted but waiting, and why (no room, mobile data, failed today).
