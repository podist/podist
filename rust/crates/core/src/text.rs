// SPDX-License-Identifier: GPL-3.0-or-later
//! Plain text from the HTML that feeds put in descriptions (shown in a details view, 06).

/// `html` as plain text: tags dropped (line and paragraph breaks become newlines),
/// common entities decoded, runs of spaces collapsed, at most one blank line in a row.
#[must_use]
pub fn plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(i) = rest.find(['<', '&']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        if rest.starts_with('<') {
            // A tag only if it looks like one and is closed: "<3" or "a < b" is text.
            let tagish = rest[1..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '/' || c == '!');
            let Some(close) = rest.find('>').filter(|_| tagish) else {
                out.push('<');
                rest = &rest[1..];
                continue;
            };
            // `<` and `>` are ASCII: these slices stay on character boundaries.
            let inner = &rest[1..close];
            let closing = inner.starts_with('/');
            let tag = inner.trim_start_matches('/').to_ascii_lowercase();
            let name = tag
                .split(|c: char| !c.is_ascii_alphanumeric())
                .next()
                .unwrap_or("");
            // A block starts a new line; a paragraph or heading ending leaves a blank one.
            let breaks = if closing {
                matches!(name, "p" | "h1" | "h2" | "h3" | "h4")
            } else {
                matches!(
                    name,
                    "br" | "p" | "div" | "li" | "h1" | "h2" | "h3" | "h4" | "tr"
                )
            };
            if breaks {
                out.push('\n');
            }
            rest = &rest[close + 1..];
        } else {
            let (text, used) = entity(rest);
            out.push_str(&text);
            rest = &rest[used..];
        }
    }
    out.push_str(rest);
    tidy(&out)
}

/// The entity at the start of `s` (which starts with `&`) and how many bytes it takes; an
/// unknown one stays as written.
fn entity(s: &str) -> (String, usize) {
    let Some(end) = s.find(';').filter(|&e| e <= 10) else {
        return ("&".into(), 1);
    };
    let name = &s[1..end];
    if name == "shy" {
        return (String::new(), end + 1); // a soft hyphen: nothing to show
    }
    let decoded = match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        // The ones feeds use most (WordPress and friends write typography as entities).
        "rsquo" => Some('\u{2019}'),
        "lsquo" => Some('\u{2018}'),
        "rdquo" => Some('\u{201D}'),
        "ldquo" => Some('\u{201C}'),
        "mdash" => Some('\u{2014}'),
        "ndash" => Some('\u{2013}'),
        "hellip" => Some('\u{2026}'),
        "bull" => Some('\u{2022}'),
        "middot" => Some('\u{00B7}'),
        "laquo" => Some('\u{00AB}'),
        "raquo" => Some('\u{00BB}'),
        "copy" => Some('\u{00A9}'),
        "reg" => Some('\u{00AE}'),
        "trade" => Some('\u{2122}'),
        "deg" => Some('\u{00B0}'),
        "times" => Some('\u{00D7}'),
        "euro" => Some('\u{20AC}'),
        "pound" => Some('\u{00A3}'),
        "cent" => Some('\u{00A2}'),
        "eacute" => Some('\u{00E9}'),
        "egrave" => Some('\u{00E8}'),
        "aacute" => Some('\u{00E1}'),
        "agrave" => Some('\u{00E0}'),
        "iacute" => Some('\u{00ED}'),
        "oacute" => Some('\u{00F3}'),
        "uacute" => Some('\u{00FA}'),
        "ntilde" => Some('\u{00F1}'),
        "ccedil" => Some('\u{00E7}'),
        "auml" => Some('\u{00E4}'),
        "ouml" => Some('\u{00F6}'),
        "uuml" => Some('\u{00FC}'),
        "szlig" => Some('\u{00DF}'),
        _ => name
            .strip_prefix("#x")
            .or_else(|| name.strip_prefix("#X"))
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .or_else(|| name.strip_prefix('#').and_then(|d| d.parse().ok()))
            .and_then(char::from_u32),
    };
    match decoded {
        Some(c) => (c.to_string(), end + 1),
        None => ("&".into(), 1),
    }
}

/// Collapses spaces within lines, trims each line, and keeps at most one blank line.
fn tidy(s: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in s.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() && lines.last().is_none_or(String::is_empty) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_named_entity_decodes_to_one_character() {
        for name in [
            "amp", "lt", "gt", "quot", "apos", "nbsp", "rsquo", "lsquo", "rdquo", "ldquo", "mdash",
            "ndash", "hellip", "bull", "middot", "laquo", "raquo", "copy", "reg", "trade", "deg",
            "times", "euro", "pound", "cent", "eacute", "egrave", "aacute", "agrave", "iacute",
            "oacute", "uacute", "ntilde", "ccedil", "auml", "ouml", "uuml", "szlig",
        ] {
            let decoded = plain_text(&format!("x&{name};x"));
            assert_eq!(decoded.chars().count(), 3, "&{name}; gave {decoded:?}");
            assert_ne!(decoded, format!("x&{name};x"), "&{name}; wasn't decoded");
        }
    }

    #[test]
    fn html_becomes_plain_text() {
        assert_eq!(
            plain_text(
                "<p>Hello &amp; <b>welcome</b>!</p><p>Line<br/>two &#8212; &#x41;&nbsp;b</p>"
            ),
            "Hello & welcome!\n\nLine\ntwo \u{2014} A b",
            "paragraphs keep a blank line between them"
        );
        assert_eq!(
            plain_text("  plain   text\n\n\n\nmore  "),
            "plain text\n\nmore"
        );
        assert_eq!(plain_text("AT&T &bogus; & done"), "AT&T &bogus; & done");
        assert_eq!(plain_text("<unclosed"), "<unclosed", "no closing >: text");
        assert_eq!(plain_text("<li>one</li><li>two</li>"), "one\ntwo");
        // A "<" that isn't a tag is text, also before a multi-byte character at the end.
        assert_eq!(plain_text("We <3 coffee \u{2615}"), "We <3 coffee \u{2615}");
        assert_eq!(plain_text("Price < $5, caf\u{e9}"), "Price < $5, caf\u{e9}");
        assert_eq!(plain_text("<b unclosed caf\u{e9}"), "<b unclosed caf\u{e9}");
        assert_eq!(
            plain_text("It&rsquo;s a show &mdash; about things&hellip; &shy;&copy;"),
            "It\u{2019}s a show \u{2014} about things\u{2026} \u{a9}"
        );
    }
}
