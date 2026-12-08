//! What `project_scan` found in each project, kept for the footer's Actions
//! menu and the action dialogs. A scan reads files, so it runs off the UI
//! thread: when a project is opened, when the footer is drawn for a project
//! not scanned yet, and when an action dialog opens. Drawing only reads; a
//! dialog observes `Scans` to draw a new scan.
use crate::code_shell::context::{self, CodeEvent};
use gpui::{App, BorrowAppContext, Global, Task};
use monocode_core::{files::path_key, project_scan::Scan};
use std::{collections::HashMap, path::Path, sync::Arc};

/// The files that make a folder a Python project even when the scan names
/// no Python technology in it.
#[cfg_attr(test, allow(dead_code))]
const PYTHON_FILES: [&str; 6] = [
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements.txt",
    "manage.py",
    "pytest.ini",
];

/// One project's scan.
#[derive(Clone, Default)]
pub(crate) struct Found {
    pub scan: Arc<Scan>,
    /// Python is part of the project, so its test runner is worth choosing.
    pub python: bool,
    /// Set by a test; a refresh leaves it alone.
    #[cfg(test)]
    fixed: bool,
}

/// Every project's scan; observe it to hear of a new one.
#[derive(Default)]
pub(crate) struct Scans {
    found: HashMap<String, Found>,
    pending: HashMap<String, Task<()>>,
}
impl Global for Scans {}

pub(super) fn init(cx: &mut App) {
    cx.set_global(Scans::default());
    let events = context::events(cx);
    cx.subscribe(&events, |_, event, cx| {
        if let CodeEvent::ProjectOpened(project) = event {
            refresh(project, cx);
        }
    })
    .detach();
}

/// What the last scan of `project` found; nothing before the first is in.
pub(crate) fn found(project: &str, cx: &App) -> Option<Found> {
    (cx.try_global::<Scans>()?.found.get(&path_key(project))).cloned()
}

/// Scans `project` unless it has been scanned or is being scanned.
pub(crate) fn ensure(project: &str, cx: &mut App) {
    let key = path_key(project);
    let known = cx
        .try_global::<Scans>()
        .is_some_and(|scans| scans.found.contains_key(&key) || scans.pending.contains_key(&key));
    if !known {
        refresh(project, cx);
    }
}

/// Scans `project` again; what was found stays until the new scan is in.
pub(crate) fn refresh(project: &str, cx: &mut App) {
    if project.trim().is_empty() || !cx.has_global::<Scans>() {
        return;
    }
    let key = path_key(project);
    let scans = cx.global::<Scans>();
    #[cfg(test)]
    if scans.found.get(&key).is_some_and(|found| found.fixed) {
        return;
    }
    if scans.pending.contains_key(&key) {
        return;
    }
    let path = project.to_owned();
    let task_key = key.clone();
    let task = cx.spawn(async move |cx| {
        let found = cx
            .background_executor()
            .spawn(async move { scan(Path::new(&path)) })
            .await;
        // Observers of the global (the open dialogs) draw it again.
        cx.update(|cx| {
            cx.update_global::<Scans, _>(|scans, _| {
                scans.pending.remove(&task_key);
                #[cfg(test)]
                if scans.found.get(&task_key).is_some_and(|known| known.fixed) {
                    return;
                }
                scans.found.insert(task_key, found);
            })
        });
    });
    cx.global_mut::<Scans>().pending.insert(key, task);
}

/// Tests run background work on their own thread, and a scan reads the
/// user's shell files: they set what a project's scan found instead.
#[cfg(test)]
fn scan(_: &Path) -> Found {
    Found::default()
}

#[cfg(not(test))]
fn scan(project: &Path) -> Found {
    let home = std::env::var_os("HOME").map_or_else(|| project.to_path_buf(), Into::into);
    // The databases it finds are not listed here, so none are left out.
    let scan = monocode_core::project_scan::scan(project, &home, &[]);
    let python = super::actions::python_in(&scan)
        || PYTHON_FILES.iter().any(|file| project.join(file).is_file());
    Found {
        scan: Arc::new(scan),
        python,
    }
}

/// Puts a hand-made scan in place of what the project's files say.
#[cfg(test)]
pub(crate) fn set(project: &str, scan: Scan, python: bool, cx: &mut App) {
    cx.default_global::<Scans>();
    cx.update_global::<Scans, _>(|scans, _| {
        scans.pending.remove(&path_key(project));
        scans.found.insert(
            path_key(project),
            Found {
                scan: Arc::new(scan),
                python,
                fixed: true,
            },
        );
    });
}
