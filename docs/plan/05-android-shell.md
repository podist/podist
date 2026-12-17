# 05 — Android shell (Kotlin)

Only these live in Kotlin: UI, the Media3 library service and session, notification,
audio focus, becoming-noisy, EQ broadcast, WorkManager/JobScheduler, network observation,
backup configuration, the JNI init shim, Android-only settings intents, and logcat lines
for counters Rust reports (the underrun and xrun counts, 08; D61).

## Modules
- `app`: `Application` runs `NativeInit` then creates `App` (Rust); Compose UI.
- `playback`: `PlaybackService : MediaLibraryService`, `RustPlayer : SimpleBasePlayer`.
- `work`: `RefreshWorker`, `DownloadWorker`, `UserDownloadJobService` (UIDT). Built so
  far: `RefreshWorker` (periodic, 6 h) refreshes and starts `DownloadWorker` when the plan
  wants downloads; `DownloadWorker` downloads one episode per run and queues the next (04,
  D57). Free space from `StatFs` on `PodistCore.downloadDir`; metered from the work's own
  network's capabilities. Tapped downloads go through `UserDownloads.start`: a
  user-initiated job (`UserDownloadJobService`, its own JobScheduler namespace) on API 34+,
  expedited `UserDownloadWorker` below; the UI watches `UserDownloads.running`/`ended`.
  A failure is final (Rust already retried, 04); a job the system stops comes back and
  resumes. A tap on an episode whose job is pending doesn't reschedule it.
- `bindings`: generated UniFFI Kotlin (JNA aar dependency), `NativeInit`, and the vendored
  rustls-platform-verifier Kotlin component (D30). R8 keep rules for JNA, generated classes
  and the verifier ship as consumer rules.
- `playback` and `work` are created when M2 and M5 need them.

## RustPlayer (L3)
- Extends Media3 `SimpleBasePlayer`. `getState()` is built from the latest `PlayerState`;
  call `invalidateState()` on the main looper when an event arrives.
- Implement `handleSetPlayWhenReady`, `handleSeek`, `handleSetPlaybackParameters` (speed),
  `handleStop`, `handleRelease`.
- Declare available commands explicitly: play/pause, seek back, seek forward, seek in
  current item, seek to next/previous (mapped to skip inputs, see below), set speed,
  get current item and metadata.
- Playback resumption: Media3 `MediaButtonReceiver`; `onPlaybackResumption` returns the
  last episode stored in Rust.

## Skip inputs (R14, D14)
Every forward/back press goes to `App.skip_input(dir)`; Rust counts taps (10). Sources:
in-app buttons, notification custom buttons, and `COMMAND_SEEK_TO_NEXT` /
`COMMAND_SEEK_TO_PREVIOUS` from headsets and cars. All behave identically.

## Notification controls (R13)
Since Android 13 the system builds media-control buttons from the player state; apps choose
which commands go in which slot, not their size. Up to 5 slots; collapsed view shows 3.
- Collapsed slots: play/pause, back (`SLOT_BACK` custom button), forward
  (`SLOT_FORWARD` custom button). No previous/next episode buttons. Their icons show the
  fixed step ("10", "30") only while a single tap is fixed; with smart single tap on for the
  item heard (its podcast's setting, else the app's) they show plain arrows (D98).
