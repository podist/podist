# 01 — Architecture

## Layers
```
┌──────────────── Kotlin (android/) ─────────────────┐
│ Compose UI │ PlaybackService + RustPlayer │ Workers │
└──────────────────────┬──────────────────────────────┘
                       │ UniFFI (JNA)  + one JNI init shim
┌──────────────────────▼──────────────────────────────┐
│ ffi: App object, records, errors, callbacks          │
├──────────────────────────────────────────────────────┤
│ core: db · feeds · search · artwork · downloads ·    │
│       policies (next episode, download, cleanup,     │
│       played, skip resolution)                       │
├──────────────────────────────────────────────────────┤
│ tonearm: Source → Decode → Resample → Stretch        │
│               → Ring → Sink trait; silence analysis  │
├──────────────────────┬───────────────────────────────┤
│ tonearm-aaudio       │ tonearm-cpal (desktop dev)    │
└──────────────────────┴───────────────────────────────┘
```

## Crates
| Crate | License | May depend on | Must not depend on |
|-------|---------|---------------|--------------------|
| core | GPL-3.0-or-later | tonearm, rusqlite (bundled), reqwest (rustls), rustls-platform-verifier, tokio, feed-rs, quick-xml, image, serde | ffi, ndk |
| ffi | GPL-3.0-or-later | core, tonearm, tonearm-aaudio (android), uniffi, jni (init shim only) | — |
| cli | GPL-3.0-or-later | core, tonearm, tonearm-cpal, crossterm | ffi |

The audio crates (`tonearm`, `tonearm-aaudio`, `tonearm-cpal`; MIT, symphonia, rubato,
wsola, rtrb, `ndk`, cpal) live in their own repository, shared with groovist (D102).

- Package names: `core`, `ffi` and `cli` live in `crates/core` etc. but are packaged as
  `podist-core`, `podist-ffi`, `podist-cli` (D28).
- Dependencies are added when code first uses them, not ahead of time (cargo warns on unused ones).
- The root LICENSE is GPL-3.0-or-later.
- Every source file starts with `// SPDX-License-Identifier: GPL-3.0-or-later`.
- `deny.toml`: allow MIT, Apache-2.0, BSD-2/3, MPL-2.0, ISC, Zlib, Unicode for all crates;
  GPL-3.0 additionally only for the GPL crates.
- Crate versions: latest stable at M0, recorded in 09.

## Threads
| Thread | Owner | Does |
|--------|-------|------|
| Android main | Kotlin | UI, Media3 session, focus callbacks |
| tokio runtime (2 workers at M0) | core (owned by `App`) | network, feed parsing, db writes, artwork, skip tap counter (10) |
| podist-player | ffi | owns the engine: commands, `Engine::update` ticks and so the stream lifecycle (idle stop, route-change reopen, D35), state callbacks (D36) |
| engine control | tonearm | runs on whichever thread drives `Engine` (podist-player in the app, the main thread in the CLI); no thread of its own |
| decode | tonearm | read, decode, resample, stretch, push to ring |
| analysis (low priority) | core | silence analysis of the download file, incremental behind the download frontier (10) |
| AAudio callback | system | pop from ring into device buffer; real-time rules apply |
| null sink | tonearm | tests and audio-less host builds only: renders and discards at real-time pace |

Commands into the engine go through a bounded channel. The real-time thread and the decode
thread communicate only through the lock-free ring and atomics. The engine knows nothing
about taps or silences: core resolves each skip to a target and sends a plain seek (D22).

