// SPDX-License-Identifier: GPL-3.0-or-later
//! Smart download and cleanup, v1 (04, R11, R12): pure functions from the library's state to
//! what to download and what to delete. The library gathers the inputs and carries out the
//! result; nothing here touches the network, the disk or the database.

use crate::policy::EpisodeOrder;

const DAY_S: i64 = 24 * 60 * 60;
/// A podcast listened to within this long, or subscribed to within `NEW_FOR_S`, is active.
const ACTIVE_FOR_S: i64 = 21 * DAY_S;
const NEW_FOR_S: i64 = 7 * DAY_S;
/// In-progress episodes listened to within this long are wanted, and never cleaned up.
const RECENT_FOR_S: i64 = 7 * DAY_S;
/// Newest-first podcasts download only episodes published within this long.
const FRESH_FOR_S: i64 = 14 * DAY_S;
/// Played episodes are deleted this long after they were played.
const PLAYED_KEEP_S: i64 = DAY_S;
/// Unplayed, unwanted downloads untouched this long are deleted.
const STALE_AFTER_S: i64 = 30 * DAY_S;
/// A failed download is tried again automatically after this long.
const RETRY_FAILED_AFTER_S: i64 = DAY_S;
/// Free space always left on the device.
pub const MIN_FREE_BYTES: u64 = 1 << 30;
/// The default total size of downloads.
pub const DEFAULT_CAP_BYTES: u64 = 2 << 30;

/// An episode, as the plan sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Episode {
    pub id: i64,
    pub published_at: Option<i64>,
    pub played: bool,
    pub played_at: Option<i64>,
    pub position_ms: u64,
    pub last_listened_at: Option<i64>,
    pub kept: bool,
    /// Downloaded (complete), and when.
    pub downloaded_at: Option<i64>,
    /// Its download failed, and when.
    pub failed_at: Option<i64>,
    /// An unfinished download's file is on the device (stopped or failed), and when it was
    /// last written.
    pub unfinished_at: Option<i64>,
    /// Its file's length, or the feed's (an estimate) when not downloaded.
    pub bytes: Option<u64>,
    /// The user deleted its download: never downloaded automatically (D71).
    pub declined: bool,
}

/// A podcast, its settings and its episodes in its effective order (03).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Podcast {
    pub id: i64,
    pub subscribed_at: i64,
    pub auto_download: bool,
    pub keep_downloaded: u32,
    pub order: EpisodeOrder,
    pub episodes: Vec<Episode>,
}

/// Everything the plan and the cleanup look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inputs {
    pub now: i64,
    pub podcasts: Vec<Podcast>,
    /// The episode playing (or last played), and the one auto-play would pick after it.
    pub current: Option<i64>,
    pub next: Option<i64>,
    /// The total size downloads may take (default [`DEFAULT_CAP_BYTES`]).
    pub cap_bytes: u64,
    /// Free space on the device now.
    pub free_bytes: u64,
    pub metered: bool,
    /// The user allows downloads on mobile data.
    pub mobile_allowed: bool,
}

/// Why an episode is wanted, most important first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Want {
    /// Auto-play would pick it after the current one.
    Next,
    /// In progress, listened to in the last 7 days.
    InProgress,
    /// One of an active podcast's next unplayed episodes (its `keep_downloaded`).
    Upcoming,
}

/// Why a wanted episode isn't downloaded now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// Downloading it would pass the size cap or the device's free space.
    OverBudget,
    /// On mobile data only the next episode downloads, and only if allowed.
    Metered,
    /// Its download failed less than a day ago.
    FailedRecently,
}

/// What to download, and what is wanted but skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub download: Vec<(i64, Want)>,
    pub skipped: Vec<(i64, Want, Skip)>,
}

/// Why a download is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delete {
    /// The user deleted it (D71).
    Asked,
    /// Played more than a day ago.
    Played,
    /// Unplayed, not wanted, untouched for 30 days.
    Stale,
    /// Over the size cap (or making room for wanted downloads): played first, then not
    /// wanted, oldest first.
    OverBudget,
}

