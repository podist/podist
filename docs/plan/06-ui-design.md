# 06 — UI design

Zune HD / Metro-inspired: typography is the interface, content before chrome, motion
explains navigation. Compose with `foundation` primitives; no Material 3 components
except where accessibility requires.

## Tokens
Color
- background `#000000` (true black, OLED)
- text primary `#FFFFFF`, secondary `#8A8A8A`, disabled `#4A4A4A`, ghost header `#2C2C2C`
- app icon (D88, D96): a ring with a stem down from its left edge and an i up from its right
  (a stem and a dot: "pi"), strokes 2.8 of 108 with round ends, white on black, whatever the
  accent.
- accent: user-selectable, default magenta `#E8559A`; also orange `#F09609`, blue `#1BA1E2`,
  green `#339933`, lime `#8CBF26`, red `#E51400` (the Metro accents; D62)
- accent only for: progress, active speed, selection, focus, skip feedback

Type (font: Selawik 1.01, OFL, vendored in `android/app/third_party/selawik`; D62)
| Token | Size | Weight | Use |
|-------|------|--------|-----|
| display | 56 sp | Light | Pivot header (lowercase, bleeds off right edge) |
| title | 28 sp | Light | Screen titles, now-playing episode title |
| action | 32 sp | Light | Actions: search, refresh, settings, subscribe, open; one `Action` component, rows ≥64 dp (D64; the podcast screen's follow in its restyle) |
| listTitle | 24 sp | Regular | Podcast names in lists (D64) |
| item | 19 sp | Regular | Row titles |
| body | 15 sp | Regular | Descriptions |
| meta | 12 sp | Regular | Secondary lines, timestamps |
Light weights only at ≥28 sp. All text scales with system font size.

Spacing: left margin 20 dp everywhere; row gap 14 dp; artwork in rows 44 dp, square,
no rounded corners. Touch targets ≥48 dp.

## Playback controls (R13)
| Control | Touch target | Glyph | Where |
|---------|--------------|-------|-------|
| Play/pause | 96 dp | 30 dp in an 84 dp ring | Now playing |
| Back / forward | 88 dp | 24 dp in a 60 dp ring | Now playing |
| Speed | 64 × 48 dp | text 19 sp, accent; a tap opens the picker | Now playing |
| Play/pause | 76 dp | 32 dp | Mini player (full height of the strip) |
- Now playing's controls sit in thin 2 dp circles (D68, Zune's), no fills. The skip arrows
  carry their step in seconds ("15", "30") under the arrowheads while a single tap is a
  fixed step; with smart single tap on for the item heard, no number (D98).
- Controls row spans the full width, targets touching, no dead zones.
- Double-tap on now-playing artwork toggles play/pause.
- Controls sit in the bottom third of the screen, within thumb reach.
- At 200% font scale, controls keep their size; text wraps around them.
- Back/forward: single tap = fixed step (or smart, per setting); double tap = jump to
  silence (10). A press acts at once; a second within 350 ms re-aims it (D76). Light haptic
  tick when a jump lands on a silence, whatever sent the press. No markers on the progress line.

## Motion
- Pivot: header slides at 0.5× content speed (parallax) on horizontal swipe. Built as: the
  header moves from one label's start to the next's while a page swipes, about half the
  content's travel at these label widths. It loops (D64, Windows Phone's pivot): the other
  labels always follow the current one, tappable from any page (forward to it), and
  swiping on from the last page comes back to the first. Android's own back gesture takes
  the screen edges before the pager does, which keeps the 24 dp gutter free of it.
- Tilt on press: item scales to 0.97 and tilts toward the touch point (≤6°), 120 ms.
- Screen change: the old screen fades out (90 ms) as the new one rises 1/16 of its height
  and fades in (200 ms); coming back it sinks (D72). Now playing slides up from the mini
  player and drags back down (D71). The header reflection slides with its label (D72).
- "Remove animations" accessibility setting: screens, pickers and now playing switch
  without motion; the pivot still follows the finger (it is direct manipulation).

## Accessibility
- TalkBack operates playback end to end: play/pause, skip back/forward and speed are
  buttons with their action in the label ("speed 1.4x"); the seek bar is a SeekBar
  (position, and set progress); the screen under now playing is hidden while it's covered.
- Decoration (the ghost title, reflections, artwork) is hidden from TalkBack.
- At 200% font scale titles wrap and controls keep their size (checked on the emulator).

## Components
`PivotScreen`, `PivotHeader`, `TiltPressable`, `PodcastRow`, `EpisodeRow`, `MiniPlayer`
(one-line strip, no card), `ProgressLine` (2 dp), `ListPicker`, `GhostTitle`,
`FromStartButton`.

