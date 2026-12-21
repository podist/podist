# 11 — Known issues and to-dos

What's known to be wrong or unconfirmed, and what's left to do before and after the first
release, as of 2026-12-20. 07 holds the task list with its history; this is the short view.
Update both: tick or remove an item here when it lands, with its 07 box.

## Known issues
| Area | Issue | Status |
|------|-------|--------|
| Streaming | A start from 0:00 takes ~1–1.3 s, nearly all of it the publisher's ad redirect chain (a TLS handshake per hop). Pre-connecting on play intent would save ~0.1–0.2 s but shows trackers a connection before a play | Kept open (user): revisit with measurements from the phone (07 M5) |
| Downloads | The downloads page says how far a stopped or failed download got, not why it stopped: the reason isn't recorded (D101) | Accepted for now |
| Downloads | Unfinished downloads (`.part` files) don't count against the storage cap, so none is deleted to make room (D101) | Accepted: they go by the played and 30-day rules |
| Downloads | A download asked for from the downloads page that fails isn't reported beyond its row's "failed" line | Accepted for now |
| Android Auto | No progress bars (Android Auto 18 draws none) and artwork is shown with rounded corners; neither can be changed by the app | Platform limit; progress shown as text (D95) |
| Android Auto | A sideloaded or F-Droid build shows in the car only after "Unknown sources" is turned on in Android Auto's developer settings | Platform rule; help text in settings › android auto |
| Testing | The FFI branch that lists a download waiting for a slot as waiting has no test (`ffi/src/lib.rs`, `downloads`); its check is tested in core | Minor |

## Fixed, waiting for confirmation
| Fix | How to confirm |
|-----|----------------|
| Titles kept after Android Auto disconnects and playback resumes on the phone (07 M9) | In the car: play, disconnect, resume on the phone; the notification and now playing keep the titles |
| New-episode notifications no longer swallowed by the app's own refresh (D100) | The next real episode of a podcast with "notify about new episodes" on brings a notification |
| Downloads page: stopped and failed downloads can be deleted or resumed, and stream leftovers are cleaned up (D101) | On the phone: old "download stopped" rows are gone after a cleanup; a new one shows its progress and can be deleted or downloaded |
| Android Auto browse, progress text, speed number, plain skip arrows with smart skip, library search (D95–D99) | One drive with podist in the car (07 M10) |
| AAudio route change: resuming on the speaker after a Bluetooth switch (07 M2) | 08 A: route switch Bluetooth ↔ speaker mid-episode |
| Smart-skip analysis race: a file replaced just as its analysis finished wasn't analysed again (CI failed `a_replaced_file_is_analysed_again` at random; reproduced every time by widening the window with a sleep) | The next CI runs on `main` pass the Rust job |

## To do before the first release
On the user's phone (Claude provides the checklist):
- [ ] 8 h continuous playback, screen off, no underruns (07 M6; counts on About › diagnostics)
- [ ] Battery: 1 h playback screen off, compared to a reference app (07 M9)
- [ ] The 08 device checklist, A–D (playback, system integration, downloads, backup and
      Android Auto)
- [ ] One real car: browse, play, single and double skip, resume (07 M10)
- [ ] Streaming start measured on the phone (see known issues)

Release:
- [ ] Create the release signing key and keep it safe (D82, D93)
- [ ] Tag the first release; `scripts/release-build.sh` and `scripts/verify-fdroid.sh`
- [ ] F-Droid inclusion request (not yet: the user's call)

Needs a Podcast Index key (registered, read-only):
- [ ] Keyed search, with the keyless search as fallback (07 M4)
- [ ] Apple Podcasts link import (`/podcasts/byitunesid`, 07 M4)

## To do later
- [ ] Instrumented Android tests (08): `RustPlayer` command and state mapping with a fake
      `App`; process death mid-episode resumes within 5 s
- [ ] Android Auto help: check the final wording against Android Auto as it is then, and
      keep the F-Droid description in step (07 M10)
- [ ] Open questions in 09: automatic skipping (O11), extra break sources (O12),
      smart-skip thresholds from jump logs (O15)
- [ ] Smart download v2 ideas (04): day-of-week patterns, completion ratio per podcast
