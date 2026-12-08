//! "Find actions in project…": every technology the scan found with the
//! suggestions the project has not saved yet, each with a checkbox (the
//! sure ones ticked), and the groups the scan suggests for them. Adding
//! saves the ticked ones as actions and makes the ticked groups.
use super::{
    actions,
    dialog::{DialogClosed, list_frame, list_row, tag, tech_icon},
    scan,
};
use crate::{code_shell::settings, modal, theme::*};
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, FontWeight, Role, SharedString, Window,
    div, prelude::*, px,
};
use monocode_core::{
    code::run::{RunGroup, StartOrder},
    project_scan::{Scan, Suggestion, Technology},
};
use std::collections::{HashMap, HashSet};

pub(crate) fn open(project: &str, window: &mut Window, cx: &mut App) {
    scan::refresh(project, cx);
    let project = project.to_owned();
    let dialog = cx.new(|cx| FindDialog::new(project, cx));
    crate::code_shell::with_shell(window, cx, |shell, window, cx| {
        shell.show_action_dialog(dialog, window, cx)
    });
}

/// A suggestion by its technology and name, which stay the same from one
/// scan to the next.
fn key(tech: &Technology, suggestion: &Suggestion) -> String {
    format!("{}/{}", tech.id, suggestion.name)
}

pub(crate) struct FindDialog {
    project: String,
    /// What the user changed; the rest is ticked when the scan is sure.
    ticks: HashMap<String, bool>,
    /// Suggested groups the user unticked, by name.
    skipped_groups: HashSet<String>,
    focus: FocusHandle,
    _scanned: gpui::Subscription,
}
impl EventEmitter<DialogClosed> for FindDialog {}
impl Focusable for FindDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FindDialog {
    pub(crate) fn new(project: String, cx: &mut Context<Self>) -> Self {
        Self {
            project,
            ticks: HashMap::new(),
            skipped_groups: HashSet::new(),
            focus: cx.focus_handle(),
            _scanned: cx.observe_global::<scan::Scans>(|_, cx| cx.notify()),
        }
    }

    fn scan(&self, cx: &App) -> Scan {
        scan::found(&self.project, cx).map_or_else(Scan::default, |found| (*found.scan).clone())
    }

    fn ticked(&self, tech: &Technology, suggestion: &Suggestion) -> bool {
        (self.ticks.get(&key(tech, suggestion)).copied()).unwrap_or(suggestion.sure)
    }

    /// The suggestions to add, in the scan's order.
    pub(crate) fn chosen(&self, cx: &App) -> Vec<Suggestion> {
        let scan = self.scan(cx);
        let runs = settings::runs(&self.project, cx);
        (actions::new_suggestions(&scan, &runs).into_iter())
            .filter(|(tech, suggestion)| self.ticked(tech, suggestion))
            .map(|(_, suggestion)| suggestion.clone())
            .collect()
    }

    pub(crate) fn toggle(
        &mut self,
        tech: &Technology,
        suggestion: &Suggestion,
        cx: &mut Context<Self>,
    ) {
        let on = self.ticked(tech, suggestion);
        self.ticks.insert(key(tech, suggestion), !on);
        cx.notify();
    }

    /// Saves the ticked suggestions as actions, then the ticked groups of
    /// them: a group of the same name gets the missing members.
    pub(crate) fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.chosen(cx);
        let scan = self.scan(cx);
        let mut runs = settings::runs(&self.project, cx);
        for suggestion in &chosen {
            runs.add(actions::from_suggestion(suggestion));
        }
        for suggested in &scan.groups {
            if self.skipped_groups.contains(&suggested.name) {
                continue;
            }
            // Only a group one of the new actions is in.
            let touches =
                (suggested.members.iter()).any(|name| chosen.iter().any(|s| s.name == *name));
            if !touches {
                continue;
            }
            let members: Vec<_> = (suggested.members.iter())
                .filter_map(|name| runs.configs.iter().find(|c| c.name == *name).cloned())
                .collect();
            let existing = (runs.groups.iter())
                .position(|group| group.name.eq_ignore_ascii_case(&suggested.name));
            let mut group = match existing {
                Some(at) => runs.groups[at].clone(),
                None => RunGroup {
                    order: StartOrder::Sequential,
                    ..RunGroup::named(&suggested.name)
                },
            };
            for config in &members {
                actions::join(&mut group, config);
            }
            match existing {
                Some(at) => runs.groups[at] = group,
                None => {
                    runs.add_group(group);
                }
            }
        }
        settings::save_runs(&self.project, runs, window, cx);
        cx.emit(DialogClosed);
    }
}

fn checkbox(on: bool) -> gpui::Div {
    div()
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
}