## Screens
1. Library pivot: `podcasts` · `new` · `downloads`; podcasts filter: all / downloaded / in progress.
   Under the header, 96 dp of space (D71: tall phones put the first rows out of reach) holding
   the current page's label mirrored, faint (14%) and fading out within 40% of the space, so only
   the letters' feet show (the user: legible upside-down text distracts), like a floor reflection.
   It slides with its label and fades as it leaves, the next fading in (D72). While selecting,
   the list's top line is "select all" / "select none" (D72). `new` rows
   show one line of title (D71), 52 dp artwork, a 21 sp title over a 14 sp line, rows 24 dp
   apart (D73). `downloads`: a long press selects a download, taps
   add or remove others, one "delete N" at the bottom (with cancel; back also leaves
   selecting) deletes them (D71). One running or waiting for a slot can't be selected. A
   stopped or failed one says how far it got ("stopped at 40% of 52 MB"), and while any is
   selected "download N" above the delete row resumes or retries them (D101).
   No episode-order indicators here. `podcasts`: first, while anything is in progress, an
   "in progress" row (the latest four in-progress episodes' artwork in a 2×2 grid,
   "N episodes" in the accent; D87) that
   opens the in-progress page (like `new`: artwork, title, podcast · time left, a 2 dp
   progress line; most recently listened first; a tap resumes); then your podcasts (56 dp artwork standing on
   its floor reflection, as on now playing, D70; the name lines up with the artwork, with
   "N new · N in progress" in the accent under it (each part only above 0): its episodes on `new` by the same rule, uncapped (`new` lists 30); rows 16 dp apart), then search and
   settings (D103); pull down to refresh, here and on `new`, with running dots while it works (D66,
   D70). Opening the app refreshes, quietly (D70); the 6-hour background refresh stays (04). `new`: episodes published (undated: first seen, D67) in the last 14 days and never
   listened to, across every podcast, newest first, at most 30 (D66), with artwork (44 dp),
   title and podcast · date · length; a tap plays (the same list as Android Auto's "New"). The page last open is kept while a podcast or now
   playing is open.
2. Podcast (D67 first pass): header art (72 dp, reflected) + title over an `episodes · settings`
   pivot. Episodes 24 dp apart; played ones hidden behind a "show N played" line at the top of
   the list (shown: greyed, 45%); a long press selects episodes, taps add more, and a bar at
   the bottom offers download · mark played (mark unplayed if all are) · cancel (D72). An episode's row: title (accent while it plays) and one status line (playing / resume /
   played, downloading / downloaded, date, length); a tap plays and opens now playing, its
   chevron opens the episode's details. Settings are name-over-value rows; several values open
   a full-screen list picker (one tap picks). Settings:
   order (oldest/newest first), auto-play next, auto-download, keep N, speed (the last speed
   used for this podcast, D39; changing it here or while playing is the same value),
   "count as played when this much is left", skip intro (off · 15 · 30 · 45 s · 1 · 1:30 · 2 ·
   2:30 · 3 · 4 · 5 min, D67),
   snap to nearest pause (only when skip intro is on), smart single tap (default / on / off).
   Moving between screens animates (D72): going deeper, the old screen fades out (90 ms) as
   the new one rises 1/16 of its height into place and fades in (200 ms); coming back, it
   sinks in. List pickers rise in the same way. No refresh summary: failures are toasts (D72).
