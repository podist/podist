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
- **D10 Auto Backup of `userdata.db` only**, plus OPML import/export in v1.
- **D11 Default order from `itunes:type`** (serial → oldest first, otherwise newest first);
  order shown only on the podcast screen.
- **D12 Played rule:** true end, or stop within a per-podcast tail (default 30 s) on a
  verified download.
- **D13 No global queue.** Each podcast continues to its next episode.
- **D14 Headset/car next/previous = in-app forward/back**, same tap counting.
- **D15 Android Auto via MediaLibraryService from day one**; Auto UI in M10 (`automotive_app_desc.xml` came forward, D74; the help, D78).
- **D16 TLS via rustls-platform-verifier** (system trust store) with a one-function JNI init shim.
- **D17 App license GPL-3.0-or-later** (`android/`, `core`, `ffi`, `cli`).
- **D18 Per-podcast skip at start**, fresh starts only, "from start" undo, optional snap to
  nearest silence. No skip at end.
- **D19 Name: podist** (lowercase wordmark).
- **D20 Audio crates are MIT** (`audio-engine`, `audio-aaudio`, `audio-cpal`); never depend on GPL code.
- **D21 Hosted at github.com/podist/podist (org `podist`); package ID `io.github.podist.app`.**
  Releases tagged `vX.Y.Z` for F-Droid builds.
- **D22 Skip tap counting lives in core**, not audio-engine. The engine only receives seeks.
- **D23 The downloader is the only writer of a `.part` file**, filling it in order from byte 0.
  Streaming reads behind it; a seek past it waits for it (D55; a separate range request
  was planned and set aside).
- **D24 Silence analysis runs right after a download completes**, low priority, no charging requirement.
- **D25 Two databases:** `userdata.db` (subscriptions, settings, listening state; backed up) and
  `cache.db` (feed metadata, downloads, silences, artwork; rebuildable, never backed up).
- **D26 Silence analysis reads the download file only**, incrementally behind the frontier.
  No analysis tap on the decode thread.
- **D27 Metered pacing:** playback-started downloads on metered networks stay 5 min ahead
  of playback instead of fetching the whole file.
