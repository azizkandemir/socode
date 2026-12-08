//! The onboarding's building blocks. Buttons, switches and segmented
//! controls are the app's own (`modal`, `settings::widgets`); the rest
//! follow the dialogs' and Settings' metrics: a hairline list card with
//! 13px rows, the small check box of the worktree dialog, and Settings'
//! section labels.
use crate::theme::*;
use gpui::{
    AnyElement, App, Div, ElementId, FontWeight, Role, SharedString, Stateful, Window, div,
    prelude::*, px,
};

/// A section's small uppercase heading, with an optional note on the right.
pub(super) fn section(label: &'static str, note: Option<SharedString>) -> Div {
    div()
        .mt(px(22.))
        .mb(px(8.))
        .flex()
        .items_center()
        .gap(px(8.))
        .text_size(px(10.))
        .line_height(px(15.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(content(0.4))
        .child(label.to_uppercase())
        .when_some(note, |d, note| {
            d.child(
                div()
                    .ml_auto()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::NORMAL)
                    .child(note),
            )
        })
}

/// The page's title and the line under it.
pub(super) fn heading(title: impl Into<SharedString>, lead: impl Into<SharedString>) -> Div {
    div()
        .child(
            div()
                .text_size(px(20.))
                .line_height(px(26.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(content(1.))
                .child(title.into()),
        )
        .child(
            div()
                .mt(px(4.))
                .mb(px(20.))
                .max_w(px(620.))
                .text_size(px(13.))
                .line_height(px(20.))
                .text_color(content(0.6))
                .child(lead.into()),
        )
}

/// A hairline card holding rows, as Settings' groups do.
pub(super) fn list() -> Div {
    div()
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded_xl()
        .border_1()
        .border_color(content(0.1))
        .bg(content(0.03))
}

/// One row of a [`list`]; rows after the first draw their top rule.
pub(super) fn row(id: impl Into<ElementId>, first: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(10.))
        .min_h(px(44.))
        .px(px(12.))
        .py(px(6.))
        .text_size(px(13.))
        .line_height(px(18.))
        .text_color(content(1.))
        .when(!first, |d| d.border_t_1().border_color(content(0.05)))
}

/// A row's text: its name and a quieter line under it.
pub(super) fn label(name: impl IntoElement, sub: Option<SharedString>, mono: bool) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .child(div().truncate().child(name))
        .when_some(sub, |d, sub| {
            // Paths and commands keep one line; prose wraps.
            d.child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(16.))
                    .text_color(content(0.45))
                    .when(mono, |d| d.truncate().font_family(crate::fonts::mono()))
                    .child(sub),
            )
        })
}

/// The muted help line under a section.
pub(super) fn help(text: impl Into<SharedString>) -> Div {
    div()
        .mt(px(8.))
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(content(0.45))
        .child(text.into())
}

/// The worktree dialog's 14px check box. Saved items show a dimmed tick
/// that cannot be cleared.
pub(super) fn check(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
    locked: bool,
    toggle: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .role(Role::CheckBox)
        .aria_label(label.into())
        .aria_toggled(if on {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
        .size(px(14.))
        .flex_shrink_0()
        .rounded(px(4.))
        .border_1()
        .border_color(content(if on { 0.9 } else { 0.35 }))
        .flex()
        .items_center()
        .justify_center()
        .when(on, |d| {
            d.bg(content(0.9))
                .child(icon("check", 10.).text_color(background_base()))
        })
        .when(locked, |d| d.opacity(0.45))
        .when(!locked, |d| {
            d.cursor_pointer().on_click(move |_, window, cx| {
                cx.stop_propagation();
                toggle(window, cx)
            })
        })
        .into_any_element()
}

/// A 15px radio button.
pub(super) fn radio(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
    pick: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .role(Role::RadioButton)
        .aria_label(label.into())
        .aria_selected(on)
        .size(px(15.))
        .flex_shrink_0()
        .rounded_full()
        .border_1()
        .border_color(content(if on { 0.92 } else { 0.3 }))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(on, |d| {
            d.child(div().size(px(7.)).rounded_full().bg(content(0.92)))
        })
        .on_click(move |_, window, cx| pick(window, cx))
        .into_any_element()
}

/// A provider's or a technology's small square tile.
pub(super) fn tile(child: impl IntoElement) -> Div {
    div()
        .size(px(22.))
        .flex_shrink_0()
        .rounded(px(6.))
        .bg(content(0.06))
        .flex()
        .items_center()
        .justify_center()
        .child(child)
}

/// A bundled file icon (`material-icons.json`'s key), drawn in color.
pub(super) fn tech_icon(key: &str, side: f32) -> AnyElement {
    gpui::img(format!("mi/{key}.svg"))
        .size(px(side))
        .flex_shrink_0()
        .into_any_element()
}

/// A row's state on the right: Saved, Ready, or what is missing.
pub(super) enum State {
    Saved,
    Ready,
    Missing(String),
}

pub(super) fn state(state: State) -> Stateful<Div> {
    let (glyph, text, color) = match state {
        State::Saved => (None, "Saved".to_owned(), content(0.5)),
        State::Ready => (Some("check-circle"), "Ready".to_owned(), ok_color()),
        State::Missing(text) => (Some("alert-circle"), text, warn_color()),
    };
    div()
        .id(SharedString::from(format!("onboard-state-{text}")))
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(5.))
        .px(px(6.))
        .py(px(2.))
        .rounded(px(6.))
        .text_size(px(11.5))
        .whitespace_nowrap()
        .text_color(color)
        .when_some(glyph, |d, glyph| {
            d.child(icon(glyph, 12.).text_color(color))
        })
        .child(text)
}

/// The green of a finished check, as the dialogs use it.
pub(super) fn ok_color() -> gpui::Hsla {
    gpui::rgb(0x4ade80).into()
}

/// The orange of a warning.
pub(super) fn warn_color() -> gpui::Hsla {
    gpui::rgb(0xf59e0b).into()
}

/// A tab of the Project setup step: a bordered pill, the current one
/// stronger.
pub(super) fn tab(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Tab)
        .aria_selected(on)
        .flex()
        .items_center()
        .gap(px(7.))
        .h(px(30.))
        .px(px(12.))
        .rounded(px(8.))
        .border_1()
        .text_size(px(13.))
        .cursor_pointer()
        .map(|d| {
            if on {
                d.border_color(content(0.3))
                    .bg(content(0.06))
                    .text_color(content(1.))
            } else {
                d.border_color(content(0.1))
                    .text_color(content(0.65))
                    .hover(|s| s.bg(content(0.04)))
            }
        })
}
