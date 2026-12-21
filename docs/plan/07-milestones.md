# 07 — Milestones

Tick boxes as tasks land. Each milestone ends with its acceptance check passing.

## M0 — Skeleton
- [x] Repo `github.com/podist/podist`, applicationId `io.github.podist.app`
- [x] Cargo workspace with all crates from 01 (empty APIs compile)
- [x] Root LICENSE (GPL-3.0-or-later), MIT LICENSE in each audio crate, SPDX headers
- [x] `rust-toolchain.toml`, `--locked` builds, `deny.toml` + `cargo deny` in CI
- [x] Gradle builds Rust for arm64-v8a, armeabi-v7a, x86_64 (cargo-ndk); bindings generated at build
- [x] UniFFI wired: `App::new` + `version()` callable from Kotlin
- [x] Android init shim + rustls-platform-verifier; an HTTPS request works on device
- [x] R8 keep rules for JNA and generated UniFFI classes
- [x] Compose app shows version string from Rust; all text from `strings.xml`
- [x] F-Droid metadata in `fastlane/metadata/android/en-US/` (title, descriptions, changelogs,
      source and issue tracker URLs in `fdroid/io.github.podist.app.yml`); tags `vX.Y.Z`
      with `versionCode` in Gradle (01)
- [x] Local F-Droid build check (fdroidserver in a container) from a clean checkout;
      scanner passes with JNA and the vendored rustls-platform-verifier (01, D30)
- [x] Two clean builds produce identical `.so` files (path remapping, pinned NDK, strip)
- [x] JNA native lib 16 KB page alignment checked; workaround recorded in 09 if needed
- [x] Record crate versions in 09
Accept: fresh clone → `./gradlew :app:installDebug` runs on an emulator; local F-Droid build succeeds.

