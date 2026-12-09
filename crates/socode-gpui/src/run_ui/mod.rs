//! Run in the interface (docs/native/code.md §3 and §6): the file header's
//! Run and Debug buttons, the gutter's run markers, runs in dock tabs kept
//! in step with the core's registry, the footer's chip for running work,
//! the footer's Actions button with its menu and dialogs (the project's
//! actions and groups, and what the project scan found), and the `Run:`
//! commands of quick open. Everything is attached through the shell's and
//! the editor's extension points; `start` is the one way a run begins.
pub(crate) mod actions;
mod chip;
mod commands;
pub(crate) mod dialog;
pub(crate) mod find;
pub(crate) mod footer;
mod groups;
mod gutter;
mod header;
mod output;
#[cfg(feature = "selftest")]
pub(crate) mod probe;
pub(crate) mod scan;
mod start;
mod targets;
#[cfg(test)]
mod tests;

use crate::code_editor;
use gpui::{App, Entity, Global};
use gutter::Marks;
use std::rc::Rc;

// What other features start runs through. The agents' tools are to call
// `start_for_agent`; nothing outside this module calls any of it yet.
#[allow(unused_imports)]
pub(crate) use start::{
    Outcome, debug, rerun_last, start, start_for_agent, start_for_plugin, stop,
};

/// The gutter's run markers, which the action dialog refreshes when the
/// project's test runner changes.
struct RunMarks(Entity<Marks>);
impl Global for RunMarks {}

/// What was installed on the editors, for the tests to ask directly.
#[cfg(test)]
struct Installed {
    marks: Entity<Marks>,
    header: Rc<header::RunHeader>,
}
#[cfg(test)]
impl Global for Installed {}

#[cfg(test)]
fn test_marks(cx: &App) -> Entity<Marks> {
    cx.global::<Installed>().marks.clone()
}

#[cfg(test)]
fn test_header(cx: &App) -> Rc<header::RunHeader> {
    cx.global::<Installed>().header.clone()
}

pub(crate) use targets::core_runnable;

pub(crate) fn init(cx: &mut App) {
    // A project going to sleep takes its runs with it, the ones an agent
    // started without a tab included.
    let events = crate::code_shell::context::events(cx);
    cx.subscribe(&events, |_, event, cx| {
        if let crate::code_shell::context::CodeEvent::ProjectSlept(project) = event {
            let key = socode_core::files::path_key(project);
            for info in socode_core::code::services::services().runs().list() {
                let here =
                    socode_core::files::path_key(&chip::checkout_of(&info, cx).project) == key;
                if info.state.is_running() && here {
                    start::stop(info.id);
                }
            }
        }
    })
    .detach();
    targets::init(cx);
    start::init(cx);
    groups::init(cx);
    header::init(cx);
    commands::init(cx);
    scan::init(cx);
    let hub = code_editor::hub(cx);
    let marks = gutter::marks(hub, cx);
    cx.set_global(RunMarks(marks.clone()));
    let header = Rc::new(header::RunHeader::default());
    #[cfg(test)]
    cx.set_global(Installed {
        marks: marks.clone(),
        header: header.clone(),
    });
    let markers = Rc::new(gutter::RunMarkers(marks));
    code_editor::register(cx, move |doc, providers, _| {
        providers.header.push(header.clone());
        if doc
            .language
            .is_some_and(code_editor::symbols::has_runnables)
        {
            providers.run_markers = Some(markers.clone());
        }
    });
}
