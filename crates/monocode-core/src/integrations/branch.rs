//! Branch names for work started on a card: `<name>/#<itemId>`, e.g.
//! `YCY/NewFeature/mssp/#1234567890`. The `#<id>` last segment is what
//! [`super::writeback::linked_item`] reads back. All pure: the Start dialog
//! previews and validates as the user types.

/// The final branch name: `<name>/#<item>` when `append_id`, else `<name>`.
/// A name that already ends in `/#<item>` is not suffixed twice.
pub fn branch_name(name: &str, item: &str, append_id: bool) -> String {
    let base = name.trim().trim_end_matches('/');
    if !append_id {
        return base.to_owned();
    }
    let base = strip_id(base);
    if base.is_empty() {
        format!("#{item}")
    } else {
        format!("{base}/#{item}")
    }
}

/// `name` without a last `/#<digits>` segment.
pub fn strip_id(name: &str) -> &str {
    match name.rsplit_once('/') {
        Some((head, last)) if is_id_segment(last) => head,
        None if is_id_segment(name) => "",
        _ => name,
    }
}

fn is_id_segment(segment: &str) -> bool {
    segment
        .strip_prefix('#')
        .is_some_and(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()))
}

/// The leading segments to remember from a chosen name, for the next
/// suggestion: `YCY/NewFeature/mssp/#1` → `YCY/NewFeature`.
pub fn remembered_prefix(name: &str) -> String {
    let base = strip_id(name.trim().trim_end_matches('/'));
    base.rsplit_once('/')
        .map(|(head, _)| head.trim_matches('/').to_owned())
        .unwrap_or_default()
}

/// The dialog's prefill: the remembered leading segments, then a PascalCase
/// slug of the card's title (`YCY/NewFeature` + "Fix login" → `YCY/NewFeature/FixLogin`).
pub fn suggest(prefix: &str, title: &str) -> String {
    let slug = pascal_slug(title);
    let slug = if slug.is_empty() {
        "Item".to_owned()
    } else {
        slug
    };
    let prefix = prefix.trim().trim_matches('/');
    if prefix.is_empty() {
        slug
    } else {
        format!("{prefix}/{slug}")
    }
}

/// Longest slug [`pascal_slug`] makes; it stops at a word boundary.
const MAX_SLUG: usize = 40;

/// ASCII PascalCase of `title`: Turkish letters folded (`ç` → `c`, `İ` → `I`),
/// other characters separate words, each word's first letter upper-cased.
pub fn pascal_slug(title: &str) -> String {
    let mut out = String::new();
    for word in ascii_words(title) {
        if !out.is_empty() && out.len() + word.len() > MAX_SLUG {
            break;
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
        }
        if out.len() >= MAX_SLUG {
            out.truncate(MAX_SLUG);
            break;
        }
    }
    out
}