/// Never deleted, and its space never counted as reclaimable: the episode played last while
/// unplayed (a finished one isn't), the next one, a kept one, one in progress listened to in
/// the last 7 days, and any the caller holds (e.g. the player's).
fn protected(inputs: &Inputs, holding: &[i64], e: &Episode) -> bool {
    (Some(e.id) == inputs.current && !e.played)
        || Some(e.id) == inputs.next
        || e.kept
        || holding.contains(&e.id)
        || (!e.played
            && e.position_ms > 0
            && e.last_listened_at
                .is_some_and(|t| inputs.now - t <= RECENT_FOR_S))
}

/// A played download that isn't protected: deleted at once to make room (04).
fn reclaimable(inputs: &Inputs, e: &Episode) -> bool {
    e.played && e.downloaded_at.is_some() && !protected(inputs, &[], e)
}

/// The wanted set in priority order (04): the next episode, recent in-progress ones, then
/// each active podcast's next unplayed episodes. Each episode once, at its best reason.
#[must_use]
pub fn wanted(inputs: &Inputs) -> Vec<(i64, Want)> {
    let mut out: Vec<(i64, Want)> = Vec::new();
    // What the user deleted isn't wanted, whatever the reason (D71).
    let declined: Vec<i64> = all_episodes(inputs)
        .iter()
        .filter(|e| e.declined)
        .map(|e| e.id)
        .collect();
    let mut add = |id: i64, why: Want| {
        if !declined.contains(&id) && !out.iter().any(|&(i, _)| i == id) {
            out.push((id, why));
        }
    };
    if let Some(next) = inputs.next {
        add(next, Want::Next);
    }
    let recent = |e: &Episode| {
        !e.played
            && e.position_ms > 0
            && e.last_listened_at
                .is_some_and(|t| inputs.now - t <= RECENT_FOR_S)
    };
    let mut in_progress: Vec<&Episode> = inputs
        .podcasts
        .iter()
        .flat_map(|p| &p.episodes)
        .filter(|e| recent(e))
        .collect();
    in_progress.sort_by_key(|e| std::cmp::Reverse(e.last_listened_at));
    for e in in_progress {
        add(e.id, Want::InProgress);
    }
    for p in inputs.podcasts.iter().filter(|p| active(p, inputs.now)) {
        if !p.auto_download {
            continue;
        }
        let fresh = |e: &Episode| {
            p.order == EpisodeOrder::OldestFirst
                || e.published_at
                    .is_some_and(|t| inputs.now - t <= FRESH_FOR_S)
        };
        for e in p
            .episodes
            .iter()
            // A declined one doesn't take a place: the next one in order does.
            .filter(|e| !e.played && !e.declined && fresh(e))
            .take(p.keep_downloaded as usize)
        {
            add(e.id, Want::Upcoming);
        }
    }
    out
}

/// Listened to in the last 21 days, or subscribed to in the last 7.
fn active(p: &Podcast, now: i64) -> bool {
    now - p.subscribed_at <= NEW_FOR_S
        || p.episodes
            .iter()
            .any(|e| e.last_listened_at.is_some_and(|t| now - t <= ACTIVE_FOR_S))
}

/// What to download (04): the wanted set in priority order, within the budget (downloads at
/// most `cap_bytes` in all, and at least 1 GB left free). Played downloads don't count: they
/// go at once to make room (`cleanup` with the room needed). On mobile data, only the next
/// episode, and only if the user allows it. A failed download waits a day.
#[must_use]
pub fn plan(inputs: &Inputs) -> Plan {
    let episodes = all_episodes(inputs);
    let size = |id: i64| episodes.iter().find(|e| e.id == id).and_then(|e| e.bytes);
    let mut used: u64 = episodes
        .iter()
        .filter(|e| e.downloaded_at.is_some() && !reclaimable(inputs, e))
        .filter_map(|e| e.bytes)
        .sum();
    let mut free = inputs.free_bytes;
    let mut out = Plan::default();
    for (id, why) in wanted(inputs) {
        if episodes
            .iter()
            .any(|e| e.id == id && e.downloaded_at.is_some())
        {
            continue;
        }
        let failed_recently = episodes.iter().any(|e| {
            e.id == id
                && e.failed_at
                    .is_some_and(|t| inputs.now - t < RETRY_FAILED_AFTER_S)
        });
        if failed_recently {
            out.skipped.push((id, why, Skip::FailedRecently));
            continue;
        }
        if inputs.metered && (why != Want::Next || !inputs.mobile_allowed) {
            out.skipped.push((id, why, Skip::Metered));
            continue;
        }
        // An unknown size counts as nothing here; the download's own checks still apply.
        let bytes = size(id).unwrap_or(0);
        // Saturating: "no limit" is u64::MAX, and a feed's length can be anything.
        if used.saturating_add(bytes) > inputs.cap_bytes
            || free.saturating_sub(bytes) < MIN_FREE_BYTES
        {
            out.skipped.push((id, why, Skip::OverBudget));
            continue;
        }
        used = used.saturating_add(bytes);
        free = free.saturating_sub(bytes);
        out.download.push((id, why));
    }
    out
}