3. Now playing slides up from the mini player (250 ms) and back down on back; a drag down
   follows the finger and closes past a quarter of the way or on a fling; a swipe up on the
   mini player opens it too (D71). Now playing (D68): the podcast as a ghost title (80 sp, lowercase, clipped by the right
   edge), the artwork centered as large as fits, standing on its reflection below (D69), all
   over the artwork blurred and darkened as a backdrop (darker toward the controls), the
   episode title (opens its
   details) and podcast (opens its page, 48 dp target), the seek bar, the times with the speed
   between them, and back · play/pause · forward in thin 2 dp circles (60 · 84 · 60 dp).
   Episode details (D67): artwork, title, podcast (a tap opens it), date · length, play or
   resume (opens now playing), download, mark played, the description. The mini player shows
   the episode's artwork (56 dp).
   The speed (accent) opens a list picker of common speeds, 0.8–1.8x by 0.1, 2.0, 2.2, 2.5x
   (D68; the podcast's speed setting offers the same); the value is saved for the podcast (D39).
   When an intro was skipped, a small "from start" text button shows for the first 10 s
   (no accent color).
4. Search: one text field and the results list. The keyboard opens with the cursor in the
   field; results come as you type (once typing pauses 400 ms, from 2 characters; enter only
   puts the keyboard away; D64). Under the field, a dim "add by feed URL" line opens a
   pop-over (D103): a dark grey panel over the dimmed screen, with a "feed URL" title, the
   field (focused, keyboard up) and `subscribe`; back or a tap outside closes it, and a
   subscribe returns to the library, where the new podcast shows. Each result: 44 dp
   artwork, name and who makes it, and `subscribe` (or `open`) beside them; a tap on the
   rest opens its details (D65): large artwork, name, maker, subscribe, the description
   (plain text, 8 lines) and its 5 newest episodes, read from the feed without subscribing.
5. Settings (from the `podcasts` page's last action, D103; back returns there): a title and sections, rows as on the podcast
   page. Built so far (M8, D76): `skip`: back (5 · 10 · 15 · 20 · 30 · 45 s · 1 min),
   forward (same), smart single tap (on/off), single tap goes up to (15 s – 2 min), double
   tap goes up to (30 s – 5 min), shortest pause (0.3 – 1.5 s), and a line of help. The
   notification's skip icons show the steps (Media3 has 5, 10, 15 and 30 s; others plain).
   `podcasts`: import from OPML (the result in its value line: added · already here ·
   couldn't be read), export to OPML (the system's save picker, `podist.opml`).
   `new` (D83): shows (10 · 20 · 30 · 50 · 100 episodes) and new means published in (the
   last day · 3 · 7 · 14 days · month), 30 and 14 days by default; the page, Android Auto's
   "New" and the podcasts' "N new" follow. `downloads` (D84): storage for downloads
   (500 MB · 1 · 2 · 5 · 10 GB · no limit), use mobile data (for the next episode only / off),
   new podcasts keep (the next 1–5 unplayed episodes); a podcast's settings have its own
   auto-download (on/off) and keep downloaded (1–5, shown while auto-download is on).
   `look`: accent color (a list picker of the six, stored in Rust's settings so a backup
   keeps it). `sound`: equalizer (the system panel for podist's session; the section is
   hidden when no equalizer app is there, or before audio has played, D78). `more`: android auto (only with Android Auto
   installed; its own screen with the help below and "open android auto settings": Android
   Auto's launcher screen, else its app info), about (its own screen, 6).
   `notifications` (D85): new episodes (off / on for the podcasts you choose; turning it
   on asks for Android's permission, refused stays off); a podcast's settings then show
   "notify about new episodes" (off by default). The notification: "4 new episodes" over the
   podcasts' names, a tap opens `new`. Episodes count as seen (not announced, the notice
   cleared) only when the `new` page is on screen, not on every open (D100).
   `downloads` ends with "download status" (D91): its own screen, three sections
   (downloaded, with space used of the limit; will download; waiting), each episode with
   its podcast and reason.
6. About: version, build (D104: the commit, `-dirty` when built with uncommitted changes to
   tracked files, and when it was built), license (GPL-3.0), source code (github.com/podist/podist),
   report an issue (github.com/podist/podist/issues), Podcast Index credit (rows; links
   open in the browser), third-party licenses (D90: every Rust crate and Android library
   shipped, with version and licenses; a tap shows the license text). Then `diagnostics`
   (D103): underruns and xruns since the player started (08's 8 h run reads them here).

Navigation: library is home; everything else is one level deep. Predictive back supported.
Keep a 24 dp gutter at screen edges free of horizontal gestures so system back doesn't
fight the pivot.

## Android Auto help (settings › android auto)
Shown from M10; hidden if Android Auto isn't installed. Plain steps, no screenshots.
Final wording in M10:

> **android auto**
> Android Auto only shows apps from the Play Store unless you allow others.
> This is a one-time setup.
> 1. Open Android Auto's settings. On Pixel: Settings › Apps › Android Auto ›
>    Additional settings in the app. On Samsung: Settings › Apps › Android Auto ›
>    Configure in Android Auto.
> 2. Scroll down and tap "Version" about 10 times until developer mode turns on.
> 3. Tap the ⋮ menu › Developer settings, and turn on "Unknown sources".
> 4. Back in Android Auto settings, open "Customize launcher" and tick podist.
> 5. Reconnect your phone to the car.
> Menu names vary by phone and Android Auto version.

Button: "open android auto settings" launches the Android Auto app if installed
(verify package and intent in M10).

## Rules
- No boxes or dividers to create structure; use type size and spacing.
- One accent color on screen at a time.
- Lowercase for headers and pivot labels; sentence case for content.
- Empty states are one line of text plus one action.
- All text from `strings.xml`.