## M1 — Engine on desktop (R1, R2, R10)
- [x] `Sink` trait + cpal sink; ring buffer; decode thread; control thread (control runs on the
      caller's thread in `Engine::update`, route changes included; D35)
- [x] symphonia decode of MP3/AAC/M4A/OGG; resample to sink rate
- [x] Position clock with segment map; pause/seek ramps
- [x] Gapless file-to-file transition; wsola speed with 1.0x bypass
- [x] Quick listen to wsola on speech at 1.5x and 2.0x; if clearly poor, pull O6 forward
      (2026-12-08: clear enough at 2.0x; O6 stays with M6)
- [x] `cli play` with keys for pause, seek, speed, next (local files; URLs come with streaming, M5)
Accept: gap-detector test (08) passes across a 3-file playlist at 1.0x and 1.5x.

## M2 — Engine on Android + background playback (R3, R4, R6, R13)
- [ ] AAudio sink (session ID, route-change reopen, stop after 60 s paused) — code and engine
      lifecycle done (D34, D35). Emulator (API 37, debug player): plays, session ID, position
      tracks wall time, skip/pause/speed, stream closes 60 s after pause and resumes on a new
      stream with the same session, ends at the end. Device (user, 2026-12-09): plays,
      Bluetooth headset controls work, Bluetooth disconnect pauses. Open until resuming on the
      speaker after that switch is confirmed (route-change reopen, 08 A)
- [x] Debug player on the skeleton screen: local files through `App` (URLs come with
      streaming in M5); files from `adb push` to the app's external files dir or the picker
- [x] `PlaybackService` as `MediaLibraryService` (Auto-ready; browse tree in M3); `RustPlayer`
      playing a file chosen on the debug player. Emulator: plays in the foreground service
      with the app in the background, after its task is removed, and with the screen off
- [x] Commands declared; notification slots: play/pause, back, forward collapsed (Media3's
      15/30 icons until the bold glyphs of 05 and smart skip's amounts)
- [x] Notification overflow: speed cycles the D44 presets (emulator: full cycle); saving it per
      podcast (D39) comes with the library-backed player
- [x] Notification overflow: mark played (D81; emulator: marked, the next episode played)
- [x] Skip inputs from app, notification, headset and car routed to `skip_input` (all go
      through `SkipInputs`; emulator: app, notification, media keys; car in 08)
- [x] Audio focus, becoming-noisy, EQ broadcast. Emulator: focus held as media/speech,
      pauses on a ringing call and resumes after it (also when answered), play pressed
      mid-call is refused, pause gives focus back; EQ session broadcast reaches MusicFX.
      Unplugging (noisy) is checked on a device (08 A)
- [x] Spike S1: custom large-button notification on Android 13–17; go/no-go in 09 (O9): no-go,
      D41 (Android 17 ignores the layout)
- [x] Wake-lock test with screen off; decide O8: none, D40 (emulator Doze; device screen-off
      test in 08 A)
Accept: 08 device checklist sections A and B pass on two devices, except reboot resume
(needs the library; M3).

## M3 — Library (R5, R6, R8, R15)
Network audio first (D45): M5's downloader and `.part` streaming land before the playback
tasks below.
- [x] `userdata.db` + `cache.db` schemas and migrations (03); subscribe by URL; refresh with conditional GET
      (core and `podist-cli import`; checked on 7 real feeds; FFI with the UI below)
- [x] Order default from `itunes:type`; user override (`policy::effective_order`; set on the
      podcast screen)
- [x] Next-episode policy + auto-play wired to engine preload: 30 s before the end the next
      episode (podcast order, played marks, auto-play setting) is opened, skip intro applied,
      and queued to follow without a gap; Media3 follows (emulator: Serial 4 → 5)
- [x] Played rule with per-podcast tail: a true end marks played; stopping within the tail of
      a verified download does too; mark played/unplayed on the podcast screen
- [x] Speed remembered per podcast (D39): a speed change while an episode plays saves its
      podcast's `default_speed`; episodes start at it (also set on the podcast screen)
- [x] Skip at start (plain value) and "from start": applied on a fresh start (nothing saved),
      not on resume or an explicit start; now playing offers "from start" for 10 s
- [x] Podcast settings; basic UI: library list, podcast screen, play (library list with
      subscribe/refresh, search; the podcast screen with play, mark played, order, auto-play
      next, speed, skip intro, played tail and unsubscribe. Auto-download and keep N come
      with M5, snap and smart single tap with smart skip)
- [x] Interim player view (D49, ahead of M7 for device testing): mini player under every
      screen, now playing with seek bar, back/forward, play/pause and speed
- [x] Browse tree backed by `browse_children`: root → in progress, new, podcasts → podcast →
      episodes (Rust- and JVM-tested; Android Auto in the DHU is M10, 08 D)
- [x] Position persisted; resume after `am kill`; playback resumption after reboot (emulator:
      position kept across a kill, tapping resumes, a media key with the app gone resumes the
      last episode; reboot is checked on a device, 08 B)
- [x] Auto Backup rules + WAL checkpoint on background: `userdata.db` only; checkpoint when
      the activity stops and the service ends; a restore with no cache refreshes on start
      (emulator: backup, uninstall, reinstall → podcasts, played marks and positions back)
Accept: subscribe to 3 real feeds; finish an episode; next plays in the configured order,
starting at its skip point. `am kill` and reboot resume the last episode; backup restore
(08 D) brings back podcasts and positions after the cache rebuilds.

## M4 — Search and artwork (R7, R9, L6)
- [ ] Podcast Index search (read-only key) + keyless fallback (keyless search and the search
      screen done, ahead of M4 for device testing; the keyed API waits for a registered key)
- [x] Artwork pipeline (original, 1080, 512, 192); notification bytes (emulator: library rows,
      podcast header, now playing at the original resolution, the media notification)
- [x] HTML page discovery: a web page's `<link rel="alternate">` feed (RSS, else Atom),
      followed once, when what's pasted isn't a feed (2026-12-15)
- [ ] Apple link import via Podcast Index (`/podcasts/byitunesid`: needs the registered key)
- [x] Tapping the notification or system media controls opens now playing, when something
      is loaded (user, 2026-12-10; emulator)
Accept: search works with the key removed; now-playing artwork is the original resolution.

## M5 — Downloads (R11, R12, L1, L4)
- [x] Downloader with If-Range integrity rules; single-writer `.part` read by streaming (D23)
      (ahead of M3, D45). Downloader done: emulator downloads real episodes; killed
      mid-download it resumes or restarts per the rules, and the file decodes cleanly.
      Streaming from the `.part` done: an episode tapped on the podcast screen plays while it
      downloads (emulator: playing at 9.7 of ~40 MB). Reads past the frontier wait (D55; no
      `RangeSource`): M4A and Ogg, whose readers look at the end, wait for the whole file.
      DAI test server (08): 40 seeded runs; a new file per request, sometimes the same
      length; If-Range honoured (real continuations, which must be appended) or ignored;
      cut connections. No downloaded, kept or streamed bytes ever mix versions, and a stream
      the file restarted under opens again whole (D59: a 206 needs the same validator).
      "No early played": a failed download never ends its stream as complete; the played
      rule (tested in policy) never counts a short stream
- [ ] Streaming starts faster (user, 2026-12-10: noticeably slow). The slow case is a resume
      or seek past the download, which waits for it (D55): now shown as "loading · 58%
      downloaded, playing from 89%" in now playing and the mini player (done). A start from
      0:00: ~1–1.3 s, nearly all the first bytes through the ad redirects (podtrac → omny →
      tritondigital, a TLS handshake each). Look at: warm connections, starting the request
      sooner, probing less before the first audio. Measured 2026-12-15 on the Mac (Planet
      Money, 4 redirects: swap.fm → byspotify → podtrac → simplecast): playback starts ~8 ms
      after the first bytes (no probing cost; the position shown lags up to one 250 ms
      tick); our client matches curl, 0.5–0.65 s to the first bytes cold, ~0.45 s with the
      pool warm (reused for 90 s); no per-process TLS cost (warming elsewhere saves <0.1 s).
      What's left is the publisher's chain. The one lever, pre-connecting to the first
      tracker on play intent (~0.1–0.2 s), shows trackers a connection before a play: not
      chosen (user, 2026-12-15: keep open, revisit with measurements from the phone)
- [x] Download progress: on the podcast screen's episode rows, and a downloads view (06's
      library pivot `downloads`; an interim link on the library, D49) listing what's
      waiting, downloading and downloaded, with progress (user, 2026-12-10; emulator)
- [x] Metered pacing for playback-started downloads (D27, D58; emulator on cellular: stopped
      at 5.9 MB playing from 0:00, read on after a skip to 7:48 and stopped at 13.0 MB;
      45 s idle then a skip: read on, no stall error)
- [x] Plan + cleanup pure functions with tests; reports in settings (functions, library and
      FFI calls done, cleanup runs on start and on an episode's end; the report is a live
      download status in settings, D91; emulator: 15 downloads with reasons, 1 to download)
- [x] WorkManager refresh/download workers; UIDT for user downloads (D57: `RefreshWorker`
      every 6 h refreshes and starts `DownloadWorker`, one episode per run; emulator:
      refresh → three runs → three downloads. Tapped downloads: `UserDownloads`, a
      user-initiated job on API 34+ (own JobScheduler namespace), expedited work below;
      emulator: process SIGKILLed at 1.2 MB, the job restarted and the `.part` resumed to
      the end)
Accept: DAI test server (08) never produces a spliced file, including when seeking past the
download frontier mid-stream; plan tests pass.

## M6 — Playback polish (R1, R10)
- [x] Speed quality review on speech at 1.2/1.5/2.0x; decide O6 (D92: wsola, the user's
      listen 2026-12-15: clearly better than Signalsmith Stretch 0.1.3 at every speed; clips
      of Serial S01E01 from 2:30 in `build/o6/`)
- [x] MediaCodec fallback for HE-AAC/Opus (symphonia demuxes, `AMediaCodec` decodes;
      `scripts/device-decode-tests.sh` on the arm64 API 37 emulator: 26 passed, Opus and
      HE-AAC at 48/44.1 kHz with the right tones and seeks. Found on the way: a seek back in
      an M4A that played to its end played nothing (symphonia's MP4 reader); fixed by
      reopening the reader)
- [ ] Long-run test: 8 h continuous playback, screen off, no underruns (underruns and
      AAudio xruns are on About › diagnostics (D103) and logged at each rise, 08; the run itself is on
      the user's phones)
Accept: zero underruns logged in the long-run test on both devices.

## M7 — Design pass (06, R13)
- [x] Tokens, font (O7), PivotScreen, TiltPressable, MiniPlayer, now playing (tokens and
      Selawik done, D62: `Theme.kt`; screens use its type, colors and spacing, except the
      interim link blue, which goes with the restyle. `PivotScreen` and `tiltPressable`
      done: the library is the `podcasts · new · downloads` pivot; emulator: swipes, header
      follows; D64 after the user's review: the pivot loops, actions 32 sp, `more`, search as
      you type. MiniPlayer and now playing: D67, D68)
- [x] Search results with artwork, a podcast details view (recent episodes, subscribe),
      subscribe on the result's row, one `Action` for the library, `more` and search (user,
      2026-12-14; D65; emulator: results with artwork and subscribe/open beside the name;
      details show the artwork, description and 5 recent episodes; search artwork is
      session-only, in its own folder)
- [x] The podcast screen's actions on the shared `Action` (with its restyle; D67 first pass:
      pivot, list picker, episode details; emulator: each screen, tap → now playing)
- [x] Now playing redesign (D68): ghost title, reflected artwork, circled controls, speed
      picker (emulator: layout and picker)
- [x] Artwork depth (D69): floor reflection and blurred backdrop on now playing, side glow on
      the podcasts list (emulator: both screens)
- [x] Refresh and the podcasts list (D70): floor reflection, "N new" marks, pull on `new`,
      refresh on open (emulator: marks after an open, pull on `new`)
- [x] Round four (D71): refresh on open at most every 5 min, now playing slides up and drags
      down, one-line `new` titles, delete downloads (select + delete, declined), header
      reflection space (emulator: each)
- [x] Round five (D72): toasts instead of the refresh summary, podcast screen spacing,
      hidden played episodes, multi-select download / mark played, screen transitions
      (emulator: each; transition frames recorded)
- [x] Developer README and a top-level justfile with the common commands (user, 2026-12-14)
- [x] Bug to reproduce (emulator, 2026-12-14): an unsubscribe did nothing (no error) while
      automatic downloads ran for that podcast; after restarting the app it worked at once
      (not reproduced after the D67 rewrite: unsubscribing while its downloads ran removed
      it and its files at once; found instead: the mini player kept the unsubscribed
      podcast's episode, now cleared)
- [x] `new` view from the library (06 pivot): new episodes across subscriptions, newest
      first, each with its artwork (user, 2026-12-10); same list as Android Auto's "New"
      (D52 browse tree), which gets artwork in M10 (`App.new_episodes`; emulator: lists the
      four podcasts' latest with artwork, a tap plays and the episode leaves the list)
- [x] Control sizes per 06 table; double-tap artwork to play/pause (the table follows D68)
- [x] Motion + reduced-motion path; accessibility audit (TalkBack, font scale 200%)
      (emulator: 200% font on library, podcast and now playing; the accessibility tree:
      seek bar operable, speed one button, the screen under now playing hidden. A pass
      with TalkBack itself on a phone is in 08's checklist)
- [x] Restyle every interim screen to 06 (library, podcast, search, mini player, now playing,
      settings), drop the debug screen, and review the app as one design: type scale, accent
      use, spacing and controls consistent throughout (D49) (D64–D74 with the user, screen by
      screen; app settings come with M9's Settings. The debug screen stays until the 8 h
      run, which reads its underrun counts on the phone (08): dropping it moved to M9)
Accept: screens match 06; TalkBack can operate playback end to end.

## M8 — Smart skip (R14, R15)
- [x] Tap counter (350 ms window) in core for all skip inputs (acts at once, D76)
- [x] `resolve_skip` with min/max distance and fallback rules
- [x] Silence analysis of the download file, incremental behind the frontier; invalidation on new `file_etag`
- [x] Skip-at-start snap to nearest silence, including the brief wait on streams
- [x] Settings: smart single tap (global + per-podcast), max distances, minimum silence
- [x] Haptic tick on silence landing
- [x] Debug-build jump log and `cli silences` landing replay for tuning (O15)
Accept: on 5 test episodes, double tap never jumps further than the setting, never lands
mid-word (manual check of 20 jumps), and falls back to the fixed step when no silence qualifies.

## M9 — Release prep
- [x] OPML import/export
- [x] Settings and About complete (the last pieces: third-party licenses, D90; the
      download status, D91)
- [x] New-episode notifications (user, 2026-12-15; D85; emulator: permission asked, the
      background refresh took the notice, the notification opens `new`)
- [x] Bug (user, 2026-12-17): never got a new-episode notification on the phone. Found:
      the podcasts with new episodes had their notify switch off (off by default, D85);
      and every open counted what the app's own refresh found as seen, so little was left
      for the 6-hourly background refresh to announce (app updates also restart its wait).
      Changed (D100): seen only when the `new` page is on screen
- [x] Downloads page (user, 2026-12-20): many "download stopped" with no reason, no retry,
      no delete; they were stream leftovers and cleanup never removed them. Now (D101): how
      far each got, selectable to delete or download again, cleaned up like finished ones
- [x] Auto-download settings at the top level (user, 2026-12-15; D84): storage cap, mobile
      data, episodes new podcasts keep; each podcast's auto-download and keep N
- [x] `new` list settings (user, 2026-12-15; D83): how many episodes to show and how new
      counts as new
- [x] Drop the debug screen (D103: its underrun and xrun counts moved to About › diagnostics,
      so it went before M6's 8 h run; `more` went with it)
- [x] App icon and wordmark (user, 2026-12-15: designed, D88). Icon done: adaptive, the white
      mark on black (following the accent was dropped: it closed the app and unpinned it).
      Wordmark: the F-Droid feature graphic, the word alone (D94). Refined after living with
      it (user, 2026-12-16): thicker strokes and the second stem as an i (D96)
- [x] In progress in the app (user, 2026-12-15, after liking Android Auto's "In progress"):
      a shortcut to an in-progress page on the `podcasts` view, and each podcast row shows
      how many of its episodes are in progress (with "N new"); designed, D87
- [ ] Bug (user, 2026-12-15): after resuming on the phone once Android Auto disconnects,
      the notification and now playing lose the episode's and podcast's titles (metadata).
      Likely cause: Android Auto plays through the legacy API, which sends only the media
      id; the item kept no titles. Fixed: a titleless episode item reads them from the
      library (as an auto-advance does). To confirm in the car
- [x] R8 minify verified on release build (2026-12-15: minified release on the emulator
      played, skipped to a silence with the haptic callback, opened settings; no missing
      classes)
- [x] Reproducible build comparison passes: our Linux x86_64 signed release matches F-Droid's build (D82;
      D93: `scripts/release-build.sh` on c1b90e7 gave the same unsigned APK as
      `scripts/fdroid-build.sh`, sha256 f1729815…, and `scripts/verify-fdroid.sh` matched with
      a debug-key signature; the release key's first run is the first tag)
- [ ] Battery check: 1 h playback screen off, compare to a reference app
- [ ] F-Droid inclusion request once a tagged release builds cleanly
Accept: release APK passes the full 08 checklist.

## M10 — Android Auto (after first release)
- [x] `automotive_app_desc.xml` (pulled forward 2026-12-14 so the user can try it, D74)
- [ ] Browse tree polish (notify on subscribe/refresh: done 2026-12-15), artwork
      sizes for car screens. Bug (user, 2026-12-15): no artwork at all for podcasts or
      episodes in Android Auto — browse items had none; now served by `ArtworkProvider`
      (D86; emulator: 512 px JPEG through it, refused without a grant; the car, user
      2026-12-16: artwork shows, rounded by Android Auto). Subtitles and progress bars
      like the app's (D95; Desktop Head Unit 2026-12-17: subtitles show; progress as "· N min
      left"/"· played" text, since Android Auto 18 draws no bars). Speed button shows its
      number (D97); skip buttons drop the number with smart single tap (D98)
- [x] Bug (user, 2026-12-15): the latest Darknet Diaries wouldn't play from Android Auto at
      first; it did after playing another podcast and coming back (a first open or stream
      start failing in the car path?). Not reproduced in the car on any of its episodes
      (user, 2026-12-16): closed
- [x] Check (user, 2026-12-15: "hard to tell"; 2026-12-16 in the car: it works): smart skip from Android Auto's controls:
      which commands the car sends for back/forward, whether two quick presses count as a
      double tap, and whether the tick or anything else shows a jump to a silence
- [x] Voice search: "play X on podist" (D79) through the session's search item
      (`onAddMediaItems`) and the Assistant's `MEDIA_PLAY_FROM_SEARCH`; the Assistant intent
      checked on the emulator, Android Auto's in the DHU check below. Android Auto's search
      button: built (user, 2026-12-17: "search doesn't really work"; D99): the library's matching
      podcasts, then episodes.
- [x] Settings › android auto help + "open android auto settings" button (pulled forward
      2026-12-15 with the settings screen; final wording still to check in M10)
- [x] Same steps in the F-Droid full description (2026-12-15: a feature line and the five
      steps; keep it in step with `auto_help` when the in-app wording is checked)
- [ ] Test with Desktop Head Unit and one real car
Accept: browse, play, skip (single/double) and resume work in DHU from an F-Droid-style build.
