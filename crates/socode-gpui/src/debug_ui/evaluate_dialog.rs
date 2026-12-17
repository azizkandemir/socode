//! Dedicated Evaluate Expression dialog: opens while paused (`Option+F8` on
//! macOS, `Alt+F8` on Windows/Linux, or from the debug toolbar / command
//! palette), prefills from the editor's selection without evaluating on open,
//! shares expression history with the session, and reuses the shared `VarTree`
//! for structured results.
use super::{
    Tip,
    model::Model,
    tree::{self, VarPath, VarRow, VarTree},
};
use crate::{
    code_shell::{self, context},
    editor_analysis::Analysis,
    input::{self, Input},
    modal,
    popover::{Anchor, Menu, MenuAction, MenuEvent, MenuItem, menu_popover},
    right_panel::icon_action,
    run_ui::dialog::DialogClosed,
    theme::*,
};
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, KeyDownEvent, Pixels, Point, Role, ScrollStrategy, SharedString, Subscription,
    UniformListScrollHandle, Window, div, prelude::*, px, rgb, uniform_list,
};
use socode_core::code::dap::{
    EvaluateContext, Evaluation, JsonAvailability, JsonRepresentation, SessionId,
    evaluation_to_json_at_epoch, json_preview_availability, looks_truncated,
};
use std::{
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

const DIALOG_WIDTH: f32 = 640.;
const RESULT_HEIGHT: f32 = 260.;

/// Which representation of an evaluation result is currently shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResultView {
    Tree,
    Json,
    Raw,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum JsonState {
    /// Eligible plain container whose children are fetched only if JSON is opened.
    Idle,
    Loading,
    Ready(JsonRepresentation),
}

struct RowContextMenu {
    menu: Entity<Menu>,
    position: Point<Pixels>,
    _events: Subscription,
}

/// Tree-sitter JSON syntax highlighting using the editor's existing grammar.
fn highlight_json(text: &str) -> Analysis {
    let session = Mutex::new(None);
    let mut analysis =
        crate::editor_syntax::analyze(&session, "result.json", text, None).unwrap_or_default();
    analysis.folds.clear();
    analysis.changes.clear();
    analysis.diagnostics.clear();
    analysis.hints.clear();
    analysis
}

pub(super) fn shortcut_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Option+F8"
    } else {
        "Alt+F8"
    }
}

fn eval_shortcut_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd+Enter"
    } else {
        "Ctrl+Enter"
    }
}

/// The focused file editor's selected text, or the expression under the caret
/// when there is no selection. Preserves newlines and indentation verbatim.
pub(super) fn selected_editor_text(cx: &App) -> Option<String> {
    let file = context::focused_file(cx)?;
    let editor = file.editor.upgrade()?;
    let input = editor.read(cx).input.read(cx);
    let range = input.selection_range();
    if !range.is_empty() {
        let text = input.content[range].to_owned();
        return (!text.trim().is_empty()).then_some(text);
    }
    let expr = super::values::expression_at(&input.content, input.caret())?;
    Some(input.content[expr].to_owned())
}

