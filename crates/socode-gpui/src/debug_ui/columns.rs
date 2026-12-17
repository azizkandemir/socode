//! The three columns of the debug tab: the call stack over the project's
//! breakpoints, the variables of the selected frame as a tree, and the
//! console with its input. The long lists are drawn by row range from the
//! rows the model keeps, so a deep stack or a large list costs what is seen.
use super::{
    Tip, breakpoints,
    model::{self, ConsoleLine, ConsoleRow, StackRow, Tone, VarKind, VarRow, WatchRow},
    tab::{DebugTab, Editing, RowContextMenu},
    tree,
};
use crate::{
    input::{self, Input},
    popover::{Menu, MenuAction, MenuEvent, MenuItem},
    right_panel::icon_action,
    theme::*,
};
use gpui::{
    AnyElement, ClipboardItem, Context, Div, ElementId, Entity, Focusable, FontWeight, Hsla,
    KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point, Role, SharedString, Stateful, Window,
    div, prelude::*, px, relative, rgb, uniform_list,
};
use socode_core::code::dap::{Breakpoint, ExceptionFilters, SessionState};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

const ROW: f32 = 22.;
const INDENT: f32 = 14.;

fn heading(title: &'static str) -> gpui::Div {
    div()
        .flex_shrink_0()
        .h(px(24.))
        .px_2()
        .flex()
        .items_center()
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(content(0.45))
        .child(title)
}

fn hint(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .px_2()
        .py_1()
        .text_color(content(0.4))
        .child(text.into())
}

fn row(id: impl Into<ElementId>, selected: bool) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(ROW))
        .w_full()
        .px_2()
        .flex()
        .items_center()
        .gap(px(6.))
        .whitespace_nowrap()
        .cursor_pointer()
        .map(|row| match selected {
            true => row.bg(content(0.1)),
            false => row.hover(|style| style.bg(content(0.05))),
        })
}

