//! What the update card shows, from plain values: the highlights in an
//! appcast item's `<description>`, download sizes and short error texts.
//! The appcast format is documented in docs/native/release.md.

/// The most highlights the card shows.
pub(crate) const MAX_HIGHLIGHTS: usize = 3;
/// A highlight longer than this is cut with an ellipsis.
const MAX_HIGHLIGHT_CHARS: usize = 120;

/// The highlights of an appcast item: the text of each `<li>` in its
/// `<description>` (`<ul><li>…</li></ul>`), tags removed, entities decoded
/// and spaces collapsed; empty items are skipped and at most
/// [`MAX_HIGHLIGHTS`] are kept. Anything outside a list item is ignored.
pub(crate) fn highlights(description: &str) -> Vec<String> {
    let lower = description.to_ascii_lowercase();
    let mut lines = Vec::new();
    let mut at = 0;
    while lines.len() < MAX_HIGHLIGHTS {
        let Some(open) = find_tag(&lower, at, "li") else {
            break;
        };
        let Some(open_end) = lower[open..].find('>').map(|i| open + i + 1) else {
            break;
        };
        // An item ends at its closing tag, the next item or the list's end.
        let end = [
            lower[open_end..].find("</li").map(|i| open_end + i),
            find_tag(&lower, open_end, "li"),
            lower[open_end..].find("</ul").map(|i| open_end + i),
            lower[open_end..].find("</ol").map(|i| open_end + i),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(lower.len());
        let text = plain_text(&description[open_end..end]);
        if !text.is_empty() {
            lines.push(shorten(&text));
        }
        at = end;
    }
    lines
}

/// The byte offset of the next `<name` start tag at or after `from` in
/// `lower` (lowercased), not one of a longer name (`<link>` for `li`).
fn find_tag(lower: &str, from: usize, name: &str) -> Option<usize> {
    let needle = format!("<{name}");
    let mut at = from;
    while let Some(i) = lower[at..].find(&needle) {
        let start = at + i;
        let next = lower[start + needle.len()..].chars().next();
        if matches!(next, Some('>' | '/') | Some(' ' | '\t' | '\n' | '\r')) {
            return Some(start);
        }
        at = start + needle.len();
    }
    None
}

/// `html` as one line of text: tags dropped, the common entities decoded,
/// runs of white space turned into one space.
fn plain_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                text.push(' ');
            }
            _ if !in_tag => text.push(c),
            _ => {}
        }
    }
    let text = decode_entities(&text);
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    // A tag between a word and its punctuation left a space before it.
    for mark in [",", ".", ";", ":", "!", "?", ")"] {
        out = out.replace(&format!(" {mark}"), mark);
    }
    out
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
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
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| name.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn shorten(text: &str) -> String {
    if text.chars().count() <= MAX_HIGHLIGHT_CHARS {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(MAX_HIGHLIGHT_CHARS - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

const KB: u64 = 1_000;
const MB: u64 = 1_000_000;
const GB: u64 = 1_000_000_000;

/// How much of a download has arrived, in the unit of its total, as Finder
/// counts (1 MB = 1,000,000 bytes): "84 / 182 MB", "1.2 / 1.6 GB". Without a
/// total, only what arrived: "84 MB".
pub(crate) fn progress_text(received: u64, total: Option<u64>) -> String {
    let Some(total) = total.filter(|total| *total > 0) else {
        return size_text(received);
    };
    let (unit, name, decimals) = if total >= GB {
        (GB, "GB", 1)
    } else if total >= MB {
        (MB, "MB", 0)
    } else {
        (KB, "KB", 0)
    };
    // The total rounds to nearest; what arrived rounds down and reaches the
    // total only when the download is complete.
    let scale = 10f64.powi(decimals);
    let shown_total = (total as f64 / unit as f64 * scale).round() / scale;
    let shown = if received >= total {
        shown_total
    } else {
        ((received as f64 / unit as f64 * scale).floor() / scale).min(shown_total)
    };
    format!(
        "{shown:.prec$} / {shown_total:.prec$} {name}",
        prec = decimals as usize
    )
}

/// One size in its own unit: "84 MB", "1.2 GB", "512 KB".
pub(crate) fn size_text(bytes: u64) -> String {
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{} MB", bytes / MB)
    } else {
        format!("{} KB", bytes / KB)
    }
}

/// The share of a download that arrived, 0 to 1; 0 without a total.
pub(crate) fn fraction(received: u64, total: Option<u64>) -> f32 {
    match total {
        Some(total) if total > 0 => (received.min(total) as f64 / total as f64) as f32,
        _ => 0.,
    }
}

/// One error of an `NSError` chain: its domain and code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ErrorLink {
    pub domain: String,
    pub code: i64,
}

const SPARKLE: &str = "SUSparkleErrorDomain";
const URL: &str = "NSURLErrorDomain";
const COCOA: &str = "NSCocoaErrorDomain";
const POSIX: &str = "NSPOSIXErrorDomain";

/// The short text the card shows for an updater error. `chain` is the error
/// and its underlying errors, outermost first; `fallback` is the error's own
/// description, used when the error is none of the known kinds.
pub(crate) fn error_text(chain: &[ErrorLink], fallback: &str) -> String {
    let has = |domain: &str, codes: &[i64]| {
        chain
            .iter()
            .any(|link| link.domain == domain && codes.contains(&link.code))
    };
    // NSURLErrorNotConnectedToInternet, CannotFindHost, CannotConnectToHost,
    // NetworkConnectionLost, TimedOut, DNSLookupFailed, DataNotAllowed.
    if has(URL, &[-1009, -1003, -1004, -1005, -1001, -1006, -1020]) {
        return "SOCode cannot reach the update server. Check your connection; SOCode tries again later."
            .into();
    }
    // SUSignatureError, SUValidationError, SUNotValidUpdateError.
    if has(SPARKLE, &[3001, 3002, 4009]) {
        return "The downloaded update did not pass its signature check, so it was not installed."
            .into();
    }
    // SURunningFromDiskImageError, SURunningTranslocated.
    if has(SPARKLE, &[1003, 1005]) {
        return "SOCode is running from the disk image or a quarantined copy. Move it to Applications, open it from there and try again."
            .into();
    }
    // SUInstallationWriteNoPermissionError, a read-only volume (EROFS) or a
    // folder SOCode may not write to (NSFileWriteNoPermission,
    // NSFileWriteVolumeReadOnly, EACCES, EPERM).
    if has(SPARKLE, &[4012]) || has(POSIX, &[30, 13, 1]) || has(COCOA, &[513, 642]) {
        return "SOCode cannot replace itself where it is installed. Move it to Applications and try again."
            .into();
    }
    // SUDownloadError without a known network cause.
    if has(SPARKLE, &[2001]) {
        return "The update could not be downloaded. SOCode tries again later.".into();
    }
    // SUAppcastParseError, SUAppcastError.
    if has(SPARKLE, &[1000, 1002]) {
        return "The update information could not be read. SOCode tries again later.".into();
    }
    let fallback = fallback.trim();
    if fallback.is_empty() {
        "The update failed.".into()
    } else {
        shorten(fallback)
    }
}

/// The feed a test run may use instead of the built-in one
/// (`MONOCODE_TEST_UPDATE_FEED_URL`): only a loopback `http` URL, so the
/// variable cannot point a user's app at another server. The updater still
/// checks every update's EdDSA signature against the app's own key.
pub(crate) fn test_feed_url(value: &str) -> Option<String> {
    let url = url::Url::parse(value.trim()).ok()?;
    let loopback = matches!(
        url.host(),
        Some(url::Host::Ipv4(ip)) if ip.is_loopback()
    ) || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback())
        || url.host_str() == Some("localhost");
    (url.scheme() == "http" && loopback).then(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_are_the_list_items_as_plain_lines() {
        let description = r#"
            <h2>SOCode 0.17.0</h2>
            <p>Intro that the card ignores.</p>
            <ul>
              <li>Faster <b>startup</b>, about 30% on Apple Silicon.</li>
              <li class="x">Tabs &amp; panes remember their <a href="https://x">size</a>.</li>
              <li>   </li>
              <li>Fixed &lt;Tab&gt; in &quot;Search&quot;&#33; Caf&#xE9;</li>
              <li>A fourth line that is not shown.</li>
            </ul>"#;
        assert_eq!(
            highlights(description),
            vec![
                "Faster startup, about 30% on Apple Silicon.",
                "Tabs & panes remember their size.",
                "Fixed <Tab> in \"Search\"! Caf\u{e9}",
            ]
        );
    }

    #[test]
    fn highlights_tolerate_unclosed_items_and_other_tags() {
        assert_eq!(
            highlights("<UL><LI>One<LI>Two</UL><link>not an item</link>"),
            vec!["One", "Two"]
        );
        assert!(highlights("<p>No list here</p>").is_empty());
        assert!(highlights("").is_empty());
        assert!(highlights("<ul><li>unterminated").len() == 1);
    }

    #[test]
    fn long_highlights_are_cut() {
        let long = "word ".repeat(60);
        let lines = highlights(&format!("<ul><li>{long}</li></ul>"));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with('…'));
        assert!(lines[0].chars().count() <= MAX_HIGHLIGHT_CHARS);
    }

    #[test]
    fn progress_uses_the_unit_of_the_total() {
        assert_eq!(progress_text(84_300_000, Some(182_000_000)), "84 / 182 MB");
        assert_eq!(progress_text(84_300_000, Some(182_600_000)), "84 / 183 MB");
        // Complete reads as complete, not "191 / 192 MB".
        assert_eq!(
            progress_text(191_734_361, Some(191_734_361)),
            "192 / 192 MB"
        );
        assert_eq!(
            progress_text(191_600_000, Some(191_734_361)),
            "191 / 192 MB"
        );
        assert_eq!(progress_text(0, Some(182_000_000)), "0 / 182 MB");
        assert_eq!(
            progress_text(1_299_000_000, Some(1_600_000_000)),
            "1.2 / 1.6 GB"
        );
        assert_eq!(progress_text(300_000, Some(900_000)), "300 / 900 KB");
        assert_eq!(progress_text(84_000_000, None), "84 MB");
        assert_eq!(progress_text(84_000_000, Some(0)), "84 MB");
        // More than announced never reads as more than the total.
        assert_eq!(
            progress_text(200_000_000, Some(182_000_000)),
            "182 / 182 MB"
        );
        assert_eq!(size_text(512_000), "512 KB");
        assert_eq!(size_text(2_500_000_000), "2.5 GB");
    }

    #[test]
    fn fraction_is_bounded() {
        assert_eq!(fraction(50, Some(200)), 0.25);
        assert_eq!(fraction(500, Some(200)), 1.);
        assert_eq!(fraction(50, None), 0.);
    }

    #[test]
    fn errors_read_as_short_causes() {
        let link = |domain: &str, code| ErrorLink {
            domain: domain.into(),
            code,
        };
        let offline = [link(SPARKLE, 2001), link(URL, -1009)];
        assert!(error_text(&offline, "x").contains("cannot reach"));
        assert!(error_text(&[link(SPARKLE, 3001)], "x").contains("signature"));
        assert!(
            error_text(&[link(SPARKLE, 4005), link(POSIX, 30)], "x").contains("replace itself")
        );
        assert!(error_text(&[link(SPARKLE, 4012)], "x").contains("replace itself"));
        assert!(error_text(&[link(SPARKLE, 1003)], "x").contains("disk image"));
        assert_eq!(
            error_text(&[link("Other", 1)], " Odd failure. "),
            "Odd failure."
        );
        assert_eq!(error_text(&[], ""), "The update failed.");
    }

    #[test]
    fn only_loopback_http_feeds_override() {
        assert_eq!(
            test_feed_url("http://127.0.0.1:8765/appcast.xml").as_deref(),
            Some("http://127.0.0.1:8765/appcast.xml")
        );
        assert!(test_feed_url("http://localhost:1/a.xml").is_some());
        assert!(test_feed_url("http://[::1]:1/a.xml").is_some());
        assert!(test_feed_url("http://example.com/a.xml").is_none());
        assert!(test_feed_url("https://example.com/a.xml").is_none());
        assert!(test_feed_url("file:///tmp/a.xml").is_none());
        assert!(test_feed_url("").is_none());
    }
}