/// What to delete (04): played more than a day ago; unplayed, unwanted and untouched for 30
/// days; and, while over the cap (counting `room` more, for downloads about to start),
/// played downloads then unwanted ones, oldest first. Unfinished downloads (stopped or
/// failed) go by the first two rules; they don't count against the cap. Never a protected
/// episode (see `protected`; `holding` adds the caller's, e.g. what the player has open).
#[must_use]
pub fn cleanup(inputs: &Inputs, room: u64, holding: &[i64]) -> Vec<(i64, Delete)> {
    let wanted: Vec<i64> = wanted(inputs).into_iter().map(|(id, _)| id).collect();
    let now = inputs.now;
    let mut downloaded: Vec<&Episode> = all_episodes(inputs)
        .into_iter()
        .filter(|e| {
            (e.downloaded_at.is_some() || e.unfinished_at.is_some())
                && !protected(inputs, holding, e)
        })
        .collect();
    let mut out = Vec::new();
    downloaded.retain(|e| {
        // The later of a listen and the download: a fresh download isn't stale.
        let written = e.downloaded_at.or(e.unfinished_at);
        let touched = e.last_listened_at.max(written).unwrap_or(now);
        let reason = if e.played && e.played_at.is_some_and(|t| now - t > PLAYED_KEEP_S) {
            Some(Delete::Played)
        } else if !e.played && !wanted.contains(&e.id) && now - touched > STALE_AFTER_S {
            Some(Delete::Stale)
        } else {
            None
        };
        reason.map(|r| out.push((e.id, r))).is_none()
    });
    // Over the cap: played first, then unwanted, each oldest first; never what's wanted.
    let mut used: u64 = all_episodes(inputs)
        .iter()
        .filter(|e| e.downloaded_at.is_some() && !out.iter().any(|&(id, _)| id == e.id))
        .filter_map(|e| e.bytes)
        .sum();
    downloaded.retain(|e| e.downloaded_at.is_some() && !wanted.contains(&e.id));
    downloaded.sort_by_key(|e| (!e.played, e.downloaded_at));
    for e in downloaded {
        if used.saturating_add(room) <= inputs.cap_bytes {
            break;
        }
        used = used.saturating_sub(e.bytes.unwrap_or(0));
        out.push((e.id, Delete::OverBudget));
    }
    out
}

/// Why a downloaded episode is on the device (the download status, D91).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// In the wanted set, for this reason.
    Wanted(Want),
    /// The episode playing (or last played), not finished: never deleted.
    Playing,
    /// The user keeps it.
    Kept,
    /// Played: deleted a day after (or at once to make room).
    Played,
    /// None of these: deleted after 30 days untouched, or to make room.
    Other,
}

/// The downloaded episodes and why each is held: the wanted ones in priority order, then the
/// rest, most recently downloaded first.
#[must_use]
pub fn held(inputs: &Inputs) -> Vec<(i64, Held)> {
    let episodes = all_episodes(inputs);
    let downloaded = |id: i64| {
        episodes
            .iter()
            .any(|e| e.id == id && e.downloaded_at.is_some())
    };
    let mut out: Vec<(i64, Held)> = wanted(inputs)
        .into_iter()
        .filter(|&(id, _)| downloaded(id))
        .map(|(id, why)| (id, Held::Wanted(why)))
        .collect();
    let mut rest: Vec<&Episode> = episodes
        .into_iter()
        .filter(|e| e.downloaded_at.is_some() && !out.iter().any(|&(id, _)| id == e.id))
        .collect();
    rest.sort_by_key(|e| std::cmp::Reverse(e.downloaded_at));
    out.extend(rest.into_iter().map(|e| {
        let why = if Some(e.id) == inputs.current && !e.played {
            Held::Playing
        } else if e.kept {
            Held::Kept
        } else if e.played {
            Held::Played
        } else {
            Held::Other
        };
        (e.id, why)
    }));
    out
}