- **D28 Package names `podist-core`, `podist-ffi`, `podist-cli`** (directories unchanged).
- **D29 TLS crypto provider: aws-lc-rs** (reqwest's `rustls` feature).
- **D30 rustls-platform-verifier's Kotlin component is vendored** at the exact version in
  `Cargo.lock` and built from source; `scripts/check-vendored.sh` enforces both.
- **D31 Kotlin style linter: ktlint** (`org.jlleitschuh.gradle.ktlint`).
- **D32 Render-side fades, flush handshake, timeline positions.** The 10 ms pause/seek fade
  runs in the renderer after the ring; seeks discard the ring via a handshake started by the
  decode thread; position comes from per-callback checkpoints (device frames → ring frames),
  not from a latency estimate.
- **D33 Speed changes apply at once** by discarding buffered audio and refilling from the
  audible position at the new speed (10 ms fade), instead of a 50 ms glide.
- **D34 Sink lifecycle: `open` reports the format, `start(renderer)` runs it.** AAudio opens a
  probe stream in `open` (format, session ID) and the real one in `start`; a mismatch is
  `SinkError::FormatChanged`. Dead streams are reported by `Sink::is_disconnected` and reopened
  by the engine, never from the callback.
- **D35 Every stream start uses a fresh ring**, refilled by the decode thread from the
  listener's position: idle restart, route-change reopen and format changes are one path.
- **D36 A `podist-player` control thread owns the engine.** FFI playback calls queue a
  command and return; `player_state` reads the last published state; failures (file, decode,
  no output) arrive as `AppEvents::playback_error`; the audio session id is part of
  `PlayerState`. State is pushed after every command and at 4 Hz while playing or buffering.
- **D37 `podist-ffi` has no desktop audio output**: off Android it plays to a silent
  real-time `NullSink` (it only runs in tests and the bindings build there). The CLI, which
  uses cpal directly, is the desktop player.
- **D38 `RustPlayer` follows Rust through numbered commands.** `load_file` loads without
  playing (Media3's prepare); play/pause stay separate calls. Every control call returns a
  number and `PlayerState.last_command` is the last one handled, so `RustPlayer` keeps
  Media3's expected state (seek target, new speed) until Rust's state includes the call.
  All back/forward inputs, including previous/next from headsets and cars, reach
  `skip_input` through a `ForwardingPlayer` (`SkipInputs`).
- **D39 Speed is remembered per podcast.** Changing speed while an episode plays stores it
  in that podcast's `subscription.default_speed`; every episode of the podcast starts at it
  (1.0x until the user changes it). There is no global speed.
- **D40 No wake lock of our own** (O8). While an AAudio stream plays, AudioFlinger holds the
  `AudioMix` partial wake lock attributed to our uid; in forced deep idle playback kept real
  time to the end of the file (emulator). Revisit only if a device test shows stalls.
- **D41 System media controls only** (O9). Spike S1 on Android 17 (API 37): a
  `DecoratedMediaCustomViewStyle` layout is ignored; SystemUI draws its own player from the
  session. Large buttons stay an in-app concern.
- **D42 Skip at start trusts the setting.** It applies to every fresh start, also when the
  episode's duration isn't known yet and however close the skip is to the end; only an
  episode no longer than the skip plays from 0. (Replaces 02's "ignored within 10 s of the
  end".)
- **D43 Serial order with loose episodes.** Oldest first sorts numbered episodes by season
  and number; episodes without a number (trailers, bonuses) go by publish date among them;
  undated ones last. If only some numbered episodes carry a season, numbers can't be trusted
  and the whole podcast goes by date. Ties fall back to ids, which follow release order (new
  episodes are inserted oldest first; feeds are taken as newest first unless most
  neighbouring items ascend). Provisional until tried on real feeds.
- **D44 Notification speed button cycles presets** 1.0 → 1.25 → 1.5 → 1.75 → 2.0 → 0.5 →
  0.75 → 1.0 (`policy::next_speed_preset`); from a speed set in the app between presets it
  goes up to the next preset, and from above 2.0x it wraps to 0.5x like 2.0 does. The in-app
  control steps 0.1x (06; since D68 a picker of common speeds).
- **D45 The downloader and streaming come before M3's playback work.** M3's acceptance plays
  feed episodes, which needs network audio; M5's first task (D23 downloader, `.part`
  streaming) moves ahead of it. Smart download, cleanup and the workers stay in M5.
- **D46 Playing an episode streams it through its own download.** Media3 media id
  `episode:<id>`; Rust opens the file or a `PartFileSource` (02). Its download starts at once,
  outside the two-download limit. While it opens, the item before goes quiet and controls
  (play/pause/seek/skip) apply to the new one. Reads past the download frontier wait (D55),
  so M4A with its index at the end and Ogg start once fully downloaded; MP3 starts at once. Debug-player files use item ids from 2^40 up.
- **D47 Keyless search ships before the rest of M4**, at the user's request, so device
  testing can find podcasts by name. Its own screen from the library; results without a feed
  URL are left out. The keyed Podcast Index API follows once a read-only key is registered.
- **D48 Unsubscribe removes the podcast entirely:** its listening state and history, cached
  episodes and downloaded files. It needs a second tap within 4 s on the podcast screen.
  Resubscribing starts fresh. The podcast screen's order cycles from-the-feed → oldest first
  → newest first.
- **D49 Interim screens until the design pass.** Library, podcast, search and the player
  views are functional placeholders on black: system font, ad-hoc sizes, a blue link color.
  The player views already follow 06's control sizes, glyphs without backgrounds, and the
  accent only on progress and the active speed. M7 restyles everything to 06 and reviews the
  app as one design (07).
- **D50 Resume and the end of an episode.** An episode loaded without a start resumes: from
  where it was just heard if it's the one being replaced, else from its saved position;
  skips pressed while it opens count from that point. An episode that plays to its end is
  saved at 0 (it starts over) until the played rule lands; its end position is never saved
  over that. The episode played last is recorded once it has opened. A played episode's
  position isn't saved (marked played while it plays, it still starts over); playing it
  again makes it unplayed (in progress) until its end or tail marks it played again.

## Crate versions (M0 baseline, 2026-12-08)
Latest stable when M0 started. Each is added to its crate when code first uses it; update
this table if a later version is taken.

| Crate | Version | Notes |
|-------|---------|-------|
| Rust toolchain | 1.100.1 | `rust-toolchain.toml`, edition 2024 |
| symphonia | 0.6.1 | |
| rubato | 5.1.0 | |
| wsola | 0.3.0 | D92; built optimized in dev/test |
| rtrb | 0.4.1 | |
| ndk | 0.9.0 | android only |
| cpal | 0.18.2 | stream owned by its own thread (not `Send` everywhere); f32 devices only for now; needs `libasound2-dev` on Linux |
| rusqlite | 0.43.0 | `bundled` |
| reqwest | 0.13.5 | `rustls` feature: rustls-platform-verifier + aws-lc-rs (D29) |
| rustls | 0.23.48 | |
| rustls-platform-verifier | 0.7.1 | |
| tokio | 1.54.1 | |
| thiserror | 2.0.21 | |
| feed-rs | 3.1.0 | |
| quick-xml | 0.42.0 | |
| serde | 1.0.230 | 1.0.229 yanked (2026-12-09) |
| image | 0.25.10 | |
| uniffi | 0.33.0 | |
| audioadapter-buffers | 5.2.0 | rubato's buffer adapters |
| crossterm | 0.29.0 | cli key input |
| jni | 0.22.4 | android only; same version rustls-platform-verifier uses |
| aws-lc-rs | 1.19.0 | via reqwest (D29) |
| Gradle | 9.9.3 | wrapper, SHA-256 pinned; daemon on JDK 21 |
| Android Gradle Plugin | 9.5.3 | built-in Kotlin |
| Kotlin | 2.5.0 | |
| Compose BOM | 2026.12.00 | needs compileSdk ≥ 37.1 |
| activity-compose | 1.13.0 | |
| kotlinx-coroutines | 1.11.0 | used by generated bindings |
| JNA | 5.19.1 | aar |
| WorkManager | 2.12.0 | `work-runtime`; AndroidX only underneath |
| Media3 (session) | 1.11.1 | `playback` module |
| JUnit | 4.13.2 | Kotlin unit tests |
| ktlint Gradle plugin | 15.0.0 | D31 |
| NDK | 30.0.16248370 | |
| compileSdk / targetSdk / minSdk | 37.2 / 37 / 28 | |

## Open (decide at the listed milestone)
| ID | Question | Options | Decide by |
|----|----------|---------|-----------|
| O11 | Automatic skipping | opt-in per podcast / never | after M8 |
| O12 | Extra break sources: chapter edges, repeated-audio fingerprints, transcripts | add / skip | after M8 |
| O15 | Smart-skip thresholds (start: 2 min double, 60 s single, 600 ms / −30 dB silence, 350 ms tap window, 150 ms landing offset) | tune from jump logs | end of M8 |

## Log
Add entries as `YYYY-MM-DD — Dn — decision — reason`.
- 2026-12-21 — D103 — `more` goes (the user, 2026-12-21: "subscribe by feed URL should be behind an option, then shown on its own pop-over from the search podcasts view. debug player can be hidden entirely, then more can be removed, and settings can be shown instead on the main podcasts view"): the `podcasts` page ends with search and settings; search has a dim "add by feed URL" line under its field (the user's pick of two places) that opens a pop-over, a dark grey panel over the dimmed screen (the user: a regular screen instead if it doesn't feel of a piece with the app). The debug screen is deleted, not hidden (the user); the underrun and xrun counts the 8 h run reads (08) move to a `diagnostics` section on About (the user's pick), and its M0 HTTPS check goes. Settings is now one level in: back returns to the library.
- 2026-12-20 — D102 — the MIT audio crates move to their own repository, tonearm (https://github.com/podist/tonearm), with their history, and are renamed `tonearm`, `tonearm-aaudio`, `tonearm-cpal` (the user, 2026-12-20): groovist, an album player, uses the same engine. podist depends on it as a git dependency pinned by `Cargo.lock`; its engine design, tests, fixtures and device decoder script moved with it, and 02 keeps only the podcast policy built on it. Behaviour is unchanged.
- 2026-12-20 — D101 — unfinished downloads (stopped or failed; most are what streaming left when playback stopped) are no longer stuck on the downloads page (the user, 2026-12-20): each says how far it got ("stopped at 40% of 52 MB", "failed at …"); a long press selects them like finished ones, "delete N" deletes their `.part` (declined, as D71) and "download N" resumes or retries them; cleanup deletes them by the played (a day after) and stale (30 days untouched, unwanted) rules (the user's pick), but they don't count against the cap, so none goes to make room. `downloaded_at` now records when an unfinished download was last written (one from before counts as long ago). Why it stopped isn't stored, so the line doesn't say. Never deleted, by cleanup or the user: one being read (the player has its `.part` open, whatever the caller holds) or asked for and waiting (for a slot, listed as waiting; or for its job to run, which the page shows as waiting and won't select).
- 2026-12-17 — D100 — new episodes count as seen (not announced, their notice cleared) only when the `new` page is on screen, not on every open of the app (the user's pick, replacing D85's rule): an open's own quiet refresh used to swallow what it found, so a frequent user was rarely notified. Played episodes leave the `new` list and so the notice anyway.
- 2026-12-17 — D99 — Android Auto's search button searches the library (the user's pick; it answered nothing before, so searches came back empty): podcasts whose names match, best first, then up to 30 episodes whose titles do, ranked as voice search ranks podcasts (D79, now `titles_matching`, every match best first; a tie goes to the earlier item: the podcast first by name, the newest episode). No online search in the car.
- 2026-12-17 — D98 — the skip buttons (notification, the system's media player, Android Auto) show a step's number only while a single tap is a fixed step; with smart single tap on for the item heard they show plain arrows, since the step isn't fixed (the user). The player reports the item's effective setting (`PlayerState.smart_single_tap`: its podcast's, else the app's). The app's own now-playing arrows, which had no numbers, now follow the same rule (the user): the step in seconds under the arrowheads, inside the ring.
- 2026-12-17 — D97 — the speed button cycles 0.8 → 1.0 → 1.2 → 1.5 → 1.8 → 2.0 (was 0.5 … 2.0 in quarters, D44), and its icon shows the speed (the user's pick): Android Auto shows only a button's icon, and Media3's numbered speed icons exist for these, all speeds the app's picker offers. A speed set in the app without a numbered icon shows the plain speed icon until pressed.
- 2026-12-16 — D96 — the icon refined (the user, after seeing it in use: "the lines need to be a little thicker"): strokes 2.13 → 2.8 of 108, and the second stem became an i: a stem and a dot as wide as a stroke, 0.9 strokes apart, reaching 1.5 units higher than the l did ("pi"). Tried and set aside: a t (crossbar on the ring, raised, left or right only, square ends), a short i at x-height, larger dots. Round ends kept. Supersedes D88's "pl" shape; white on black stays.
- 2026-12-16 — D95 — Android Auto items carry the app's information (the user's pick of the hints Android Auto takes, after asking whether its styling, rounded artwork corners included, can match the app: it can't): podcasts get their row's "N new · N in progress" as subtitle, episodes Android Auto's played marks and progress bar. Seen in the Desktop Head Unit (2026-12-17): Android Auto 18 draws no progress bars; the episode's subtitle says it instead, as Audible and Pocket Casts do: the time first, then the podcast's name cut to 30 characters ("49 min left · Actually Sounds Like (A-Side/…"; the user's pick, since the app can't know the car's screen width). Not taken for now: grid vs list styles, a downloaded badge, group headings.
- 2026-12-15 — D94 — the wordmark (F-Droid feature graphic) is the word alone: "podist" in Selawik Light, white on black, large from the left margin like a pivot title (the user's pick of four: mark beside, word only, bleeding off the edge, stacked). `docs/design/feature-graphic.py` draws it from the app's font.
- 2026-12-15 — D93 — our releases are built in F-Droid's pinned fdroidserver image (the user's pick): `scripts/release-build.sh` builds a clean clone of a commit with plain Gradle there (not F-Droid's tooling), on Linux x86_64 (Docker, emulated on the Mac), and signs it with our key; `scripts/verify-fdroid.sh` runs fdroidserver's own `verify_apks` against F-Droid's build. Checked on c1b90e7: the unsigned APKs are byte-identical (all 182 entries), and `verify_apks` accepts our (debug-key) signature on F-Droid's build. The image digest is shared with `scripts/fdroid-build.sh` and bumped on purpose; the toolchain (image, NDK, rustup, cargo-ndk) is read from the commit being built. One accepted difference: our build runs the Gradle wrapper, which F-Droid's scanner removes along with `gradle-daemon-jvm.properties` (it builds with its own Gradle); a change to either could make the APKs differ, so `verify-fdroid.sh` runs before every release.
- 2026-12-15 — D92 — O6 closed: wsola stays the time-stretch engine. The user's listen of the comparison clips (Serial S01E01, 60 s, at 1.2/1.5/2.0x): wsola clearly better at every speed. Signalsmith Stretch was ~10× cheaper on CPU (147–243× real time vs wsola's 14–24× on the Mac) and needed a C++ build plus bindgen; quality decides, and the M6 8 h run checks wsola's cost on a device.
- 2026-12-15 — D91 — the download report is a live status, not a stored last report (the user's pick): the worker downloads one episode per run, so a last-run report would mostly hold one download and the skip list. Opened from settings › downloads, it runs the plan on the current state (free space and network now) and shows what's downloaded and why it's held, what will download (with downloads running now, the plan's or ones the user asked for, marked downloading), and what's waiting and why. Offline it says so and shows the plan as on wi-fi; it's worked out again when the network comes or goes. Nothing is stored; nothing downloads from it.
- 2026-12-15 — D90 — third-party licenses (About): AboutLibraries 15.3.0 (Apache-2.0, the user approved it) lists the Android libraries from Gradle's own dependency data, offline (F-Droid builds without network), its list kept through resource shrinking. Offline it names licenses but carries no text, so the app bundles the Apache-2.0 and LGPL-2.1 texts (from JNA's jar) and shows them by SPDX id. The Rust crates come from a bindings build task: `cargo tree -e normal,no-proc-macro` for each Android target (what the library links, ~180 crates, our own crates left out), with each crate's LICENSE/COPYING/COPYRIGHT/NOTICE/UNLICENSE files and its manifest's `license-file` bundled once per text (MIT, BSD and Apache ask for their text with the software), as an asset (~450 KB before compression). A few crates ship no license file (uniffi, jni, ndk…): they show the license expression. One screen lists both; a tap shows the text.
- 2026-12-15 — D89 — Android Lint's "a newer version exists" checks (`NewerVersionAvailable`, `AndroidGradlePluginVersion`, `GradleDependency`) are off: they ask the network, so an unchanged tree failed the gates the day Gradle 9.9.4 and ktlint-gradle 15.0.1 came out (and F-Droid builds offline). Dependency updates are deliberate changes of their own.
- 2026-12-15 — D88 — the app icon, the user's design pass (five rounds; `docs/design/icon-final.svg`, "R1"): "pl" from basic shapes, not the font, for symmetry: a thin ring centered on the icon, a stem down from its left edge and one up from its right, the same length, so the mark is the same under a half turn; one thin stroke throughout (3.2 on the 108 dp grid). White on black (the user found magenta wrong for it). It doesn't follow the accent after all: the user first chose that (launcher aliases, one per accent), but in testing a switch closed the app on the spot and, on most launchers, unpins it from the home screen and dock at each change; the user then chose a fixed white icon. On the launcher it's drawn at 2/3 of the design sheet's size (ring r 9.33, stroke 2.13 on the 108 dp grid), so it fills the visible 72 dp as it fills the sheet's circle. Tried and dropped: a "p" with a play button in its counter (bold, light, from Selawik's own glyph) and a play as the bowl (read as a flag).
- 2026-12-15 — D87 — "in progress" in the app, the user's design pass (after liking Android Auto's list): a row at the top of the `podcasts` page, before the podcasts, styled like theirs (a resume glyph for artwork, "in progress", "N episodes"), opening an in-progress page; each podcast's accent line reads "2 new · 1 in progress" (either part only above 0); the page lists like `new` (artwork, title, podcast · time left), most recently listened first, with a thin progress line under each; a tap resumes and opens now playing. The same list as Android Auto's "In progress". As built: the row shows only while something is in progress; in place of artwork, the latest four in-progress episodes' artwork in a 2×2 grid (one fills it alone; empty cells dim; the user's pick from seven glyphs, after the first, a ring with a play, didn't please); the progress line is 2 dp, the accent over the ghost color, shown when the length is known.
- 2026-12-15 — D86 — artwork in Android Auto (the user's report: none shown): browse items carry `content://` artwork URIs served by podist's `ArtworkProvider`, which is not exported; the playback service grants the browser asking read access to the URIs it lists, so other apps can't read the library through it. Only artwork already stored is served (an episode's own, else its podcast's): browsing in the car never downloads images, on mobile data least of all; what isn't stored shows the car's placeholder. URIs carry the stored file's name as a version, so a changed image gets a new URI past browsers' caches. Made while fixing the report; open to the user's review.
- 2026-12-15 — D85 — new-episode notifications, the user's design: one summary notification ("4 new episodes", the podcasts named) whose tap opens the `new` page; a global switch in settings, off by default, plus a per-podcast switch, also off by default, which applies only while the global one is on; only the background refresh (every 6 h) notifies, since the app shows the "N new" marks when it's open. As built: a refresh marks episodes it adds to a podcast that already had episodes (`cache.episode.announce`; a podcast's first fill, after subscribing or a rebuilt cache, never does); a background refresh announces the marked ones still on the `new` list of podcasts that notify, then clears every mark; opening the app clears them too (and the notification), as do refreshes while it's open, since the "N new" marks show them. Turning notifications on clears old marks. A notice while an earlier one is still up adds to it. Blocked by Android (permission, app or channel), nothing is taken: the marks wait; settings then says so and a tap opens Android's notification settings (also after the permission was refused for good). Its own channel, "New episodes", default importance.
- 2026-12-15 — D84 — top-level download settings, the user's pick: the storage cap, mobile data, and episodes kept per podcast (the default for new subscriptions; each podcast still has its own). Not exposed: auto-download for new podcasts. As built: caps 500 MB · 1 · 2 · 5 · 10 GB · no limit; keep 1–5 (at least one, also as the default); each podcast's settings get its own auto-download on/off and keep N (06 already listed both), keep N shown while auto-download is on. A change runs the download plan at once, and a lower cap runs the cleanup at once.
- 2026-12-15 — D83 — the `new` list's settings, the user's pick: how many it shows (10 · 20 · 30 · 50 · 100) and how new is new (published in the last 1 · 3 · 7 · 14 days or month, 30 days); defaults stay 30 and 14 days (D66, D73). Stored in Rust's settings; the app's page, Android Auto's "New" and each podcast's "N new" use them.
- 2026-12-15 — D82 — O16 decided by the user: F-Droid verifies reproducible builds against our own signature ("I'd rather verify against our own signature"), so releases are built and signed by us on Linux x86_64 (01) and F-Droid's build must match them byte for byte.
- 2026-12-15 — D81 — the notification's "mark played", the user's rule: the episode is marked played and playback moves to the next episode, or stops if there isn't another. "Next" is what would follow if it had ended (its podcast's order; a podcast with auto-play next off stops), and it plays if the marked one was playing (paused: it's shown, opened on play). A stop leaves the marked episode paused at its start (where a played episode starts over). Any controller may send it, like speed: the notification's commands come through the system UI's controller, so it can't be limited to podist's package. The move-on is Kotlin calling Rust (mark, next, load) for now; a single Rust call doing it like a natural end is a follow-up.
- 2026-12-15 — D80 — web page discovery as built (M4, made while the user was away, open to their review): a pasted URL that isn't a feed is read as a web page for its `<link rel="alternate">` feed: RSS first, Atom if that's all there is (many blogs only have Atom); only the first 512 KB, skipping comments, scripts, styles and templates; relative links against `<base href>` or the page's final URL (temporary redirects included); followed once (a page naming another page fails); a feed already subscribed returns that podcast. OPML outlines go through the same path.
- 2026-12-15 — D79 — voice search, the user's rule: "play X on podist" assumes X is a podcast; it resumes the newest episode of that podcast in progress (started, not marked played), or starts the newest episode if none is in progress. Matching (made while the user was away): case and punctuation don't count; a title the same as X wins, then one containing X, then one with all of X's words, then one whose words are all in X ("planet money podcast"); ties to the shorter title. Newest by publish date, undated as oldest (03). No name resumes the episode played last; no match plays nothing.
- 2026-12-15 — D78 — settings as built (M9, made while the user was away, open to their review): sections look · sound · skip · podcasts · more. The accent is stored in Rust's `setting` table (key `accent`, by name), so a backup keeps it; a pick made before the stored one is read wins, and writes go one at a time. The equalizer row shows only when an equalizer app is there and audio has played (no session to attach to before that). Android Auto's help and button come forward from M10 (D15) onto the settings screen, shown only with Android Auto installed; the button opens Android Auto's launcher screen if it has one, else its app info (step 1 of the help). About has version, license, source, issues and the Podcast Index credit; third-party licenses wait for a generated list.
- 2026-12-15 — D77 — OPML as built (M9; made while the user was away, open to their review): Kotlin passes the file's text, not a path (01 had paths; the system file picker gives content URIs, so Kotlin reads and writes through it); a file with a UTF-16 byte order mark is decoded as such, else UTF-8. Import subscribes 4 feeds at a time, skips URLs already subscribed, counts a feed that turns out to be one already here (moved, redirected, listed twice) as "already", and reports added · already here · couldn't be read in the import row. It runs in the library model, so leaving settings doesn't stop it. Export is OPML 2.0, `podist.opml`, every subscription with its title.
- 2026-12-14 — D76 — smart skip as built (M8, the user's choices): a skip press acts at once and a second within 350 ms re-aims it as a double tap from where the first started (10's wait-out-the-window would delay every press 350 ms); the haptic tick is for every input, given by the playback service; global skip settings get a settings screen from `more` (the start of 06's settings). The analysis keeps silences from 300 ms (the shortest the setting offers) and skips filter by the setting, so changing it needs no re-analysis; the threshold isn't a setting yet. Behind a stream the analysis follows the player's reader without counting for pacing (D58) and stops when nobody listens; an episode the player opens is analysed first. Silences are stored only for whole files, against `file_etag` and length (03 v3 `silence_analysis`). The player gets each item's settings when it opens and again when they change, off its thread; it reads silences from memory only. Skips while an episode opens or reopens are fixed steps. The notification's skip icons follow the steps. The jump log is a file in the app's data, on when the app is debuggable (the Rust library is always built for release).
- 2026-12-14 — D75 — closing M7: unsubscribing a podcast whose episode is in the player drops it from the player (paused or playing): it no longer exists, and play would fail. Only a missing episode counts (`App.episode_exists`); a failing library leaves the player alone. The app sends a custom `CLEAR` session command, offered only to its own package, rather than Media3's item-change command, which would open queue editing to every controller. The debug screen stays until M6's 8 h run reads its underrun counts on the phone, then goes (M9). Accessibility: the seek bar is a SeekBar labelled "position", in whole percent, adjustable only while the length is known; double-tap play/pause is on the artwork itself.
- 2026-12-14 — D74 — Android Auto's `automotive_app_desc.xml` comes forward from M10 (the user didn't see podist in the car and chose to add it now); voice search, artwork and help text stay in M10. A sideloaded APK still needs "Unknown sources" in Android Auto's developer settings.
- 2026-12-14 — D73 — `new`'s rows a little larger and further apart (the user: 52 dp artwork, 21 sp title, 14 sp details, 24 dp gaps). The header reflection's fade is measured in pages, not label widths (a short label left the next one's reflection showing).
- 2026-12-14 — D72 — the user's fifth round (2026-12-14): no refresh summary, failures (the library's and the podcast screen's) are toasts, as the "new" marks already show what a refresh found (a refresh with failed podcasts toasts how many); the podcast screen spaces episodes further apart, hides played ones behind "show N played" (greyed when shown) and selects several episodes (long press, then taps) for download or mark played, like downloads' delete; every screen change animates (the old screen fades out as the new one rises and fades in, no delay so what takes taps shows; back sinks), as do list pickers. Search's and details' own failures stay in place. Opening the app with nothing in the player (the process was gone) puts the episode played last back, paused and not loaded (nothing fetched until play; its saved position shows until then, and Rust picks the start on load, so skip intro still applies), so the mini player shows it. A failure toasts once; the same one again within 10 s (reloads failing alike) doesn't (the user reported its absence as a bug). While selecting (episodes or downloads), the top line selects all of what's shown, or none once all are (the user asked for a select all). The header's reflection is placed like the labels: it slides with its label and fades as it leaves while the next fades in (the user's suggestion). Symphonia's ID3v2 reader is on: without it a tag over 1 MB (cover art) made an MP3 unplayable (Darknet Diaries, the user's report).
- 2026-12-14 — D71 — the user's fourth round (2026-12-14): the refresh on open runs at most every 5 minutes (a refresh the user asks for always runs); now playing is a sheet that slides up from the mini player and drags back down; `new` titles are one line; deleting downloads: a long press selects, taps add more, one delete at the bottom (user's design, between a long-press menu and a select mode); a deleted download is marked declined (`episode_state.declined`, userdata v2) and automatic downloads skip it from then on, the next one taking its place (user's pick over letting it come back or marking it played), until the user downloads it; the playing one is kept. The library pivot gets 96 dp under its header for reach, filled with the current label's floor reflection (user's idea).
- 2026-12-14 — D70 — refresh and the podcasts list (user, 2026-12-14): the list's artwork stands on a floor reflection like now playing (user's pick after a trial; the side glow of D69 is gone); each podcast shows "N new" in the accent, its count on `new` by the same rule (user's pick over "since last refresh" or a dot), so it drops as you listen; `new` refreshes with a pull down too; every app open refreshes (user's pick over a 1 h or 15 min cool-down; a rotation isn't an open, but returning from another app or waking the screen is), quietly: no notice when it ends, none offline (other failures are reported), as the marks show what it found. It runs beside the user's actions rather than blocking them; a refresh the user asks for waits for it, then runs and reports. The first open after a restored backup rebuilds with a reported refresh instead (03). The marks count without `new`'s cap of 30, and reload when what plays changes. The 6-hour background refresh (04) is the timer.
- 2026-12-14 — D69 — depth for artwork, after the user asked for a natural-looking reflection (researched: iPod/iTunes Cover Flow stood covers on a black floor with the reflection below; Zune HD's now playing used full-screen artist imagery instead): now playing centers the artwork with its reflection below (2 dp gap, 30% fading out over 30% of its height) over the artwork blurred and darkened as a backdrop (user's pick over the floor alone or a Cover Flow tilt). The blur is a two-step shrink to a few pixels drawn large with bilinear filtering, so it works below API 31 (no `Modifier.blur`). The podcasts list turns the same idea sideways (user: "similar to the large player, but the effect should go to the side"): the side reflection plus the blurred artwork glowing behind the name, faint (16%) and fading by half the row, after the user found a stronger one too much; rows 32 dp apart. Artwork is fitted, not cropped, in both.
- 2026-12-14 — D68 — the large player's redesign (user's picks, 2026-12-14): a ghost podcast title over the artwork (with the library's reflection), then the episode title and podcast with larger targets, the seek bar, and Zune-style controls in thin circles. Speed is the accent value between the times; a tap opens a list picker of common speeds (0.8–1.8x by 0.1, 2.0, 2.2, 2.5x), replacing the −/+ steps here and in podcast settings. The engine still takes 0.5–3.0x (the notification's 0.5 and 0.75 presets stay; such a speed shows with nothing highlighted in the picker).
- 2026-12-14 — D67 — the podcast view's first pass and episode details, after the user's review (2026-12-14: "selecting an episode should launch the large player", "skip intro needs to go up to at least 3 min ... single taps seem inefficient", reach the episode's details and the podcast from the large player, mini player artwork): a tap on an episode plays it and opens now playing; the podcast view is an `episodes · settings` pivot with one-line episode status and a chevron to details; settings with several values use a Windows Phone list picker (two taps for any value); skip intro offers up to 5 min; episode details (`App.episode_details`) hold play, download, mark played and the description; the mini player shows the episode's artwork. `new` dates an undated episode by when a refresh first saw it (`cache.episode.first_seen_at`, cache v2; user's pick over always or never listing them): so an undated back catalogue counts as new for 14 days after subscribing or a cache rebuild, up to the cap of 30. Android Auto's in-progress list keeps its 50. Awaiting the user's specific feedback.
- 2026-12-14 — D66 — the user's second design review: `new` (and Android Auto's "New") lists episodes published in the last 14 days, not listened to, newest first, at most 30 (user's pick; it listed every unheard episode, back catalogue included); the `podcasts` page lists your podcasts first, then (40 dp apart) search and more; refresh is a pull down from the top, with Windows Phone's running dots while it works; podcast artwork 56 dp with a faint mirrored reflection to its right, rows 20 dp apart; text fields are a 2 dp line, grey idle and accent while typing (user's pick over a Windows Phone box or a quieter outline); actions' glyphs are centered in their line, so they line up with what's beside them.
- 2026-12-14 — D65 — search results as the user asked (2026-12-14: artwork, a details view with recent episodes, subscribe on the name's row, one action size): the details are a page over search (back returns to the results, the keyboard stays down), not a bottom sheet; they read the feed without storing anything (`App.preview_podcast`, 5 newest episodes, the description as plain text); a podcast already in the library shows `open`; every action is the one `Action` (32 sp light, ≥64 dp) — a page matches the rest of the app's navigation and has room for the episodes; a preview that stores nothing can't leave half a subscription behind.
- 2026-12-14 — D64 — the user's design review of the first M7 build: the pivot loops (labels always visible and tappable, Windows Phone style); actions are 32 sp Light on ≥64 dp rows, white, and podcast names 24 sp (Windows Phone's "extra large"/list sizes); "add by feed URL" and the debug player move to a `more` screen at the end of `podcasts`; search focuses its field and searches as you type (400 ms pause, 2 characters) — the user picked each from options, 2026-12-14: "it's not going to be clear to users that they can swipe", "search podcasts is very small", "hide the feed url and debug player", "search as they enter text".
- 2026-12-14 — D63 — the library pivot as built (06): the header follows the swipe from one label's start to the next (about 0.5× the content at these widths), without wrap-around; the open page is kept while a podcast or now playing is open; `new` hides the episode that's playing and reloads after every library load — the closest to 06's motion that stays exact for any label width; leaving the library shouldn't lose your place; and an episode you just started isn't new.
- 2026-12-14 — D62 — O7: the font is Selawik 1.01 (OFL; Light and Regular, unmodified, checked by `check-vendored.sh`) and the default accent magenta `#E8559A`, with the Metro accents as the others — the user, 2026-12-14: "Yes, that seems like a good starting point" (Claude's recommendation: the closest open match to Segoe UI's Zune/Metro look; Android falls back to system fonts for scripts Selawik lacks).
- 2026-12-13 — D61 — Kotlin writes logcat lines for counters Rust reports (underruns, xruns) — logging is the JVM's job and the comparison is a subtraction; Rust has no logger and the audio thread must never log.
- 2026-12-13 — D60 — HE-AAC and Opus decode with `AMediaCodec` on Android, fed packets symphonia demuxed (not `AMediaExtractor`); AAC goes there when its config signals SBR/PS or its LC core is ≤ 24 kHz (implicit SBR), and a symphonia failure isn't retried on the platform — one demuxer keeps probing, seeking, read errors and trimming in one tested path; the low-core rule catches implicitly signalled HE-AAC, which otherwise plays dull at half rate, and the platform decodes a plain low-rate LC stream just as well. Opus seeks there are within 30 ms, not sample-exact.
- 2026-12-13 — D59 — a resumed `206` is appended only if it carries the same validator, of the same kind, as the response that began the file; none, a weak `ETag`, or another kind restarts — a server that ignores `If-Range` can send a different file of the same length, and start plus total can't tell them apart (L1); the cost is a fresh download where a CDN drops validators from range responses.
- 2026-12-10 — D58 — automatic downloads may use mobile data by default (still only the next episode); playback downloads there are paced as built in 04 — the user: "As long as we pace them, downloads over mobile data is fine"; pacing by the readers' byte positions needs no position plumbing from the player; a paused download holds its connection rather than asking again, because hosts that serve a different file per request (D55) would restart the file under the player.
- 2026-12-10 — D57 — automatic downloads: the refresh worker asks Rust whether the plan wants anything and only then starts a one-time download worker; it downloads one episode per run and queues the next; its network constraint is "connected", not "unmetered" — Android 12+ often refuses a background worker the foreground service, and plain work is stopped after ~10 min, so a run must be short and resumable (a stopped run retries, the `.part` resumes); no download notification when nothing downloads; "unmetered" as a constraint would forbid the mobile-data rule 04 already has (next episode, if allowed), so the plan decides that from the work's own network. (User, 2026-12-10: agreed; not waiting for Wi-Fi is fine.)
- 2026-12-10 — D56 — smart download and cleanup v1 as built (04): listening recency from `last_listened_at`; a finished last-played episode isn't protected; played downloads make room at once; failed downloads retry after a day; unknown sizes count as 0; undated newest-first episodes aren't fresh — 04's rules leave these open; each picks the reading that keeps 04's intent (don't hold played audio, don't hammer a failing host) with the data the library has. Open to the user's feedback after use.
- 2026-12-10 — D55 — a streamed episode resumed or seeked past its download waits for the download (exact position), showing how far it has got; no `RangeSource` for now — chosen by the user over a range request: ad-inserting hosts (Serial, NPR, iHeart) serve a different file per request, so a validated range request never applies to them, and an unvalidated one would resume off by the difference in ad lengths. Measured: resuming at 12:38 waited ~6 s on the emulator, 2.4 s on a fast connection; a start from 0:00 takes 1–1.3 s.
- 2026-12-10 — D54 — a tap on the media notification or system media controls opens now playing (when something is loaded; not again from Recents) — asked by the user after device testing; the library opened before.
- 2026-12-10 — D53 — retry a read failure: reopen where heard after 2, 5, 15 s, then stop with the error — asked by the user ("attempt to resume when the episode fails, but stopping is better than playing another episode"); the timings were proposed and not changed. Only read errors: damaged audio would fail again.
- 2026-12-10 — D52 — engine interface as resources with revisions; clear ownership (engine: the audio path; player: library meaning; Kotlin: Media3) — asked by the user after three review rounds of races: the player kept a second copy of the engine's queue and guessed what each command did, and entries were keyed by episode id, so two instances of one episode were indistinguishable. A queued next episode is now dropped up to the boundary (stop-after), replacing the 15 s window in which it stayed (user: auto-play off must never play it).
- 2026-12-10 — D51 — artwork in Compose with `BitmapFactory`, no Coil (O17) — chosen by the user: Rust already fetches, stores and sizes the artwork, so an image library would add a dependency for caching the current screens don't need; revisit in M7 if long artwork lists stutter.
- 2026-12-09 — D50 — resume rules and "finished starts over" — resuming a finished episode at its last second would end it at once; the played rule (03) will refine what ending means.
- 2026-12-09 — D49 — interim screens, player view ahead of M7 — device testing needs a player now; the user asked that the design pass make the whole app cohesive afterwards.
- 2026-12-09 — D48 — unsubscribe deletes everything of the podcast — matches 03's split (nothing in userdata outlives its subscription); keeping files nobody can reach would only take space. Confirmation by a timed second tap rather than a dialog (no dialogs in the design yet).
- 2026-12-09 — D47 — keyless search early — the user wanted search and unsubscribe before testing on a device; the keyless endpoint needs no account.
- 2026-12-09 — D46 — streaming through the download, interim wait past the frontier — the single-writer rule (D23) is built first; the range request for far reads comes next.
- 2026-12-09 — D45 — downloader and streaming pulled ahead of M3 playback — chosen by the user over a throwaway download-then-play or plain streaming; built once to D23's rules.
- 2026-12-09 — D44 — notification speed presets — chosen by the user after device testing; a notification button can only cycle, so quarter steps with the slow speeds after 2.0.
- 2026-12-09 — D39 — per-podcast speed memory — the user expects The Daily at 1.2x and another show at its own last speed, without setting it each time.
- 2026-12-09 — D40 — no app wake lock (O8) — the audio framework already keeps the CPU awake for an active stream; confirm in the device screen-off test.
- 2026-12-09 — D41 — system media controls only (O9) — Android 13+ ignores custom media notification layouts.
- 2026-12-09 — D42 — skip at start applies whenever set — the user chose the skip; second-guessing it near the end or with an unknown duration surprises more than it helps.
- 2026-12-09 — D43 — loose episodes in serials by date; release-order ids for ties — sorting missing numbers first put a post-finale Q&A before episode 1; feedback after hands-on testing with real feeds.
- 2026-12-09 — D38 — numbered control calls — without them SimpleBasePlayer either shows a stale Rust state right after each call (position and speed flicker back) or guesses when the call took effect.
- 2026-12-08 — D22 — tap counter and `resolve_skip` call moved from the engine control thread to core — `resolve_skip` is in core, and the MIT engine must not depend on core or know skip concepts (D20).
- 2026-12-08 — D23 — single in-order writer for `.part`; out-of-range seeks stream from a separate, unsaved range request — streamer and downloader writing one file out of order would splice responses (L1).
- 2026-12-08 — position persistence, resume, backup and browse tree moved from M2 to M3 — they need the schema, which lands in M3.
- 2026-12-08 — D9 — keyless fallback confirmed: `api.podcastindex.org/search?term=` answers without auth (iTunes-compatible JSON) — M4 acceptance depends on it.
- 2026-12-08 — D24 — silence analysis no longer waits for charging — analysis takes seconds; waiting left fresh downloads without smart skip.
- 2026-12-08 — D25 — split into `userdata.db` / `cache.db`, linked by `(subscription_id, guid)`; `order_set_by_user` replaced by nullable `episode_order` — keeps the backup far below Auto Backup's 25 MB cap, which large feeds' show notes could exceed.
- 2026-12-08 — D26 — removed the decode-thread look-ahead analysis tap — since D23 all streamed audio lands in the `.part` file, so one analysis path covers downloads and streams; multi-minute seeks (the only `RangeSource` case) are place-finding, not ad skipping.
- 2026-12-08 — D18 — snap at start on a stream waits up to ~3 s for the download to cover `skip_start_s` + 5 s, then snaps; else plain value — the download already starts from byte 0.
- 2026-12-08 — D27 — metered pacing for playback-started downloads — single-file streaming would otherwise fetch a whole episode on mobile data for a short listen.
- 2026-12-08 — D28 — app crates packaged as `podist-core`/`podist-ffi`/`podist-cli` — a package named `core` shadows Rust's built-in `core` crate, and a cdylib named `ffi` would produce `libffi.so`, the name of a common system library.
- 2026-12-08 — D29 — aws-lc-rs over ring — rustls 0.23.48 deprecated its ring provider (no post-quantum key exchange); aws-lc-rs cross-compiles for Android with plain cc (no cmake), costs ~1.6 MB per ABI. Its license no longer includes OpenSSL terms.
- 2026-12-08 — D30 — vendor rustls-platform-verifier's Kotlin component — upstream now ships it only as a prebuilt AAR from a GitHub-hosted Maven repo, which F-Droid's source builds would reject; the AAR also forces `-dontobfuscate` app-wide.
- 2026-12-08 — D31 — ktlint over detekt — detekt's last stable (1.23.8) predates Kotlin 2.5 and detekt 2 is alpha.
- 2026-12-08 — note — exported async calls spawn onto core's runtime — found on the emulator: UniFFI polled the TLS handshake on the UI thread and the verifier's Java revocation fetch hit `NetworkOnMainThreadException`.
- 2026-12-08 — note — M0 build checks: same-host builds are byte-identical (two clean clones, `.so` and unsigned APK); F-Droid build and scanner pass and the APK runs; 64-bit libraries are 16 KB-aligned, so no JNA workaround is needed. macOS and Linux builds differ in every crate with a build script or proc-macro dependency (host-dependent Cargo metadata hashes), which raises O16.
- 2026-12-08 — D32 — fade after the ring, flush handshake, checkpoint timeline — a fade before the ring (as 02 first had it) would delay pause and seek by the 2–4 s buffer; a latency estimate (rendered − presented) misreports position right after a seek (discarded frames) and while paused (silence in flight).
- 2026-12-08 — D33 — speed change = flush + refill at the new speed — a glide on audio already in the ring would only be heard after the 2–4 s buffer; the refill is immediate with the standard 10 ms fade.
- 2026-12-08 — O6/D33 — M1 listening check: wsola speech clear enough at 2.0x, so O6 stays for the M6 review; instant speed changes (D33) confirmed by ear.
- 2026-12-08 — D34 — sink lifecycle and AAudio probe stream — the renderer needs the device format before the stream starts; AAudio timestamps are sampled off the callback because `getTimestamp` can block on the legacy path.
- 2026-12-08 — note — M2 debug player plays local files only; URL playback needs the HTTP source and downloads (M5), and 08 A/B need no streaming.
- 2026-12-08 — D36 — player control thread — review of the first FFI cut: the engine behind a mutex shared by Kotlin calls and the ticker could block the main thread on a stream open, a route-change restart or a 1 s flush wait (ANR risk), delayed state up to the 1 s idle tick, and blocked whichever thread dropped `App`.
- 2026-12-08 — D37 — no cpal in `podist-ffi` — the Gradle bindings build compiles it for the host, and on Linux cpal needs ALSA headers that F-Droid's build servers don't have; nothing plays audio through `podist-ffi` on a desktop, so an opt-in feature would be a switch nobody sets.
- 2026-12-08 — D35 — fresh ring per stream start — keeping the renderer alive across restarts needed a lock in the callback, left flushes waiting on a stopped stream, carried gain over (clicks) and made the same-format and new-format paths diverge; refilling from the audible position is near-instant.
