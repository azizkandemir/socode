//! Dedicated Evaluate Expression dialog: opens while paused (`Option+F8` on
//! macOS, `Alt+F8` on Windows/Linux, or from the debug toolbar / command
//! palette), prefills from the editor's selection without evaluating on open,
//! shares expression history with the session, and reuses the shared `VarTree`
//! for structured results.
use super::{
    model::Model,
    tree::{self, VarPath, VarRow, VarTree},
};
use crate::{
    code_shell::{self, context},
    input::{self, Input},
    modal,
    right_panel::icon_action,
    run_ui::dialog::DialogClosed,
    theme::*,
};
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, KeyDownEvent, ScrollStrategy, SharedString, Subscription, UniformListScrollHandle,
    Window, div, prelude::*, px, rgb, uniform_list,
};
use socode_core::code::dap::{EvaluateContext, Evaluation, SessionId};
use std::rc::Rc;

const DIALOG_WIDTH: f32 = 640.;
const RESULT_HEIGHT: f32 = 260.;

pub(super) fn shortcut_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Option+F8"
    } else {
        "Alt+F8"
    }
}

/// The focused file editor's selected text, if non-empty. Preserves newlines
/// and indentation verbatim.
pub(super) fn selected_editor_text(cx: &App) -> Option<String> {
    let file = context::focused_file(cx)?;
    let editor = file.editor.upgrade()?;
    let input = editor.read(cx).input.read(cx);
    let range = input.selection_range();
    if range.is_empty() {
        return None;
    }
    let text = input.content[range].to_owned();
    (!text.trim().is_empty()).then_some(text)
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
}

