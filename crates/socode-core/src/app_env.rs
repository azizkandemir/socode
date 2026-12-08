//! The app's environment variables are `SOCODE_*`; they were `MONOCODE_*`
//! until 2026-12-08.
//!
//! Every subcommand (the app, its MCP servers, the `app` and `visual` CLIs,
//! the plugin host) starts in the same `main`, which calls [`adopt_legacy`]
//! first: an old name the environment still carries (a script, a shell
//! profile, a process an earlier build started) becomes the new one there,
//! so the code reads only `SOCODE_*`.
//!
//! What other programs read is set under both names: worktree setup scripts
//! ([`crate::worktree::setup::env`]), plugin workers
//! ([`crate::plugin_worker::environment`]) and the visual tools' executable
//! an agent may call from its shell.

use std::ffi::{OsStr, OsString};

pub const PREFIX: &str = "SOCODE_";
pub const LEGACY_PREFIX: &str = "MONOCODE_";

/// `SOCODE_<rest>` for `MONOCODE_<rest>`; `None` for any other name.
pub fn current_name(name: &OsStr) -> Option<OsString> {
    let rest = name.to_str()?.strip_prefix(LEGACY_PREFIX)?;
    (!rest.is_empty()).then(|| format!("{PREFIX}{rest}").into())
}

/// The old name of a `SOCODE_*` variable, for what other programs read.
pub fn legacy_name(name: &str) -> String {
    match name.strip_prefix(PREFIX) {
        Some(rest) => format!("{LEGACY_PREFIX}{rest}"),
        None => name.to_owned(),
    }
}

/// The `SOCODE_*` variables to set for the `MONOCODE_*` ones in `vars`
/// whose new name is not there already.
pub fn adoptions(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let vars: Vec<_> = vars.into_iter().collect();
    vars.iter()
        .filter_map(|(name, value)| {
            let current = current_name(name)?;
            (!vars.iter().any(|(other, _)| *other == current)).then(|| (current, value.clone()))
        })
        .collect()
}

/// Sets `SOCODE_<rest>` from every `MONOCODE_<rest>` the process was given,
/// unless the new name is set too (it wins).
///
/// # Safety
///
/// Changes the process environment: call it before any other thread exists.
pub unsafe fn adopt_legacy() {
    for (name, value) in adoptions(std::env::vars_os()) {
        // SAFETY: the caller guarantees no other thread exists.
        unsafe { std::env::set_var(name, value) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(vars: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        vars.iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value)))
            .collect()
    }

    #[test]
    fn old_names_become_new_ones_unless_the_new_one_is_set() {
        let adopted = adoptions(pairs(&[
            ("MONOCODE_NATIVE_DATA_DIR", "/old"),
            ("MONOCODE_FRAME_LOG", "/log"),
            ("SOCODE_FRAME_LOG", "/new-log"),
            ("MONOCODE_", "empty rest"),
            ("PATH", "/usr/bin"),
        ]));
        assert_eq!(adopted, pairs(&[("SOCODE_NATIVE_DATA_DIR", "/old")]));
    }

    #[test]
    fn names_map_both_ways() {
        assert_eq!(
            current_name(OsStr::new("MONOCODE_APP_TOKEN")),
            Some("SOCODE_APP_TOKEN".into())
        );
        assert_eq!(current_name(OsStr::new("SOCODE_APP_TOKEN")), None);
        assert_eq!(legacy_name("SOCODE_PLUGIN_KEY"), "MONOCODE_PLUGIN_KEY");
        assert_eq!(legacy_name("ORCA_ROOT_PATH"), "ORCA_ROOT_PATH");
    }
}
