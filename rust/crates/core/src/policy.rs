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

/// The notification and Android Auto speed button's presets, ascending (D44, D97): speeds
/// the app's picker offers that have a numbered icon, so the button shows what it's set to.
pub const SPEED_PRESETS: [f32; 6] = [0.8, 1.0, 1.2, 1.5, 1.8, 2.0];

/// The speed after `current` on the speed button (D44, D97): the next preset above it,
/// wrapping from the top (2.0, or anything faster) to the slowest. From 1.0 that cycles
/// 1.0 → 1.2 → 1.5 → 1.8 → 2.0 → 0.8 → 1.0; a speed set in the app between presets goes up
/// to the next one.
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

/// Spoken or typed words as comparable text: lowercase letters and digits ("Planet
/// Money!" and "planet  money" match). Apostrophes go ("Carlin's" is "carlins", as speech
/// gives it), and so does "and" (titles write "&").
fn words(s: &str) -> Vec<String> {
    s.replace(['\'', '\u{2019}'], "")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .filter(|w| w != "and")
        .collect()
}

/// The podcast a voice search means ("play X on podist", D79): the best of
/// [`titles_matching`]. `None` when nothing matches or `query` has no words.
#[must_use]
pub fn podcast_for_query<'a>(
    podcasts: impl IntoIterator<Item = (i64, &'a str)>,
    query: &str,
) -> Option<i64> {
    titles_matching(podcasts, query).first().copied()
}

/// The items whose titles match `query`, best first (D79; Android Auto's search, D99): a
/// title the same as `query`, then ones containing its words in a row, then ones with all
/// its words, then ones whose words all appear in it ("planet money podcast"). Within a
/// kind, the closer match first: the shorter title, or for the last kind the longer one;
/// then the earlier item, so callers order `items` by what should win a tie. Empty when
/// `query` has no words.
#[must_use]
pub fn titles_matching<'a>(
    items: impl IntoIterator<Item = (i64, &'a str)>,
    query: &str,
) -> Vec<i64> {
    let q = words(query);
    if q.is_empty() {
        return Vec::new();
    }
    let mut ranked: Vec<(u8, i64, usize, i64)> = items
        .into_iter()
        .enumerate()
        .filter_map(|(at, (id, title))| {
            let t = words(title);
            let len = i64::try_from(t.len()).unwrap_or(i64::MAX);
            // Within a rank, the closer match: the shorter title, except where the title is
            // the part (the one covering more of what was said).
            let (rank, closer) = if t == q {
                (4, 0)
            } else if t.windows(q.len()).any(|w| w == q.as_slice()) {
                (3, -len)
            } else if q.iter().all(|w| t.contains(w)) {
                (2, -len)
            } else if !t.is_empty() && t.iter().all(|w| q.contains(w)) {
                (1, len)
            } else {
                return None;
            };
            Some((rank, closer, at, id))
        })
        .collect();
    ranked.sort_by_key(|&(rank, closer, at, _)| (std::cmp::Reverse((rank, closer)), at));
    ranked.into_iter().map(|(_, _, _, id)| id).collect()
}

/// An episode as a voice search weighs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceEpisode {
    pub id: i64,
    pub published_at: Option<i64>,
    pub position_ms: u64,
    pub played: bool,
}

/// Which of a podcast's episodes a voice search plays (D79): the newest one in progress
/// (started, not played), resumed; else the newest. Undated episodes count as oldest; ties
/// go to the later id (03's newest-first rule).
#[must_use]
pub fn episode_for_voice(episodes: &[VoiceEpisode]) -> Option<i64> {
    let newest = |e: &&VoiceEpisode| (e.published_at.is_some(), e.published_at, e.id);
    episodes
        .iter()
        .filter(|e| e.position_ms > 0 && !e.played)
        .max_by_key(newest)
        .or_else(|| episodes.iter().max_by_key(newest))
        .map(|e| e.id)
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
        assert_eq!(seen, [1.0, 1.2, 1.5, 1.8, 2.0, 0.8, 1.0]);
        assert!(
            (next_speed_preset(1.3) - 1.5).abs() < f32::EPSILON,
            "between presets: up"
        );
        assert!(
            (next_speed_preset(0.5) - 0.8).abs() < f32::EPSILON,
            "below all: the slowest"
        );
        assert!(
            (next_speed_preset(2.5) - 0.8).abs() < f32::EPSILON,
            "above all: wrap"
        );
        assert!(
            (next_speed_preset(1.1999) - 1.5).abs() < f32::EPSILON,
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

    #[test]
    fn voice_search_finds_the_podcast_meant() {
        let podcasts = [
            (1, "Planet Money"),
            (2, "The Indicator from Planet Money"),
            (3, "Radiolab"),
            (4, "Serial"),
            (5, ""),
            (6, "Dan Carlin's Hardcore History"),
            (7, "Conan O’Brien Needs a Friend"),
            (8, "StartUp"),
            (10, "Tom & Jerry"),
            (9, "The Art of Manliness"),
        ];
        let cases = [
            ("planet money", Some(1)),
            ("Planet Money!", Some(1)),
            ("indicator", Some(2)),
            ("the indicator planet money", Some(2)),
            ("money planet", Some(1)),
            ("planet money podcast", Some(1)),
            ("radio lab", None),
            ("radiolab", Some(3)),
            ("lab", None),
            ("money", Some(1)),
            ("dan carlins hardcore history", Some(6)),
            ("conan obrien", Some(7)),
            ("startup", Some(8)),
            ("tom and jerry", Some(10)),
            ("art", Some(9)),
            ("", None),
            ("  ?! ", None),
            ("unknown show", None),
        ];
        for (query, want) in cases {
            assert_eq!(podcast_for_query(podcasts, query), want, "{query:?}");
        }
        // Titles that are parts of what was said: the one covering more of it.
        let parts = [(1, "Money"), (2, "Planet Money")];
        assert_eq!(podcast_for_query(parts, "planet money podcast"), Some(2));
        // Every match, best first, for Android Auto's search (D99).
        let all = [
            (1, "Planet Money Extra"),
            (2, "Money Talks"),
            (3, "Planet Money"),
            (4, "The Indicator"),
        ];
        assert_eq!(titles_matching(all, "planet money"), [3, 1]);
        assert_eq!(
            titles_matching(all, "money"),
            [2, 3, 1],
            "a tie: the earlier first"
        );
        assert_eq!(titles_matching(all, "  "), Vec::<i64>::new());
    }

    #[test]
    fn voice_search_resumes_the_newest_in_progress_else_plays_the_newest() {
        let e = |id, published_at, position_ms, played| VoiceEpisode {
            id,
            published_at,
            position_ms,
            played,
        };
        // Newest in progress wins over a newer untouched one.
        let eps = [
            e(1, Some(100), 5_000, false),
            e(2, Some(300), 0, false),
            e(3, Some(200), 9_000, false),
        ];
        assert_eq!(episode_for_voice(&eps), Some(3));
        // Played ones aren't in progress: the newest then.
        let eps = [
            e(1, Some(100), 5_000, true),
            e(2, Some(300), 0, true),
            e(3, None, 0, false),
        ];
        assert_eq!(episode_for_voice(&eps), Some(2));
        // Undated count as oldest; same date: the later id.
        let eps = [
            e(1, None, 0, false),
            e(2, Some(50), 0, false),
            e(3, Some(50), 0, false),
        ];
        assert_eq!(episode_for_voice(&eps), Some(3));
        assert_eq!(episode_for_voice(&[]), None);
    }
}