## FFI surface (sketch, refine in M0)
```rust
#[derive(uniffi::Object)]
pub struct App { /* core + engine handles */ }

#[uniffi::export]
impl App {
    #[uniffi::constructor]
    pub fn new(cfg: AppConfig, events: Arc<dyn AppEvents>) -> Result<Arc<Self>, AppError>;

    // library
    pub async fn subscribe(&self, url: String) -> Result<PodcastId, AppError>;
    pub async fn search(&self, query: String) -> Result<Vec<SearchResult>, AppError>;
    pub async fn refresh_all(&self) -> Result<RefreshReport, AppError>;
    pub fn podcasts(&self) -> Vec<PodcastSummary>;
    pub fn episodes(&self, podcast: PodcastId) -> Vec<EpisodeSummary>;
    pub fn podcast_settings(&self, podcast: PodcastId) -> PodcastSettings;
    pub fn set_podcast_settings(&self, podcast: PodcastId, s: PodcastSettings) -> Result<(), AppError>;
    pub fn mark_played(&self, episode: EpisodeId, played: bool) -> Result<(), AppError>;
    pub async fn import_opml(&self, xml: String) -> Result<OpmlImport, AppError>;  // file text:
    pub async fn export_opml(&self) -> Result<String, AppError>;  // Kotlin reads/writes via SAF

    // playback
    pub fn play(&self, episode: EpisodeId) -> Result<(), AppError>;
    pub fn pause(&self);
    pub fn seek_to(&self, ms: u64);
    pub fn skip_input(&self, dir: SkipDirection);   // every forward/back press; Rust counts taps (10)
    pub fn play_from_start(&self);                   // undo skip-at-start
    pub fn set_speed(&self, speed: f32);
    pub fn audio_session_id(&self) -> Option<i32>;

    // browse tree (Media3 library service, Android Auto)
    pub fn browse_children(&self, node: BrowseNode) -> Vec<BrowseItem>;

    // downloads and housekeeping
    pub async fn run_download_plan(&self) -> Result<PlanReport, AppError>;
    pub async fn run_cleanup(&self) -> Result<CleanupReport, AppError>;
    pub fn download_now(&self, episode: EpisodeId) -> Result<(), AppError>;
    pub fn set_network(&self, net: NetworkInfo);
    pub fn checkpoint_db(&self);                     // WAL checkpoint of userdata.db before backup

    // settings
    pub fn settings(&self) -> GlobalSettings;
    pub fn set_settings(&self, s: GlobalSettings) -> Result<(), AppError>;
}

#[uniffi::export(with_foreign)]
pub trait AppEvents: Send + Sync {
    fn player_state(&self, s: PlayerState);        // ~4 Hz while playing; includes skipped_intro_ms
    fn library_changed(&self, podcast: Option<PodcastId>);
    fn download_progress(&self, p: DownloadProgress);
    fn smart_skip_landed(&self);                   // UI haptic tick
}
```
- `async` exports become Kotlin `suspend` functions. Each spawns its work onto core's tokio
  runtime and only awaits the handle: UniFFI polls a future on whatever thread Kotlin awaits
  from (often the UI thread), and TLS verification calls back into Java networking, which
  Android forbids on the main thread.
