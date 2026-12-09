// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure playback policies (03, 02): episode order, the next episode, the played rule and
//! skip at start. No I/O; table-tested (08).

/// Episode order for a podcast (03).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpisodeOrder {
    OldestFirst,
    NewestFirst,
}

impl EpisodeOrder {
    /// The value stored in `subscription.episode_order`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OldestFirst => "oldest_first",
            Self::NewestFirst => "newest_first",
        }
    }

    /// Parses a stored value; anything else is "not set".
    #[must_use]
    pub fn from_stored(s: &str) -> Option<Self> {
        match s {
            "oldest_first" => Some(Self::OldestFirst),
            "newest_first" => Some(Self::NewestFirst),
            _ => None,
        }
    }
}

/// The order in effect: the user's choice if set, else the feed's: `serial` plays oldest
/// first, anything else newest first.
#[must_use]
pub fn effective_order(chosen: Option<EpisodeOrder>, itunes_type: Option<&str>) -> EpisodeOrder {
    chosen.unwrap_or(match itunes_type {
        Some(t) if t.eq_ignore_ascii_case("serial") => EpisodeOrder::OldestFirst,
        _ => EpisodeOrder::NewestFirst,
    })
}

/// The notification speed button's presets, ascending (D44).
pub const SPEED_PRESETS: [f32; 7] = [0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];

/// The speed after `current` on the notification's speed button (D44): the next preset
/// above it, wrapping from the top (2.0, or anything faster) to the slowest. From 1.0 that
/// cycles 1.0 → 1.25 → 1.5 → 1.75 → 2.0 → 0.5 → 0.75 → 1.0; a speed set in the app between
/// presets goes up to the next one.
#[must_use]
pub fn next_speed_preset(current: f32) -> f32 {
    SPEED_PRESETS
        .into_iter()
        .find(|&p| p > current + 0.001)
        .unwrap_or(SPEED_PRESETS[0])
}

/// What the next-episode policy needs to know about an episode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeInfo {
    pub id: i64,
    pub season: Option<i64>,
    pub number: Option<i64>,
    /// Unix seconds.
    pub published_at: Option<i64>,
    pub played: bool,
}

/// The episode to play after `current` in its podcast (R5, 03), or `None` to stop.
/// There is no global queue: each podcast continues to its own next episode.
/// - Oldest first: see [`serial_order`]; the first unplayed after `current`.
/// - Newest first: by published, newest first; the first unplayed published before
///   `current`, else the newest unplayed overall.
#[must_use]
pub fn next_episode(
    current: i64,
    episodes: &[EpisodeInfo],
    order: EpisodeOrder,
    auto_play_next: bool,
) -> Option<i64> {
    if !auto_play_next {
        return None;
    }
    let sorted = in_order(episodes, order);
    let unplayed = |e: &&&EpisodeInfo| !e.played && e.id != current;
    let first_unplayed = || sorted.iter().find(unplayed);
    match sorted.iter().position(|e| e.id == current) {
        Some(i) => {
            let after = sorted[i + 1..].iter().find(unplayed);
            match order {
                // A serial ends with its last episode.
                EpisodeOrder::OldestFirst => after,
                // Nothing older: the newest unplayed.
                EpisodeOrder::NewestFirst => after.or_else(first_unplayed),
            }
        }
        // Current unknown (e.g. gone from the feed): the first unplayed in order.
        None => first_unplayed(),
    }
    .map(|e| e.id)
}

/// The episodes in `order`: oldest first as [`serial_order`]; newest first by publish date
/// (undated ones count as oldest), ties by id (release order). The podcast screen lists
/// them this way and [`next_episode`] walks it.
#[must_use]
pub fn in_order(episodes: &[EpisodeInfo], order: EpisodeOrder) -> Vec<&EpisodeInfo> {
    match order {
        EpisodeOrder::OldestFirst => serial_order(episodes),
        EpisodeOrder::NewestFirst => {
            let mut sorted: Vec<&EpisodeInfo> = episodes.iter().collect();
            sorted.sort_by_key(|e| std::cmp::Reverse((e.published_at, e.id)));
            sorted
        }
    }
}

