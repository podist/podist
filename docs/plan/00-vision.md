# 00 — Vision

A podcast player that does a few things perfectly: plays without glitches,
remembers where you were, and has the next episode ready before you need it.

## Requirements
| ID  | Requirement |
|-----|-------------|
| R1  | High-quality playback: f32 pipeline, quality resampling, no clipping, no added processing at 1.0x |
| R2  | Zero-gap playback: no glitches, no buffering silence, seamless move to next episode |
| R3  | System EQ apps can attach to our audio |
| R4  | Background playback with notification, lock screen, Bluetooth, headset and car controls |
| R5  | Auto-play next episode of the same podcast; order (oldest/newest first) set per podcast |
| R6  | Per-episode listening position, survives process death, reboot and reinstall (backup) |
| R7  | Search for new podcasts |
| R8  | Subscribe by RSS URL; OPML import and export |
| R9  | Full-resolution podcast and episode artwork |
| R10 | Playback speed with pitch preserved, per-podcast default |
| R11 | Smart download: fetch what the user is likely to play next, when conditions are good |
| R12 | Smart cleanup: remove played and stale downloads automatically |
| R13 | Large playback controls in the app; in the notification, the best layout the system allows |
| R14 | Smart skip: double tap forward/back jumps to next/previous silence; optional smart single taps; bounded so it never over-skips (10) |
| R15 | Per-podcast skip at the start of episodes, with optional snap to the nearest pause |

## Lessons from Pocket Casts (user complaints, late 2026)
| ID | Their problem | Our rule |
|----|---------------|----------|
| L1 | Streams with dynamically inserted ads go silent or end early and get marked played | One fetch = one immutable file. Never splice byte ranges across responses. Strict played rule (03) |
| L2 | Sync writes stale state back: played episodes return, positions jump back 20–30 min | Local-first. Position only moves from real playback or explicit user action |
| L3 | Resume from notification/Bluetooth fails; car skip buttons ignored | Declare every supported Media3 command; test hardware buttons each release |
| L4 | Slow episode-to-episode transitions; auto-downloads missing; battery drain | Preload next episode; deterministic download plan; no background work without a reason |
| L5 | Ads for paid users; redesigns that move or remove things | Free software, no ads, no account. Stable navigation once shipped |
| L6 | Search outages on their backend break discovery | Query Podcast Index directly; RSS paste always works |

## Non-goals (v1)
Video podcasts, cloud sync, accounts, social features, transcripts UI, chapters UI,
automatic dead-air trimming, volume boost, Wear OS, home-screen widget, global queue,
skip at end of episodes, tablet-specific layouts, Android Auto UI in the first build
(the playback service is built for it from day one; see 05 and M10).

## Principles
- Content before chrome. Typography carries the UI.
- Free software only, distributed through F-Droid. Nothing that would earn an F-Droid
  anti-feature (no tracking, no proprietary network services, no non-free dependencies).
- Every feature must be testable on desktop through the `cli` crate first.
- Prefer a boring, deterministic policy over a clever, opaque one.
