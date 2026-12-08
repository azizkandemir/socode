//! The files SOCode keeps inside a project, which the team commits with it.
//!
//! | File | Now | Before 2026-12-08 |
//! |---|---|---|
//! | Tracker settings, API collections | `.socode/` | `.monocode/` |
//! | Worktree setup | `socode.yaml` | `monocode.yaml` (and Orca's `orca.yaml`) |
//!
//! Nothing is moved: the old names are the team's committed files. A project
//! that has a `.monocode/` folder and no `.socode/` keeps using it, so every
//! file SOCode writes lands beside the ones already there.

use std::path::{Path, PathBuf};

/// The project's settings folder.
pub const DIR: &str = ".socode";
/// The settings folder before 2026-12-08.
pub const LEGACY_DIR: &str = ".monocode";

/// The project's settings folder: `.socode/`, or `.monocode/` when only that
/// one exists.
pub fn dir(project: &Path) -> PathBuf {
    let current = project.join(DIR);
    let legacy = project.join(LEGACY_DIR);
    if !current.is_dir() && legacy.is_dir() {
        legacy
    } else {
        current
    }
}

/// `name` (a file or a folder) in the project's settings folder: where it
/// already is, `.socode/` first, else in [`dir`].
pub fn path(project: &Path, name: &str) -> PathBuf {
    [DIR, LEGACY_DIR]
        .into_iter()
        .map(|folder| project.join(folder).join(name))
        .find(|path| path.exists())
        .unwrap_or_else(|| dir(project).join(name))
}

/// A file in the project's settings folder as people see it, relative to
/// the project: `.socode/integrations.json`. Without a project, the current
/// name.
pub fn shown(project: Option<&Path>, file: &str) -> String {
    match project {
        Some(project) => {
            let path = path(project, file);
            path.strip_prefix(project)
                .map(|relative| relative.to_string_lossy().into_owned())
                .unwrap_or_else(|_| path.to_string_lossy().into_owned())
        }
        None => format!("{DIR}/{file}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_project_uses_the_new_folder() {
        let project = tempfile::tempdir().unwrap();
        assert_eq!(dir(project.path()), project.path().join(".socode"));
        assert_eq!(
            shown(Some(project.path()), "integrations.json"),
            ".socode/integrations.json"
        );
        assert_eq!(shown(None, "api"), ".socode/api");
    }

    #[test]
    fn a_project_with_only_the_old_folder_keeps_it() {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join(".monocode")).unwrap();
        assert_eq!(dir(project.path()), project.path().join(".monocode"));
        assert_eq!(
            shown(Some(project.path()), "integrations.json"),
            ".monocode/integrations.json"
        );
    }

    #[test]
    fn the_new_folder_wins_when_both_exist() {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join(".monocode")).unwrap();
        std::fs::create_dir(project.path().join(".socode")).unwrap();
        assert_eq!(dir(project.path()), project.path().join(".socode"));
    }

    #[test]
    fn a_file_is_found_in_whichever_folder_has_it() {
        let project = tempfile::tempdir().unwrap();
        let p = project.path();
        std::fs::create_dir_all(p.join(".socode/api")).unwrap();
        std::fs::create_dir(p.join(".monocode")).unwrap();
        std::fs::write(p.join(".monocode/integrations.json"), "{}").unwrap();
        // The team's committed file stays where it is.
        assert_eq!(
            path(p, "integrations.json"),
            p.join(".monocode/integrations.json")
        );
        assert_eq!(path(p, "api"), p.join(".socode/api"));
        // A new file goes to the new folder.
        assert_eq!(path(p, "other.json"), p.join(".socode/other.json"));
    }
}