/// Oldest-first order (D43): numbered episodes by (season, number, published, id); episodes
/// without a number (bonus, trailer) go by publish date among them, before the first
/// numbered episode released after them; undated unnumbered ones last. If only some
/// numbered episodes carry a season, the numbers can't be trusted and everything goes by
/// date. Ties fall back to the id, which follows release order (the library inserts new
/// episodes oldest first).
fn serial_order(episodes: &[EpisodeInfo]) -> Vec<&EpisodeInfo> {
    let by_date = |e: &&EpisodeInfo| (e.published_at.is_none(), e.published_at, e.id);
    let (mut numbered, mut loose): (Vec<&EpisodeInfo>, Vec<&EpisodeInfo>) =
        episodes.iter().partition(|e| e.number.is_some());
    let seasons = numbered.iter().filter(|e| e.season.is_some()).count();
    if seasons > 0 && seasons < numbered.len() {
        let mut all: Vec<&EpisodeInfo> = episodes.iter().collect();
        all.sort_by_key(by_date);
        return all;
    }
    numbered.sort_by_key(|e| (e.season, e.number, e.published_at, e.id));
    loose.sort_by_key(by_date);
    let mut loose = loose.into_iter().peekable();
    let mut out = Vec::with_capacity(episodes.len());
    for n in numbered {
        if let Some(date) = n.published_at {
            // Released before it: earlier date, or the same date and an earlier id.
            while let Some(l) =
                loose.next_if(|l| l.published_at.is_some_and(|d| (d, l.id) < (date, n.id)))
            {
                out.push(l);
            }
        }
        out.push(n);
    }
    out.extend(loose);
    out
}

/// How playback of an episode stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackEnd {
    /// The engine reached the end of the stream (02).
    EndOfStream { full_length_consumed: bool },
    /// Playback stopped (pause, switch, close) at `position_ms` of `duration_ms`.
    Stopped { position_ms: u64, duration_ms: u64 },
}

/// The played rule (03): played at a true end of stream with the whole expected length
/// consumed, or when stopping within the podcast's tail (`played_tail_s`, 0 = off) of the
/// end of a verified complete download. An episode no longer than the tail counts only at
/// its true end (else pausing it anywhere would). A stream that ends short, or a partial
/// file, never counts.
#[must_use]
pub fn is_played(end: PlaybackEnd, played_tail_s: u32, verified_download: bool) -> bool {
    match end {
        PlaybackEnd::EndOfStream {
            full_length_consumed,
        } => full_length_consumed,
        PlaybackEnd::Stopped {
            position_ms,
            duration_ms,
        } => {
            let tail_ms = u64::from(played_tail_s) * 1000;
            tail_ms > 0
                && verified_download
                && duration_ms > tail_ms
                && duration_ms.saturating_sub(position_ms) < tail_ms
        }
    }
}

/// How an episode starts playing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartKind {
    /// From position 0 by playing it, by auto-play next, or from the notification or a car.
    Fresh,
    /// From a saved position.
    Resume,
    /// The user asked for the very start ("from start", or a seek to 0).
    FromStart,
}