fn ascii_words(title: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    for ch in title.chars() {
        let folded = match ch {
            'Ç' => Some('C'),
            'Ğ' => Some('G'),
            'İ' => Some('I'),
            'Ö' => Some('O'),
            'Ş' => Some('S'),
            'Ü' => Some('U'),
            '\u{307}' => continue,
            c if c.is_ascii_alphanumeric() => Some(c),
            c => super::fold_to_ascii(c),
        };
        match folded {
            Some(c) => word.push(c),
            None if !word.is_empty() => words.push(std::mem::take(&mut word)),
            None => {}
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Checks `name` against Git's branch name rules (`git check-ref-format
/// --branch`) without running Git; the error is for the dialog.
pub fn validate(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("Enter a branch name.".into());
    }
    if name.starts_with('-') {
        return Err("A branch name cannot start with \"-\".".into());
    }
    if name.starts_with('@') {
        return Err("A branch name cannot start with \"@\".".into());
    }
    if name == "HEAD" {
        return Err("\"HEAD\" is not a branch name.".into());
    }
    if let Some(bad) = name.chars().find(|c| {
        c.is_ascii_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) {
        let shown = if bad == ' ' {
            "spaces".to_owned()
        } else if bad.is_ascii_control() {
            "control characters".to_owned()
        } else {
            format!("\"{bad}\"")
        };
        return Err(format!("A branch name cannot contain {shown}."));
    }
    if name.contains("..") {
        return Err("A branch name cannot contain \"..\".".into());
    }
    if name.contains("@{") {
        return Err("A branch name cannot contain \"@{\".".into());
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return Err("A branch name cannot start or end with \"/\" or have empty parts.".into());
    }
    if name.ends_with('.') {
        return Err("A branch name cannot end with \".\".".into());
    }
    for part in name.split('/') {
        if part.starts_with('.') {
            return Err("No part of a branch name can start with \".\".".into());
        }
        if part.ends_with(".lock") {
            return Err("No part of a branch name can end with \".lock\".".into());
        }
    }
    Ok(())
}

/// The worktree folder for a card's branch: the name without `#`, plus the
/// item id: `YCY/NewFeature/mssp/#1234567890` → `YCY-NewFeature-mssp-1234567890`.
pub fn worktree_folder(name: &str, item: &str) -> String {
    let base = strip_id(name.trim().trim_end_matches('/'));
    let base = base.trim_end_matches(['-', '/']);
    let raw = if base.is_empty() {
        item.to_owned()
    } else if base.ends_with(item) {
        base.to_owned()
    } else {
        format!("{base}-{item}")
    };
    crate::worktree::naming::slug(&raw).unwrap_or_else(|_| item.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_item_id_is_a_last_segment() {
        assert_eq!(
            branch_name("YCY/NewFeature/mssp", "1234567890", true),
            "YCY/NewFeature/mssp/#1234567890"
        );
        assert_eq!(
            branch_name("YCY/NewFeature/mssp/", "1", true),
            "YCY/NewFeature/mssp/#1"
        );
        assert_eq!(branch_name("a/#1", "1", true), "a/#1");
        assert_eq!(
            branch_name("a/#9", "1", true),
            "a/#1",
            "a stale id is replaced"
        );
        assert_eq!(
            branch_name("YCY/NewFeature/mssp", "1", false),
            "YCY/NewFeature/mssp"
        );
        assert_eq!(branch_name("", "1", true), "#1");
        for name in ["YCY/NewFeature/mssp/#1234567890", "#1"] {
            assert_eq!(validate(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn suggestions_reuse_the_remembered_prefix() {
        assert_eq!(
            remembered_prefix("YCY/NewFeature/mssp/#1234567890"),
            "YCY/NewFeature"
        );
        assert_eq!(remembered_prefix("mssp"), "");
        assert_eq!(
            suggest("YCY/NewFeature/", "Fix login redirect!"),
            "YCY/NewFeature/FixLoginRedirect"
        );
        assert_eq!(suggest("", "Fix ÇĞ İ ş ü crash"), "FixCGISUCrash");
        assert_eq!(suggest("x", "MSSP console – v2"), "x/MSSPConsoleV2");
        assert_eq!(suggest("", "  !! "), "Item");
        let long = pascal_slug(&"word ".repeat(30));
        assert!(long.len() <= MAX_SLUG && long.ends_with("Word"), "{long}");
    }

    #[test]
    fn git_rules_are_checked_with_readable_errors() {
        for bad in [
            "",
            "-x",
            "@x",
            "HEAD",
            "a b",
            "a~1",
            "a^",
            "a:b",
            "a?",
            "a*",
            "a[",
            "a\\b",
            "a..b",
            "a@{1}",
            "/a",
            "a/",
            "a//b",
            "a.",
            ".a",
            "a/.b",
            "a.lock",
            "a/b.lock/c",
            "a\tb",
        ] {
            assert!(validate(bad).is_err(), "{bad:?} should be refused");
        }
        assert_eq!(
            validate("a b").unwrap_err(),
            "A branch name cannot contain spaces."
        );
        for good in [
            "main",
            "feature/x-1",
            "YCY/NewFeature/mssp/#12",
            "a.b",
            "a@b",
            "aş",
        ] {
            assert_eq!(validate(good), Ok(()), "{good}");
        }
    }

    #[test]
    fn worktree_folders_drop_the_hash() {
        assert_eq!(
            worktree_folder("YCY/NewFeature/mssp/#1234567890", "1234567890"),
            "YCY-NewFeature-mssp-1234567890"
        );
        assert_eq!(
            worktree_folder("YCY/NewFeature/mssp", "12"),
            "YCY-NewFeature-mssp-12"
        );
        assert_eq!(worktree_folder("#12", "12"), "12");
        assert_eq!(worktree_folder("fix-12", "12"), "fix-12");
    }
}