impl Render for FindDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scan = self.scan(cx);
        let runs = settings::runs(&self.project, cx);
        let fresh = actions::new_suggestions(&scan, &runs);
        let pending = scan::found(&self.project, cx).is_none();
        let name = std::path::Path::new(&self.project).file_name().map_or_else(
            || self.project.clone(),
            |n| n.to_string_lossy().into_owned(),
        );
        let mut sections: Vec<gpui::AnyElement> = Vec::new();
        let mut row_ix: usize = 0;
        for tech in &scan.technologies {
            let mine: Vec<&Suggestion> = (fresh.iter())
                .filter(|(t, _)| t.id == tech.id)
                .map(|(_, s)| *s)
                .collect();
            if mine.is_empty() {
                continue;
            }
            let head = div()
                .mt(px(4.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(tech_icon(&tech.icon, 16.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tech.name.clone()),
                )
                .when(!tech.folder.is_empty(), |d| {
                    d.child(tag(format!("{}/", tech.folder)))
                })
                .child(
                    div()
                        .ml_auto()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(content(0.45))
                        .child(tech.source.clone()),
                );
            let rows = mine.into_iter().map(|suggestion| {
                let on = self.ticked(tech, suggestion);
                let (t, s) = (tech.clone(), suggestion.clone());
                let ix = row_ix;
                row_ix += 1;
                list_row(
                    Some(checkbox(on).into_any_element()),
                    icon(actions::icon_of(&suggestion.icon), 15.)
                        .text_color(content(0.7))
                        .into_any_element(),
                    suggestion.name.clone(),
                    &suggestion.command,
                )
                .id(("find-suggestion", ix))
                .debug_selector(move || format!("find-suggestion-{ix}"))
                .role(Role::CheckBox)
                .aria_label(suggestion.name.clone())
                .aria_toggled(if on {
                    gpui::Toggled::True
                } else {
                    gpui::Toggled::False
                })
                .cursor_pointer()
                .hover(|st| st.bg(content(0.05)))
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(190.))
                        .text_size(px(11.5))
                        .text_color(content(0.45))
                        .child(suggestion.why.clone()),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(&t, &s, cx)))
            });
            sections.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(head)
                    .child(list_frame().children(rows))
                    .into_any_element(),
            );
        }
        let chosen = self.chosen(cx);
        let groups: Vec<gpui::AnyElement> = (scan.groups.iter().enumerate())
            .filter(|(_, group)| {
                (group.members.iter()).any(|name| chosen.iter().any(|s| s.name == *name))
            })
            .map(|(ix, group)| {
                let on = !self.skipped_groups.contains(&group.name);
                let name = group.name.clone();
                div()
                    .id(("find-group", ix))
                    .debug_selector(move || format!("find-group-{ix}"))
                    .role(Role::CheckBox)
                    .aria_label(group.name.clone())
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(10.))
                    .min_h(px(34.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(|st| st.bg(content(0.05)))
                    .child(checkbox(on))
                    .child(icon("queue-list", 15.).text_color(content(0.7)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .child(format!("Group \u{201c}{}\u{201d}", group.name)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .text_color(content(0.45))
                            .child(group.members.join(", ")),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.skipped_groups.remove(&name) {
                            this.skipped_groups.insert(name.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        let count = chosen.len();
        let add_label: SharedString = match count {
            1 => "Add 1 action".into(),
            n => format!("Add {n} actions").into(),
        };
        let empty = sections.is_empty();
        let height = window.viewport_size().height.as_f32();
        let width = 580f32.min(window.viewport_size().width.as_f32() - 24.);
        let weak = cx.weak_entity();
        let close = move |cx: &mut App| {
            let _ = weak.update(cx, |_, cx| cx.emit(DialogClosed));
        };
        let close_button = close.clone();
        let card = modal::card()
            .w(px(width))
            .flex()
            .flex_col()
            .max_h(px(height - 48.))
            .child(
                div()
                    .id("find-actions-dialog")
                    .debug_selector(|| "find-actions-dialog".into())
                    .role(Role::Dialog)
                    .aria_label("Actions found in the project")
                    .track_focus(&self.focus)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(20.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(modal::title(format!("Actions found in {name}")))
                    .child(modal::body(if pending {
                        "Reading the project's files\u{2026}"
                    } else if empty {
                        "Nothing new: every command the project's files describe is saved already."
                    } else {
                        "Read from the project's files. The ones you already have are left out."
                    }))
                    .children(sections)
                    .when(!groups.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .mt(px(4.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Groups"),
                                )
                                .child(list_frame().children(groups)),
                        )
                    }),
            )
            .child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .px(px(20.))
                    .pb(px(20.))
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        modal::ghost_button("find-actions-cancel", "Cancel")
                            .debug_selector(|| "find-actions-cancel".into())
                            .cursor_pointer()
                            .on_click(move |_, _, cx| close_button(cx)),
                    )
                    .child(
                        modal::disabled(
                            modal::primary_button("find-actions-add", add_label)
                                .debug_selector(|| "find-actions-add".into()),
                            count == 0,
                        )
                        .when(count > 0, |b| {
                            b.on_click(cx.listener(|this, _, window, cx| this.add(window, cx)))
                        }),
                    ),
            );
        modal::overlay("find-actions", card, move |_, cx| close(cx))
    }
}
