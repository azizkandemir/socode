//! Shared variable tree state, row construction and row rendering reused by
//! the Variables column, expandable console evaluation results, the Evaluate
//! Expression dialog and Watch Expressions.
use super::Tip;
use crate::{right_panel::icon_action, theme::*};
use gpui::{
    AnyElement, App, ClipboardItem, ElementId, FontWeight, MouseButton, MouseDownEvent, Pixels,
    Point, SharedString, Window, div, prelude::*, px, rgb,
};
use socode_core::code::dap::{Evaluation, Page, Refresh, Session, SessionId, Variable};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};

/// The children of a large sequence are fetched and listed this many at a time.
pub(super) const PAGE_SIZE: u64 = 100;
/// Bounds expansion depth so cyclic or deeply nested graphs never recurse forever.
pub(super) const MAX_DEPTH: usize = 32;
pub(super) const ROW_HEIGHT: f32 = 22.;
pub(super) const INDENT: f32 = 14.;

/// Names from a root down to a variable: what stays the same across stops,
/// so that what was open stays open while stepping.
pub(super) type VarPath = Vec<SharedString>;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum VarKind {
    Scope,
    Variable,
    /// Lists the next page of a large sequence when pressed.
    More,
    Loading,
    /// Fetching children failed, or a cycle / depth limit was hit.
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct VarRow {
    pub kind: VarKind,
    pub depth: usize,
    pub path: VarPath,
    pub name: SharedString,
    pub value: SharedString,
    pub type_name: Option<SharedString>,
    pub expandable: bool,
    pub expanded: bool,
    /// The reference whose child this is, for assigning to it (`0` when not editable).
    pub parent: i64,
    /// The variable's own reference (`0` for leaves or expired results).
    pub variables_reference: i64,
    /// The expression that reaches this value from the frame, if known.
    pub evaluate_name: Option<SharedString>,
}

pub(super) enum ChildFetch {
    Loaded(Vec<Variable>),
    Error(String),
    Loading,
}

/// Expansion, paging and in-flight request state for one variable tree.
#[derive(Default)]
pub(super) struct VarTree {
    /// Paths whose open state differs from their default.
    pub(super) toggled: HashSet<VarPath>,
    /// Extra pages listed for a large sequence.
    pub(super) pages: HashMap<VarPath, u64>,
    /// Lists asked of the adapter since the last stop, to ask once.
    pub(super) requested: HashSet<(SessionId, i64, Option<Page>)>,
}

impl VarTree {
    pub(super) fn toggle(&mut self, path: &VarPath) {
        if !self.toggled.remove(path) {
            self.toggled.insert(path.clone());
        }
    }

    pub(super) fn show_more(&mut self, path: &VarPath) {
        *self.pages.entry(path.clone()).or_default() += 1;
    }

    pub(super) fn is_toggled(&self, path: &VarPath) -> bool {
        self.toggled.contains(path)
    }

    pub(super) fn clear_requests(&mut self) {
        self.requested.clear();
    }

    pub(super) fn invalidate_reference(&mut self, session: &Session, reference: i64) {
        let id = session.id();
        self.requested.retain(|(session_id, known, page)| {
            *session_id != id
                || *known != reference
                || session.cached_variables(reference, *page).is_some()
                || session.cached_variable_error(reference, *page).is_some()
        });
    }

    /// Removes expansion and paging state for a root prefix (e.g. a removed watch).
    pub(super) fn remove_prefix(&mut self, root: &str) {
        self.toggled
            .retain(|path| path.first().map(SharedString::as_ref) != Some(root));
        self.pages
            .retain(|path, _| path.first().map(SharedString::as_ref) != Some(root));
    }

    /// The cached list or error, or a background request for it.
    pub(super) fn children_of(
        &mut self,
        session: &Arc<Session>,
        reference: i64,
        page: Option<Page>,
    ) -> ChildFetch {
        if let Some(cached) = session.cached_variables(reference, page) {
            return ChildFetch::Loaded(cached);
        }
        if let Some(error) = session.cached_variable_error(reference, page) {
            return ChildFetch::Error(error);
        }
        if self.requested.insert((session.id(), reference, page)) {
            session.refresh(Refresh::Variables(reference, page));
        }
        ChildFetch::Loading
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_children(
        &mut self,
        session: &Arc<Session>,
        reference: i64,
        indexed: Option<u64>,
        path: &VarPath,
        depth: usize,
        ancestors: &mut HashSet<i64>,
        rows: &mut Vec<VarRow>,
    ) {
        let filler = |kind: VarKind, name: String| VarRow {
            kind,
            depth,
            path: path.clone(),
            name: name.into(),
            value: "".into(),
            type_name: None,
            expandable: false,
            expanded: false,
            parent: reference,
            variables_reference: 0,
            evaluate_name: None,
        };
        if depth >= MAX_DEPTH {
            rows.push(filler(
                VarKind::Error,
                "Maximum nesting depth reached.".into(),
            ));
            return;
        }
        if reference <= 0 {
            return;
        }
        if !ancestors.insert(reference) {
            rows.push(filler(VarKind::Error, "Circular reference.".into()));
            return;
        }
        let total = indexed.filter(|count| *count > PAGE_SIZE);
        let pages = match total {
            Some(_) => 1 + self.pages.get(path).copied().unwrap_or(0),
            None => 1,
        };
        let mut finished = true;
        for index in 0..pages {
            let page = total.map(|_| Page {
                start: index * PAGE_SIZE,
                count: PAGE_SIZE,
            });
            if total.is_some_and(|total| index * PAGE_SIZE >= total) {
                break;
            }
            let variables = match self.children_of(session, reference, page) {
                ChildFetch::Loaded(variables) => variables,
                ChildFetch::Loading => {
                    rows.push(filler(VarKind::Loading, "Loading…".into()));
                    finished = false;
                    break;
                }
                ChildFetch::Error(message) => {
                    rows.push(filler(VarKind::Error, message));
                    finished = false;
                    break;
                }
            };
            for variable in variables {
                let mut child = path.clone();
                child.push(variable.name.clone().into());
                let expandable = variable.variables_reference > 0;
                let expanded = expandable && self.toggled.contains(&child);
                rows.push(VarRow {
                    kind: VarKind::Variable,
                    depth,
                    name: variable.name.into(),
                    value: variable.value.into(),
                    type_name: variable.type_name.map(Into::into),
                    expandable,
                    expanded,
                    parent: reference,
                    variables_reference: variable.variables_reference,
                    evaluate_name: variable.evaluate_name.map(Into::into),
                    path: child.clone(),
                });
                if expanded {
                    self.push_children(
                        session,
                        variable.variables_reference,
                        variable.indexed_children,
                        &child,
                        depth + 1,
                        ancestors,
                        rows,
                    );
                }
            }
        }
        if finished
            && let Some(total) = total
            && pages * PAGE_SIZE < total
        {
            rows.push(filler(
                VarKind::More,
                format!("Show more ({} of {total})", pages * PAGE_SIZE),
            ));
        }
        ancestors.remove(&reference);
    }

    /// Appends an evaluation result as a root row and, when expanded and live,
    /// its lazily loaded descendants.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_evaluation(
        &mut self,
        session: Option<&Arc<Session>>,
        live: bool,
        root_key: SharedString,
        label: SharedString,
        evaluation: &Evaluation,
        default_expanded: bool,
        depth: usize,
        rows: &mut Vec<VarRow>,
    ) {
        let path: VarPath = vec![root_key];
        let expandable = live && session.is_some() && evaluation.is_expandable();
        let expanded = expandable && (self.toggled.contains(&path) != default_expanded);
        rows.push(VarRow {
            kind: VarKind::Variable,
            depth,
            path: path.clone(),
            name: label,
            value: evaluation.result.clone().into(),
            type_name: evaluation.type_name.clone().map(Into::into),
            expandable,
            expanded,
            parent: 0,
            variables_reference: if live {
                evaluation.variables_reference
            } else {
                0
            },
            evaluate_name: None,
        });
        if expanded && let Some(session) = session {
            let mut ancestors = HashSet::new();
            self.push_children(
                session,
                evaluation.variables_reference,
                evaluation.indexed_children,
                &path,
                depth + 1,
                &mut ancestors,
                rows,
            );
        }
    }
}

pub(super) type PathAction = Rc<dyn Fn(VarPath, &mut Window, &mut App)>;
pub(super) type RowMenuAction = Rc<dyn Fn(VarRow, Point<Pixels>, &mut Window, &mut App)>;

/// Renders a single row of any variable tree (Variables panel, console result,
/// Evaluate Expression dialog, or Watch).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_row(
    id_prefix: &'static str,
    ix: usize,
    data: &VarRow,
    on_toggle: PathAction,
    on_more: PathAction,
    on_context_menu: Option<RowMenuAction>,
    value_slot: Option<AnyElement>,
    extra_actions: Vec<AnyElement>,
    expired: bool,
) -> AnyElement {
    let path = data.path.clone();
    let indent = px(8. + data.depth as f32 * INDENT);
    let arrow = |open: bool| {
        icon(
            if open {
                "chevron-down"
            } else {
                "chevron-right"
            },
            12.,
        )
    };
    let base_row = |id: (&'static str, usize), clickable: bool| {
        div()
            .id(id)
            .h(px(ROW_HEIGHT))
            .w_full()
            .px_2()
            .flex()
            .items_center()
            .gap(px(6.))
            .whitespace_nowrap()
            .when(clickable, |row| row.cursor_pointer())
            .hover(|style| style.bg(content(0.05)))
    };

    match data.kind {
        VarKind::Loading => base_row((id_prefix, ix), false)
            .pl(indent + px(18.))
            .text_color(content(0.4))
            .child(data.name.clone())
            .into_any_element(),
        VarKind::Error => base_row((id_prefix, ix), false)
            .pl(indent + px(18.))
            .text_color(rgb(0xf87171))
            .child(data.name.clone())
            .into_any_element(),
        VarKind::More => base_row((id_prefix, ix), true)
            .pl(indent + px(18.))
            .text_color(accent_color())
            .child(data.name.clone())
            .on_click(move |_, window, cx| on_more(path.clone(), window, cx))
            .into_any_element(),
        VarKind::Scope => base_row((id_prefix, ix), true)
            .pl(indent)
            .child(arrow(data.expanded))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(content(0.7))
                    .child(data.name.clone()),
            )
            .on_click(move |_, window, cx| on_toggle(path.clone(), window, cx))
            .into_any_element(),
        VarKind::Variable => {
            let group_name: SharedString = format!("{id_prefix}-group-{ix}").into();
            let copied = data.value.clone();
            let expandable = data.expandable;
            let has_name = !data.name.is_empty();
            base_row((id_prefix, ix), expandable)
                .group(group_name.clone())
                .pl(indent)
                .font_family("monospace")
                .child(match expandable {
                    true => arrow(data.expanded).into_any_element(),
                    false => div().w(px(12.)).flex_shrink_0().into_any_element(),
                })
                .when(has_name, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(0x7dd3fc))
                            .child(data.name.clone()),
                    )
                })
                .child(match value_slot {
                    Some(slot) => slot,
                    None => div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(if expired {
                            content(0.55)
                        } else {
                            content(0.85)
                        })
                        .child(data.value.clone())
                        .into_any_element(),
                })
                .children(data.type_name.clone().map(|type_name| {
                    div()
                        .flex_shrink_0()
                        .max_w(px(120.))
                        .truncate()
                        .text_color(content(0.4))
                        .child(type_name)
                }))
                .when(expired && data.depth == 0, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.))
                            .text_color(content(0.35))
                            .child("(expired)"),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .invisible()
                        .group_hover(group_name, |style| style.visible())
                        .child(
                            icon_action(
                                ElementId::from((
                                    SharedString::from(format!("{id_prefix}-copy")),
                                    ix,
                                )),
                                "Copy value",
                                "copy",
                                true,
                            )
                            .tooltip(|_, cx| cx.new(|_| Tip("Copy value".into())).into())
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    copied.to_string(),
                                ));
                            }),
                        )
                        .children(extra_actions),
                )
                .when(expandable, |row| {
                    row.on_click(move |_, window, cx| on_toggle(path.clone(), window, cx))
                })
                .when_some(on_context_menu, |row, menu| {
                    let data = data.clone();
                    row.on_mouse_down(
                        MouseButton::Right,
                        move |event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            menu(data.clone(), event.position, window, cx);
                        },
                    )
                })
                .into_any_element()
        }
    }
}