fn checkbox(id: impl Into<ElementId>, label: &'static str, on: bool) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::CheckBox)
        .aria_label(label)
        .size(px(14.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .border_1()
        .cursor_pointer()
        .map(|mark| match on {
            true => mark
                .border_color(accent_color())
                .bg(accent_color())
                .child(icon("check", 10.).text_color(white(1.))),
            false => mark.border_color(content(0.3)),
        })
}

/// Half of a divider line in the console.
fn rule() -> Div {
    div().flex_1().h(px(1.)).bg(content(0.15))
}

fn error_color() -> Hsla {
    rgb(0xf87171).into()
}

/// What an evaluated value looks like, read from its text alone, so it is
/// coloured the way the editor colours such a literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ValueKind {
    Number,
    Text,
    /// `None`, `True`, `False` and their kin in other languages.
    Constant,
    /// An object shown by its type: `Order(...)`, `<function f at 0x...>`.
    Object,
    /// A collection or anything else, shown as it is.
    Plain,
}

pub(super) fn value_kind(value: &str) -> ValueKind {
    let value = value.trim();
    let quoted = |text: &str| {
        text.len() >= 2
            && ((text.starts_with('\'') && text.ends_with('\''))
                || (text.starts_with('"') && text.ends_with('"')))
    };
    // Python marks byte, raw and unicode strings with a letter before the
    // quote: `b'...'`, `r'...'`.
    let prefixed = value.strip_prefix(['b', 'r', 'u', 'f']).is_some_and(quoted);
    if quoted(value) || prefixed {
        return ValueKind::Text;
    }
    if matches!(
        value,
        "None" | "True" | "False" | "null" | "undefined" | "true" | "false" | "nil" | "NaN"
    ) {
        return ValueKind::Constant;
    }
    let digits = value.trim_start_matches('-');
    let number = value.parse::<f64>().is_ok()
        || (digits.starts_with("0x") && i64::from_str_radix(&digits[2..], 16).is_ok())
        // An imaginary number, `3j`. A complex one, `(1+2j)`, reads as a
        // tuple and stays `Plain`.
        || (digits.ends_with('j') && digits[..digits.len() - 1].parse::<f64>().is_ok());
    if number && !digits.is_empty() {
        return ValueKind::Number;
    }
    let first = value.chars().next();
    let named = value.find('(').is_some_and(|open| {
        open > 0
            && value.ends_with(')')
            && value[..open]
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
    });
    if named || (first == Some('<') && value.ends_with('>')) {
        return ValueKind::Object;
    }
    ValueKind::Plain
}

fn value_color(value: &str) -> Hsla {
    match value_kind(value) {
        ValueKind::Number => syntax_color("var(--syntax-number)"),
        ValueKind::Text => syntax_color("var(--syntax-string)"),
        ValueKind::Constant => syntax_color("var(--syntax-keyword)"),
        ValueKind::Object => syntax_color("var(--syntax-type)"),
        ValueKind::Plain => content(1.),
    }
}

/// The narrow column at a console line's start that says what kind of line
/// it is: a bar beside the program's output, `›` before an expression, `‹`
/// before its value, a cross before an error.
fn console_mark(tone: Tone) -> AnyElement {
    let slot = || {
        div()
            .w(px(10.))
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
    };
    let bar = |color: Hsla| {
        slot()
            .child(div().w(px(2.)).h(px(14.)).rounded_full().bg(color))
            .into_any_element()
    };
    match tone {
        Tone::Stdout => bar(content(0.18)),
        Tone::Stderr => bar(error_color().opacity(0.6)),
        Tone::Input => slot()
            .text_color(accent_color())
            .child("›")
            .into_any_element(),
        Tone::Result => slot()
            .text_color(content(0.35))
            .child("‹")
            .into_any_element(),
        Tone::Error => slot()
            .child(icon("close", 10.).text_color(error_color()))
            .into_any_element(),
        Tone::Info | Tone::Divider | Tone::Pause => slot().into_any_element(),
    }
}

/// What a console line shows inside its row: a rule with the word or the
/// place across the column for a divider or a stop, otherwise its mark and
/// its text in the colour its kind reads best in.
fn console_text(row: Stateful<Div>, line: &ConsoleLine) -> Stateful<Div> {
    match line.tone {
        Tone::Divider | Tone::Pause => row
            .gap(px(6.))
            .text_size(px(11.))
            .text_color(content(0.45))
            .child(rule())
            .when(line.tone == Tone::Pause, |row| {
                row.child(icon("queue-pause", 10.).text_color(content(0.45)))
            })
            .child(line.text.clone())
            .child(rule()),
        tone => {
            let color = match tone {
                Tone::Stdout => content(0.85),
                Tone::Stderr | Tone::Error => error_color(),
                Tone::Input => content(1.),
                Tone::Result => value_color(&line.text),
                Tone::Info | Tone::Divider | Tone::Pause => content(0.45),
            };
            row.child(console_mark(tone)).child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(color)
                    .when(tone == Tone::Info, |text| text.italic())
                    .child(line.text.clone()),
            )
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy())
        .into_owned()
}

impl DebugTab {
    // The stack and the breakpoints.

    pub(super) fn stack_column(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (rows, state) = {
            let model = self.model.read(cx);
            (model.stack_rows.clone(), model.selected().state())
        };
        let entity = cx.entity();
        div()
            .id("debug-stack")
            .debug_selector(|| "debug-stack".into())
            .size_full()
            .flex()
            .flex_col()
            .child(heading("Call stack"))
            .child(if rows.is_empty() {
                hint(match state {
                    SessionState::Starting => "The program is starting.",
                    SessionState::Running => "The program is running.",
                    SessionState::Stopped(_) => "The debugger gave no stack.",
                    SessionState::Terminated { .. } => "The program has ended.",
                })
                .flex_1()
                .into_any_element()
            } else {
                uniform_list("debug-stack-rows", rows.len(), move |range, _, cx| {
                    entity.update(cx, |this, cx| {
                        range
                            .filter_map(|ix| rows.get(ix).map(|row| this.stack_row(ix, row, cx)))
                            .collect::<Vec<_>>()
                    })
                })
                .track_scroll(&self.stack_scroll)
                .flex_1()
                .min_h_0()
                .into_any_element()
            })
            .child(self.breakpoint_list(cx))
            .into_any_element()
    }

    fn stack_row(&self, ix: usize, row_data: &StackRow, cx: &mut Context<Self>) -> AnyElement {
        match row_data.clone() {
            StackRow::Session {
                id,
                label,
                state,
                selected,
            } => row(("debug-session-row", ix), selected)
                .child(icon("bug", 12.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .child(label),
                )
                .child(div().text_color(content(0.45)).child(state))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model
                        .update(cx, |model, cx| model.select_session(id, cx));
                }))
                .into_any_element(),
            StackRow::Thread {
                session,
                id,
                name,
                selected,
            } => row(("debug-thread-row", ix), selected)
                .pl(px(8. + INDENT))
                .text_color(content(0.7))
                .child(div().min_w_0().truncate().child(name))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model
                        .update(cx, |model, cx| model.select_thread(session, id, cx));
                }))
                .into_any_element(),
            StackRow::Frame {
                session,
                thread,
                frame,
                selected,
                dim,
            } => {
                let place = (frame.path.as_deref())
                    .map(|path| format!("{}:{}", file_name(path), frame.line));
                let (id, target) = (frame.id, frame.path.clone().map(|path| (path, frame.line)));
                row(("debug-frame-row", ix), selected)
                    .pl(px(8. + INDENT))
                    .when(dim, |row| row.text_color(content(0.45)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family("monospace")
                            .child(SharedString::from(frame.name)),
                    )
                    .child(div().flex_1())
                    .children(place.map(|place| {
                        div()
                            .flex_shrink_0()
                            .text_color(content(0.45))
                            .child(SharedString::from(place))
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.model
                            .update(cx, |model, cx| model.select_frame(session, thread, id, cx));
                        if let Some((path, line)) = &target {
                            model::open_at(path, *line, window, cx);
                        }
                    }))
                    .into_any_element()
            }
        }
    }

    /// The breakpoints of the tab's project, and the two exception filters.
    fn breakpoint_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let checkout = self.model.read(cx).checkout.clone();
        let store = breakpoints::store();
        let listed: Vec<(PathBuf, Breakpoint)> = (store.files().into_iter())
            .filter(|path| {
                path.starts_with(&checkout.folder) || path.starts_with(&checkout.project)
            })
            .flat_map(|path| {
                let breakpoints = store.in_file(&path);
                breakpoints
                    .into_iter()
                    .map(move |breakpoint| (path.clone(), breakpoint))
            })
            .collect();
        let filters = store.exceptions();
        let filter =
            |id: &'static str, label: &'static str, on: bool, flip: fn(&mut ExceptionFilters)| {
                row(id, false)
                    .debug_selector(move || id.into())
                    .child(checkbox((id, 1usize), label, on))
                    .child(div().text_color(content(0.75)).child(label))
                    .on_click(move |_, _, _| {
                        let mut filters = breakpoints::store().exceptions();
                        flip(&mut filters);
                        breakpoints::store().set_exceptions(filters);
                    })
            };
        div()
            .id("debug-breakpoints")
            .debug_selector(|| "debug-breakpoints".into())
            .flex_shrink_0()
            .max_h(relative(0.5))
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(content(0.08))
            .overflow_y_scroll()
            .child(heading("Breakpoints"))
            .children(
                listed
                    .into_iter()
                    .enumerate()
                    .map(|(ix, (path, breakpoint))| {
                        let line = breakpoint.line;
                        let detail = (breakpoint.condition.clone())
                            .or_else(|| breakpoint.log_message.clone())
                            .or_else(|| breakpoint.hit_condition.clone());
                        let (toggled, removed, opened) = (path.clone(), path.clone(), path.clone());
                        row(("debug-breakpoint-row", ix), false)
                            .group("debug-breakpoint-row")
                            .child(
                                checkbox(
                                    ("debug-breakpoint-on", ix),
                                    "Enabled",
                                    breakpoint.enabled,
                                )
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    breakpoints::update(&toggled, line, |breakpoint| {
                                        breakpoint.enabled = !breakpoint.enabled
                                    });
                                }),
                            )
                            .child(
                                div().flex_shrink_0().child(SharedString::from(format!(
                                    "{}:{line}",
                                    file_name(&path)
                                ))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(content(0.45))
                                    .children(detail.map(SharedString::from)),
                            )
                            .child(
                                icon_action(
                                    ("debug-breakpoint-remove", ix),
                                    "Remove",
                                    "close",
                                    true,
                                )
                                .invisible()
                                .group_hover("debug-breakpoint-row", |style| style.visible())
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    breakpoints::store().remove(&removed, line);
                                }),
                            )
                            .on_click(move |_, window, cx| {
                                model::open_at(&opened, line, window, cx)
                            })
                    }),
            )
            .child(filter(
                "debug-filter-raised",
                "Raised exceptions",
                filters.raised,
                |filters| filters.raised = !filters.raised,
            ))
            .child(filter(
                "debug-filter-uncaught",
                "Uncaught exceptions",
                filters.uncaught,
                |filters| filters.uncaught = !filters.uncaught,
            ))
            .into_any_element()
    }

    // Variables.

    pub(super) fn variable_column(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (rows, paused) = {
            let model = self.model.read(cx);
            (
                model.var_rows.clone(),
                model.selected().state().stop().is_some(),
            )
        };
        let entity = cx.entity();
        div()
            .id("debug-variables")
            .debug_selector(|| "debug-variables".into())
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(heading("Variables"))
                    .child(if rows.is_empty() {
                        hint(if paused {
                            "Select a frame to see its variables."
                        } else {
                            "Variables show while the program is paused."
                        })
                        .flex_1()
                        .into_any_element()
                    } else {
                        uniform_list("debug-variable-rows", rows.len(), move |range, _, cx| {
                            entity.update(cx, |this, cx| {
                                range
                                    .filter_map(|ix| {
                                        rows.get(ix).map(|row| this.variable_row(ix, row, cx))
                                    })
                                    .collect::<Vec<_>>()
                            })
                        })
                        .track_scroll(&self.variable_scroll)
                        .flex_1()
                        .min_h_0()
                        .into_any_element()
                    }),
            )
            .child(self.watch_section(cx))
            .into_any_element()
    }

    // Watch Expressions.

    fn watch_section(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (rows, has_project, can_refresh) = {
            let model = self.model.read(cx);
            (
                model.watch_rows.clone(),
                !model.checkout.project.is_empty(),
                model.can_evaluate() && !model.watch_rows.is_empty(),
            )
        };
        let entity = cx.entity();
        let adding = self.adding_watch.as_ref().map(|(field, _)| field.clone());
        let has_body = !rows.is_empty() || adding.is_some();
        div()
            .id("debug-watches")
            .debug_selector(|| "debug-watches".into())
            .flex_shrink_0()
            .border_t_1()
            .border_color(content(0.08))
            .flex()
            .flex_col()
            .when(has_body, |section| section.h(relative(0.42)).min_h(px(88.)))
            .child(
                div()
                    .flex_shrink_0()
                    .h(px(24.))
                    .px_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(content(0.45))
                            .child("Watch"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                icon_action(
                                    "debug-watch-refresh",
                                    "Refresh watches",
                                    "rotate-ccw",
                                    can_refresh,
                                )
                                .debug_selector(|| "debug-watch-refresh".into())
                                .tooltip(|_, cx| cx.new(|_| Tip("Refresh watches".into())).into())
                                .when(can_refresh, |btn| {
                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                        this.model.update(cx, |model, cx| {
                                            model.force_refresh_watches(cx);
                                        });
                                    }))
                                }),
                            )
                            .child(
                                icon_action(
                                    "debug-watch-add",
                                    "Add watch expression",
                                    "plus",
                                    has_project,
                                )
                                .debug_selector(|| "debug-watch-add".into())
                                .tooltip(|_, cx| {
                                    cx.new(|_| Tip("Add watch expression".into())).into()
                                })
                                .when(has_project, |btn| {
                                    btn.on_click(cx.listener(|this, _, window, cx| {
                                        this.start_add_watch(window, cx);
                                    }))
                                }),
                            ),
                    ),
            )
            .children(adding.map(|field| {
                div()
                    .id("debug-watch-add-row")
                    .debug_selector(|| "debug-watch-add-row".into())
                    .flex_shrink_0()
                    .h(px(26.))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px(20.))
                            .px_1()
                            .rounded(px(4.))
                            .bg(content(0.1))
                            .font_family("monospace")
                            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                if event.keystroke.key == "escape" {
                                    this.adding_watch = None;
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                            }))
                            .child(field),
                    )
            }))
            .child(if rows.is_empty() {
                if self.adding_watch.is_none() {
                    hint("No watch expressions.").into_any_element()
                } else {
                    div().flex_1().into_any_element()
                }
            } else {
                uniform_list("debug-watch-rows", rows.len(), move |range, _, cx| {
                    entity.update(cx, |this, cx| {
                        range
                            .filter_map(|ix| rows.get(ix).map(|row| this.watch_row(ix, row, cx)))
                            .collect::<Vec<_>>()
                    })
                })
                .track_scroll(&self.watch_scroll)
                .flex_1()
                .min_h_0()
                .into_any_element()
            })
            .into_any_element()
    }

    fn start_add_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_watch = None;
        let field = cx.new(|cx| {
            let mut input =
                Input::field("Watch expression", "Expression to watch", content(0.35), cx);
            input.set_font_size(12.);
            input
        });
        window.focus(&field.focus_handle(cx), cx);
        let sub = cx.subscribe(&field, |this, field, _: &input::Submitted, cx| {
            let expr = field.read(cx).content.to_string();
            this.adding_watch = None;
            this.model.update(cx, |model, cx| {
                model.add_watch(expr, cx);
            });
            cx.notify();
        });
        self.adding_watch = Some((field, sub));
        cx.notify();
    }

    fn start_edit_watch(
        &mut self,
        index: usize,
        current: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.adding_watch = None;
        let field = cx.new(|cx| {
            let mut input = Input::field("Edit watch", "Expression to watch", content(0.35), cx);
            input.set_font_size(12.);
            input.set_text(current, cx);
            input
        });
        window.focus(&field.focus_handle(cx), cx);
        let sub = cx.subscribe(&field, move |this, field, _: &input::Submitted, cx| {
            let expr = field.read(cx).content.to_string();
            this.editing_watch = None;
            this.model.update(cx, |model, cx| {
                model.edit_watch(index, expr, cx);
            });
            cx.notify();
        });
        self.editing_watch = Some((index, field, sub));
        cx.notify();
    }

    fn watch_row(&self, ix: usize, data: &WatchRow, cx: &mut Context<Self>) -> AnyElement {
        let render_edit = |field: Entity<Input>, cx: &mut Context<Self>| {
            div()
                .id(("debug-watch-edit-row", ix))
                .h(px(ROW))
                .w_full()
                .px_2()
                .flex()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(18.))
                        .px_1()
                        .rounded(px(3.))
                        .bg(content(0.1))
                        .font_family("monospace")
                        .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                            if event.keystroke.key == "escape" {
                                this.editing_watch = None;
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }))
                        .child(field),
                )
                .into_any_element()
        };

        match data {
            WatchRow::Tree {
                watch_index,
                expression,
                row,
                expired,
            } => {
                let watch_index = *watch_index;
                if row.depth == 0
                    && let Some((editing_ix, field, _)) = &self.editing_watch
                    && *editing_ix == watch_index
                {
                    return render_edit(field.clone(), cx);
                }
                let model = self.model.clone();
                let on_toggle: tree::PathAction = Rc::new({
                    let model = model.clone();
                    move |path, _, cx| {
                        model.update(cx, |model, cx| model.toggle(&path, cx));
                    }
                });
                let on_more: tree::PathAction = Rc::new(move |path, _, cx| {
                    model.update(cx, |model, cx| model.show_more(&path, cx));
                });
                let mut extra = Vec::new();
                if row.depth == 0 {
                    let expr_edit = expression.to_string();
                    extra.push(
                        icon_action(("debug-watch-edit", ix), "Edit watch", "pencil", true)
                            .tooltip(|_, cx| cx.new(|_| Tip("Edit watch".into())).into())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.start_edit_watch(watch_index, expr_edit.clone(), window, cx);
                            }))
                            .into_any_element(),
                    );
                    extra.push(
                        icon_action(("debug-watch-remove", ix), "Remove watch", "close", true)
                            .tooltip(|_, cx| cx.new(|_| Tip("Remove watch".into())).into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.model.update(cx, |model, cx| {
                                    model.remove_watch(watch_index, cx);
                                });
                            }))
                            .into_any_element(),
                    );
                }
                let tab = cx.entity();
                let expr_menu = expression.clone();
                let on_menu: tree::RowMenuAction = Rc::new(move |row, pos, window, cx| {
                    tab.update(cx, |this, cx| {
                        this.open_watch_menu(
                            watch_index,
                            expr_menu.clone(),
                            Some(row),
                            None,
                            pos,
                            window,
                            cx,
                        );
                    });
                });
                tree::render_row(
                    "debug-watch-row",
                    ix,
                    row,
                    on_toggle,
                    on_more,
                    Some(on_menu),
                    None,
                    extra,
                    *expired,
                )
            }
            WatchRow::Status {
                watch_index,
                expression,
                text,
                is_error,
            } => {
                let watch_index = *watch_index;
                if let Some((editing_ix, field, _)) = &self.editing_watch
                    && *editing_ix == watch_index
                {
                    return render_edit(field.clone(), cx);
                }
                let group_name: SharedString = format!("debug-watch-status-{ix}").into();
                let expr_edit = expression.to_string();
                let expr_menu = expression.clone();
                let error_text = (*is_error).then(|| text.clone());
                let copy_error = text.to_string();
                div()
                    .id(("debug-watch-status", ix))
                    .group(group_name.clone())
                    .h(px(ROW))
                    .w_full()
                    .px_2()
                    .pl(px(26.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .whitespace_nowrap()
                    .font_family("monospace")
                    .hover(|style| style.bg(content(0.05)))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(0x7dd3fc))
                            .child(expression.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(if *is_error {
                                rgb(0xf87171).into()
                            } else {
                                content(0.45)
                            })
                            .child(text.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .invisible()
                            .group_hover(group_name, |style| style.visible())
                            .when(*is_error, |actions| {
                                actions.child(
                                    icon_action(
                                        ("debug-watch-copy-err", ix),
                                        "Copy error",
                                        "copy",
                                        true,
                                    )
                                    .tooltip(|_, cx| cx.new(|_| Tip("Copy error".into())).into())
                                    .on_click(
                                        move |_, _, cx| {
                                            cx.stop_propagation();
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_error.clone(),
                                            ));
                                        },
                                    ),
                                )
                            })
                            .child(
                                icon_action(
                                    ("debug-watch-status-edit", ix),
                                    "Edit watch",
                                    "pencil",
                                    true,
                                )
                                .tooltip(|_, cx| cx.new(|_| Tip("Edit watch".into())).into())
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.start_edit_watch(
                                            watch_index,
                                            expr_edit.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                icon_action(
                                    ("debug-watch-status-remove", ix),
                                    "Remove watch",
                                    "close",
                                    true,
                                )
                                .tooltip(|_, cx| cx.new(|_| Tip("Remove watch".into())).into())
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.model.update(cx, |model, cx| {
                                            model.remove_watch(watch_index, cx);
                                        });
                                    },
                                )),
                            ),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_watch_menu(
                                watch_index,
                                expr_menu.clone(),
                                None,
                                error_text.clone(),
                                event.position,
                                window,
                                cx,
                            );
                        }),
                    )
                    .into_any_element()
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn open_watch_menu(
        &mut self,
        watch_index: usize,
        watch_expression: SharedString,
        row: Option<VarRow>,
        error_text: Option<SharedString>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut items = Vec::new();
        let is_root = row.as_ref().is_none_or(|row| row.depth == 0);
        let value_text = if let Some(row) = &row {
            items.push(
                MenuAction::new("copy-value", "Copy Value")
                    .icon("copy")
                    .into(),
            );
            if is_root {
                items.push(
                    MenuAction::new("copy-raw", "Copy Raw Result")
                        .icon("copy")
                        .into(),
                );
            }
            Some(row.value.to_string())
        } else if let Some(err) = &error_text {
            items.push(
                MenuAction::new("copy-value", "Copy Error")
                    .icon("copy")
                    .into(),
            );
            Some(err.to_string())
        } else {
            None
        };
        let expr_to_copy = if is_root {
            Some(watch_expression.to_string())
        } else {
            row.as_ref().and_then(|row| {
                row.evaluate_name
                    .as_ref()
                    .map(|name| name.to_string())
                    .or_else(|| (!row.name.is_empty()).then(|| row.name.to_string()))
            })
        };
        if expr_to_copy.is_some() {
            items.push(
                MenuAction::new("copy-expr", "Copy Expression")
                    .icon("copy")
                    .into(),
            );
        }
        if is_root {
            items.push(MenuItem::Separator);
            items.push(
                MenuAction::new("edit-watch", "Edit Watch")
                    .icon("pencil")
                    .into(),
            );
            items.push(
                MenuAction::new("remove-watch", "Remove Watch")
                    .icon("close")
                    .danger()
                    .into(),
            );
        }
        let expr_for_edit = watch_expression.to_string();
        let menu = cx.new(|cx| Menu::new("Watch actions", items, window, cx).width(200.));
        let events = cx.subscribe_in(
            &menu,
            window,
            move |this, _, event: &MenuEvent, window, cx| {
                this.context_menu = None;
                if let MenuEvent::Picked(id, _) = event {
                    match id.as_ref() {
                        "copy-value" | "copy-raw" => {
                            if let Some(value) = &value_text {
                                cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                            }
                        }
                        "copy-expr" => {
                            if let Some(expr) = &expr_to_copy {
                                cx.write_to_clipboard(ClipboardItem::new_string(expr.clone()));
                            }
                        }
                        "edit-watch" if is_root => {
                            this.start_edit_watch(watch_index, expr_for_edit.clone(), window, cx);
                        }
                        "remove-watch" if is_root => {
                            this.model.update(cx, |model, cx| {
                                model.remove_watch(watch_index, cx);
                            });
                        }
                        _ => {}
                    }
                }
                cx.notify();
            },
        );
        self.context_menu = Some(RowContextMenu {
            menu,
            position,
            _events: events,
        });
        cx.notify();
    }

    fn variable_row(&self, ix: usize, data: &VarRow, cx: &mut Context<Self>) -> AnyElement {
        let model = self.model.clone();
        let on_toggle: tree::PathAction = Rc::new({
            let model = model.clone();
            move |path, _, cx| {
                model.update(cx, |model, cx| model.toggle(&path, cx));
            }
        });
        let on_more: tree::PathAction = Rc::new(move |path, _, cx| {
            model.update(cx, |model, cx| model.show_more(&path, cx));
        });
        let value_slot = (data.kind == VarKind::Variable)
            .then(|| {
                self.editing
                    .as_ref()
                    .filter(|editing| editing.path == data.path)
                    .map(|editing| editing.field.clone())
            })
            .flatten()
            .map(|field| {
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(18.))
                    .px_1()
                    .rounded(px(3.))
                    .bg(content(0.1))
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            this.editing = None;
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                    .child(field)
                    .into_any_element()
            });
        let mut extra = Vec::new();
        if data.kind == VarKind::Variable
            && data.parent != 0
            && self.model.read(cx).can_set_variables()
        {
            let (edited, parent, name) = (data.path.clone(), data.parent, data.name.to_string());
            extra.push(
                icon_action(("debug-variable-edit", ix), "Edit value", "pencil", true)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.edit(edited.clone(), parent, name.clone(), window, cx);
                    }))
                    .into_any_element(),
            );
        }
        let tab = cx.entity();
        let on_menu: tree::RowMenuAction = Rc::new(move |row, pos, window, cx| {
            tab.update(cx, |this, cx| {
                this.open_variable_menu(row, None, pos, window, cx)
            });
        });
        tree::render_row(
            "debug-variable-row",
            ix,
            data,
            on_toggle,
            on_more,
            Some(on_menu),
            value_slot,
            extra,
            false,
        )
    }

    pub(super) fn open_variable_menu(
        &mut self,
        row: VarRow,
        root_expression: Option<SharedString>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut items = vec![
            MenuAction::new("copy-value", "Copy Value")
                .icon("copy")
                .into(),
        ];
        let is_console_root = root_expression.is_some() && row.depth == 0;
        if is_console_root {
            items.push(
                MenuAction::new("copy-raw", "Copy Raw Result")
                    .icon("copy")
                    .into(),
            );
        }
        let expr = if is_console_root {
            root_expression.as_ref().map(|expr| expr.to_string())
        } else {
            row.evaluate_name
                .as_ref()
                .map(|name| name.to_string())
                .or_else(|| (!row.name.is_empty()).then(|| row.name.to_string()))
        };
        let can_watch = expr.is_some() && !self.model.read(cx).checkout.project.is_empty();
        if expr.is_some() {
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
        let can_edit =
            root_expression.is_none() && row.parent != 0 && self.model.read(cx).can_set_variables();
        if can_edit {
            items.push(MenuItem::Separator);
            items.push(
                MenuAction::new("edit-value", "Edit Value")
                    .icon("pencil")
                    .into(),
            );
        }
        let value = row.value.to_string();
        let edit_target = (row.path.clone(), row.parent, row.name.to_string());
        let menu = cx.new(|cx| Menu::new("Variable actions", items, window, cx).width(200.));
        let events = cx.subscribe_in(
            &menu,
            window,
            move |this, _, event: &MenuEvent, window, cx| {
                this.context_menu = None;
                if let MenuEvent::Picked(id, _) = event {
                    match id.as_ref() {
                        "copy-value" | "copy-raw" => {
                            cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                        }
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
                        "edit-value" if can_edit => {
                            this.edit(
                                edit_target.0.clone(),
                                edit_target.1,
                                edit_target.2.clone(),
                                window,
                                cx,
                            );
                        }
                        _ => {}
                    }
                }
                cx.notify();
            },
        );
        self.context_menu = Some(RowContextMenu {
            menu,
            position,
            _events: events,
        });
        cx.notify();
    }

    /// Puts a field in the variable's row with its value, to change it.
    pub(super) fn edit(
        &mut self,
        path: model::VarPath,
        parent: i64,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.model.read(cx).var_rows.clone();
        let Some(current) = rows.iter().find(|row| row.path == path) else {
            return;
        };
        let value = current.value.to_string();
        let field = cx.new(|cx| {
            let mut field = Input::field("New value", "", content(0.35), cx);
            field.set_text(value, cx);
            field
        });
        window.focus(&field.focus_handle(cx), cx);
        let events = cx.subscribe(&field, |this, field, _: &input::Submitted, cx| {
            let value = field.read(cx).content.to_string();
            if let Some(editing) = this.editing.take() {
                this.model.update(cx, |model, cx| {
                    model.set_variable(editing.parent, editing.name, value, cx)
                });
            }
            cx.notify();
        });
        self.editing = Some(Editing {
            path,
            parent,
            name,
            field,
            _events: events,
        });
        cx.notify();
    }

    // The console.

    pub(super) fn console_column(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (rows, can_type, live) = {
            let model = self.model.read(cx);
            (
                model.console_rows.clone(),
                model.can_console_evaluate(),
                model.live(),
            )
        };
        let count = rows.len();
        let entity = cx.entity();
        div()
            .id("debug-console")
            .debug_selector(|| "debug-console".into())
            .size_full()
            .flex()
            .flex_col()
            .child(heading("Console"))
            .child(
                uniform_list("debug-console-lines", count, move |range, _, cx| {
                    entity.update(cx, |this, cx| {
                        range
                            .filter_map(|ix| rows.get(ix).map(|row| this.console_row(ix, row, cx)))
                            .collect::<Vec<_>>()
                    })
                })
                .track_scroll(&self.console_scroll)
                .flex_1()
                .min_h_0(),
            )
            .child(
                div()
                    .id("debug-console-input")
                    .debug_selector(|| "debug-console-input".into())
                    .flex_shrink_0()
                    .h(px(28.))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .border_t_1()
                    .border_color(content(0.08))
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        let older = match event.keystroke.key.as_str() {
                            "up" => true,
                            "down" => false,
                            _ => return,
                        };
                        this.recall(older, cx);
                        cx.stop_propagation();
                    }))
                    .child(div().text_color(accent_color()).child("›"))
                    .child(match can_type {
                        true => div()
                            .flex_1()
                            .min_w_0()
                            .child(self.input.clone())
                            .into_any_element(),
                        false => div()
                            .flex_1()
                            .text_color(content(0.35))
                            .child(if !live {
                                "The session has ended."
                            } else {
                                "Take over the session to evaluate here."
                            })
                            .into_any_element(),
                    }),
            )
            .into_any_element()
    }

    fn console_row(&self, ix: usize, data: &ConsoleRow, cx: &mut Context<Self>) -> AnyElement {
        match data {
            ConsoleRow::Line(line) => {
                let copyable = matches!(line.tone, Tone::Result | Tone::Input);
                let copied = line.text.clone();
                let menu_text = line.text.clone();
                let menu_tone = line.tone;
                let group_name: SharedString = format!("debug-console-line-{ix}").into();
                div()
                    .id(("debug-console-line", ix))
                    .group(group_name.clone())
                    .h(px(ROW))
                    .w_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .whitespace_nowrap()
                    .font_family("monospace")
                    .map(|row| console_text(row, line))
                    .when(copyable, |row| {
                        let tip: SharedString = if line.tone == Tone::Input {
                            "Copy expression"
                        } else {
                            "Copy value"
                        }
                        .into();
                        let tip_hover = tip.clone();
                        row.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                let label = if menu_tone == Tone::Input {
                                    "Copy Expression"
                                } else {
                                    "Copy Value"
                                };
                                let text = menu_text.to_string();
                                let items =
                                    vec![MenuAction::new("copy", label).icon("copy").into()];
                                let menu = cx.new(|cx| {
                                    Menu::new("Console actions", items, window, cx).width(180.)
                                });
                                let events = cx.subscribe_in(
                                    &menu,
                                    window,
                                    move |this, _, event: &MenuEvent, _, cx| {
                                        this.context_menu = None;
                                        if let MenuEvent::Picked(id, _) = event
                                            && id.as_ref() == "copy"
                                        {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                text.clone(),
                                            ));
                                        }
                                        cx.notify();
                                    },
                                );
                                this.context_menu = Some(RowContextMenu {
                                    menu,
                                    position: event.position,
                                    _events: events,
                                });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .invisible()
                                .group_hover(group_name, |style| style.visible())
                                .child(
                                    icon_action(("debug-console-copy", ix), tip, "copy", true)
                                        .tooltip(move |_, cx| {
                                            cx.new(|_| Tip(tip_hover.clone())).into()
                                        })
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copied.to_string(),
                                            ));
                                        }),
                                ),
                        )
                    })
                    .into_any_element()
            }
            ConsoleRow::EvalVar {
                expression,
                row,
                expired,
            } => {
                let model = self.model.clone();
                let on_toggle: tree::PathAction = Rc::new({
                    let model = model.clone();
                    move |path, _, cx| {
                        model.update(cx, |model, cx| model.toggle(&path, cx));
                    }
                });
                let on_more: tree::PathAction = Rc::new(move |path, _, cx| {
                    model.update(cx, |model, cx| model.show_more(&path, cx));
                });
                let tab = cx.entity();
                let expression = expression.clone();
                let on_menu: tree::RowMenuAction = Rc::new(move |row, pos, window, cx| {
                    tab.update(cx, |this, cx| {
                        this.open_variable_menu(row, Some(expression.clone()), pos, window, cx)
                    });
                });
                tree::render_row(
                    "debug-console-var",
                    ix,
                    row,
                    on_toggle,
                    on_more,
                    Some(on_menu),
                    None,
                    Vec::new(),
                    *expired,
                )
            }
        }
    }
}
