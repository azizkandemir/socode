//! Find in the Database view: one bar over the console's text or the rows the
//! grid has loaded.

use super::*;
use regex::{Regex, RegexBuilder};
use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum FindTarget {
    Console,
    Results,
}

/// Plain text, whatever its case; the regex engine only folds the case.
pub(super) fn pattern(query: &str) -> Option<Regex> {
    if query.is_empty() {
        return None;
    }
    RegexBuilder::new(&regex::escape(query))
        .case_insensitive(true)
        .build()
        .ok()
}

/// NULL matches nothing.
pub(super) fn cell_matches(pattern: &Regex, value: Option<&str>) -> bool {
    value.is_some_and(|text| pattern.is_match(text))
}

impl DatabaseView {
    /// The result console `ix` shows as a grid.
    pub(super) fn grid_result(&self, ix: usize) -> Option<Arc<QueryResult>> {
        let console = self.consoles.get(ix)?;
        // A Redis string is drawn as text, not as a grid.
        let text = (console.redis_key.as_ref())
            .and_then(|key| key.meta.as_ref())
            .is_some_and(|meta| meta.kind == "string");
        if text || console.error.is_some() || console.plan.is_some() {
            return None;
        }
        (console.result.clone()).filter(|result| !result.columns.is_empty())
    }

    /// ⌘F: the grid when the keyboard is in it (or in a find over it), the
    /// console otherwise.
    pub(super) fn find_target(&self, window: &Window, cx: &Context<Self>) -> FindTarget {
        let in_bar = self.find_input.focus_handle(cx).is_focused(window);
        if self.grid_focus.is_focused(window) || (in_bar && self.find == Some(FindTarget::Results))
        {
            FindTarget::Results
        } else {
            FindTarget::Console
        }
    }

    pub(super) fn open_find(
        &mut self,
        target: FindTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.active_index() else {
            return;
        };
        let modal = self.pending.is_some()
            || self.rename.is_some()
            || self.dialog.is_some()
            || self.history_open
            || self.export_menu
            || self.preview.is_some()
            || self.redis_prompt.is_some()
            || self.redis_confirm.is_some();
        if modal {
            return;
        }
        let target = if self.results_hidden || self.grid_result(ix).is_none() {
            FindTarget::Console
        } else {
            target
        };
        if self.find.is_none() && target == FindTarget::Console {
            let editor = self.consoles[ix].editor.read(cx);
            let selected = editor.content[editor.selection_range()].to_owned();
            if !selected.is_empty() && !selected.contains('\n') {
                self.find_input
                    .update(cx, |field, cx| field.set_text(selected, cx));
            }
        }
        self.find = Some(target);
        let query = self.find_input.read(cx).content.len();
        self.find_input
            .update(cx, |field, cx| field.select_range(0..query, cx));
        window.focus(&self.find_input.focus_handle(cx), cx);
        self.step_find(None, cx);
    }

    /// Before a draw: another console or another result is searched again.
    pub(super) fn sync_find(&mut self, cx: &mut Context<Self>) {
        let seen = self.active_index().map(|ix| {
            let result = self.consoles[ix].result.as_ref();
            (ix, result.map_or(0, |r| Arc::as_ptr(r) as usize))
        });
        if self.find.is_some() && seen != self.find_seen {
            self.find_seen = seen;
            self.step_find(None, cx);
        }
    }

    /// Highlights the matches in console `ix` (none while the grid is
    /// searched) and returns them.
    pub(super) fn mark_console(&self, ix: usize, cx: &mut Context<Self>) -> Vec<Range<usize>> {
        let editor = &self.consoles[ix].editor;
        let ranges = match (&self.find_pattern, self.find) {
            (Some(pattern), Some(FindTarget::Console)) => (pattern
                .find_iter(&editor.read(cx).content))
            .map(|m| m.range())
            .collect(),
            _ => Vec::new(),
        };
        editor.update(cx, |input, cx| input.set_search_matches(ranges.clone(), cx));
        ranges
    }