/// Opens the Evaluate Expression dialog for `model` in the shell's modal layer.
pub(super) fn open(model: Entity<Model>, window: &mut Window, cx: &mut App) {
    let prefill = selected_editor_text(cx);
    let dialog = cx.new(|cx| EvaluateDialog::new(model, prefill, window, cx));
    code_shell::with_shell(window, cx, |shell, window, cx| {
        shell.show_action_dialog(dialog, window, cx)
    });
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum DialogOutcome {
    Value {
        expression: SharedString,
        session: SessionId,
        stop_epoch: u64,
        frame: Option<i64>,
        evaluation: Evaluation,
    },
    Error {
        expression: SharedString,
        message: SharedString,
    },
    Discarded {
        expression: SharedString,
        reason: SharedString,
    },
}

pub(crate) struct EvaluateDialog {
    model: Entity<Model>,
    input: Entity<Input>,
    json_viewer: Entity<Input>,
    raw_viewer: Entity<Input>,
    recalled: Option<usize>,
    evaluating: bool,
    request_id: u64,
    outcome: Option<DialogOutcome>,
    view: ResultView,
    json_state: Option<JsonState>,
    json_cancel: Option<Arc<AtomicBool>>,
    /// True when `json_state` was temporarily marked expired due to leaving the
    /// result's frame or session; returning within the same stop restores `Idle`.
    json_expired_by_context: bool,
    tree: VarTree,
    rows: Rc<Vec<VarRow>>,
    scroll: UniformListScrollHandle,
    last_invalidated: u64,
    context_menu: Option<RowContextMenu>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DialogClosed> for EvaluateDialog {}
impl Focusable for EvaluateDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}
impl Drop for EvaluateDialog {
    fn drop(&mut self) {
        self.cancel_json_walk();
    }
}

impl EvaluateDialog {
    pub(super) fn new(
        model: Entity<Model>,
        prefill: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = if cfg!(target_os = "macos") {
            "Expression to evaluate (Cmd+Enter to evaluate, Enter for newline)"
        } else {
            "Expression to evaluate (Ctrl+Enter to evaluate, Enter for newline)"
        };
        let input = cx.new(|cx| {
            let mut field = Input::action_lines("Expression", placeholder, cx);
            field.set_font_size(12.5);
            field.set_line_height(19.);
            field.set_min_height(56.);
            field.set_max_height(140.);
            if let Some(text) = prefill {
                field.set_text(text, cx);
            }
            field
        });
        let json_viewer = cx.new(|cx| {
            let mut viewer = Input::editor(cx);
            viewer.set_read_only(true);
            viewer.set_editor_path("result.json".into());
            viewer
        });
        let raw_viewer = cx.new(|cx| {
            let mut viewer = Input::editor(cx);
            viewer.set_read_only(true);
            viewer.set_editor_path("result.txt".into());
            viewer
        });
        window.focus(&input.focus_handle(cx), cx);
        let last_invalidated = model.read(cx).variables_invalidated;
        let subscriptions = vec![
            cx.observe(&model, |this, model, cx| {
                let invalidated = model.read(cx).variables_invalidated;
                if invalidated != this.last_invalidated {
                    this.last_invalidated = invalidated;
                    this.tree.clear_requests();
                }
                if !this.outcome_matches_current(cx) {
                    this.cancel_json_walk();
                    if matches!(this.json_state, Some(JsonState::Idle | JsonState::Loading)) {
                        this.json_expired_by_context = true;
                        this.json_state = Some(JsonState::Ready(JsonRepresentation::Unavailable {
                            reason: "Result expired because the selected frame or stop changed."
                                .into(),
                        }));
                    }
                } else if this.json_expired_by_context {
                    this.json_expired_by_context = false;
                    this.json_state = Some(JsonState::Idle);
                    if this.view == ResultView::Json
                        && matches!(
                            &this.outcome,
                            Some(DialogOutcome::Value { evaluation, .. }) if evaluation.is_expandable()
                        )
                    {
                        this.view = ResultView::Tree;
                    }
                }
                this.rebuild_rows(cx);
                cx.notify();
            }),
            cx.subscribe(&input, |this, _, _: &input::Submitted, cx| {
                this.evaluate(cx);
            }),
            cx.subscribe(&input, |this, _, _: &input::Changed, cx| {
                let matches_recalled = this.recalled.is_some_and(|ix| {
                    this.model
                        .read(cx)
                        .history
                        .get(ix)
                        .is_some_and(|entry| entry == this.input.read(cx).content.as_ref())
                });
                if !matches_recalled {
                    this.recalled = None;
                }
                cx.notify();
            }),
        ];
        Self {
            model,
            input,
            json_viewer,
            raw_viewer,
            recalled: None,
            evaluating: false,
            request_id: 0,
            outcome: None,
            view: ResultView::Tree,
            json_state: None,
            json_cancel: None,
            json_expired_by_context: false,
            tree: VarTree::default(),
            rows: Rc::default(),
            scroll: UniformListScrollHandle::new(),
            last_invalidated,
            context_menu: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    pub(super) fn expression(&self, cx: &App) -> String {
        self.input.read(cx).content.to_string()
    }

    #[cfg(test)]
    pub(super) fn set_expression(&mut self, text: String, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.set_text(text, cx));
        cx.notify();
    }

    pub(super) fn evaluate(&mut self, cx: &mut Context<Self>) {
        let raw = self.expression(cx);
        if raw.trim().is_empty() || !self.model.read(cx).can_evaluate() {
            return;
        }
        let (session, session_id, stop_epoch, frame) = self.model.update(cx, |model, _| {
            model.record_history(&raw);
            let session = model.selected();
            let id = session.id();
            let epoch = session.stop_epoch();
            let frame = model.selected_frame_id();
            (session, id, epoch, frame)
        });
        self.recalled = None;
        self.evaluating = true;
        self.context_menu = None;
        self.cancel_json_walk();
        self.request_id += 1;
        let request_id = self.request_id;
        let asked_expr = raw.clone();
        let eval_session = session.clone();
        let asked = cx.background_executor().spawn(async move {
            let evaluation = eval_session.evaluate(&raw, frame, EvaluateContext::Repl)?;
            let preview = json_preview_availability(&evaluation);
            let analysis = match &preview {
                JsonAvailability::Ready(JsonRepresentation::Available { text, .. }) => {
                    Some(highlight_json(text))
                }
                _ => None,
            };
            Ok::<_, socode_core::code::dap::DapError>((evaluation, preview, analysis))
        });
        cx.spawn(async move |this, cx| {
            let answer = asked.await;
            let _ = this.update(cx, |this, cx| {
                if this.request_id != request_id {
                    return;
                }
                this.cancel_json_walk();
                this.json_expired_by_context = false;
                this.evaluating = false;
                let still_matches = this.model.read_with(cx, |model, _| {
                    let current = model.selected();
                    current.id() == session_id
                        && model.selected_frame_id() == frame
                        && current.state().stop().is_some()
                        && current.stop_epoch() == stop_epoch
                });
                if !still_matches {
                    this.tree = VarTree::default();
                    this.json_state = None;
                    this.raw_viewer.update(cx, |viewer, cx| {
                        viewer.set_text(String::new(), cx);
                        viewer.set_editor_analysis(Analysis::default(), cx);
                    });
                    this.json_viewer.update(cx, |viewer, cx| {
                        viewer.set_text(String::new(), cx);
                        viewer.set_editor_analysis(Analysis::default(), cx);
                    });
                    this.outcome = Some(DialogOutcome::Discarded {
                        expression: asked_expr.into(),
                        reason: "Result discarded because the selected frame or stop changed."
                            .into(),
                    });
                    this.rebuild_rows(cx);
                    cx.notify();
                    return;
                }
                this.tree = VarTree::default();
                this.last_invalidated = this.model.read(cx).variables_invalidated;
                match answer {
                    Ok((evaluation, preview, analysis)) => {
                        let raw_text = evaluation.result.clone();
                        this.raw_viewer.update(cx, |viewer, cx| {
                            viewer.set_text(raw_text, cx);
                            viewer.set_editor_analysis(Analysis::default(), cx);
                        });
                        this.json_viewer.update(cx, |viewer, cx| {
                            viewer.set_text(String::new(), cx);
                            viewer.set_editor_analysis(Analysis::default(), cx);
                        });
                        let expandable = evaluation.is_expandable();
                        this.view = if expandable {
                            ResultView::Tree
                        } else {
                            ResultView::Raw
                        };
                        match preview {
                            JsonAvailability::Ready(repr) => {
                                if let JsonRepresentation::Available { text, .. } = &repr {
                                    let formatted = text.clone();
                                    let analysis = analysis.unwrap_or_default();
                                    this.json_viewer.update(cx, |viewer, cx| {
                                        viewer.set_text(formatted, cx);
                                        viewer.set_editor_analysis(analysis, cx);
                                    });
                                    let trimmed = text.trim_start();
                                    if !expandable
                                        && (trimmed.starts_with('{') || trimmed.starts_with('['))
                                    {
                                        this.view = ResultView::Json;
                                    }
                                }
                                this.json_state = Some(JsonState::Ready(repr));
                            }
                            JsonAvailability::NeedsFetch => {
                                this.json_state = Some(JsonState::Idle);
                            }
                        }
                        this.outcome = Some(DialogOutcome::Value {
                            expression: asked_expr.into(),
                            session: session_id,
                            stop_epoch,
                            frame,
                            evaluation,
                        });
                        this.rebuild_rows(cx);
                        this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    }
                    Err(error) => {
                        this.json_state = None;
                        this.outcome = Some(DialogOutcome::Error {
                            expression: asked_expr.into(),
                            message: error.to_string().into(),
                        });
                        this.rebuild_rows(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn cancel_json_walk(&mut self) {
        if let Some(flag) = self.json_cancel.take() {
            flag.store(true, Ordering::Release);
        }
    }

    fn outcome_matches_current(&self, cx: &App) -> bool {
        let Some(DialogOutcome::Value {
            session,
            stop_epoch,
            frame,
            ..
        }) = &self.outcome
        else {
            return false;
        };
        let model = self.model.read(cx);
        let current = model.selected();
        current.id() == *session
            && model.selected_frame_id() == *frame
            && current.state().stop().is_some()
            && current.stop_epoch() == *stop_epoch
    }

    fn prepare_json(&mut self, cx: &mut Context<Self>) {
        if self.evaluating {
            return;
        }
        let Some(DialogOutcome::Value {
            session: session_id,
            stop_epoch,
            frame,
            evaluation,
            ..
        }) = self.outcome.clone()
        else {
            return;
        };
        if !self.outcome_matches_current(cx) {
            self.cancel_json_walk();
            self.json_expired_by_context = true;
            self.json_state = Some(JsonState::Ready(JsonRepresentation::Unavailable {
                reason: "Result expired because the selected frame or stop changed.".into(),
            }));
            return;
        }
        let Some(session) = self.model.read(cx).find_session(session_id) else {
            self.cancel_json_walk();
            self.json_expired_by_context = false;
            self.json_state = Some(JsonState::Ready(JsonRepresentation::Unavailable {
                reason: "Variable reference has expired.".into(),
            }));
            return;
        };
        self.cancel_json_walk();
        self.json_expired_by_context = false;
        let cancel = Arc::new(AtomicBool::new(false));
        self.json_cancel = Some(cancel.clone());
        let request_id = self.request_id;
        self.json_state = Some(JsonState::Loading);
        let walk_cancel = cancel.clone();
        cx.spawn(async move |this, cx| {
            if walk_cancel.load(Ordering::Acquire) {
                return;
            }
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let repr = evaluation_to_json_at_epoch(
                    Some(&session),
                    Some(stop_epoch),
                    Some(walk_cancel),
                    &evaluation,
                );
                let analysis = match &repr {
                    JsonRepresentation::Available { text, .. } => Some(highlight_json(text)),
                    JsonRepresentation::Unavailable { .. } => None,
                };
                let _ = tx.send_blocking((repr, analysis));
            });
            let Ok((repr, analysis)) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this
                    .json_cancel
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &cancel))
                {
                    this.json_cancel = None;
                }
                if cancel.load(Ordering::Acquire) || this.request_id != request_id {
                    return;
                }
                let still_matches = this.model.read_with(cx, |model, _| {
                    let current = model.selected();
                    current.id() == session_id
                        && model.selected_frame_id() == frame
                        && current.state().stop().is_some()
                        && current.stop_epoch() == stop_epoch
                });
                if !still_matches {
                    this.json_viewer.update(cx, |viewer, cx| {
                        viewer.set_text(String::new(), cx);
                        viewer.set_editor_analysis(Analysis::default(), cx);
                    });
                    this.json_expired_by_context = true;
                    this.json_state = Some(JsonState::Ready(JsonRepresentation::Unavailable {
                        reason: "Result expired because the selected frame or stop changed.".into(),
                    }));
                    cx.notify();
                    return;
                }
                if let JsonRepresentation::Available { text, .. } = &repr {
                    let formatted = text.clone();
                    let analysis = analysis.unwrap_or_default();
                    this.json_viewer.update(cx, |viewer, cx| {
                        viewer.set_text(formatted, cx);
                        viewer.set_editor_analysis(analysis, cx);
                    });
                }
                this.json_expired_by_context = false;
                this.json_state = Some(JsonState::Ready(repr));
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn set_view(&mut self, view: ResultView, cx: &mut Context<Self>) {
        if self.evaluating || !self.view_available(view) {
            return;
        }
        self.view = view;
        if view == ResultView::Json && self.json_state == Some(JsonState::Idle) {
            self.prepare_json(cx);
        }
        cx.notify();
    }

    pub(super) fn view_available(&self, view: ResultView) -> bool {
        let Some(DialogOutcome::Value { evaluation, .. }) = &self.outcome else {
            return false;
        };
        match view {
            ResultView::Tree => evaluation.is_expandable(),
            ResultView::Json => matches!(
                &self.json_state,
                Some(
                    JsonState::Idle
                        | JsonState::Loading
                        | JsonState::Ready(JsonRepresentation::Available { .. })
                )
            ),
            ResultView::Raw => true,
        }
    }

    fn json_ready(&self) -> bool {
        matches!(
            &self.json_state,
            Some(JsonState::Ready(JsonRepresentation::Available { .. }))
        )
    }

    pub(super) fn copy_json_label(&self) -> &'static str {
        match &self.json_state {
            Some(JsonState::Ready(JsonRepresentation::Available {
                incomplete: true, ..
            })) => "Copy JSON (incomplete)",
            _ => "Copy JSON",
        }
    }

    fn json_unavailable_reason(&self) -> Option<SharedString> {
        match &self.json_state {
            Some(JsonState::Loading) => Some("Preparing JSON view…".into()),
            Some(JsonState::Ready(JsonRepresentation::Unavailable { reason })) => {
                Some(reason.clone().into())
            }
            Some(JsonState::Idle | JsonState::Ready(JsonRepresentation::Available { .. }))
            | None => None,
        }
    }

    /// Walks the session's expression history, newest first.
    pub(super) fn recall(&mut self, older: bool, cx: &mut Context<Self>) {
        let history = self.model.read(cx).history.clone();
        if history.is_empty() {
            return;
        }
        let at = match (self.recalled, older) {
            (None, true) => history.len().checked_sub(1),
            (Some(at), true) => Some(at.saturating_sub(1)),
            (Some(at), false) if at + 1 < history.len() => Some(at + 1),
            _ => None,
        };
        self.recalled = at;
        let text = at
            .and_then(|at| history.get(at).cloned())
            .unwrap_or_default();
        self.input.update(cx, |input, cx| input.set_text(text, cx));
        cx.notify();
    }

    pub(super) fn toggle(&mut self, path: &VarPath, cx: &mut Context<Self>) {
        if let Some(reference) = self
            .rows
            .iter()
            .find(|row| &row.path == path)
            .map(|row| row.variables_reference)
            .filter(|reference| *reference > 0)
            && let Some(DialogOutcome::Value { session, .. }) = &self.outcome
            && let Some(found) = self.model.read(cx).find_session(*session)
        {
            self.tree.forget_reference(&found, reference);
        }
        self.tree.toggle(path);
        self.rebuild_rows(cx);
        cx.notify();
    }

    pub(super) fn show_more(&mut self, path: &VarPath, cx: &mut Context<Self>) {
        self.tree.show_more(path);
        self.rebuild_rows(cx);
        cx.notify();
    }

    pub(super) fn is_result_live(&self, cx: &App) -> bool {
        let Some(DialogOutcome::Value {
            session,
            stop_epoch,
            ..
        }) = &self.outcome
        else {
            return false;
        };
        let model = self.model.read(cx);
        model.find_session(*session).is_some_and(|session| {
            session.state().stop().is_some() && session.stop_epoch() == *stop_epoch
        })
    }

    fn rebuild_rows(&mut self, cx: &App) {
        let Some(DialogOutcome::Value {
            session,
            stop_epoch,
            evaluation,
            ..
        }) = self.outcome.clone()
        else {
            self.rows = Rc::default();
            return;
        };
        let found = self.model.read(cx).find_session(session);
        let live = found.as_ref().is_some_and(|session| {
            session.state().stop().is_some() && session.stop_epoch() == stop_epoch
        });
        let default_expanded = evaluation.is_expandable() && !evaluation.is_lazy();
        let mut rows = Vec::new();
        self.tree.push_evaluation(
            found.as_ref(),
            live,
            "$dialog".into(),
            "".into(),
            &evaluation,
            default_expanded,
            0,
            &mut rows,
        );
        self.rows = Rc::new(rows);
    }

    /// Copies the currently selected representation in full.
    pub(super) fn copy_result(&self, cx: &mut App) {
        let Some(DialogOutcome::Value { evaluation, .. }) = &self.outcome else {
            return;
        };
        let text = match self.view {
            ResultView::Json => match &self.json_state {
                Some(JsonState::Ready(JsonRepresentation::Available { text, .. })) => text.clone(),
                _ => evaluation.result.clone(),
            },
            ResultView::Tree | ResultView::Raw => evaluation.result.clone(),
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    pub(super) fn copy_raw(&self, cx: &mut App) {
        if let Some(DialogOutcome::Value { evaluation, .. }) = &self.outcome {
            cx.write_to_clipboard(ClipboardItem::new_string(evaluation.result.clone()));
        }
    }

    pub(super) fn copy_json(&self, cx: &mut App) {
        if let Some(JsonState::Ready(JsonRepresentation::Available { text, .. })) = &self.json_state
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        }
    }

    pub(super) fn copy_expression(&self, cx: &mut App) {
        let expr = match &self.outcome {
            Some(DialogOutcome::Value { expression, .. })
            | Some(DialogOutcome::Error { expression, .. })
            | Some(DialogOutcome::Discarded { expression, .. }) => expression.to_string(),
            None => self.expression(cx),
        };
        if !expr.trim().is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(expr));
        }
    }

    pub(super) fn add_to_watch(&self, cx: &mut App) -> bool {
        let expr = match &self.outcome {
            Some(DialogOutcome::Value { expression, .. })
            | Some(DialogOutcome::Error { expression, .. })
            | Some(DialogOutcome::Discarded { expression, .. }) => expression.to_string(),
            None => self.expression(cx),
        };
        if expr.trim().is_empty() {
            return false;
        }
        self.model.update(cx, |model, cx| model.add_watch(expr, cx))
    }

    fn row_menu_items(&self, row: &VarRow, cx: &App) -> (Vec<MenuItem>, Option<String>, bool) {
        let mut items = vec![
            MenuAction::new("copy-value", "Copy Value")
                .icon("copy")
                .into(),
        ];
        let is_root = row.depth == 0;
        let json_available = is_root && self.json_ready();
        if is_root {
            items.push(
                MenuAction::new("copy-raw", "Copy Raw Result")
                    .icon("copy")
                    .into(),
            );
            if json_available {
                items.push(
                    MenuAction::new("copy-json", self.copy_json_label())
                        .icon("copy")
                        .into(),
                );
            }
        }
        let expr = if is_root {
            match &self.outcome {
                Some(DialogOutcome::Value { expression, .. }) => Some(expression.to_string()),
                _ => None,
            }
        } else {
            row.evaluate_name
                .as_ref()
                .map(|name| name.to_string())
                .or_else(|| (!row.name.is_empty()).then(|| row.name.to_string()))
        };
        let can_watch = expr.is_some() && !self.model.read(cx).checkout.project.is_empty();
        if expr.is_some() {
            items.push(MenuItem::Separator);
            items.push(
                MenuAction::new("copy-expr", "Copy Expression")
                    .icon("copy")
                    .into(),
            );
        }
        if can_watch {
            items.push(
                MenuAction::new("add-watch", "Add to Watch")
                    .icon("eye")
                    .into(),
            );
        }
        (items, expr, can_watch)
    }

    #[cfg(test)]
    pub(super) fn row_menu_labels(&self, row: &VarRow, cx: &App) -> Vec<String> {
        let (items, _, _) = self.row_menu_items(row, cx);
        items
            .into_iter()
            .filter_map(|item| match item {
                MenuItem::Action(action) => Some(action.label.to_string()),
                _ => None,
            })
            .collect()
    }

    fn open_row_menu(
        &mut self,
        row: VarRow,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (items, expr, can_watch) = self.row_menu_items(&row, cx);
        let value = row.value.to_string();
        let menu = cx.new(|cx| Menu::new("Value actions", items, window, cx).width(200.));
        let events = cx.subscribe_in(&menu, window, move |this, _, event: &MenuEvent, _, cx| {
            this.context_menu = None;
            if let MenuEvent::Picked(id, _) = event {
                match id.as_ref() {
                    "copy-value" => {
                        cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                    }
                    "copy-raw" => this.copy_raw(cx),
                    "copy-json" => this.copy_json(cx),
                    "copy-expr" => {
                        if let Some(expr) = &expr {
                            cx.write_to_clipboard(ClipboardItem::new_string(expr.clone()));
                        }
                    }
                    "add-watch" if can_watch => {
                        if let Some(expr) = &expr {
                            this.model.update(cx, |model, cx| {
                                model.add_watch(expr.clone(), cx);
                            });
                        }
                    }
                    _ => {}
                }
            }
            cx.notify();
        });
        self.context_menu = Some(RowContextMenu {
            menu,
            position,
            _events: events,
        });
        cx.notify();
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        self.cancel_json_walk();
        self.context_menu = None;
        cx.emit(DialogClosed);
    }

    #[cfg(test)]
    pub(super) fn rows(&self) -> Rc<Vec<VarRow>> {
        self.rows.clone()
    }

    #[cfg(test)]
    pub(super) fn outcome(&self) -> Option<&DialogOutcome> {
        self.outcome.as_ref()
    }

    #[cfg(test)]
    pub(super) fn is_evaluating(&self) -> bool {
        self.evaluating
    }

    #[cfg(test)]
    pub(super) fn active_view(&self) -> ResultView {
        self.view
    }

    #[cfg(test)]
    pub(super) fn json_state(&self) -> Option<&JsonState> {
        self.json_state.as_ref()
    }

    #[cfg(test)]
    pub(super) fn json_tokens_count(&self, cx: &App) -> usize {
        self.json_viewer.read(cx).editor_analysis().tokens.len()
    }

    #[cfg(test)]
    pub(super) fn raw_text(&self, cx: &App) -> String {
        self.raw_viewer.read(cx).content.to_string()
    }

    fn render_tree(&self, expired: bool, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.rows.clone();
        let entity = cx.entity();
        uniform_list(
            "debug-eval-dialog-rows",
            rows.len(),
            move |range, _, _cx| {
                let dialog = entity.clone();
                let on_toggle: tree::PathAction = Rc::new({
                    let dialog = dialog.clone();
                    move |path, _, cx| {
                        dialog.update(cx, |this, cx| this.toggle(&path, cx));
                    }
                });
                let on_more: tree::PathAction = Rc::new({
                    let dialog = dialog.clone();
                    move |path, _, cx| {
                        dialog.update(cx, |this, cx| this.show_more(&path, cx));
                    }
                });
                let on_menu: tree::RowMenuAction = Rc::new(move |row, pos, window, cx| {
                    dialog.update(cx, |this, cx| this.open_row_menu(row, pos, window, cx));
                });
                range
                    .filter_map(|ix| {
                        rows.get(ix).map(|row| {
                            tree::render_row(
                                "debug-eval-dialog-var",
                                ix,
                                row,
                                on_toggle.clone(),
                                on_more.clone(),
                                Some(on_menu.clone()),
                                None,
                                Vec::new(),
                                expired,
                            )
                        })
                    })
                    .collect::<Vec<_>>()
            },
        )
        .track_scroll(&self.scroll)
        .size_full()
        .into_any_element()
    }

    fn view_tab(
        &self,
        id: &'static str,
        label: &'static str,
        view: ResultView,
        disabled_reason: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.view == view;
        let enabled = self.view_available(view);
        div()
            .id(id)
            .debug_selector(move || id.into())
            .role(Role::Tab)
            .aria_label(label)
            .h(px(24.))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .text_size(px(12.))
            .font_weight(if active {
                FontWeight::MEDIUM
            } else {
                FontWeight::NORMAL
            })
            .map(|tab| {
                if active {
                    tab.bg(content(0.12)).text_color(content(1.))
                } else if enabled {
                    tab.text_color(content(0.65))
                        .cursor_pointer()
                        .hover(|s| s.bg(content(0.06)).text_color(content(0.95)))
                } else {
                    tab.text_color(content(0.35)).opacity(0.6)
                }
            })
            .when_some(disabled_reason.filter(|_| !enabled), |tab, reason| {
                tab.tooltip(move |_, cx| cx.new(|_| Tip(reason.clone())).into())
            })
            .when(enabled, |tab| {
                tab.on_click(cx.listener(move |this, _, _, cx| this.set_view(view, cx)))
            })
            .child(label)
            .into_any_element()
    }
}

impl Render for EvaluateDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_evaluate, frame_label, has_history, has_project) = {
            let model = self.model.read(cx);
            (
                model.can_evaluate(),
                model.selected_frame_label(),
                !model.history.is_empty(),
                !model.checkout.project.is_empty(),
            )
        };
        let empty = self.expression(cx).trim().is_empty();
        let eval_disabled = !can_evaluate || empty || self.evaluating;
        let has_value = matches!(self.outcome, Some(DialogOutcome::Value { .. }));
        let live = self.is_result_live(cx);
        let expired = has_value && !live;
        let (type_name, raw_truncated) = match &self.outcome {
            Some(DialogOutcome::Value { evaluation, .. }) => (
                evaluation.type_name.clone().filter(|kind| !kind.is_empty()),
                looks_truncated(&evaluation.result),
            ),
            _ => (None, false),
        };
        let json_note = match &self.json_state {
            Some(JsonState::Ready(JsonRepresentation::Available {
                incomplete: true,
                note,
                ..
            })) => note
                .clone()
                .or_else(|| Some("JSON representation is incomplete.".into())),
            _ => None,
        };
        let json_available = self.json_ready();
        let copy_json_label = self.copy_json_label();
        let copy_label = match self.view {
            ResultView::Json => copy_json_label,
            ResultView::Raw => "Copy Raw",
            ResultView::Tree => "Copy",
        };
        let subtitle: SharedString = if !can_evaluate {
            "Pause the program to evaluate expressions.".into()
        } else if let Some(frame) = frame_label {
            format!("Evaluating in {frame}").into()
        } else {
            "Evaluating in the selected frame".into()
        };

        let banner = |text: String| {
            div()
                .flex_shrink_0()
                .px_2()
                .py(px(4.))
                .border_b_1()
                .border_color(content(0.08))
                .bg(gpui::Hsla::from(rgb(0xfbbf24)).opacity(0.1))
                .text_size(px(11.))
                .text_color(rgb(0xfbbf24))
                .child(text)
        };

        let result_body: AnyElement = if self.evaluating {
            div()
                .p_3()
                .text_size(px(12.))
                .text_color(content(0.5))
                .child("Evaluating…")
                .into_any_element()
        } else {
            match &self.outcome {
                Some(DialogOutcome::Error { message, .. }) => div()
                    .id("debug-eval-dialog-error")
                    .debug_selector(|| "debug-eval-dialog-error".into())
                    .p_3()
                    .font_family("monospace")
                    .text_size(px(12.))
                    .text_color(rgb(0xf87171))
                    .child(message.clone())
                    .into_any_element(),
                Some(DialogOutcome::Discarded { reason, .. }) => div()
                    .id("debug-eval-dialog-discarded")
                    .debug_selector(|| "debug-eval-dialog-discarded".into())
                    .p_3()
                    .text_size(px(12.))
                    .text_color(rgb(0xfbbf24))
                    .child(reason.clone())
                    .into_any_element(),
                Some(DialogOutcome::Value { .. }) => match self.view {
                    ResultView::Tree => self.render_tree(expired, cx),
                    ResultView::Json => match &self.json_state {
                        Some(JsonState::Loading) => div()
                            .p_3()
                            .text_size(px(12.))
                            .text_color(content(0.5))
                            .child("Preparing JSON view…")
                            .into_any_element(),
                        Some(JsonState::Ready(JsonRepresentation::Unavailable { reason })) => div()
                            .p_3()
                            .text_size(px(12.))
                            .text_color(content(0.5))
                            .child(SharedString::from(reason.clone()))
                            .into_any_element(),
                        _ => div()
                            .size_full()
                            .flex()
                            .flex_col()
                            .children(
                                json_note.map(|note| banner(format!("Incomplete JSON: {note}"))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .child(self.json_viewer.clone()),
                            )
                            .into_any_element(),
                    },
                    ResultView::Raw => div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .when(raw_truncated, |box_div| {
                            box_div
                                .child(banner("The debugger returned a truncated result.".into()))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .child(self.raw_viewer.clone()),
                        )
                        .into_any_element(),
                },
                None => div()
                    .p_3()
                    .text_size(px(12.))
                    .text_color(content(0.45))
                    .child("Enter an expression and press Evaluate.")
                    .into_any_element(),
            }
        };

        let card =
            modal::card().w(px(DIALOG_WIDTH)).child(
                modal::card_body()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(modal::title("Evaluate Expression"))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(if can_evaluate {
                                                content(0.55)
                                            } else {
                                                rgb(0xf87171).into()
                                            })
                                            .child(subtitle),
                                    ),
                            )
                            .child(
                                icon_action("debug-eval-dialog-close-x", "Close", "close", true)
                                    .tooltip(|_, cx| {
                                        cx.new(|_| Tip("Close (Escape)".into())).into()
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(content(0.55))
                                            .child("Expression"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(2.))
                                            .child(
                                                icon_action(
                                                    "debug-eval-history-prev",
                                                    "Previous expression",
                                                    "chevron-left",
                                                    has_history,
                                                )
                                                .tooltip(|_, cx| {
                                                    cx.new(|_| {
                                                        Tip("Previous expression (Alt+Up)".into())
                                                    })
                                                    .into()
                                                })
                                                .when(has_history, |btn| {
                                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                                        this.recall(true, cx);
                                                    }))
                                                }),
                                            )
                                            .child(
                                                icon_action(
                                                    "debug-eval-history-next",
                                                    "Next expression",
                                                    "chevron-right",
                                                    self.recalled.is_some(),
                                                )
                                                .tooltip(|_, cx| {
                                                    cx.new(|_| {
                                                        Tip("Next expression (Alt+Down)".into())
                                                    })
                                                    .into()
                                                })
                                                .when(self.recalled.is_some(), |btn| {
                                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                                        this.recall(false, cx);
                                                    }))
                                                }),
                                            )
                                            .child(
                                                icon_action(
                                                    "debug-eval-add-watch",
                                                    "Add to Watch",
                                                    "eye",
                                                    !empty && has_project,
                                                )
                                                .tooltip(|_, cx| {
                                                    cx.new(|_| Tip("Add to Watch".into())).into()
                                                })
                                                .when(!empty && has_project, |btn| {
                                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                                        this.add_to_watch(cx);
                                                    }))
                                                }),
                                            )
                                            .child(
                                                icon_action(
                                                    "debug-eval-copy-expr",
                                                    "Copy expression",
                                                    "copy",
                                                    !empty,
                                                )
                                                .tooltip(|_, cx| {
                                                    cx.new(|_| Tip("Copy expression".into())).into()
                                                })
                                                .when(!empty, |btn| {
                                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                                        this.copy_expression(cx);
                                                    }))
                                                }),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_start()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .id("debug-eval-dialog-input")
                                            .debug_selector(|| "debug-eval-dialog-input".into())
                                            .flex_1()
                                            .min_w_0()
                                            .min_h(px(64.))
                                            .px_2()
                                            .py(px(6.))
                                            .rounded(px(8.))
                                            .bg(content(0.06))
                                            .border_1()
                                            .border_color(content(0.1))
                                            .font_family("monospace")
                                            .capture_key_down(cx.listener(
                                                |this, event: &KeyDownEvent, _, cx| {
                                                    let older = match event.keystroke.key.as_str() {
                                                        "up" => true,
                                                        "down" => false,
                                                        _ => return,
                                                    };
                                                    let multiline =
                                                        this.expression(cx).contains('\n');
                                                    if multiline && !event.keystroke.modifiers.alt {
                                                        return;
                                                    }
                                                    this.recall(older, cx);
                                                    cx.stop_propagation();
                                                },
                                            ))
                                            .child(self.input.clone()),
                                    )
                                    .child(
                                        modal::disabled(
                                            modal::primary_button(
                                                "debug-eval-dialog-run",
                                                "Evaluate",
                                            ),
                                            eval_disabled,
                                        )
                                        .debug_selector(|| "debug-eval-dialog-run".into())
                                        .tooltip(|_, cx| {
                                            cx.new(|_| {
                                                Tip(format!("Evaluate ({})", eval_shortcut_label())
                                                    .into())
                                            })
                                            .into()
                                        })
                                        .when(
                                            !eval_disabled,
                                            |btn| {
                                                btn.on_click(cx.listener(|this, _, _, cx| {
                                                    this.evaluate(cx);
                                                }))
                                            },
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(content(0.55))
                                                    .child("Result"),
                                            )
                                            .children(type_name.map(|kind| {
                                                div()
                                                    .text_size(px(11.))
                                                    .font_family("monospace")
                                                    .text_color(content(0.4))
                                                    .child(SharedString::from(kind))
                                            }))
                                            .when(expired, |row| {
                                                row.child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .text_color(content(0.45))
                                                        .child(
                                                            "Expired (program resumed or stepped)",
                                                        ),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .when(raw_truncated, |row| {
                                                row.child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .text_color(rgb(0xfbbf24))
                                                        .mr(px(4.))
                                                        .child("Truncated by debugger"),
                                                )
                                            })
                                            .when(
                                                json_available && self.view != ResultView::Json,
                                                |row| {
                                                    row.child(
                                                        modal::ghost_button(
                                                            "debug-eval-dialog-copy-json",
                                                            copy_json_label,
                                                        )
                                                        .h(px(24.))
                                                        .px(px(8.))
                                                        .text_size(px(12.))
                                                        .cursor_pointer()
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.copy_json(cx);
                                                        })),
                                                    )
                                                },
                                            )
                                            .child(
                                                modal::disabled(
                                                    modal::ghost_button(
                                                        "debug-eval-dialog-copy",
                                                        copy_label,
                                                    )
                                                    .h(px(24.))
                                                    .px(px(10.))
                                                    .text_size(px(12.)),
                                                    !has_value,
                                                )
                                                .when(has_value, |btn| {
                                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                                        this.copy_result(cx);
                                                    }))
                                                }),
                                            ),
                                    ),
                            )
                            .when(has_value, |section| {
                                section.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .child(self.view_tab(
                                            "debug-eval-view-tree",
                                            "Tree",
                                            ResultView::Tree,
                                            Some("Result has no expandable properties.".into()),
                                            cx,
                                        ))
                                        .child(self.view_tab(
                                            "debug-eval-view-json",
                                            "JSON",
                                            ResultView::Json,
                                            self.json_unavailable_reason(),
                                            cx,
                                        ))
                                        .child(self.view_tab(
                                            "debug-eval-view-raw",
                                            "Raw",
                                            ResultView::Raw,
                                            None,
                                            cx,
                                        )),
                                )
                            })
                            .child(
                                div()
                                    .id("debug-eval-dialog-result")
                                    .debug_selector(|| "debug-eval-dialog-result".into())
                                    .w_full()
                                    .h(px(RESULT_HEIGHT))
                                    .rounded(px(8.))
                                    .bg(content(0.03))
                                    .border_1()
                                    .border_color(content(0.08))
                                    .overflow_hidden()
                                    .text_size(px(12.))
                                    .child(result_body),
                            ),
                    )
                    .child(
                        modal::actions().mt(px(4.)).child(
                            modal::ghost_button("debug-eval-dialog-close", "Close")
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                        ),
                    ),
            );

        let entity = cx.weak_entity();
        div()
            .id("debug-eval-dialog")
            .debug_selector(|| "debug-eval-dialog".into())
            .size_full()
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    if this.context_menu.take().is_some() {
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    this.close(cx);
                    cx.stop_propagation();
                }
            }))
            .child(modal::overlay("debug-evaluate", card, move |_, cx| {
                let _ = entity.update(cx, |this, cx| this.close(cx));
            }))
            .children(
                self.context_menu
                    .as_ref()
                    .map(|open| menu_popover(&open.menu, Anchor::Point(open.position), cx).gap(0.)),
            )
    }
}
