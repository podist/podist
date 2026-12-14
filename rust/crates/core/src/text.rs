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
            let end = rest.find('>').map_or(rest.len(), |e| e + 1);
            let inner = &rest[1..end.saturating_sub(1).max(1)];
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
            rest = &rest[end..];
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
    let decoded = match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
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
        assert_eq!(plain_text("<unclosed"), "");
        assert_eq!(plain_text("<li>one</li><li>two</li>"), "one\ntwo");
    }
}
