// SPDX-License-Identifier: GPL-3.0-or-later
//! OPML (R8, 03): the feed URLs in a subscription list another app exported, and the list
//! podist exports.

use std::fmt::Write as _;

use quick_xml::escape::escape;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

/// A file that isn't OPML. The message is safe to show to the user.
#[derive(Debug, thiserror::Error)]
#[error("not an OPML file: {0}")]
pub struct OpmlError(String);

/// The feed URLs in `xml`: every `outline` with an `xmlUrl`, however nested (apps group
/// them in folders), in order, each once.
///
/// # Errors
/// If it isn't XML with an `opml` root.
pub fn feeds(xml: &str) -> Result<Vec<String>, OpmlError> {
    let mut reader = Reader::from_str(xml);
    let mut urls: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut root = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) => {
                let name = e.local_name();
                if root.is_none() {
                    root = Some(name.as_ref().eq_ignore_ascii_case("opml"));
                }
                if name.as_ref().eq_ignore_ascii_case("outline")
                    && let Some(url) = xml_url(&e)
                    && seen.insert(url.clone())
                {
                    urls.push(url);
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(e) => return Err(OpmlError(e.to_string())),
        }
    }
    match root {
        Some(true) => Ok(urls),
        _ => Err(OpmlError("no opml element".into())),
    }
}

/// An outline's `xmlUrl`, however its name is cased (exporters vary: `xmlURL`, `xmlurl`).
fn xml_url(e: &BytesStart) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref().eq_ignore_ascii_case("xmlurl"))
        .and_then(|a| {
            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.trim().to_owned())
        })
        .filter(|v| !v.is_empty())
}

/// An OPML 2.0 subscription list of `podcasts` (title, feed URL), as other podcast apps
/// import it.
#[must_use]
pub fn export(podcasts: &[(String, String)]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml version=\"2.0\">\n  <head>\n    \
         <title>podist subscriptions</title>\n  </head>\n  <body>\n",
    );
    for (title, url) in podcasts {
        let title = if title.is_empty() { url } else { title };
        let _ = writeln!(
            out,
            "    <outline type=\"rss\" text=\"{t}\" title=\"{t}\" xmlUrl=\"{u}\"/>",
            t = escape(title.as_str()),
            u = escape(url.as_str()),
        );
    }
    out.push_str("  </body>\n</opml>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_feed_however_nested_once() {
        let xml = r#"<?xml version="1.0"?>
            <opml version="1.0"><head><title>x</title></head><body>
              <outline text="News">
                <outline type="rss" text="A" xmlUrl=" https://a/feed?x=1&amp;y=2 "/>
                <outline type="rss" text="B" xmlUrl="https://b/rss"></outline>
              </outline>
              <outline text="no feed"/>
              <outline text="A again" xmlUrl="https://a/feed?x=1&amp;y=2"/>
              <OUTLINE xmlURL="https://c/rss"/>
            </body></opml>"#;
        assert_eq!(
            feeds(xml).unwrap(),
            ["https://a/feed?x=1&y=2", "https://b/rss", "https://c/rss"]
        );
    }

    #[test]
    fn something_else_is_an_error() {
        assert!(feeds("<rss><channel/></rss>").is_err());
        assert!(feeds("").is_err());
        assert!(feeds("<opml><body><outline xmlUrl=\"x\"></body></opml>").is_err());
        assert_eq!(feeds("<opml/>").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn exports_what_it_reads_back() {
        let list = vec![
            (
                "Tom & Jerry's \"show\"".to_owned(),
                "https://a/feed?x=1&y=2".to_owned(),
            ),
            (String::new(), "https://b/rss".to_owned()),
        ];
        let xml = export(&list);
        assert!(
            xml.contains(r#"text="Tom &amp; Jerry&apos;s &quot;show&quot;""#),
            "{xml}"
        );
        assert!(xml.contains(r#"text="https://b/rss""#), "untitled: its URL");
        assert_eq!(
            feeds(&xml).unwrap(),
            ["https://a/feed?x=1&y=2", "https://b/rss"]
        );
    }
}
