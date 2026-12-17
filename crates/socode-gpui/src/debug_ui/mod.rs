//! Debug in the interface: breakpoints in the gutter and the debug dock tab
//! over the sessions agents and the user share (docs/native/code.md §5).
//! The debugger itself is `socode_core::code::dap`; everything here reads
//! its shared instances (`services().dap()`, `services().breakpoints()`)
//! and draws through the shell's and the editor's extension points.
use gpui::{App, Context, IntoElement, Render, SharedString, Window, div, prelude::*, px};

mod breakpoints;
mod columns;
mod evaluate_dialog;
mod hover;
mod keys;
mod launch;
mod model;
#[cfg(feature = "selftest")]
pub(crate) mod probe;
mod sessions;
mod tab;
mod toolbar;
mod tree;
mod values;
mod watches;

#[cfg(test)]
mod real_tests;
#[cfg(test)]
mod tests;

pub(crate) use keys::EvaluateExpression;

/// Whether `project` currently has a paused debug session the user can evaluate in.
pub(crate) fn has_paused_session(project: &str, cx: &App) -> bool {
    sessions::paused_for_project(project, cx).is_some()
}

pub(crate) fn init(cx: &mut App) {
    breakpoints::init(cx);
    watches::init(cx);
    sessions::init(cx);
    toolbar::init(cx);
    launch::init(cx);
    // After code insight's registration, whose hover this one wraps.
    hover::init(cx);
    keys::init(cx);
}

/// A button's tooltip, as the rest of the chrome draws them.
struct Tip(SharedString);
impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(crate::theme::pane_fill())
            .border_1()
            .border_color(crate::theme::content(0.15))
            .text_size(px(12.))
            .text_color(crate::theme::content(1.))
            .child(self.0.clone())
    }
}