    /// Searches again and shows the next match (`Some(true)`: the previous
    /// one), or with `None` the one at or after the caret or the selected
    /// cell. A cell counts as the range `n..n + 1` of its place in the grid.
    pub(super) fn step_find(&mut self, backwards: Option<bool>, cx: &mut Context<Self>) {
        let (Some(target), Some(ix)) = (self.find, self.active_index()) else {
            return;
        };
        let query = self.find_input.read(cx).content.to_string();
        self.find_pattern = pattern(&query);
        let editor = self.consoles[ix].editor.clone();
        let result = self.grid_result(ix);
        let cols = result.as_ref().map_or(1, |r| r.columns.len());
        let mut matches = self.mark_console(ix, cx);
        let mut at = editor.read(cx).selection_range().start;
        if let (FindTarget::Results, Some(pattern), Some(result)) =
            (target, &self.find_pattern, &result)
        {
            for (row, values) in result.rows.iter().enumerate() {
                for (col, value) in values.iter().enumerate() {
                    if cell_matches(pattern, value.as_deref()) {
                        matches.push(row * cols + col..row * cols + col + 1);
                    }
                }
            }
            at = (self.consoles[ix].selected).map_or(0, |(row, col)| row * cols + col);
        }
        let index = match backwards {
            None => matches.iter().position(|m| m.start >= at),
            Some(false) => matches.iter().position(|m| m.start > at),
            Some(true) => {
                (matches.iter().rposition(|m| m.start < at)).or(matches.len().checked_sub(1))
            }
        }
        .or((!matches.is_empty()).then_some(0));
        match (index.map(|i| matches[i].clone()), target) {
            (Some(range), FindTarget::Console) => {
                editor.update(cx, |input, cx| input.select_range(range, cx))
            }
            (Some(range), FindTarget::Results) => {
                let cell = (range.start / cols, range.start % cols);
                self.consoles[ix].selected = Some(cell);
                self.consoles[ix].anchor = None;
                self.reveal_cell(ix, cell);
            }
            (None, _) => {}
        }
        self.find_status = (!query.is_empty()).then(|| (index.map_or(0, |i| i + 1), matches.len()));
        cx.notify();
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.find.take() else {
            return;
        };
        for console in &self.consoles {
            (console.editor).update(cx, |input, cx| input.set_search_matches(Vec::new(), cx));
        }
        if let Some(ix) = self.active_index() {
            if target == FindTarget::Results && self.grid_result(ix).is_some() {
                window.focus(&self.grid_focus, cx);
            } else {
                window.focus(&self.consoles[ix].editor.focus_handle(cx), cx);
            }
        }
        cx.notify();
    }

    pub(super) fn find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let bad = matches!(self.find_status, Some((_, 0)));
        let status = match self.find_status {
            None => String::new(),
            Some((_, 0)) => "No results".to_owned(),
            Some((index, count)) => format!("{index} of {count}"),
        };
        div()
            .id("database-find-bar")
            .debug_selector(|| "database-find-bar".into())
            .h(px(34.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .border_b_1()
            .border_color(content(0.07))
            // A press on a button is not a wish to leave the field.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .child(
                div()
                    .h(px(26.))
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .px_2()
                    .rounded_md()
                    .border_1()
                    .border_color(if bad {
                        rgb(0xf87171).opacity(0.55).into()
                    } else {
                        content(0.1)
                    })
                    .bg(content(0.06))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.find_input.focus_handle(cx), cx)
                        }),
                    )
                    .child(div().flex_1().min_w_0().child(self.find_input.clone()))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(if bad {
                                rgb(0xf87171).into()
                            } else {
                                content(0.45)
                            })
                            .child(status),
                    ),
            )
            .child(
                icon_button("database-find-prev", "Previous Match (⇧↩)", "chevron-up")
                    .size(px(24.))
                    .on_click(cx.listener(|this, _, _, cx| this.step_find(Some(true), cx))),
            )
            .child(
                icon_button("database-find-next", "Next Match (↩)", "chevron-down")
                    .size(px(24.))
                    .on_click(cx.listener(|this, _, _, cx| this.step_find(Some(false), cx))),
            )
            .child(
                icon_button("database-find-close", "Close (Esc)", "x")
                    .size(px(24.))
                    .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_is_literal_and_ignores_case() {
        let dots = pattern("a.B").unwrap();
        let found: Vec<_> = dots.find_iter("a.b A.B axb").map(|m| m.range()).collect();
        assert_eq!(found, [0..3, 4..7]);
        assert!(pattern("").is_none());
        assert!(cell_matches(&pattern("ş(").unwrap(), Some("xŞ(")));
        assert!(!cell_matches(&pattern("null").unwrap(), None));
    }
}
