// SPDX-License-Identifier: GPL-3.0-or-later
//! Feed parsing (03): feed-rs for RSS, Atom and their iTunes and Podcasting 2.0 tags, plus a
//! scan for iTunes tags feed-rs misses: the channel's `itunes:type` and `itunes:new-feed-url`
//! (not modelled), and an item's `itunes:duration`, `season`, `episode` and `image`, which
//! feed-rs 3.1 drops when the item has no other iTunes text (and it misreads `MM:SS`
//! durations).

use feed_rs::model::Entry;
use quick_xml::events::Event;
use quick_xml::name::{Namespace, ResolveResult};
use quick_xml::reader::{NsReader, Reader};
use quick_xml::writer::Writer;

const ITUNES: &str = "http://www.itunes.com/dtds/podcast-1.0.dtd";

/// A feed that couldn't be read. The message is safe to show to the user.
#[derive(Debug, thiserror::Error)]
#[error("not a podcast feed: {0}")]
pub struct FeedError(String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFeed {
    pub title: String,
    pub author: Option<String>,
    pub description: Option<String>,
    pub artwork_url: Option<String>,
    /// `serial` or `episodic`, lowercased; drives the default episode order.
    pub itunes_type: Option<String>,
    /// `itunes:new-feed-url`: the publisher moved the feed.
    pub new_feed_url: Option<String>,
    pub episodes: Vec<ParsedEpisode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEpisode {
    /// The item's guid, or `enclosure:` and a hash of the enclosure URL when it has none.
    pub guid: String,
    pub title: String,
    pub description: Option<String>,
    /// Unix seconds.
    pub published_at: Option<i64>,
    pub season: Option<i64>,
    pub number: Option<i64>,
    pub duration_ms: Option<i64>,
    pub enclosure_url: String,
    pub enclosure_type: Option<String>,
    pub enclosure_length: Option<i64>,
    pub artwork_url: Option<String>,
}

/// Parses a feed document. Items without an audio or video enclosure are left out: there
/// is nothing to play.
///
/// # Errors
/// If `xml` isn't a feed, or a feed with neither a title nor any episode.
pub fn parse(xml: &[u8]) -> Result<ParsedFeed, FeedError> {
    let cleaned = drop_empty_elements(xml);
    let xml = cleaned.as_deref().unwrap_or(xml);
    // An empty id makes missing guids visible: they get the enclosure hash below.
    let feed = feed_rs::parser::Builder::new()
        .id_generator(|_, _, _| String::new())
        .sanitize_content(false)
        .build()
        .parse(xml)
        .map_err(|e| FeedError(e.to_string()))?;
    let scan = scan(xml);
    // Items in document order; only trusted if the counts agree.
    let extras = |i: usize| {
        (scan.items.len() == feed.entries.len())
            .then(|| scan.items.get(i))
            .flatten()
    };
    let episodes: Vec<ParsedEpisode> = feed
        .entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| episode(e, extras(i)))
        .collect();
    let title = feed.title.map(|t| t.content.trim().to_owned());
    let title = match title {
        Some(t) if !t.is_empty() => t,
        _ if !episodes.is_empty() => String::new(),
        _ => return Err(FeedError("no title and no episodes".into())),
    };
    let channel = scan.channel;
    Ok(ParsedFeed {
        title,
        author: feed.authors.first().and_then(|p| p.name.clone()),
        description: feed.description.map(|t| t.content),
        artwork_url: feed.logo.or(feed.icon).map(|i| i.uri),
        itunes_type: channel.itunes_type,
        new_feed_url: channel.new_feed_url,
        episodes,
    })
}

fn episode(entry: &Entry, extra: Option<&ItemTags>) -> Option<ParsedEpisode> {
    // The item's RSS `<enclosure>` first (the podcast standard): feed-rs 3.1 replaces a
    // `media:content` URL with a nested `media:player`'s (a web page), so its media objects
    // can point at HTML. They're the fallback (Atom, feeds without an enclosure).
    // Unless feed-rs found something more playable (an audio file beside a video one).
    let media = enclosure(entry);
    let rss = extra.and_then(|x| x.enclosure.clone()).filter(|e| {
        let best = media.as_ref().and_then(rank).unwrap_or(u8::MAX);
        rank(e).is_some_and(|r| r <= best)
    });
    let enclosure = rss.or(media)?;
    let url = enclosure.url.clone();
    let media = || entry.media.iter();
    let extra = extra.cloned().unwrap_or_default();
    let guid = if entry.id.is_empty() {
        format!("enclosure:{:016x}", fnv1a(url.as_bytes()))
    } else {
        entry.id.clone()
    };
    Some(ParsedEpisode {
        guid,
        title: entry
            .title
            .as_ref()
            .map_or_else(String::new, |t| t.content.trim().to_owned()),
        description: entry
            .summary
            .as_ref()
            .map(|t| t.content.clone())
            .or_else(|| entry.content.as_ref().and_then(|c| c.body.clone())),
        published_at: entry
            .published
            .as_ref()
            .or(entry.updated.as_ref())
            .map(|d| d.timestamp().as_second()),
        season: media()
            .find_map(|m| m.season.as_ref())
            .map(|s| i64::from(s.number))
            .or(extra.season),
        #[expect(
            clippy::cast_possible_truncation,
            reason = "episode numbers are small; fractional ones round down"
        )]
        number: media()
            .find_map(|m| m.episode.as_ref())
            .map(|e| e.number as i64)
            .or(extra.episode),
        // The scan's first: feed-rs 3.1 reads `45:30` as 45 s.
        duration_ms: extra.duration_ms.or_else(|| {
            media()
                .find_map(|m| m.duration)
                .or(enclosure.duration)
                .and_then(|d| i64::try_from(d.as_millis()).ok())
        }),
        enclosure_url: url,
        enclosure_type: enclosure.content_type,
        enclosure_length: enclosure.length.and_then(|s| i64::try_from(s).ok()),
        artwork_url: media()
            .find_map(|m| m.thumbnails.first())
            .map(|t| t.image.uri.clone())
            .or(extra.image),
    })
}

