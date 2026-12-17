//! Scratch files: throwaway files of any language kept in the app's data
//! folder (`scratches/`), outside every project, and the folder each of
//! them runs in (`scratches.json` beside it).
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub const DIR: &str = "scratches";
pub const SETTINGS_FILE: &str = "scratches.json";
/// A new scratch is `scratch.py`, then `scratch_1.py`, `scratch_2.py`…
pub const STEM: &str = "scratch";

/// The languages offered first for a new scratch, by their id in
/// [`crate::notes::LANGUAGES`].
pub const COMMON_LANGUAGES: [&str; 8] = [
    "python",
    "json",
    "sql",
    "javascript",
    "typescript",
    "bash",
    "markdown",
    "plain",
];

pub fn dir(data_dir: &Path) -> PathBuf {
    data_dir.join(DIR)
}

/// Creates an empty scratch with `extension` in `dir`, making the folder if
/// it is not there, and returns its path.
pub fn create(dir: &Path, extension: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let extension = extension.trim_start_matches('.');
    for number in 0..10_000 {
        let stem = match number {
            0 => STEM.to_owned(),
            n => format!("{STEM}_{n}"),
        };
        let name = match extension.is_empty() {
            true => stem,
            false => format!("{stem}.{extension}"),
        };
        let path = dir.join(name);
        match std::fs::File::create_new(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
    }
    Err("Too many scratch files.".into())
}

/// A scratch's path below the scratch folder, with `/` between its parts:
/// the name the settings know it by.
fn key(path: &Path, dir: &Path) -> Option<String> {
    let inside = path.strip_prefix(dir).ok()?;
    let parts: Vec<String> = (inside.components())
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// The Scratches tab is in the right panel.
    pub show_tab: bool,
    /// The folder each scratch runs in, by its path below the scratch
    /// folder: its working directory, and where its interpreter and virtual
    /// environment are looked for. A scratch without one runs in the
    /// project of the pane it is open in.
    pub run_roots: BTreeMap<String, String>,
}

impl Settings {
    pub fn run_root(&self, path: &Path, dir: &Path) -> Option<&str> {
        self.run_roots.get(&key(path, dir)?).map(String::as_str)
    }

    /// Gives the scratch a folder to run in, or takes it back with `None`.
    pub fn set_run_root(&mut self, path: &Path, dir: &Path, folder: Option<String>) {
        let Some(key) = key(path, dir) else {
            return;
        };
        match folder {
            Some(folder) => self.run_roots.insert(key, folder),
            None => self.run_roots.remove(&key),
        };
    }

    /// Forgets the folders of scratches that are gone.
    pub fn prune(&mut self, dir: &Path) {
        self.run_roots.retain(|key, _| dir.join(key).is_file());
    }
}

fn settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SETTINGS_FILE)
}

/// The saved settings; the defaults when there are none or they do not parse.
pub fn load_settings(data_dir: &Path) -> Settings {
    std::fs::read_to_string(settings_path(data_dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save_settings(data_dir: &Path, settings: &Settings) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|error| error.to_string())?;
    let text = serde_json::to_string_pretty(settings).map_err(|error| error.to_string())?;
    std::fs::write(settings_path(data_dir), text).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_scratches_are_numbered_per_extension() {
        let data = tempfile::tempdir().unwrap();
        let dir = dir(data.path());
        let name = |path: PathBuf| path.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name(create(&dir, "py").unwrap()), "scratch.py");
        assert_eq!(name(create(&dir, "py").unwrap()), "scratch_1.py");
        assert_eq!(name(create(&dir, ".json").unwrap()), "scratch.json");
        assert_eq!(name(create(&dir, "py").unwrap()), "scratch_2.py");
        assert_eq!(name(create(&dir, "").unwrap()), "scratch");
    }

    #[test]
    fn each_scratch_keeps_its_own_run_root_until_it_is_gone() {
        let data = tempfile::tempdir().unwrap();
        let dir = dir(data.path());
        assert_eq!(load_settings(data.path()), Settings::default());
        let first = create(&dir, "py").unwrap();
        let second = create(&dir, "py").unwrap();
        let mut settings = Settings {
            show_tab: true,
            ..Settings::default()
        };
        settings.set_run_root(&first, &dir, Some("/work/api".into()));
        assert_eq!(settings.run_root(&first, &dir), Some("/work/api"));
        assert_eq!(settings.run_root(&second, &dir), None);
        assert_eq!(settings.run_root(&data.path().join("other.py"), &dir), None);
        assert_eq!(settings.run_root(&dir, &dir), None);
        save_settings(data.path(), &settings).unwrap();
        assert_eq!(load_settings(data.path()), settings);

        settings.set_run_root(&second, &dir, Some("/work/web".into()));
        settings.set_run_root(&first, &dir, None);
        assert_eq!(settings.run_root(&first, &dir), None);
        std::fs::remove_file(&second).unwrap();
        settings.prune(&dir);
        assert!(settings.run_roots.is_empty());

        std::fs::write(data.path().join(SETTINGS_FILE), "{").unwrap();
        assert_eq!(load_settings(data.path()), Settings::default());
    }

    #[test]
    fn the_common_languages_are_known() {
        for id in COMMON_LANGUAGES {
            assert_eq!(crate::notes::language(id).id, id);
        }
    }
}
