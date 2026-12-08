//! Which files of `whats-new/` hold release notes. Shared by `build.rs`,
//! which embeds them, and `whats_new`, which tests the rule.

/// The version a notes file is for: `0.2.0.md` gives `0.2.0`. README.md and
/// any name that does not start with a digit give none.
pub fn version_of(file_name: &str) -> Option<&str> {
    let stem = file_name.strip_suffix(".md")?;
    let valid = stem.starts_with(|c: char| c.is_ascii_digit())
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    valid.then_some(stem)
}