/// An item's playable file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Enclosure {
    url: String,
    content_type: Option<String>,
    length: Option<u64>,
    duration: Option<std::time::Duration>,
}

/// The playable file: the first audio enclosure, else the first video one, else the first
/// of any other type but image or text (untyped, `application/octet-stream`, `application/ogg`:
/// common in older feeds). RSS enclosures and media content come through feed-rs's media
/// objects, Atom ones as `rel="enclosure"` links.
fn enclosure(entry: &Entry) -> Option<Enclosure> {
    let media = entry.media.iter().flat_map(|m| &m.content).filter_map(|c| {
        Some(Enclosure {
            url: c.url.as_ref()?.to_string(),
            content_type: c.content_type.as_ref().map(ToString::to_string),
            length: c.size,
            duration: c.duration,
        })
    });
    let links = entry
        .links
        .iter()
        .filter(|l| l.rel.as_deref() == Some("enclosure"))
        .map(|l| Enclosure {
            url: l.href.clone(),
            content_type: l.media_type.clone(),
            length: l.length,
            duration: None,
        });
    let all: Vec<Enclosure> = media.chain(links).collect();
    all.into_iter()
        .filter_map(|e| rank(&e).map(|r| (r, e)))
        .min_by_key(|(r, _)| *r)
        .map(|(_, e)| e)
}

/// An RSS `<enclosure>` element's file, if it has a URL.
fn rss_enclosure(e: &quick_xml::events::BytesStart) -> Option<Enclosure> {
    let attr = |name: &str| {
        e.try_get_attribute(name)
            .ok()
            .flatten()
            .and_then(|a| {
                a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .ok()
                    .map(std::borrow::Cow::into_owned)
            })
            .filter(|v| !v.trim().is_empty())
    };
    Some(Enclosure {
        url: attr("url")?.trim().to_owned(),
        content_type: attr("type"),
        length: attr("length").and_then(|l| l.trim().parse().ok()),
        duration: None,
    })
}

/// How much of a page is looked through for its feed link: links are in the head, and a
/// file pasted by mistake (an episode) isn't read whole.
const DISCOVER_BYTES: usize = 512 * 1024;