fn all_episodes(inputs: &Inputs) -> Vec<&Episode> {
    inputs.podcasts.iter().flat_map(|p| &p.episodes).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000_000_000;
    const MB: u64 = 1 << 20;

    fn episode(id: i64) -> Episode {
        Episode {
            id,
            published_at: Some(NOW - DAY_S),
            played: false,
            played_at: None,
            position_ms: 0,
            last_listened_at: None,
            kept: false,
            downloaded_at: None,
            failed_at: None,
            unfinished_at: None,
            bytes: Some(50 * MB),
            declined: false,
        }
    }

    fn podcast(id: i64, episodes: Vec<Episode>) -> Podcast {
        Podcast {
            id,
            subscribed_at: NOW - 100 * DAY_S,
            auto_download: true,
            keep_downloaded: 2,
            order: EpisodeOrder::NewestFirst,
            episodes,
        }
    }

    #[test]
    fn held_lists_downloads_wanted_first_then_newest() {
        let downloaded = |id, at: i64| Episode {
            downloaded_at: Some(NOW - at),
            ..episode(id)
        };
        let mut inp = inputs(vec![podcast(
            1,
            vec![
                downloaded(1, 50),
                Episode {
                    kept: true,
                    ..downloaded(2, 40)
                },
                Episode {
                    played: true,
                    played_at: Some(NOW - 10),
                    ..downloaded(3, 30)
                },
                downloaded(4, 20),
                downloaded(5, 10),
                episode(6),
            ],
        )]);
        // Not active (no listening, subscribed long ago): only the next one is wanted.
        inp.next = Some(1);
        inp.current = Some(4);
        assert_eq!(
            held(&inp),
            [
                (1, Held::Wanted(Want::Next)),
                (5, Held::Other),
                (4, Held::Playing),
                (3, Held::Played),
                (2, Held::Kept),
            ]
        );
    }

    fn inputs(podcasts: Vec<Podcast>) -> Inputs {
        Inputs {
            now: NOW,
            podcasts,
            current: None,
            next: None,
            cap_bytes: DEFAULT_CAP_BYTES,
            free_bytes: 10 << 30,
            metered: false,
            mobile_allowed: false,
        }
    }

    fn listened(mut e: Episode, days_ago: i64, ms: u64) -> Episode {
        e.last_listened_at = Some(NOW - days_ago * DAY_S);
        e.position_ms = ms;
        e
    }

    #[test]
    fn the_wanted_set_in_priority_order() {
        let a = podcast(
            1,
            vec![listened(episode(10), 2, 5_000), episode(11), episode(12)],
        );
        let mut quiet = podcast(2, vec![episode(20), episode(21)]);
        // Never listened, subscribed long ago: inactive, nothing automatic.
        quiet.subscribed_at = NOW - 100 * DAY_S;
        let mut new = podcast(3, vec![episode(30), episode(31), episode(32)]);
        new.subscribed_at = NOW - DAY_S;
        let mut i = inputs(vec![a, quiet, new]);
        i.next = Some(11);
        assert_eq!(
            wanted(&i),
            [
                (11, Want::Next),
                (10, Want::InProgress),
                (30, Want::Upcoming),
                (31, Want::Upcoming)
            ]
        );
    }

    #[test]
    fn a_declined_episode_is_never_wanted_and_the_next_takes_its_place() {
        let p = podcast(1, vec![episode(2), episode(3), listened(episode(4), 1, 0)]);
        let mut i = inputs(vec![p]);
        i.podcasts[0].order = EpisodeOrder::OldestFirst;
        i.podcasts[0].keep_downloaded = 1;
        assert_eq!(wanted(&i), [(2, Want::Upcoming)]);
        i.podcasts[0].episodes[0].declined = true;
        assert_eq!(wanted(&i), [(3, Want::Upcoming)]);
        // Not as the next episode either (D71).
        i.next = Some(2);
        assert_eq!(wanted(&i), [(3, Want::Upcoming)]);
    }

    #[test]
    fn newest_first_takes_only_fresh_episodes_and_played_ones_are_passed_over() {
        let mut old = episode(2);
        old.published_at = Some(NOW - 20 * DAY_S);
        let mut played = episode(1);
        played.played = true;
        let p = podcast(1, vec![played, old, listened(episode(3), 1, 0)]);
        let mut i = inputs(vec![p]);
        assert_eq!(wanted(&i), [(3, Want::Upcoming)]);
        // Oldest first (serial): no freshness limit.
        i.podcasts[0].order = EpisodeOrder::OldestFirst;
        assert_eq!(wanted(&i), [(2, Want::Upcoming), (3, Want::Upcoming)]);
        // Auto-download off: only the next and in-progress ones.
        i.podcasts[0].auto_download = false;
        assert_eq!(wanted(&i), []);
    }

    #[test]
    fn the_plan_fills_the_budget_in_priority_order() {
        let mut have = episode(10);
        have.downloaded_at = Some(NOW);
        let p = podcast(
            1,
            vec![
                listened(have, 1, 1_000),
                episode(11),
                episode(12),
                episode(13),
            ],
        );
        let mut i = inputs(vec![p]);
        i.podcasts[0].keep_downloaded = 3;
        i.next = Some(13);
        // 50 MB each: a cap of 120 MB holds the one there and one more.
        i.cap_bytes = 120 * MB;
        let plan = plan(&i);
        assert_eq!(plan.download, [(13, Want::Next)]);
        assert_eq!(
            plan.skipped,
            [
                (11, Want::Upcoming, Skip::OverBudget),
                (12, Want::Upcoming, Skip::OverBudget)
            ]
        );
        // Free space: always 1 GB left.
        i.cap_bytes = DEFAULT_CAP_BYTES;
        i.free_bytes = MIN_FREE_BYTES + 60 * MB;
        assert_eq!(super::plan(&i).download, [(13, Want::Next)]);
    }

    #[test]
    fn on_mobile_data_only_the_next_episode_and_only_if_allowed() {
        let p = podcast(1, vec![episode(10), episode(11)]);
        let mut i = inputs(vec![p]);
        i.podcasts[0].subscribed_at = NOW;
        i.next = Some(10);
        i.metered = true;
        let plan = plan(&i);
        assert_eq!(plan.download, []);
        assert_eq!(plan.skipped[0], (10, Want::Next, Skip::Metered));
        i.mobile_allowed = true;
        let plan = super::plan(&i);
        assert_eq!(plan.download, [(10, Want::Next)]);
        assert_eq!(plan.skipped, [(11, Want::Upcoming, Skip::Metered)]);
    }

    fn downloaded(mut e: Episode, days_ago: i64) -> Episode {
        e.downloaded_at = Some(NOW - days_ago * DAY_S);
        e
    }

    fn unfinished(mut e: Episode, days_ago: i64) -> Episode {
        e.unfinished_at = Some(NOW - days_ago * DAY_S);
        e
    }

    #[test]
    fn cleanup_deletes_unfinished_downloads_by_the_same_rules_but_not_for_the_cap() {
        let mut played = unfinished(episode(1), 5);
        played.played = true;
        played.played_at = Some(NOW - 2 * DAY_S);
        let mut stale = unfinished(episode(2), 40);
        stale.published_at = Some(NOW - 40 * DAY_S);
        // Streamed a little a month ago, listened to yesterday: in progress, kept.
        let recent = unfinished(listened(episode(3), 1, 9_000), 40);
        let mut fresh = unfinished(episode(4), 2);
        fresh.published_at = Some(NOW - 40 * DAY_S);
        let mut next = unfinished(episode(5), 40);
        next.published_at = Some(NOW - 40 * DAY_S);
        let mut p = podcast(1, vec![played, stale, recent, fresh, next]);
        p.auto_download = false;
        let mut i = inputs(vec![p]);
        i.next = Some(5);
        assert_eq!(
            cleanup(&i, 0, &[]),
            [(1, Delete::Played), (2, Delete::Stale)]
        );
        // Over the cap: they don't count against it, so none goes for room.
        i.cap_bytes = 0;
        assert_eq!(
            cleanup(&i, 10 * MB, &[]),
            [(1, Delete::Played), (2, Delete::Stale)]
        );
    }

    #[test]
    fn cleanup_deletes_played_and_stale_downloads_and_protects_the_rest() {
        let mut played_long_ago = downloaded(episode(1), 5);
        played_long_ago.played = true;
        played_long_ago.played_at = Some(NOW - 2 * DAY_S);
        let mut played_just_now = downloaded(episode(2), 5);
        played_just_now.played = true;
        played_just_now.played_at = Some(NOW - 3600);
        let mut stale = downloaded(episode(3), 40);
        stale.published_at = Some(NOW - 40 * DAY_S);
        let mut kept = downloaded(episode(4), 40);
        kept.kept = true;
        kept.published_at = Some(NOW - 40 * DAY_S);
        let in_progress = downloaded(listened(episode(5), 3, 9_000), 40);
        let mut current = downloaded(episode(6), 40);
        current.played = true;
        current.played_at = Some(NOW - 5 * DAY_S);
        let mut p = podcast(
            1,
            vec![
                played_long_ago,
                played_just_now,
                stale,
                kept,
                in_progress,
                current,
            ],
        );
        p.auto_download = false;
        let mut i = inputs(vec![p]);
        i.current = Some(6);
        // The last played episode, finished: no longer protected.
        assert_eq!(
            cleanup(&i, 0, &[]),
            [(1, Delete::Played), (3, Delete::Stale), (6, Delete::Played)]
        );
        // Held by the caller (the player has it open): kept.
        assert_eq!(cleanup(&i, 0, &[1, 6]), [(3, Delete::Stale)]);
        // Downloaded today after a listen long ago: not stale.
        let mut fresh = downloaded(listened(episode(7), 60, 0), 0);
        fresh.published_at = Some(NOW - 60 * DAY_S);
        i.podcasts[0].episodes = vec![fresh];
        assert_eq!(cleanup(&i, 0, &[]), []);
    }

    #[test]
    fn played_downloads_make_room_and_failed_ones_wait_a_day() {
        let mut played = downloaded(episode(1), 1);
        played.played = true;
        played.played_at = Some(NOW - 3600);
        let mut failed = episode(3);
        failed.failed_at = Some(NOW - 3600);
        let p = podcast(1, vec![played, episode(2), failed]);
        let mut i = inputs(vec![p]);
        i.podcasts[0].subscribed_at = NOW;
        i.podcasts[0].keep_downloaded = 3;
        // Cap 60 MB: the played 50 MB doesn't count, so episode 2 fits...
        i.cap_bytes = 60 * MB;
        let plan = plan(&i);
        assert_eq!(plan.download, [(2, Want::Upcoming)]);
        // ...the failed one waits...
        assert_eq!(plan.skipped, [(3, Want::Upcoming, Skip::FailedRecently)]);
        // ...and making room for it deletes the played one.
        assert_eq!(cleanup(&i, 50 * MB, &[]), [(1, Delete::OverBudget)]);
        // A day later the failed one is tried again.
        i.podcasts[0].episodes[2].failed_at = Some(NOW - 2 * DAY_S);
        i.cap_bytes = DEFAULT_CAP_BYTES;
        assert_eq!(super::plan(&i).download.len(), 2);
    }

    #[test]
    fn over_the_cap_unwanted_go_played_first_then_oldest() {
        let mut played = downloaded(episode(1), 1);
        played.played = true;
        played.played_at = Some(NOW - 3600);
        let mut older = downloaded(episode(2), 10);
        older.published_at = Some(NOW - 30 * DAY_S);
        let mut newer = downloaded(episode(3), 5);
        newer.published_at = Some(NOW - 30 * DAY_S);
        let wanted_one = downloaded(episode(4), 20);
        let p = podcast(1, vec![played, older, newer, wanted_one]);
        let mut i = inputs(vec![p]);
        i.podcasts[0].subscribed_at = NOW;
        i.podcasts[0].keep_downloaded = 1;
        // 4 × 50 MB downloaded, cap 120 MB: two must go; episode 4 is wanted (upcoming).
        i.cap_bytes = 120 * MB;
        assert_eq!(
            cleanup(&i, 0, &[]),
            [(1, Delete::OverBudget), (2, Delete::OverBudget)]
        );
    }
}
