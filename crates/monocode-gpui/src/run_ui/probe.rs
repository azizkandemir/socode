//! What the self-test (`shell/code_selftest.rs`) reads of run in the
//! running app, and the one thing it saves as the action dialog does; only
//! in a build with the `selftest` feature.
use super::{chip, header, start};
use crate::{code_editor::DocumentInfo, code_shell::settings, popover::MenuItem};
use gpui::{App, Window};
use monocode_core::code::run::{RunConfig, RunId, RunInfo};
use std::path::Path;

/// Whether a run has an open dock tab.
pub(crate) fn has_tab(id: RunId, cx: &App) -> bool {
    start::tab_of(id, cx).is_some()
}

/// A run's row in the footer chip's list as `(title, detail)`.
pub(crate) fn chip_row(info: &RunInfo, cx: &App) -> (String, Option<String>) {
    let item = chip::item(info, cx);
    (
        item.title.to_string(),
        item.detail.map(|detail| detail.to_string()),
    )
}

/// The last sentence a start showed the user.
pub(crate) fn last_notice(cx: &App) -> Option<String> {
    start::last_notice(cx)
}

/// The header's run menu for a file as `(id, label, ticked)`.
pub(crate) fn header_menu(path: &Path, root: &Path, cx: &App) -> Vec<(String, String, bool)> {
    let doc = DocumentInfo::new(path, root);
    (header::menu(&doc, None, cx).iter())
        .filter_map(|item| match item {
            MenuItem::Action(action) => Some((
                action.id.to_string(),
                action.label.to_string(),
                action.checked,
            )),
            _ => None,
        })
        .collect()
}

/// The tooltips of the header's buttons for a file, as `(id, tooltip)`.
pub(crate) fn header_tooltips(path: &Path, root: &Path, cx: &App) -> Vec<(String, String)> {
    use crate::code_editor::HeaderProvider;
    let doc = DocumentInfo::new(path, root);
    (header::RunHeader::default().actions(&doc, cx).iter())
        .map(|action| (action.id.to_string(), action.tooltip.to_string()))
        .collect()
}

/// Adds an action as the action dialog saves one, and returns its id.
pub(crate) fn add_configuration(
    project: &str,
    name: &str,
    command: &str,
    window: &mut Window,
    cx: &mut App,
) -> Option<String> {
    let mut runs = settings::runs(project, cx);
    let id = runs.add(RunConfig {
        name: name.to_owned(),
        command: command.to_owned(),
        icon: "test-tube".into(),
        shell: true,
        ..RunConfig::default()
    });
    settings::save_runs(project, runs, window, cx);
    Some(id)
}