/// The feed a web page names (03: subscribing by a podcast's site): the first
/// `<link rel="alternate">` of type RSS, else Atom, its `href` resolved against the page's
/// `<base href>` or `page`. Comments, scripts, styles and templates are skipped.
#[must_use]
pub fn discover(html: &[u8], page: &str) -> Option<String> {
    let head = &html[..html.len().min(DISCOVER_BYTES)];
    let text = String::from_utf8_lossy(head);
    // ASCII lowercasing keeps byte offsets, so `lower` indexes `text` too.
    let lower = text.to_ascii_lowercase();
    let mut base = reqwest::Url::parse(page).ok()?;
    let mut base_set = false;
    let mut atom = None;
    let mut at = 0;
    while let Some(i) = lower[at..].find('<') {
        let start = at + i;
        let rest = &lower[start..];
        if rest.starts_with("<!--") {
            at = rest.find("-->").map_or(lower.len(), |e| start + e + 3);
            continue;
        }
        if let Some(skip) = ["script", "style", "template"]
            .into_iter()
            .find(|t| is_tag(rest, t))
        {
            let close = format!("</{skip}");
            at = rest
                .find(&close)
                .map_or(lower.len(), |e| start + e + close.len());
            continue;
        }
        let end = rest.find('>').map_or(lower.len(), |e| start + e);
        let tag = &text[start + 1..end];
        at = end.max(start + 1);
        if is_tag(rest, "base") && !base_set {
            if let Some(b) = attribute(tag, "href").and_then(|h| base.join(h.trim()).ok()) {
                base = b;
            }
            base_set = true;
            continue;
        }
        if !is_tag(rest, "link") {
            continue;
        }
        let alternate = attribute(tag, "rel").is_some_and(|r| {
            r.split_ascii_whitespace()
                .any(|w| w.eq_ignore_ascii_case("alternate"))
        });
        let kind = attribute(tag, "type").map(|t| {
            t.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        });
        let Some(url) = attribute(tag, "href")
            .filter(|_| alternate)
            .and_then(|h| base.join(h.trim()).ok())
            .filter(|u| matches!(u.scheme(), "http" | "https"))
        else {
            continue;
        };
        match kind.as_deref() {
            Some("application/rss+xml") => return Some(url.into()),
            Some("application/atom+xml") if atom.is_none() => atom = Some(url.into()),
            _ => {}
        }
    }
    atom
}

/// Whether `rest` (lowercase, from a `<`) opens a `name` tag: `<name` then a space, `/` or
/// `>` (not `<link-preview`).
fn is_tag(rest: &str, name: &str) -> bool {
    rest.get(1..=name.len()) == Some(name)
        && rest[name.len() + 1..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || c == '/' || c == '>')
}

/// An HTML tag's attribute value (`name="v"`, `name='v'`, `name=v`), character references
/// decoded.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag.split_once(char::is_whitespace).map_or("", |(_, r)| r);
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        let key_end = rest.find(|c: char| c == '=' || c.is_whitespace())?;
        let key = &rest[..key_end];
        let after_key = rest[key_end..].trim_start();
        let Some(after_eq) = after_key.strip_prefix('=') else {
            // A bare attribute (`async`): no value.
            rest = after_key;
            continue;
        };
        let after = after_eq.trim_start();
        let (value, next) = if let Some(q @ ('"' | '\'')) = after.chars().next() {
            let body = &after[1..];
            let close = body.find(q).unwrap_or(body.len());
            (&body[..close], body.get(close + 1..).unwrap_or(""))
        } else {
            let stop = after.find(char::is_whitespace).unwrap_or(after.len());
            (&after[..stop], &after[stop..])
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(decode_references(value));
        }
        rest = next;
    }
}