- Overflow: speed (cycles 0.8 → 1.0 → 1.2 → 1.5 → 1.8 → 2.0, D44, D97; its icon shows the
  speed's number, the plain speed icon for one set in the app without a numbered icon), mark played
  (D81: marks the episode played and moves on as if it ended: its podcast's next episode,
  playing if it was, or a stop when none follows or auto-play next is off).
- Bold, heavy-stroke glyphs so they read at the system's fixed size.
- Spike S1 (O9, decided D41: system controls only): tested a custom large-button layout using
  `MediaStyleNotificationHelper.DecoratedMediaCustomViewStyle` on Android 13–17. Ship only
  if the system media player in quick settings and on the lock screen still works and
  nothing conflicts with Media3's notification provider.
- Notification artwork: pass `artworkData` (bytes of the 512 px copy), not a file URI.
- Tapping the notification (or the system's media controls) opens the app on now playing:
  the session activity is the launch intent with `EXTRA_OPEN_PLAYER` (D54). Only when
  something is loaded, and not again when the task is relaunched from Recents.

## Service and manifest
```xml
<uses-permission android:name="android.permission.INTERNET"/>
<uses-permission android:name="android.permission.ACCESS_NETWORK_STATE"/>
<uses-permission android:name="android.permission.FOREGROUND_SERVICE"/>
<uses-permission android:name="android.permission.FOREGROUND_SERVICE_MEDIA_PLAYBACK"/>
<uses-permission android:name="android.permission.FOREGROUND_SERVICE_DATA_SYNC"/>
<uses-permission android:name="android.permission.POST_NOTIFICATIONS"/>
<uses-permission android:name="android.permission.RUN_USER_INITIATED_JOBS"/>
<uses-permission android:name="android.permission.VIBRATE"/>  <!-- smart skip's tick (10) -->
<queries>  <!-- settings rows shown only when there's something to open (06) -->
  <intent><action android:name="android.media.action.DISPLAY_AUDIO_EFFECT_CONTROL_PANEL"/></intent>
  <package android:name="com.google.android.projection.gearhead"/>
</queries>

<service android:name=".playback.PlaybackService"
    android:foregroundServiceType="mediaPlayback"
    android:exported="true">
  <intent-filter>
    <action android:name="androidx.media3.session.MediaLibraryService"/>
    <action android:name="android.media.browse.MediaBrowserService"/>
  </intent-filter>
</service>
```
No wake lock of our own: the audio framework holds one while the stream plays (D40).

## Audio focus and noisy
- Request `AUDIOFOCUS_GAIN` with an `AudioFocusRequest` (usage media, content speech,
  `setWillPauseWhenDucked(true)`).
- Loss transient → pause; resume on regain if we paused. Loss → pause and abandon.
- `ACTION_AUDIO_BECOMING_NOISY` → pause.

## System EQ (R3)
- When Rust reports a session ID, broadcast `AudioEffect.ACTION_OPEN_AUDIO_EFFECT_CONTROL_SESSION`
  with `EXTRA_AUDIO_SESSION`, `EXTRA_PACKAGE_NAME`, `EXTRA_CONTENT_TYPE = CONTENT_TYPE_VOICE`.
- Broadcast `ACTION_CLOSE_AUDIO_EFFECT_CONTROL_SESSION` when the service is destroyed.
- Settings "equalizer" launches `ACTION_DISPLAY_AUDIO_EFFECT_CONTROL_PANEL` if an activity
  resolves; otherwise the row is hidden.

## Network observation
`ConnectivityManager.NetworkCallback` → `App.set_network(NetworkInfo { connected, metered })`.

## Backup (D10)
- `android:allowBackup="true"`, `android:dataExtractionRules` (API 31+),
  `android:fullBackupContent` (API 28–30).
- Include `userdata.db` only (03). Exclude `cache.db`, downloads, `.part` files, artwork cache, temp files.
- Call `App.checkpoint_db()` when the app goes to the background so a backup never captures
  a half-written database. Auto Backup is capped at 25 MB per app; `userdata.db` stays far below it.
  Implementation: checkpoints run on the saver thread, after the saves queued before them;
  playback stopping (pause, switch, end) checkpoints too, since a backgrounded process can be
  killed without `onDestroy`. Auto restore happens on install, so no stale `-wal` exists
  then; a manual `bmgr restore` over a used install isn't supported. When the UI opens with
  podcasts but an empty cache (a restore), the library refreshes once.

## Android Auto readiness (D15)
- From M2 the service is a `MediaLibraryService`; from M3 a `MediaLibrarySession.Callback` serves a browse tree
  (root → "in progress", "new", "podcasts" → podcast → episodes) backed by `browse_children`.
  In progress: started and unplayed, most recently listened first; new: never listened to
  and unplayed, newest first; 50 each. A podcast's episodes are in its order. Folder names
  are Kotlin strings. Browsers are told "in progress" and "new" changed when listening stops
  or the episode changes; when the library changes (subscribe, unsubscribe, OPML import,
  a refresh that found something, a played mark, an order change) Rust's `library_changed`
  names the podcasts touched, and the service notifies "podcasts", "in progress", "new" and
  those podcasts' nodes, merged over 500 ms so a burst is told once.
- Browse items use the 512 px artwork, as `content://<package>.artwork/podcast/<id>?v=<file>`
  and `…/episode/<id>?v=<file>` URIs (D86): Android Auto can't read podist's files, so
  `ArtworkProvider` serves stored artwork only (never fetching), read-only, not exported:
  the service grants each browser read access to the URIs it lists. Items with nothing
  stored have no artwork.
- What else the car shows (D95): a podcast's subtitle is its row's "2 new · 1 in progress";
  an episode's is how far it is, as the in-progress page says it, then its podcast, cut to 30
  characters ("49 min left · Actually Sounds Like (A-Side/…", "played · Serial"): Android
  Auto 18 draws no progress bars (Audible and Pocket Casts put progress in that line too), and
  the app can't know the car's screen width, so the time leads and long names are cut. Episodes still carry Media3's completion status and fraction,
  for head units that draw them. Items set a
  display title, or the legacy browser Android Auto uses drops the subtitle. Fonts, colours
  and the artwork's rounded corners are Android Auto's own.
- `automotive_app_desc.xml` is in (D74, pulled forward from M10); help text (06, D78).
- Voice search (D79): "play X on podist" treats X as a podcast (`App.voice_search`: the
  title the same, else containing it, else with all its words); it resumes that podcast's
  newest episode in progress, else starts its newest. No name resumes the episode played
  last (from the Assistant; Media3 appears to drop an empty query from the car, where
  playback resumption answers instead: to confirm in the DHU check). Android Auto's request reaches the session as an item with a search query
  (`onAddMediaItems`); the phone's Assistant sends `MEDIA_PLAY_FROM_SEARCH` to the activity,
  which plays it and opens now playing. Nothing matching plays nothing.
- Android Auto's search button (D99): `onSearch` counts and `onGetSearchResult` lists the
  library's matches (`App.browse_search`): podcasts whose names match, best first (tap opens
  their episodes), then up to 30 episodes whose titles do (tap plays), the same matching as
  voice search. No online search in the car.
- Do not use the Car App Library: apps built on it reportedly won't run in Android Auto
  unless installed from Google Play.
- F-Droid users must enable "Unknown sources" in Android Auto developer settings
  (in-app help, 06).

## SDK levels
minSdk 28 (AAudio usage, content type and session IDs need API 28); targetSdk latest stable
at M0. UIDT gated to API 34+ with a WorkManager fallback.