/// Where skip at start (R15, 02) puts a starting episode, in ms: `None` plays from where it
/// starts. The user's setting is trusted: it applies to every fresh start, also when the
/// duration isn't known yet; only an episode no longer than the skip plays from 0 (there
/// would be nothing left to hear). Off when `skip_start_s` is 0. (Snapping to a silence
/// comes with smart skip, M8.)
#[must_use]
pub fn skip_start_ms(start: StartKind, skip_start_s: u32, duration_ms: Option<u64>) -> Option<u64> {
    let target = u64::from(skip_start_s) * 1000;
    // A feed's duration of 0 means "unknown".
    let fits = duration_ms.filter(|&d| d > 0).is_none_or(|d| target < d);
    (start == StartKind::Fresh && target > 0 && fits).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use EpisodeOrder::{NewestFirst, OldestFirst};

    #[test]
    fn order_default_and_override() {
        let cases = [
            (None, Some("serial"), OldestFirst),
            (None, Some("Serial"), OldestFirst),
            (None, Some("episodic"), NewestFirst),
            (None, None, NewestFirst),
            (Some(NewestFirst), Some("serial"), NewestFirst),
            (Some(OldestFirst), None, OldestFirst),
        ];
        for (chosen, ty, want) in cases {
            assert_eq!(effective_order(chosen, ty), want, "{chosen:?} {ty:?}");
        }
        for o in [OldestFirst, NewestFirst] {
            assert_eq!(EpisodeOrder::from_stored(o.as_str()), Some(o));
        }
        assert_eq!(EpisodeOrder::from_stored("random"), None);
    }

    /// (id, season, number, published, played)
    type Row = (i64, Option<i64>, Option<i64>, Option<i64>, bool);

    fn eps(rows: &[Row]) -> Vec<EpisodeInfo> {
        rows.iter()
            .map(|&(id, season, number, published_at, played)| EpisodeInfo {
                id,
                season,
                number,
                published_at,
                played,
            })
            .collect()
    }

    #[test]
    fn next_in_a_serial() {
        // Season 2 was published before a season-1 bonus: order follows season and number.
        let list = eps(&[
            (1, Some(1), Some(1), Some(100), true),
            (2, Some(1), Some(2), Some(200), false),
            (3, Some(2), Some(1), Some(300), false),
            (4, Some(1), Some(3), Some(400), true),
            (5, Some(1), Some(4), Some(500), false),
        ]);
        let cases = [
            (1, Some(2)),
            (2, Some(5)), // 4 is played
            (5, Some(3)),
            (3, None),     // last; nothing unplayed after it
            (99, Some(2)), // current unknown: first unplayed
        ];
        for (current, want) in cases {
            assert_eq!(
                next_episode(current, &list, OldestFirst, true),
                want,
                "after {current}"
            );
        }
    }

    #[test]
    fn unnumbered_serial_episodes_go_by_date() {
        // E1–E3 on days 10, 20, 30; a trailer before, a bonus between, a Q&A after, and an
        // undated extra.
        let list = eps(&[
            (1, Some(1), Some(1), Some(10), false),
            (2, Some(1), Some(2), Some(20), false),
            (3, Some(1), Some(3), Some(30), false),
            (10, None, None, Some(5), false),  // trailer
            (11, None, None, Some(25), false), // bonus
            (12, None, None, Some(40), false), // Q&A
            (13, None, None, None, false),     // undated
        ]);
        let order: Vec<i64> = serial_order(&list).iter().map(|e| e.id).collect();
        assert_eq!(order, [10, 1, 2, 11, 3, 12, 13]);
        assert_eq!(
            next_episode(3, &list, OldestFirst, true),
            Some(12),
            "the Q&A after the finale"
        );
        assert_eq!(next_episode(99, &list, OldestFirst, true), Some(10));
        // An undated numbered episode keeps its number's place; loose ones wait for a date.
        let list = eps(&[
            (1, Some(1), Some(1), None, false),
            (2, Some(1), Some(2), Some(20), false),
            (10, None, None, Some(5), false),
        ]);
        let order: Vec<i64> = serial_order(&list).iter().map(|e| e.id).collect();
        assert_eq!(order, [1, 10, 2]);
        // Launch day: trailer and E1–E2 share a date; release order (ids) decides.
        let list = eps(&[
            (5, None, None, Some(10), false),
            (6, Some(1), Some(1), Some(10), false),
            (7, Some(1), Some(2), Some(10), false),
        ]);
        let order: Vec<i64> = serial_order(&list).iter().map(|e| e.id).collect();
        assert_eq!(order, [5, 6, 7]);
    }

    #[test]
    fn mixed_season_tags_fall_back_to_dates() {
        // Season 1 tagged, season 2 not: by numbers alone S2 would come first.
        let list = eps(&[
            (1, Some(1), Some(1), Some(10), false),
            (2, Some(1), Some(2), Some(20), false),
            (3, None, Some(1), Some(30), false),
            (4, None, Some(2), Some(40), false),
        ]);
        let order: Vec<i64> = serial_order(&list).iter().map(|e| e.id).collect();
        assert_eq!(order, [1, 2, 3, 4]);
    }

    #[test]
    fn next_in_a_news_show() {
        let list = eps(&[
            (1, None, None, Some(100), false),
            (2, None, None, Some(200), true),
            (3, None, None, Some(300), false),
            (4, None, None, Some(400), false),
        ]);
        let cases = [
            (4, Some(3)), // the next older one
            (3, Some(1)), // 2 is played
            (1, Some(4)), // nothing older: the newest unplayed
            (99, Some(4)),
        ];
        for (current, want) in cases {
            assert_eq!(
                next_episode(current, &list, NewestFirst, true),
                want,
                "after {current}"
            );
        }
    }

    #[test]
    fn no_next_without_auto_play_or_anything_unplayed() {
        let list = eps(&[
            (1, None, None, Some(1), false),
            (2, None, None, Some(2), true),
        ]);
        assert_eq!(next_episode(2, &list, NewestFirst, false), None);
        assert_eq!(
            next_episode(1, &list, NewestFirst, true),
            None,
            "only itself is unplayed"
        );
        assert_eq!(next_episode(1, &[], OldestFirst, true), None);
    }

    #[test]
    fn same_date_episodes_keep_a_stable_order() {
        let list = eps(&[
            (7, None, None, Some(5), false),
            (8, None, None, Some(5), false),
        ]);
        assert_eq!(next_episode(8, &list, NewestFirst, true), Some(7));
        assert_eq!(next_episode(7, &list, OldestFirst, true), Some(8));
    }

    #[test]
    fn speed_presets_cycle() {
        let mut speed = 1.0;
        let mut seen = vec![speed];
        for _ in 0..SPEED_PRESETS.len() {
            speed = next_speed_preset(speed);
            seen.push(speed);
        }
        assert_eq!(seen, [1.0, 1.25, 1.5, 1.75, 2.0, 0.5, 0.75, 1.0]);
        assert!(
            (next_speed_preset(1.3) - 1.5).abs() < f32::EPSILON,
            "between presets: up"
        );
        assert!(
            (next_speed_preset(2.5) - 0.5).abs() < f32::EPSILON,
            "above all: wrap"
        );
        assert!(
            (next_speed_preset(1.2499) - 1.5).abs() < f32::EPSILON,
            "float noise"
        );
        assert!(
            (next_speed_preset(0.995) - 1.0).abs() < f32::EPSILON,
            "just below a preset"
        );
    }

    #[test]
    fn played_rule() {
        use PlaybackEnd::{EndOfStream, Stopped};
        let cases = [
            (
                EndOfStream {
                    full_length_consumed: true,
                },
                30,
                false,
                true,
            ),
            (
                EndOfStream {
                    full_length_consumed: true,
                },
                0,
                false,
                true,
            ),
            (
                EndOfStream {
                    full_length_consumed: false,
                },
                30,
                true,
                false,
            ), // short read
            (
                Stopped {
                    position_ms: 570_001,
                    duration_ms: 600_000,
                },
                30,
                true,
                true,
            ),
            (
                Stopped {
                    position_ms: 570_000,
                    duration_ms: 600_000,
                },
                30,
                true,
                false,
            ),
            (
                Stopped {
                    position_ms: 595_000,
                    duration_ms: 600_000,
                },
                30,
                false,
                false,
            ), // stream or partial file
            (
                Stopped {
                    position_ms: 600_000,
                    duration_ms: 600_000,
                },
                0,
                true,
                false,
            ), // tail off: only a true end
            (
                Stopped {
                    position_ms: 1_000,
                    duration_ms: 25_000,
                },
                30,
                true,
                false,
            ), // shorter than the tail
            (
                Stopped {
                    position_ms: 24_000,
                    duration_ms: 25_000,
                },
                30,
                true,
                false,
            ),
        ];
        for (end, tail, verified, want) in cases {
            assert_eq!(
                is_played(end, tail, verified),
                want,
                "{end:?} tail {tail} verified {verified}"
            );
        }
    }

    #[test]
    fn skip_at_start() {
        use StartKind::{Fresh, FromStart, Resume};
        let cases = [
            (Fresh, 30, Some(600_000), Some(30_000)),
            (Fresh, 30, None, Some(30_000)), // duration unknown yet
            (Resume, 30, Some(600_000), None),
            (FromStart, 30, Some(600_000), None),
            (Fresh, 0, Some(600_000), None),
            (Fresh, 30, Some(30_001), Some(30_000)), // close to the end: still trusted
            (Fresh, 30, Some(30_000), None),         // nothing left after the skip
            (Fresh, 30, Some(0), Some(30_000)),      // a bogus feed duration of 0
        ];
        for (start, skip, duration, want) in cases {
            assert_eq!(
                skip_start_ms(start, skip, duration),
                want,
                "{start:?} {skip} {duration:?}"
            );
        }
    }
}