/// HTML character references in an attribute: numeric ones and the few named ones a URL
/// holds (`&amp;`, `&quot;`, `&apos;`, `&lt;`, `&gt;`).
fn decode_references(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let decoded = tail.find(';').filter(|&e| e <= 10).and_then(|e| {
            let name = &tail[1..e];
            let c = match name {
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "lt" => Some('<'),
                "gt" => Some('>'),
                _ => name
                    .strip_prefix("#x")
                    .or_else(|| name.strip_prefix("#X"))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .or_else(|| name.strip_prefix('#').and_then(|d| d.parse().ok()))
                    .and_then(char::from_u32),
            }?;
            Some((c, e + 1))
        });
        let (c, len) = decoded.unwrap_or(('&', 1));
        out.push(c);
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

/// How playable an enclosure is by its type: audio, then video, then untyped or other;
/// `None` for an image or text.
fn rank(e: &Enclosure) -> Option<u8> {
    let kind = e.content_type.as_deref().map(|t| {
        t.split('/')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    });
    match kind.as_deref() {
        Some("audio") => Some(0),
        Some("video") => Some(1),
        Some("image" | "text") => None,
        _ => Some(2),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Channel {
    itunes_type: Option<String>,
    new_feed_url: Option<String>,
}

/// iTunes tags of one item.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ItemTags {
    duration_ms: Option<i64>,
    season: Option<i64>,
    episode: Option<i64>,
    image: Option<String>,
    /// The item's first RSS `<enclosure>` with a URL.
    enclosure: Option<Enclosure>,
}

#[derive(Debug, Default)]
struct Scan {
    channel: Channel,
    /// One per `item` (or Atom `entry`), in document order.
    items: Vec<ItemTags>,
}

/// Reads the iTunes tags listed in the module doc, by namespace. Best effort: what this
/// can't read is simply missing.
fn scan(xml: &[u8]) -> Scan {
    let mut reader = NsReader::from_reader(xml);
    let mut out = Scan::default();
    // The iTunes element being read and its text so far (entities arrive separately).
    let mut current: Option<(String, String)> = None;
    let mut in_item = false;
    let mut buf = Vec::new();
    loop {
        let event = reader.read_resolved_event_into(&mut buf);
        // Apple's own docs long spelled it `DTDs/Podcast-1.0.dtd`: compare case-insensitively.
        let itunes = matches!(&event, Ok((ResolveResult::Bound(Namespace(ns)), _)) if ns.eq_ignore_ascii_case(ITUNES));
        match event {
            Ok((_, Event::Start(e) | Event::Empty(e)))
                if itunes && in_item && e.local_name().as_ref() == "image" =>
            {
                let href = e.try_get_attribute("href").ok().flatten();
                if let (Some(item), Some(href)) = (out.items.last_mut(), href) {
                    item.image = href
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .ok()
                        .map(std::borrow::Cow::into_owned);
                }
            }
            // An RSS `<enclosure>` (no namespace) in an item: the first with a URL.
            Ok((ResolveResult::Unbound, Event::Start(e) | Event::Empty(e)))
                if in_item && e.local_name().as_ref() == "enclosure" =>
            {
                if let Some(item) = out.items.last_mut()
                    && item.enclosure.is_none()
                {
                    item.enclosure = rss_enclosure(&e);
                }
            }
            Ok((_, Event::Start(e))) if itunes => {
                current = Some((e.local_name().as_ref().to_owned(), String::new()));
            }
            Ok((_, Event::Start(e))) => {
                if matches!(e.local_name().as_ref(), "item" | "entry") {
                    in_item = true;
                    out.items.push(ItemTags::default());
                }
                current = None;
            }
            Ok((_, Event::Text(t))) => {
                if let Some((_, text)) = &mut current {
                    text.push_str(&t.xml10_content());
                }
            }
            Ok((_, Event::CData(t))) => {
                if let Some((_, text)) = &mut current {
                    text.push_str(&t.xml10_content());
                }
            }
            Ok((_, Event::GeneralRef(r))) => {
                if let Some((_, text)) = &mut current {
                    match (r.resolve_char_ref(), &*r) {
                        (Ok(Some(c)), _) => text.push(c),
                        (_, "amp") => text.push('&'),
                        (_, "lt") => text.push('<'),
                        (_, "gt") => text.push('>'),
                        (_, "quot") => text.push('"'),
                        (_, "apos") => text.push('\''),
                        _ => {}
                    }
                }
            }
            Ok((_, Event::End(e))) => {
                if let Some((name, text)) = current.take() {
                    let value = text.trim();
                    match (in_item, out.items.last_mut()) {
                        (true, Some(item)) => match name.as_str() {
                            "duration" => item.duration_ms = parse_duration_ms(value),
                            "season" => item.season = value.parse().ok(),
                            "episode" => item.episode = value.parse().ok(),
                            _ => {}
                        },
                        _ if value.is_empty() => {}
                        _ => match name.as_str() {
                            "type" => out.channel.itunes_type = Some(value.to_lowercase()),
                            "new-feed-url" => out.channel.new_feed_url = Some(value.to_owned()),
                            _ => {}
                        },
                    }
                } else if matches!(e.local_name().as_ref(), "item" | "entry") {
                    in_item = false;
                }
            }
            Ok((_, Event::Eof)) | Err(_) => break,
            Ok(_) => {}
        }
        buf.clear();
    }
    out
}

/// `itunes:duration`: seconds (`3723`, `3723.5`), `MM:SS` or `HH:MM:SS`.
fn parse_duration_ms(s: &str) -> Option<i64> {
    let mut seconds = 0.0_f64;
    for part in s.split(':') {
        let v: f64 = part
            .trim()
            .parse()
            .ok()
            .filter(|v: &f64| v.is_finite() && *v >= 0.0)?;
        seconds = seconds * 60.0 + v;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "durations are far below i64's range; checked finite and non-negative"
    )]
    Some((seconds * 1000.0).round() as i64)
}

/// The document without elements that carry nothing (no attributes, no content but
/// whitespace), such as `<itunes:summary></itunes:summary>`: feed-rs 3.1 rejects the whole
/// feed over one of those. `None` if there are none, or the document can't be read (feed-rs
/// then reports the error).
fn drop_empty_elements(xml: &[u8]) -> Option<Vec<u8>> {
    let mut reader = Reader::from_reader(xml);
    let mut writer = Writer::new(Vec::with_capacity(xml.len()));
    // A start tag without attributes, and the whitespace after it, not written yet.
    let mut held: Vec<Event<'static>> = Vec::new();
    let mut dropped = false;
    let mut buf = Vec::new();
    loop {
        let event = reader.read_event_into(&mut buf).ok()?.into_owned();
        match &event {
            Event::Eof => break,
            Event::Empty(e) if e.attributes().next().is_none() => dropped = true,
            Event::End(_) if !held.is_empty() => {
                held.clear();
                dropped = true;
            }
            Event::Text(t) if !held.is_empty() && t.as_ref().trim().is_empty() => {
                held.push(event);
            }
            _ => {
                for h in held.drain(..) {
                    writer.write_event(h).ok()?;
                }
                if let Event::Start(e) = &event
                    && e.attributes().next().is_none()
                {
                    held.push(event);
                } else {
                    writer.write_event(event).ok()?;
                }
            }
        }
        buf.clear();
    }
    dropped.then(|| writer.into_inner())
}

/// FNV-1a: a hash that stays the same across Rust versions (guids are stored).
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
<channel>
  <title> The Show </title>
  <description>About things</description>
  <itunes:author>Jo Host</itunes:author>
  <itunes:image href="https://example.com/art.jpg"/>
  <itunes:type>Serial</itunes:type>
  <itunes:new-feed-url>https://new.example.com/feed.xml?a=1&amp;b=2</itunes:new-feed-url>
  <item>
    <title>Episode 2</title>
    <guid isPermaLink="false">ep-2</guid>
    <pubDate>Tue, 02 Jan 2024 10:00:00 +0000</pubDate>
    <description>Second</description>
    <enclosure url="https://example.com/2.mp3" type="audio/mpeg" length="1234"/>
    <itunes:duration>01:02:03</itunes:duration>
    <itunes:season>1</itunes:season>
    <itunes:episode>2</itunes:episode>
    <itunes:image href="https://example.com/ep2.jpg"/>
    <itunes:type>full</itunes:type>
  </item>
  <item>
    <title>No guid</title>
    <enclosure url="https://example.com/1.mp3" type="audio/mpeg"/>
  </item>
  <item>
    <title>Blog post, nothing to play</title>
    <guid>post</guid>
  </item>
</channel>
</rss>"#;

    /// feed-rs replaces a `media:content` URL with a nested `media:player`'s web page: the
    /// RSS enclosure wins (seen in Omny/iHeart feeds).
    #[test]
    fn the_rss_enclosure_wins_over_a_media_player_page() {
        let xml = r#"<rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/"><channel>
          <title>S</title>
          <item><guid>a</guid><title>A</title>
            <media:content url="https://e/a.mp3?x=1&amp;y=2" type="audio/mpeg">
              <media:player url="https://e/a/embed?media=Audio" />
            </media:content>
            <media:content url="https://e/a.jpg" type="image/jpeg" />
            <enclosure url="https://e/a.mp3?x=1&amp;y=2" length="70626165" type="audio/mpeg" />
          </item>
          <item><guid>b</guid><title>B</title>
            <enclosure url="https://e/b.jpg" type="image/jpeg" />
            <media:content url="https://e/b.mp3" type="audio/mpeg" />
          </item>
          <item><guid>c</guid><title>C</title>
            <enclosure url="https://e/c.mp4" type="video/mp4" />
            <media:content url="https://e/c.mp3" type="audio/mpeg" />
          </item>
        </channel></rss>"#;
        let f = parse(xml.as_bytes()).unwrap();
        assert_eq!(f.episodes[0].enclosure_url, "https://e/a.mp3?x=1&y=2");
        assert_eq!(f.episodes[0].enclosure_length, Some(70_626_165));
        // An image enclosure isn't playable, nor better than audio a video one: the media
        // content is used instead.
        assert_eq!(f.episodes[1].enclosure_url, "https://e/b.mp3");
        assert_eq!(f.episodes[2].enclosure_url, "https://e/c.mp3");
    }

    #[test]
    fn parses_a_podcast_feed() {
        let f = parse(FEED.as_bytes()).unwrap();
        assert_eq!(f.title, "The Show");
        assert_eq!(f.author.as_deref(), Some("Jo Host"));
        assert_eq!(f.description.as_deref(), Some("About things"));
        assert_eq!(
            f.artwork_url.as_deref(),
            Some("https://example.com/art.jpg")
        );
        assert_eq!(
            f.itunes_type.as_deref(),
            Some("serial"),
            "channel's, not the item's"
        );
        assert_eq!(
            f.new_feed_url.as_deref(),
            Some("https://new.example.com/feed.xml?a=1&b=2")
        );
        assert_eq!(
            f.episodes.len(),
            2,
            "the item without an enclosure is left out"
        );
        let e = &f.episodes[0];
        assert_eq!(
            *e,
            ParsedEpisode {
                guid: "ep-2".into(),
                title: "Episode 2".into(),
                description: Some("Second".into()),
                published_at: Some(1_704_189_600),
                season: Some(1),
                number: Some(2),
                duration_ms: Some(3_723_000),
                enclosure_url: "https://example.com/2.mp3".into(),
                enclosure_type: Some("audio/mpeg".into()),
                enclosure_length: Some(1234),
                artwork_url: Some("https://example.com/ep2.jpg".into()),
            }
        );
    }

    #[test]
    fn itunes_item_tags_from_feed_rs_or_the_scan() {
        // With itunes:summary feed-rs keeps the item's iTunes object; without, the scan fills in.
        let xml = |extra: &str| {
            format!(
                r#"<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"><channel><title>T</title>
                <item><guid>a</guid><enclosure url="https://e/a.mp3" type="audio/mpeg"/>{extra}
                <itunes:duration>45:30</itunes:duration><itunes:season>3</itunes:season><itunes:episode>7</itunes:episode></item>
                </channel></rss>"#
            )
        };
        for extra in ["", "<itunes:summary>S</itunes:summary>"] {
            let e = &parse(xml(extra).as_bytes()).unwrap().episodes[0];
            assert_eq!(
                (e.duration_ms, e.season, e.number),
                (Some(2_730_000), Some(3), Some(7)),
                "{extra:?}"
            );
        }
        // The image too, from either side; an image without href is ignored.
        for extra in ["", "<itunes:summary>S</itunes:summary>"] {
            let x = xml(&format!(
                "{extra}<itunes:image/><itunes:image href=\"https://e/i.jpg\"/>"
            ));
            let e = &parse(x.as_bytes()).unwrap().episodes[0];
            assert_eq!(
                e.artwork_url.as_deref(),
                Some("https://e/i.jpg"),
                "{extra:?}"
            );
        }
    }

    #[test]
    fn empty_elements_do_not_sink_the_feed() {
        let xml = r#"<?xml version="1.0"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"><channel><title>T &amp; U</title>
<itunes:summary></itunes:summary><itunes:subtitle/>
<item><guid>a</guid><title><![CDATA[A <b>bold</b>]]></title><itunes:summary>
  </itunes:summary><itunes:title></itunes:title>
<enclosure url="https://e/a.mp3?x=1&amp;y=2" type="audio/mpeg"/><!-- c --></item></channel></rss>"#;
        let f = parse(xml.as_bytes()).unwrap();
        assert_eq!(f.title, "T & U");
        assert_eq!(f.episodes[0].title, "A <b>bold</b>");
        assert_eq!(f.episodes[0].enclosure_url, "https://e/a.mp3?x=1&y=2");
        // Untouched when there is nothing to drop, or nothing readable.
        assert_eq!(drop_empty_elements(b"<a><b>x</b><c k=\"v\"/></a>"), None);
        assert_eq!(drop_empty_elements(b"<a></b>"), None);
    }

    #[test]
    fn media_rss_duration_when_itunes_has_none() {
        let xml = r#"<rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/"><channel><title>T</title>
            <item><guid>a</guid><media:content url="https://e/a.mp3" type="audio/mpeg" duration="61"/></item>
            </channel></rss>"#;
        assert_eq!(
            parse(xml.as_bytes()).unwrap().episodes[0].duration_ms,
            Some(61_000)
        );
    }

    #[test]
    fn scan_reads_cdata_and_entities() {
        let xml = r#"<rss xmlns:itunes="http://www.itunes.com/DTDs/Podcast-1.0.dtd"><channel>
            <itunes:type><![CDATA[ Serial ]]></itunes:type>
            <itunes:new-feed-url>https://x/?q=&#38;&lt;&gt;&quot;&apos;&nope;</itunes:new-feed-url>
            <item><itunes:image href="https://e/i.jpg"></itunes:image></item>
            </channel></rss>"#;
        let scan = scan(xml.as_bytes());
        assert_eq!(scan.items[0].image.as_deref(), Some("https://e/i.jpg"));
        assert_eq!(
            scan.channel,
            Channel {
                itunes_type: Some("serial".into()),
                new_feed_url: Some("https://x/?q=&<>\"'".into()),
            }
        );
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration_ms("3723"), Some(3_723_000));
        assert_eq!(parse_duration_ms("3723.5"), Some(3_723_500));
        assert_eq!(parse_duration_ms("02:03"), Some(123_000));
        assert_eq!(parse_duration_ms("1:02:03"), Some(3_723_000));
        assert_eq!(parse_duration_ms(""), None);
        assert_eq!(parse_duration_ms("1:xx"), None);
        assert_eq!(parse_duration_ms("-5"), None);
    }

    #[test]
    fn a_missing_guid_falls_back_to_a_stable_enclosure_hash() {
        let f = parse(FEED.as_bytes()).unwrap();
        let guid = &f.episodes[1].guid;
        assert_eq!(
            *guid,
            format!("enclosure:{:016x}", fnv1a(b"https://example.com/1.mp3"))
        );
        // Pinned: a stored guid must never change.
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn prefers_audio_over_other_enclosures() {
        let xml = r#"<rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/"><channel><title>T</title>
            <item><guid>a</guid>
              <media:content url="https://e/cover.jpg" type="image/jpeg"/>
              <media:content url="https://e/video.mp4" type="video/mp4"/>
              <enclosure url="https://e/audio.m4a" type="audio/x-m4a"/>
            </item>
            <item><guid>b</guid><enclosure url="https://e/video.mp4" type="video/mp4"/></item>
            <item><guid>c</guid><enclosure url="https://e/old.mp3"/></item>
            <item><guid>d</guid><media:content url="https://e/only.jpg" type="image/jpeg"/></item>
            <item><guid>e</guid><enclosure url="https://e/bin.mp3" type="application/octet-stream"/></item>
            </channel></rss>"#;
        let urls: Vec<String> = parse(xml.as_bytes())
            .unwrap()
            .episodes
            .into_iter()
            .map(|e| e.enclosure_url)
            .collect();
        assert_eq!(
            urls,
            [
                "https://e/audio.m4a",
                "https://e/video.mp4",
                "https://e/old.mp3",
                "https://e/bin.mp3"
            ]
        );
    }

    #[test]
    fn atom_feeds_work_too() {
        let xml = r#"<feed xmlns="http://www.w3.org/2005/Atom"><title>A</title><id>urn:a</id>
            <entry><id>urn:a:1</id><title>One</title><updated>2024-01-01T00:00:00Z</updated>
            <link rel="enclosure" href="https://e/cover.png" type="image/png"/>
            <link rel="enclosure" href="https://e/1.ogg" type="Audio/OGG" length="10"/></entry></feed>"#;
        let f = parse(xml.as_bytes()).unwrap();
        assert_eq!(f.title, "A");
        assert_eq!(f.itunes_type, None);
        assert_eq!(f.episodes[0].guid, "urn:a:1");
        assert_eq!(f.episodes[0].enclosure_url, "https://e/1.ogg");
        assert_eq!(f.episodes[0].published_at, Some(1_704_067_200));
    }

    #[test]
    fn not_a_feed_is_an_error() {
        for bad in [
            "<html><body>hi</body></html>",
            "hello",
            "<rss version=\"2.0\"><channel></channel></rss>",
            "<rss version=\"2.0\"><channel><item><guid>post</guid></item></channel></rss>",
        ] {
            let err = parse(bad.as_bytes()).unwrap_err();
            assert!(err.to_string().starts_with("not a podcast feed: "), "{err}");
        }
    }

    #[test]
    fn an_untitled_feed_with_episodes_is_fine() {
        let xml = r#"<rss version="2.0"><channel><item><guid>a</guid><enclosure url="https://e/a.mp3" type="audio/mpeg"/></item></channel></rss>"#;
        let f = parse(xml.as_bytes()).unwrap();
        assert_eq!(f.title, "");
        assert_eq!(f.episodes.len(), 1);
    }

    #[test]
    fn a_web_page_names_its_feed() {
        let page = "https://show.example/about/";
        let html = br#"<html><head>
            <link rel="stylesheet" href="/s.css">
            <LINK REL="alternate" TYPE="application/atom+xml" HREF="atom.xml">
            <link data-x rel='Alternate  home' type='application/rss+xml' href='/feed?a=1&amp;b=2'/>
            </head></html>"#;
        assert_eq!(
            discover(html, page).as_deref(),
            Some("https://show.example/feed?a=1&b=2"),
            "RSS first, relative to the page"
        );
        let atom = br#"<link rel="alternate" type="application/atom+xml" href="atom.xml">"#;
        assert_eq!(
            discover(atom, page).as_deref(),
            Some("https://show.example/about/atom.xml")
        );
        let none = br#"<link rel="alternate" type="text/html" href="x"><link href=y type=application/rss+xml>
            <link rel=alternate type=application/rss+xml href="javascript:x">"#;
        assert_eq!(discover(none, page), None);
        assert_eq!(
            discover(
                b"<link rel=alternate type=application/rss+xml href=f>",
                "nonsense"
            ),
            None
        );
        assert_eq!(
            discover(b"<link rel=alternate type=application/rss+xml href=f", page).as_deref(),
            Some("https://show.example/about/f"),
            "an unclosed tag still reads"
        );
        // Not links: commented out, in a script, a similar tag name.
        let hidden = br#"<!-- <link rel="alternate" type="application/rss+xml" href="/old"> -->
            <script>var s = '<link rel="alternate" type="application/rss+xml" href="/js">';</script>
            <link-preview rel="alternate" type="application/rss+xml" href="/preview">
            <link async rel="alternate" type=" application/RSS+xml; charset=utf-8" href="/feed?id=5&#38;f=&#x72;ss">"#;
        assert_eq!(
            discover(hidden, page).as_deref(),
            Some("https://show.example/feed?id=5&f=rss")
        );
        // A base href moves relative links.
        let based = br#"<base href="https://cdn.example/shows/"><link rel=alternate type=application/rss+xml href=feed.xml>"#;
        assert_eq!(
            discover(based, page).as_deref(),
            Some("https://cdn.example/shows/feed.xml")
        );
        // Only the start of a big body is read.
        let mut big = vec![b' '; DISCOVER_BYTES];
        big.extend_from_slice(b"<link rel=alternate type=application/rss+xml href=late>");
        assert_eq!(discover(&big, page), None);
        assert_eq!(
            decode_references("a&amp;b&quot;&#65;&#x42;&bogus;&"),
            "a&b\"AB&bogus;&"
        );
    }
}
