//! What each project is written in, for whatever shows or hides itself by
//! it: the settings pages a project's menu lists, the tools a project is
//! told are missing. `socode_core::code::languages` reads the folder; a
//! project corrects the answer here, one language at a time, and the
//! correction is kept with the project's other code settings.
use super::settings::{self, PageHost};
use gpui::{App, Window};
use socode_core::{
    code::languages::{self, Choices, Languages, ProjectLanguage},
    files::path_key,
};
use std::{
    collections::HashMap,
    path::Path,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

/// The key a project's choices are saved under, beside its pages' values.
pub(crate) const KEY: &str = "languages";

/// How long a look at a folder is trusted. A menu that opens twice in a
/// row does not read the disk twice; a project that gained a
/// `pyproject.toml` shows its Python pages a moment later.
const FRESH: Duration = Duration::from_secs(20);

static SEEN: LazyLock<Mutex<HashMap<String, (Languages, Instant)>>> = LazyLock::new(Mutex::default);

/// What the project's folder shows, as last looked at.
pub(crate) fn detected(project: &str) -> Languages {
    let key = path_key(project);
    let mut seen = SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    match seen.get(&key) {
        Some((found, at)) if at.elapsed() < FRESH => *found,
        _ => {
            let found = languages::detect(Path::new(project));
            seen.insert(key, (found, Instant::now()));
            found
        }
    }
}

/// Has the project's folder looked at again the next time it is asked about.
pub(crate) fn forget(project: &str) {
    let mut seen = SEEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    seen.remove(&path_key(project));
}

/// What the project said about itself, by `ProjectLanguage::id`.
pub(crate) fn choices(project: &str, cx: &App) -> Choices {
    settings::value(project, KEY, cx)
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// The languages the project counts as written in: what its folder shows,
/// as the project corrected it.
pub(crate) fn of(project: &str, cx: &App) -> Languages {
    detected(project).with(&choices(project, cx))
}

/// Has `language` count for the project or not, whatever its folder
/// shows. A choice that says what the folder says anyway is forgotten, so
/// the project follows its folder again.
pub(crate) fn choose(
    project: &str,
    language: ProjectLanguage,
    on: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let mut choices = choices(project, cx);
    match detected(project).contains(language) == on {
        true => choices.remove(language.id()),
        false => choices.insert(language.id().to_owned(), on),
    };
    let host = PageHost {
        project: project.to_owned(),
        page: KEY,
    };
    let value = (!choices.is_empty())
        .then(|| serde_json::to_value(&choices).ok())
        .flatten();
    host.save(value, window, cx);
}