- The sketch above is the target; `AppConfig` fields and `AppEvents` methods are added when a
  feature first needs them. M2 has: `App::new(config, events)`, `load_file(path, item_id,
  start_ms)` (local files until the library lands in M3; loads without changing play/pause,
  like Media3's prepare), `play`, `pause`, `seek_to`, `skip_input` (fixed −15/+30 s until
  M8), `set_speed`, `player_state` (which carries the audio session id);
  `AppEvents::player_state` and `playback_error(item_id?, message)`. M3 adds
  `AppConfig.data_dir` (the app's files dir, where both databases live), async `subscribe`,
  `refresh_all`, `podcasts`, `episodes` (async so a refresh's write never blocks the UI
  thread; their database reads run on the blocking pool), and `AppError::NotAFeed`. (M2's
  speed button added `next_speed_preset`, D44.) The downloader adds
  `AppConfig.download_dir`, `download_now(episode)` and `EpisodeSummary.download`; streaming
  adds `load_episode(episode, start_ms)` (Media3 media id `episode:<id>`). Search adds
  async `search(query)` and `AppConfig.search_url` (a test override; `None` = Podcast Index).
  Managing adds `unsubscribe`, `podcast_settings`, `set_podcast_order`, `set_podcast_speed`;
  `set_speed` while an episode plays saves it for its podcast (D39). Positions:
  `load_episode(episode, start_ms: Option<u64>)` resumes when `None`; the player reports
  speed and position to an in-order saver thread; `EpisodeSummary.position_ms`; async
  `last_played()` for playback resumption. Played rule and skip at start add
  `mark_played`, `set_podcast_skip_and_tail`, `EpisodeSummary.played`,
  `PodcastSettings.{skip_start_s, played_tail_s}` and `PlayerState.skipped_intro_ms`.
  Auto-play next adds `AppEvents::item_advanced`, `episode_titles`,
  `set_podcast_auto_play` and `PodcastSettings.auto_play_next`. Backup adds
  `checkpoint_db` (non-blocking) and `cache_missing` (a restore: refresh rebuilds). The
  browse tree is `browse_children(BrowseNode) -> Option<Vec<BrowseItem>>` (async; `None`
  for a podcast that isn't there); Kotlin's `BrowseTree` maps nodes to media ids and names
  the fixed folders. Artwork adds `podcast_artwork` and `episode_artwork(id, ArtworkSize)`
  (file paths; fetched and derived on first use). Downloads add `downloads()` (every episode with a download,
  under way first) and `download_progress(episode)` (a running download's bytes and total).
- Each control call returns its command number; `PlayerState.last_command` is the last one
  handled, so a state that carries it already reflects the call. `RustPlayer` keeps Media3's
  expected state (e.g. the seek target) until then instead of showing a stale state.
- Playback controls never block the caller (often the main thread). A `podist-player`
  control thread owns the engine: calls queue a command and `player_state` returns the last
  published state. The thread creates the engine on first playback (so `App` works without
  an audio device), opens files (failures arrive as `playback_error`), and calls
  `Engine::update` (which does the stream housekeeping) after every command and on ticks:
  4 Hz while playing or buffering, 1 Hz otherwise. It sends `player_state` after every
  command, every active tick, and on change. Dropping `App` stops the thread without
  waiting; the engine shuts down on it. A callback that throws is caught (UniFFI turns it
  into a panic) so it can't kill the thread (D36).
- `podist-ffi` uses AAudio on Android. On a desktop it only runs in tests and the bindings
  build, so it plays to a silent real-time sink; the CLI is the desktop player (D37).
- Callbacks arrive on Rust threads. Kotlin hops to the main looper before touching Media3 or UI.
- `AppConfig`: `data_dir`, `cache_dir`, `downloads_dir`, user agent, Podcast Index read-only key.

## State ownership
Rust owns all state; SQLite is the source of truth: `userdata.db` for what the user created,
`cache.db` for everything re-downloadable (03). Kotlin holds view state only, rebuilt
from `App` queries after `library_changed`. One process; `App` is created in
`Application.onCreate` and shared with the service.

## Errors
`thiserror` enums in core, mapped to one `AppError` (UniFFI error) with a user-safe message
and a `kind` (Network, NotAFeed, Unsupported, Storage, Internal). It is a flat error
(`#[uniffi(flat_error)]`): Kotlin gets `AppException.<Kind>` whose `message` is the Rust
`Display` text. Network messages include the full cause chain. Kinds are added as used.

## Android init shim (the one JNI exception)
UniFFI loads the library through JNA, which does not call `JNI_OnLoad`, so Rust never
receives the JavaVM or Context. `rustls-platform-verifier` needs both.
- Kotlin: `NativeInit` loads `podist_ffi`; `NativeInit.init(applicationContext)` runs in
  `Application.onCreate`, before `App.new`.
- Rust: one function, `Java_io_github_podist_app_core_NativeInit_init`, calls
  `rustls_platform_verifier::android::init_with_env`, which stores the JavaVM itself. No
  `JNI_OnLoad`. Errors and panics become a Kotlin `RuntimeException`.

## TLS
`reqwest` with rustls (aws-lc-rs provider, D29) and `rustls-platform-verifier`: Android's
system trust store, including user-installed certificates. The verifier's Kotlin component
is vendored and built from source (D30, `android/bindings/src/vendor/`). Checked on an
emulator in M0: valid certificates pass; expired, self-signed and wrong-host ones fail.

## Build reproducibility (F-Droid)
- `rust-toolchain.toml` pins Rust; `Cargo.lock` committed; builds use `--locked`.
- Gradle runs cargo-ndk for arm64-v8a, armeabi-v7a, x86_64 (`:bindings:cargoNdk`, always
  `--release`). UniFFI bindings are generated from a host (debug) build of the ffi crate
  (`:bindings:uniffiBindgen`, `--features bindgen`); nothing generated is committed. The app
  sets `abiFilters` to those three ABIs, since JNA ships more.
- Gradle wrapper pinned with `distributionSha256Sum`; the daemon runs on JDK 21
  (`gradle/gradle-daemon-jvm.properties`, no auto-download).
- No prebuilt native libraries in the repo.
- Native libs are byte-reproducible on the same host platform: pinned NDK; `cargoNdk` maps
  the cargo home, the checkout and the NDK to `/cargo`, `/podist` and `/ndk`
  (`--remap-path-prefix` for Rust; `-ffile-prefix-map` in per-target `CFLAGS_<triple>` and
  `CXXFLAGS_<triple>` for C/C++); release profile strips symbols. Verified in M0: two clean
  clones at different paths give identical `.so` files and an identical unsigned APK, and so
  does a checkout whose path contains a space built with a separate `CARGO_HOME`. No build
  produces absolute paths in the `.so`. (The NDK location itself wasn't moved in a test.)
- Gradle's Rust build sets `CARGO_ENCODED_RUSTFLAGS`, which replaces any `RUSTFLAGS` or
  cargo-config `rustflags`: put Android rustflags in `cargoNdk`, not in `.cargo/config.toml`.
- About's build line (D104) comes from git at build time (`:app:buildInfo`, an asset): the
  commit, whether the tree differs from it (new files count; ignored ones and the Gradle
  wrapper files `fdroid build`'s scanner deletes don't), and the commit's time for a clean
  tree. Only a dirty tree uses the clock, so a clean checkout of a commit gives the same bytes
  anywhere, F-Droid's included (checked with `scripts/fdroid-build.sh`).
- The NDK version is pinned in Gradle, CI and the F-Droid recipe; `scripts/check-ndk.sh`
  checks they agree.
- Not reproducible across host platforms (macOS vs Linux): Cargo hashes the host-built build
  scripts and proc-macros into downstream crates' metadata, which changes symbol names and
  code layout. Anything compared with F-Droid's build must be built on Linux x86_64 (D82).
- Releases (D93): `scripts/release-build.sh [ref]` builds a clean clone in F-Droid's pinned
  image (Linux x86_64; same NDK, Rust and cargo-ndk as the recipe, read from it) and signs
  with `$PODIST_KEYSTORE`; `scripts/verify-fdroid.sh <signed APK>` checks it against
  `scripts/fdroid-build.sh`'s output with fdroidserver's `verify_apks`. Verified on c1b90e7:
  identical unsigned APKs.
- F-Droid: `fdroid/io.github.podist.app.yml` is the build recipe; `scripts/fdroid-build.sh`
  runs it in fdroidserver's Docker image. M0: build and scanner pass (the scanner only removes
  the Gradle wrapper jar and `gradle-daemon-jvm.properties`, as for every app); the resulting
  APK runs on the emulator.
- 16 KB pages: all 64-bit libraries, JNA's included, have 16 KB-aligned LOAD segments
  (NDK r30 default); armv7 is 4 KB, which is fine since 16 KB devices are 64-bit.
- Versions: tag `vX.Y.Z`; `versionName` = `X.Y.Z` = the Rust workspace version; `versionCode`
  goes up by 1 per release. F-Droid tracks tags (`UpdateCheckMode: Tags`).
- R8 keep rules for JNA and generated UniFFI classes from M0.
- Workspace `Cargo.toml`: `repository = "https://github.com/podist/podist"`.
- Kotlin package root `io.github.podist.app`; `uniffi.toml` `package_name = "io.github.podist.app.core"`.