pub(crate) struct EvaluateDialog {
    model: Entity<Model>,
    input: Entity<Input>,
    recalled: Option<usize>,
    evaluating: bool,
    request_id: u64,
    outcome: Option<DialogOutcome>,
    tree: VarTree,
    rows: Rc<Vec<VarRow>>,
    scroll: UniformListScrollHandle,
    last_invalidated: u64,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DialogClosed> for EvaluateDialog {}
impl Focusable for EvaluateDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl EvaluateDialog {
    pub(super) fn new(
        model: Entity<Model>,
        prefill: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut field = Input::field(
                "Expression",
                "Expression to evaluate in the selected frame",
                content(0.35),
                cx,
            );
            field.set_font_size(12.5);
            if let Some(text) = prefill {
                field.set_text(text, cx);
            }
            field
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
            recalled: None,
            evaluating: false,
            request_id: 0,
            outcome: None,
            tree: VarTree::default(),
            rows: Rc::default(),
            scroll: UniformListScrollHandle::new(),
            last_invalidated,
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
        self.request_id += 1;
        let request_id = self.request_id;
        let asked_expr = raw.clone();
        let asked = cx
            .background_executor()
            .spawn(async move { session.evaluate(&raw, frame, EvaluateContext::Repl) });
        cx.spawn(async move |this, cx| {
            let answer = asked.await;
            let _ = this.update(cx, |this, cx| {
                if this.request_id != request_id {
                    return;
                }
                this.evaluating = false;
                let still_matches = this.model.read_with(cx, |model, _| {
                    let current = model.selected();
                    current.id() == session_id
                        && model.selected_frame_id() == frame
                        && current.state().stop().is_some()
                        && current.stop_epoch() == stop_epoch
                });
                if !still_matches {
                    this.rebuild_rows(cx);
                    cx.notify();
                    return;
                }
                this.tree = VarTree::default();
                this.last_invalidated = this.model.read(cx).variables_invalidated;
                this.outcome = Some(match answer {
                    Ok(evaluation) => DialogOutcome::Value {
                        expression: asked_expr.into(),
                        session: session_id,
                        stop_epoch,
                        frame,
                        evaluation,
                    },
                    Err(error) => DialogOutcome::Error {
                        expression: asked_expr.into(),
                        message: error.to_string().into(),
                    },
                });
                this.rebuild_rows(cx);
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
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

    pub(super) fn copy_result(&self, cx: &mut App) {
        if let Some(DialogOutcome::Value { evaluation, .. }) = &self.outcome {
            cx.write_to_clipboard(ClipboardItem::new_string(evaluation.result.clone()));
        }
    }

    pub(super) fn copy_expression(&self, cx: &mut App) {
        let expr = match &self.outcome {
            Some(DialogOutcome::Value { expression, .. })
            | Some(DialogOutcome::Error { expression, .. }) => expression.to_string(),
            None => self.expression(cx),
        };
        if !expr.trim().is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(expr));
        }
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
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
                let on_more: tree::PathAction = Rc::new(move |path, _, cx| {
                    dialog.update(cx, |this, cx| this.show_more(&path, cx));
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
}

impl Render for EvaluateDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (can_evaluate, frame_label, has_history) = {
            let model = self.model.read(cx);
            (
                model.can_evaluate(),
                model.selected_frame_label(),
                !model.history.is_empty(),
            )
        };
        let empty = self.expression(cx).trim().is_empty();
        let eval_disabled = !can_evaluate || empty || self.evaluating;
        let has_value = matches!(self.outcome, Some(DialogOutcome::Value { .. }));
        let live = self.is_result_live(cx);
        let expired = has_value && !live;
        let type_name = match &self.outcome {
            Some(DialogOutcome::Value { evaluation, .. }) => {
                evaluation.type_name.clone().filter(|kind| !kind.is_empty())
            }
            _ => None,
        };
        let subtitle: SharedString = if !can_evaluate {
            "Pause the program to evaluate expressions.".into()
        } else if let Some(frame) = frame_label {
            format!("Evaluating in {frame}").into()
        } else {
            "Evaluating in the selected frame".into()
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
                Some(DialogOutcome::Value { .. }) => self.render_tree(expired, cx),
                None => div()
                    .p_3()
                    .text_size(px(12.))
                    .text_color(content(0.45))
                    .child("Enter an expression and press Evaluate.")
                    .into_any_element(),
            }
        };

        let card = modal::card().w(px(DIALOG_WIDTH)).child(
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
                                            .when(
                                                has_history,
                                                |btn| {
                                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                                        this.recall(true, cx);
                                                    }))
                                                },
                                            ),
                                        )
                                        .child(
                                            icon_action(
                                                "debug-eval-history-next",
                                                "Next expression",
                                                "chevron-right",
                                                self.recalled.is_some(),
                                            )
                                            .when(
                                                self.recalled.is_some(),
                                                |btn| {
                                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                                        this.recall(false, cx);
                                                    }))
                                                },
                                            ),
                                        )
                                        .child(
                                            icon_action(
                                                "debug-eval-copy-expr",
                                                "Copy expression",
                                                "copy",
                                                !empty,
                                            )
                                            .when(
                                                !empty,
                                                |btn| {
                                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                                        this.copy_expression(cx);
                                                    }))
                                                },
                                            ),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .id("debug-eval-dialog-input")
                                        .debug_selector(|| "debug-eval-dialog-input".into())
                                        .flex_1()
                                        .min_w_0()
                                        .h(px(32.))
                                        .px_2()
                                        .flex()
                                        .items_center()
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
                                                this.recall(older, cx);
                                                cx.stop_propagation();
                                            },
                                        ))
                                        .child(self.input.clone()),
                                )
                                .child(
                                    modal::disabled(
                                        modal::primary_button("debug-eval-dialog-run", "Evaluate"),
                                        eval_disabled,
                                    )
                                    .debug_selector(|| "debug-eval-dialog-run".into())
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
                                                    .child("Expired (program resumed or stepped)"),
                                            )
                                        }),
                                )
                                .child(
                                    modal::disabled(
                                        modal::ghost_button("debug-eval-dialog-copy", "Copy")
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
                        )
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
                    this.close(cx);
                    cx.stop_propagation();
                }
            }))
            .child(modal::overlay("debug-evaluate", card, move |_, cx| {
                let _ = entity.update(cx, |this, cx| this.close(cx));
            }))
    }
}
