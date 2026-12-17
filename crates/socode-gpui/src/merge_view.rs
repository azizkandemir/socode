//! The three-way merge of one conflicted file, as IntelliJ shows it: our
//! version on the left, theirs on the right, and the result in the middle,
//! which starts as the common ancestor and can be edited. Each change has
//! buttons beside it to take it or leave it out; the three texts scroll
//! together.
use crate::{
    code_editor::{RowBand, SpanTint},
    input::{self, Input},
    modal,
    right_panel::{icon_action, stroke},
    theme::*,
};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla,
    KeyDownEvent, SharedString, Subscription, Task, Window, div, prelude::*, px, rgb,
};
use socode_core::merge3::{Chunk, ChunkKind, Merge, Pane, Side};
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    ops::Range,
    time::Duration,
};

/// Width of the column of buttons between two texts.
const GUTTER: f32 = 46.;
const BUTTON: f32 = 18.;
/// Earlier states kept so undoing in the result brings a change back.
const SNAPSHOTS: usize = 100;

const CONFLICT: u32 = 0xf87171;
const CHANGED: u32 = 0x60a5fa;
const ADDED: u32 = 0x4ade80;
const REMOVED: u32 = 0x9ca3af;

pub(crate) enum MergeViewEvent {
    /// Resolve the file with this text.
    Apply(String),
    Cancel,
}

fn pane_index(pane: Pane) -> usize {
    match pane {
        Pane::Ours => 0,
        Pane::Result => 1,
        Pane::Theirs => 2,
    }
}
fn side_pane(side: Side) -> Pane {
    match side {
        Side::Ours => Pane::Ours,
        Side::Theirs => Pane::Theirs,
    }
}

fn fingerprint(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Syntax colours for one text, with nothing else an editor would mark.
fn highlight(path: &str, text: &str) -> Option<crate::editor_analysis::Analysis> {
    let mut analysis = if crate::editor_syntax::supports(path) {
        let session = std::sync::Mutex::new(None);
        crate::editor_syntax::analyze(&session, path, text, None).ok()?
    } else {
        crate::editor_analysis::analyze(path, text, None).ok()?
    };
    analysis.folds.clear();
    analysis.changes.clear();
    analysis.diagnostics.clear();
    analysis.hints.clear();
    Some(analysis)
}

fn tone(chunk: &Chunk) -> u32 {
    match chunk.kind {
        ChunkKind::Conflict => CONFLICT,
        _ if chunk.base.is_empty() => ADDED,
        ChunkKind::Ours if chunk.ours.is_empty() => REMOVED,
        ChunkKind::Theirs if chunk.theirs.is_empty() => REMOVED,
        _ => CHANGED,
    }
}

/// The tinted rows of one text.
fn bands(merge: &Merge, pane: Pane) -> Vec<RowBand> {
    let mut out = Vec::new();
    for chunk in merge.chunks() {
        let shown = match pane {
            Pane::Ours => chunk.changed_by(Side::Ours),
            Pane::Theirs => chunk.changed_by(Side::Theirs),
            Pane::Result => !chunk.resolved(),
        };
        if !shown {
            continue;
        }
        let waiting = match pane {
            Pane::Ours => chunk.pending(Side::Ours),
            Pane::Theirs => chunk.pending(Side::Theirs),
            Pane::Result => true,
        };
        let color: Hsla = rgb(tone(chunk)).into();
        out.push(RowBand {
            rows: chunk.lines(pane).clone(),
            color: color.opacity(if waiting { 0.17 } else { 0.06 }),
        });
    }
    out
}

/// The names the three texts go by in ids, left to right.
const PANE_NAMES: [&str; 3] = ["ours", "result", "theirs"];

/// One text's own find bar.
struct Find {
    field: Entity<Input>,
    open: bool,
    match_case: bool,
    matches: Vec<Range<usize>>,
    /// The match Previous and Next count from.
    index: usize,
    task: Option<Task<()>>,
}

/// Where each line of a text starts, with its end after the last.
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
    if starts.last() != Some(&text.len()) {
        starts.push(text.len());
    }
    starts
}

/// A line of a text without its end.
fn line_at<'a>(text: &'a str, starts: &[usize], row: usize) -> Option<(usize, &'a str)> {
    let (from, to) = (*starts.get(row)?, *starts.get(row + 1)?);
    Some((from, text[from..to].trim_end_matches(['\n', '\r'])))
}

/// The parts of the changed lines that differ, for the three texts: what a
/// side still offers against the lines the result has in their place, line
/// by line. They are tinted over the row's own band.
fn span_tints(merge: &Merge, texts: [&str; 3]) -> [Vec<SpanTint>; 3] {
    let starts = texts.map(line_starts);
    let mut out: [Vec<SpanTint>; 3] = Default::default();
    for chunk in merge.chunks() {
        let color: Hsla = rgb(tone(chunk)).into();
        let color = color.opacity(0.3);
        let mut in_result: Vec<Range<usize>> = Vec::new();
        for side in [Side::Ours, Side::Theirs] {
            if !chunk.changed_by(side) || !chunk.pending(side) {
                continue;
            }
            let ix = pane_index(side_pane(side));
            for (row, result_row) in chunk.range(side).clone().zip(chunk.result.clone()) {
                let (Some((from, line)), Some((result_from, result_line))) = (
                    line_at(texts[ix], &starts[ix], row),
                    line_at(texts[1], &starts[1], result_row),
                ) else {
                    continue;
                };
                let Some([old, new]) = crate::diff_view::changed_bytes(result_line, line) else {
                    continue;
                };
                out[ix].extend(new.into_iter().map(|range| SpanTint {
                    range: from + range.start..from + range.end,
                    color,
                }));
                in_result
                    .extend((old.into_iter()).map(|r| result_from + r.start..result_from + r.end));
            }
        }
        // Both sides may point at the same words of the result.
        in_result.sort_by_key(|range| range.start);
        let mut joined: Vec<Range<usize>> = Vec::new();
        for range in in_result {
            match joined.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => joined.push(range),
            }
        }
        out[1].extend(joined.into_iter().map(|range| SpanTint { range, color }));
    }
    out
}

pub(crate) struct MergeView {
    path: String,
    labels: [SharedString; 2],
    merge: Merge,
    /// Ours, the result, theirs.
    panes: [Entity<Input>; 3],
    /// A find bar for each text, searching only that one.
    finds: [Find; 3],
    /// Each text's scroll position as last seen, to tell which one moved.
    scrolls: [f32; 3],
    /// States before each change taken, by the result text they had.
    snapshots: Vec<(u64, Merge)>,
    /// The change Previous and Next count from.
    current: Option<usize>,
    /// Apply was pressed with changes left over and waits to be confirmed.
    confirming: bool,
    highlight_request: u64,
    _highlights: Vec<Task<()>>,
    _result_highlight: Option<Task<()>>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}
impl EventEmitter<MergeViewEvent> for MergeView {}
impl Focusable for MergeView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MergeView {
    pub(crate) fn new(
        path: String,
        labels: [String; 2],
        base: &str,
        ours: &str,
        theirs: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let merge = Merge::new(base, ours, theirs);
        let texts = [ours.to_string(), merge.result(), theirs.to_string()];
        let panes: [Entity<Input>; 3] = std::array::from_fn(|ix| {
            let text = texts[ix].clone();
            let path = path.clone();
            cx.new(|cx| {
                let mut input = Input::editor(cx);
                input.set_editor_path(path);
                // Lines of the three texts sit beside each other only while
                // each takes one row.
                input.set_word_wrap(false, cx);
                input.reload_file(text, false, cx);
                input.set_read_only(ix != 1);
                input
            })
        });
        let mut subscriptions = vec![cx.subscribe(&panes[1], |this, _, _: &input::Changed, cx| {
            this.result_edited(cx)
        })];
        for (ix, pane) in panes.iter().enumerate() {
            subscriptions.push(cx.observe(pane, move |this, _, cx| this.scrolled(ix, cx)));
        }
        let finds: [Find; 3] = std::array::from_fn(|ix| {
            let field = cx.new(|cx| {
                let mut field = Input::field("Find", "Find", content(0.35), cx);
                field.set_font_size(12.);
                field
            });
            subscriptions.push(
                cx.subscribe(&field, move |this, _, _: &input::Changed, cx| {
                    this.find(ix, true, cx)
                }),
            );
            subscriptions.push(
                cx.subscribe(&field, move |this, _, _: &input::Submitted, cx| {
                    this.step_find(ix, false, cx)
                }),
            );
            Find {
                field,
                open: false,
                match_case: false,
                matches: Vec::new(),
                index: 0,
                task: None,
            }
        });
        let focus = cx.focus_handle();
        let result_focus = panes[1].focus_handle(cx);
        window.focus(&result_focus, cx);
        let mut this = Self {
            path,
            labels: labels.map(SharedString::from),
            merge,
            panes,
            finds,
            scrolls: [0.; 3],
            snapshots: Vec::new(),
            current: None,
            confirming: false,
            highlight_request: 0,
            _highlights: Vec::new(),
            _result_highlight: None,
            focus,
            _subscriptions: subscriptions,
        };
        this.paint_bands(cx);
        for ix in [0, 2] {
            this.highlight_pane(ix, cx);
        }
        this.highlight_result(false, cx);
        this
    }

    #[cfg(test)]
    pub(crate) fn merge(&self) -> &Merge {
        &self.merge
    }
    #[cfg(test)]
    pub(crate) fn result_text(&self, cx: &gpui::App) -> String {
        self.panes[1].read(cx).content.to_string()
    }

    fn paint_bands(&mut self, cx: &mut Context<Self>) {
        for pane in Pane::ALL {
            let rows = bands(&self.merge, pane);
            self.panes[pane_index(pane)].update(cx, |input, cx| input.set_row_bands(rows, cx));
        }
        let texts: [gpui::SharedString; 3] =
            std::array::from_fn(|ix| self.panes[ix].read(cx).content.clone());
        let tints = span_tints(&self.merge, [&texts[0], &texts[1], &texts[2]]);
        for (pane, spans) in self.panes.iter().zip(tints) {
            pane.update(cx, |input, cx| input.set_span_tints(spans, cx));
        }
    }

    fn highlight_pane(&mut self, ix: usize, cx: &mut Context<Self>) {
        let text = self.panes[ix].read(cx).content.clone();
        let path = self.path.clone();
        let pane = self.panes[ix].clone();
        self._highlights.push(cx.spawn(async move |_, cx| {
            let source = text.clone();
            let work = cx
                .background_executor()
                .spawn(async move { highlight(&path, &source) });
            let Some(analysis) = work.await else {
                return;
            };
            pane.update(cx, |input, cx| {
                if input.content == text {
                    input.set_editor_analysis(analysis, cx);
                }
            });
        }));
    }

    /// Colours the result again, after a pause when it is being typed in.
    fn highlight_result(&mut self, wait: bool, cx: &mut Context<Self>) {
        self.highlight_request += 1;
        let request = self.highlight_request;
        let path = self.path.clone();
        let pane = self.panes[1].clone();
        self._result_highlight = Some(cx.spawn(async move |this, cx| {
            if wait {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
            }
            let text = pane.read_with(cx, |input, _| input.content.clone());
            let source = text.clone();
            let work = cx
                .background_executor()
                .spawn(async move { highlight(&path, &source) });
            let Some(analysis) = work.await else {
                return;
            };
            let current = this
                .read_with(cx, |this, _| this.highlight_request == request)
                .unwrap_or(false);
            if current {
                pane.update(cx, |input, cx| {
                    if input.content == text {
                        input.set_editor_analysis(analysis, cx);
                    }
                });
            }
        }));
    }

    /// The result was typed in, or undone to an earlier state.
    fn result_edited(&mut self, cx: &mut Context<Self>) {
        let text = self.panes[1].read(cx).content.clone();
        if text.as_ref() == self.merge.result() {
            return;
        }
        let mark = fingerprint(&text);
        let earlier = (self.snapshots.iter())
            .rposition(|(found, merge)| *found == mark && merge.result() == text.as_ref());
        match earlier {
            // Undo went back to before a change was taken: it waits again.
            Some(at) => self.merge = self.snapshots[at].1.clone(),
            None => self.merge.edited(&text),
        }
        self.confirming = false;
        self.paint_bands(cx);
        self.highlight_result(true, cx);
        self.result_find_stale(cx);
        cx.notify();
    }

    fn remember(&mut self) {
        let text = self.merge.result();
        if self.snapshots.len() == SNAPSHOTS {
            self.snapshots.remove(0);
        }
        self.snapshots
            .push((fingerprint(&text), self.merge.clone()));
    }

    /// Writes the model's result into the editor as one edit that undo can
    /// take back, touching only the part that differs.
    fn write_result(&mut self, cx: &mut Context<Self>) {
        let new = self.merge.result();
        let old = self.panes[1].read(cx).content.clone();
        if old.as_ref() == new {
            return;
        }
        let (a, b) = (old.as_bytes(), new.as_bytes());
        let mut prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
            prefix -= 1;
        }
        let room = a.len().min(b.len()) - prefix;
        let mut suffix = (a.iter().rev().zip(b.iter().rev()))
            .take(room)
            .take_while(|(x, y)| x == y)
            .count();
        while !old.is_char_boundary(a.len() - suffix) || !new.is_char_boundary(b.len() - suffix) {
            suffix -= 1;
        }
        let range = prefix..a.len() - suffix;
        let text = new[prefix..b.len() - suffix].to_string();
        self.panes[1].update(cx, |input, cx| input.replace_bytes(range, &text, 0, cx));
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.confirming = false;
        self.write_result(cx);
        self.paint_bands(cx);
        self.highlight_result(false, cx);
        self.result_find_stale(cx);
        cx.notify();
    }

    fn accept(&mut self, chunk: usize, side: Side, cx: &mut Context<Self>) {
        self.remember();
        self.merge.accept(chunk, side);
        self.current = Some(chunk);
        self.changed(cx);
    }
    fn ignore(&mut self, chunk: usize, side: Side, cx: &mut Context<Self>) {
        self.merge.ignore(chunk, side);
        self.current = Some(chunk);
        self.changed(cx);
    }
    fn apply_non_conflicting(&mut self, only: Option<Side>, cx: &mut Context<Self>) {
        if !self.merge.has_non_conflicting(only) {
            return;
        }
        self.remember();
        self.merge.apply_non_conflicting(only);
        self.changed(cx);
    }
    fn accept_all(&mut self, side: Side, cx: &mut Context<Self>) {
        self.remember();
        self.merge.accept_all(side);
        self.changed(cx);
    }

    /// Goes to the next (or previous) change still waiting.
    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let open: Vec<usize> = (self.merge.chunks().iter().enumerate())
            .filter(|(_, chunk)| !chunk.resolved())
            .map(|(ix, _)| ix)
            .collect();
        let next = match (self.current, forward) {
            (Some(at), true) => open.iter().find(|ix| **ix > at).or(open.first()),
            (Some(at), false) => open.iter().rev().find(|ix| **ix < at).or(open.last()),
            (None, true) => open.first(),
            (None, false) => open.last(),
        };
        let Some(next) = next.copied() else {
            return;
        };
        self.current = Some(next);
        let row = self.merge.chunks()[next].result.start;
        self.panes[1].update(cx, |input, cx| {
            let height = input.viewport_height();
            let top = input.row_top(row);
            input.set_scroll_top(top - height / 3., cx);
        });
        cx.notify();
    }

    /// One text scrolled: the other two follow, keeping the lines at the
    /// middle of the view beside each other.
    fn scrolled(&mut self, ix: usize, cx: &mut Context<Self>) {
        let now = self.panes[ix].read(cx).scroll_top();
        if (now - self.scrolls[ix]).abs() < 0.5 {
            return;
        }
        self.scrolls[ix] = now;
        let (first, step, height) = {
            let input = self.panes[ix].read(cx);
            let first = input.row_top(0);
            (first, input.row_top(1) - first, input.viewport_height())
        };
        if step <= 0. || height <= 0. {
            return;
        }
        let from = Pane::ALL[ix];
        let line = ((now + height / 2. - first) / step).max(0.);
        for (other, to) in Pane::ALL.into_iter().enumerate() {
            if other == ix {
                continue;
            }
            let target = first + self.merge.map_line(from, to, line) * step - height / 2.;
            self.scrolls[other] = self.panes[other].update(cx, |input, cx| {
                input.set_scroll_top(target, cx);
                input.scroll_top()
            });
        }
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        if self.merge.unresolved() > 0 && !self.confirming {
            self.confirming = true;
            cx.notify();
            return;
        }
        let text = self.panes[1].read(cx).content.to_string();
        cx.emit(MergeViewEvent::Apply(text));
    }

    /// The text a find key is meant for: the one holding the keyboard, in
    /// itself or in its find bar, and the result when none does.
    fn find_target(&self, window: &Window, cx: &gpui::App) -> usize {
        (0..3)
            .find(|&ix| {
                self.panes[ix].focus_handle(cx).is_focused(window)
                    || self.finds[ix].field.focus_handle(cx).is_focused(window)
            })
            .unwrap_or(1)
    }

    fn open_find(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let reopened = !self.finds[ix].open;
        // What is selected in the text is what to look for, also when the
        // bar is open already. From the bar's own field the selection is
        // only the match it went to, and the query stays as typed.
        if reopened || self.panes[ix].focus_handle(cx).is_focused(window) {
            let pane = self.panes[ix].read(cx);
            let selected = pane.content[pane.selection_range()].to_owned();
            if !selected.is_empty() && !selected.contains('\n') {
                // Its `Changed` searches for it.
                self.finds[ix]
                    .field
                    .update(cx, |field, cx| field.set_text(selected, cx));
            }
        }
        self.finds[ix].open = true;
        // The query that was left is selected, so typing replaces it.
        let query = self.finds[ix].field.read(cx).content.len();
        if query > 0 {
            self.find(ix, true, cx);
            self.finds[ix]
                .field
                .update(cx, |field, cx| field.select_range(0..query, cx));
        }
        window.focus(&self.finds[ix].field.focus_handle(cx), cx);
        cx.notify();
    }

    fn close_find(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let find = &mut self.finds[ix];
        find.open = false;
        find.task = None;
        find.matches.clear();
        self.panes[ix].update(cx, |pane, cx| pane.set_search_matches(Vec::new(), cx));
        window.focus(&self.panes[ix].focus_handle(cx), cx);
        cx.notify();
    }

    /// Searches one text for its bar's query. `select` goes to the match at
    /// or after the one that was current; without it the caret stays.
    fn find(&mut self, ix: usize, select: bool, cx: &mut Context<Self>) {
        let source = self.panes[ix].read(cx).content.clone();
        let query = self.finds[ix].field.read(cx).content.clone();
        let case = self.finds[ix].match_case;
        let previous = (self.finds[ix].matches.get(self.finds[ix].index)).map_or(0, |m| m.start);
        self.finds[ix].task = Some(cx.spawn(async move |this, cx| {
            let text = source.clone();
            let found = cx
                .background_executor()
                .spawn(async move {
                    crate::editor_analysis::search(&text, &query, "", case, false, false)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.panes[ix].read(cx).content != source {
                    return;
                }
                let matches: Vec<Range<usize>> = found
                    .map(|found| found.matches.iter().map(|m| m.from..m.to).collect())
                    .unwrap_or_default();
                let find = &mut this.finds[ix];
                find.index = (matches.iter())
                    .position(|m| m.start >= previous)
                    .unwrap_or(0);
                find.matches = matches.clone();
                this.panes[ix].update(cx, |pane, cx| pane.set_search_matches(matches, cx));
                if select {
                    this.show_match(ix, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The result changed under its find bar: its matches are found again,
    /// leaving the caret where it is typing.
    fn result_find_stale(&mut self, cx: &mut Context<Self>) {
        if self.finds[1].open {
            self.find(1, false, cx);
        }
    }

    fn show_match(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(found) = self.finds[ix].matches.get(self.finds[ix].index).cloned() else {
            return;
        };
        self.panes[ix].update(cx, |pane, cx| {
            pane.select_range(found, cx);
            let row = pane.cursor_location().0 - 1;
            pane.reveal_row(row, cx);
        });
    }

    fn step_find(&mut self, ix: usize, backwards: bool, cx: &mut Context<Self>) {
        let find = &mut self.finds[ix];
        if find.matches.is_empty() {
            return;
        }
        find.index = (find.index as isize + if backwards { -1 } else { 1 })
            .rem_euclid(find.matches.len() as isize) as usize;
        self.show_match(ix, cx);
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        let command = keys.modifiers.platform || keys.modifiers.control;
        let ix = self.find_target(window, cx);
        let open = self.finds[ix].open;
        match keys.key.as_str() {
            "f7" => self.step(!keys.modifiers.shift, cx),
            "f" if command && !keys.modifiers.alt => self.open_find(ix, window, cx),
            "escape" if open => self.close_find(ix, window, cx),
            "f3" if open => self.step_find(ix, keys.modifiers.shift, cx),
            "g" if open && command => self.step_find(ix, keys.modifiers.shift, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// One text's find bar: the query with its count, Match Case, the two
    /// steps and Close.
    fn find_bar(&self, ix: usize, cx: &mut Context<Self>) -> gpui::Div {
        let name = PANE_NAMES[ix];
        let find = &self.finds[ix];
        let empty = find.field.read(cx).content.is_empty();
        let bad =
            !empty && find.matches.is_empty() && find.task.as_ref().is_none_or(Task::is_ready);
        let count = if empty {
            String::new()
        } else if find.matches.is_empty() {
            if bad {
                "No results".into()
            } else {
                String::new()
            }
        } else {
            format!(
                "{} of {}{}",
                find.index + 1,
                find.matches.len().min(999),
                if find.matches.len() > 999 { "+" } else { "" }
            )
        };
        let found = !find.matches.is_empty();
        let case = find.match_case;
        let query = div()
            .id(SharedString::from(format!("merge-find-query-{name}")))
            .debug_selector(move || format!("merge-find-query-{name}"))
            .h(px(24.))
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .rounded_md()
            .border_1()
            .border_color(if bad {
                rgb(CONFLICT).opacity(0.55).into()
            } else {
                content(0.1)
            })
            .bg(content(0.06))
            // Anywhere in the box, not only on its text.
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    window.focus(&this.finds[ix].field.focus_handle(cx), cx)
                }),
            )
            .child(div().flex_1().min_w_0().child(find.field.clone()))
            .child(
                div()
                    .debug_selector(move || format!("merge-find-count-{name}"))
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(if bad {
                        rgb(CONFLICT).into()
                    } else {
                        content(0.45)
                    })
                    .child(count),
            );
        div()
            .flex_1()
            .min_w_0()
            .h(px(32.))
            .px_2()
            .flex()
            .items_center()
            .gap_1()
            // A press on a button is not a wish to leave the field.
            .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                window.prevent_default()
            })
            .child(query)
            .child(
                icon_action(
                    SharedString::from(format!("merge-find-case-{name}")),
                    "Match Case",
                    "case-sensitive",
                    true,
                )
                .debug_selector(move || format!("merge-find-case-{name}"))
                .tooltip(tip("Match Case"))
                .aria_toggled(if case {
                    gpui::Toggled::True
                } else {
                    gpui::Toggled::False
                })
                .when(case, |d| d.bg(accent_color().opacity(0.25)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.finds[ix].match_case = !this.finds[ix].match_case;
                    this.find(ix, true, cx);
                })),
            )
            .child(
                icon_action(
                    SharedString::from(format!("merge-find-previous-{name}")),
                    "Previous Match",
                    "chevron-up",
                    found,
                )
                .debug_selector(move || format!("merge-find-previous-{name}"))
                .tooltip(tip("Previous Match (Shift+Enter)"))
                .on_click(cx.listener(move |this, _, _, cx| this.step_find(ix, true, cx))),
            )
            .child(
                icon_action(
                    SharedString::from(format!("merge-find-next-{name}")),
                    "Next Match",
                    "chevron-down",
                    found,
                )
                .debug_selector(move || format!("merge-find-next-{name}"))
                .tooltip(tip("Next Match (Enter)"))
                .on_click(cx.listener(move |this, _, _, cx| this.step_find(ix, false, cx))),
            )
            .child(
                icon_action(
                    SharedString::from(format!("merge-find-close-{name}")),
                    "Close Find",
                    "x",
                    true,
                )
                .debug_selector(move || format!("merge-find-close-{name}"))
                .tooltip(tip("Close Find (Escape)"))
                .on_click(cx.listener(move |this, _, window, cx| this.close_find(ix, window, cx))),
            )
    }

    /// The button in a text's title that opens its find bar.
    fn find_button(&self, ix: usize, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let name = PANE_NAMES[ix];
        let open = self.finds[ix].open;
        icon_action(
            SharedString::from(format!("merge-find-{name}")),
            "Find in this text",
            "search",
            true,
        )
        .debug_selector(move || format!("merge-find-{name}"))
        .tooltip(tip("Find in this text"))
        .when(open, |d| d.bg(content(0.1)))
        .on_click(cx.listener(move |this, _, window, cx| {
            if this.finds[ix].open {
                this.close_find(ix, window, cx)
            } else {
                this.open_find(ix, window, cx)
            }
        }))
    }

    fn mini_button(
        id: String,
        label: String,
        icon_path: &'static str,
        color: Hsla,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(SharedString::from(id.clone()))
            .debug_selector(move || id.clone())
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(label))
            .size(px(BUTTON))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|s| s.bg(content(0.12)))
            .child(icon(icon_path, 13.).text_color(color))
    }

    /// The buttons between a side and the result: take or leave each change
    /// that side still offers, level with its first line.
    fn gutter(&self, side: Side, cx: &mut Context<Self>) -> AnyElement {
        let pane = self.panes[pane_index(side_pane(side))].read(cx);
        let scroll = pane.scroll_top();
        let height = pane.viewport_height();
        let step = pane.row_top(1) - pane.row_top(0);
        let name = match side {
            Side::Ours => "ours",
            Side::Theirs => "theirs",
        };
        let mut column = div()
            .w(px(GUTTER))
            .h_full()
            .flex_shrink_0()
            .relative()
            .overflow_hidden()
            .border_l_1()
            .border_r_1()
            .border_color(stroke());
        for (ix, chunk) in self.merge.chunks().iter().enumerate() {
            if !chunk.pending(side) {
                continue;
            }
            let top = pane.row_top(chunk.range(side).start) - scroll + (step - BUTTON) / 2.;
            if top < -BUTTON || (height > 0. && top > height) {
                continue;
            }
            let color: Hsla = rgb(tone(chunk)).into();
            let take = Self::mini_button(
                format!("merge-accept-{name}-{ix}"),
                format!(
                    "Accept change {} from {}",
                    ix + 1,
                    self.labels[side as usize]
                ),
                match side {
                    Side::Ours => "chevron-right",
                    Side::Theirs => "chevron-left",
                },
                color,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.accept(ix, side, cx)));
            let leave = Self::mini_button(
                format!("merge-ignore-{name}-{ix}"),
                format!(
                    "Ignore change {} from {}",
                    ix + 1,
                    self.labels[side as usize]
                ),
                "x",
                content(0.55),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.ignore(ix, side, cx)));
            let row = div()
                .absolute()
                .top(px(top))
                .left_0()
                .right_0()
                .h(px(BUTTON))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(2.));
            column = column.child(match side {
                Side::Ours => row.child(leave).child(take),
                Side::Theirs => row.child(take).child(leave),
            });
        }
        column.into_any_element()
    }

    fn title(label: impl Into<SharedString>, hint: &'static str) -> gpui::Div {
        div()
            .flex_1()
            .min_w_0()
            .h(px(28.))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(12.))
            .child(
                div()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(content(0.85))
                    .child(label.into()),
            )
            .child(div().flex_shrink_0().text_color(content(0.4)).child(hint))
            .child(div().flex_1())
    }

    fn tool(id: &'static str, label: &'static str, enabled: bool) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .debug_selector(|| id.into())
            .role(gpui::Role::Button)
            .aria_label(label)
            .h(px(24.))
            .px_2()
            .flex()
            .flex_shrink_0()
            .items_center()
            .rounded_md()
            .text_size(px(12.))
            .whitespace_nowrap()
            .text_color(content(if enabled { 0.75 } else { 0.3 }))
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(content(0.08)).text_color(content(1.)))
            })
            .child(label)
    }
}

impl Render for MergeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.merge.unresolved();
        let conflicts = self.merge.conflicts();
        let status = if open == 0 {
            "All changes have been processed".to_string()
        } else {
            format!(
                "{open} change{} left, {conflicts} conflict{}",
                if open == 1 { "" } else { "s" },
                if conflicts == 1 { "" } else { "s" },
            )
        };
        let (ours, theirs, all) = (
            self.merge.has_non_conflicting(Some(Side::Ours)),
            self.merge.has_non_conflicting(Some(Side::Theirs)),
            self.merge.has_non_conflicting(None),
        );
        let toolbar = div()
            .h(px(36.))
            .flex_shrink_0()
            .px_3()
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(stroke())
            .child(
                div()
                    .mr_1()
                    .text_size(px(12.))
                    .text_color(content(0.45))
                    .child("Apply non-conflicting changes:"),
            )
            .child(Self::tool("merge-apply-ours", "Left", ours).on_click(
                cx.listener(|this, _, _, cx| this.apply_non_conflicting(Some(Side::Ours), cx)),
            ))
            .child(
                Self::tool("merge-apply-all", "All", all)
                    .on_click(cx.listener(|this, _, _, cx| this.apply_non_conflicting(None, cx))),
            )
            .child(Self::tool("merge-apply-theirs", "Right", theirs).on_click(
                cx.listener(|this, _, _, cx| this.apply_non_conflicting(Some(Side::Theirs), cx)),
            ))
            .child(div().w(px(1.)).h(px(16.)).mx_2().bg(stroke()))
            .child(
                icon_button_enabled(
                    "merge-previous",
                    "Previous change (Shift+F7)",
                    "arrow-up",
                    open > 0,
                )
                .debug_selector(|| "merge-previous".into())
                .on_click(cx.listener(|this, _, _, cx| this.step(false, cx))),
            )
            .child(
                icon_button_enabled("merge-next", "Next change (F7)", "arrow-down", open > 0)
                    .debug_selector(|| "merge-next".into())
                    .on_click(cx.listener(|this, _, _, cx| this.step(true, cx))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .debug_selector(|| "merge-status".into())
                    .text_size(px(12.))
                    .text_color(if conflicts > 0 {
                        rgb(CONFLICT).into()
                    } else {
                        content(0.55)
                    })
                    .child(status),
            );
        let titles = div()
            .flex_shrink_0()
            .flex()
            .border_b_1()
            .border_color(stroke())
            .child(Self::title(self.labels[0].clone(), "yours").child(self.find_button(0, cx)))
            .child(div().w(px(GUTTER)).flex_shrink_0())
            .child(Self::title("Result", "").child(self.find_button(1, cx)))
            .child(div().w(px(GUTTER)).flex_shrink_0())
            .child(Self::title(self.labels[1].clone(), "theirs").child(self.find_button(2, cx)));
        // One row for the three bars, so the texts under them stay level
        // whichever of them are open.
        let finding = self.finds.iter().any(|find| find.open);
        let find_cell = |this: &Self, ix: usize, cx: &mut Context<Self>| {
            if this.finds[ix].open {
                this.find_bar(ix, cx)
            } else {
                div().flex_1().min_w_0()
            }
        };
        let finds = finding.then(|| {
            div()
                .flex_shrink_0()
                .flex()
                .border_b_1()
                .border_color(stroke())
                .child(find_cell(self, 0, cx))
                .child(div().w(px(GUTTER)).flex_shrink_0())
                .child(find_cell(self, 1, cx))
                .child(div().w(px(GUTTER)).flex_shrink_0())
                .child(find_cell(self, 2, cx))
        });
        let pane = |ix: usize| {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .child(self.panes[ix].clone())
        };
        let body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(pane(0))
            .child(self.gutter(Side::Ours, cx))
            .child(pane(1))
            .child(self.gutter(Side::Theirs, cx))
            .child(pane(2));
        let footer = div()
            .flex_shrink_0()
            .px_4()
            .py_3()
            .flex()
            .items_center()
            .gap_2()
            .border_t_1()
            .border_color(stroke())
            .child(
                modal::ghost_button("merge-accept-left", "Accept Left")
                    .debug_selector(|| "merge-accept-left".into())
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.accept_all(Side::Ours, cx))),
            )
            .child(
                modal::ghost_button("merge-accept-right", "Accept Right")
                    .debug_selector(|| "merge-accept-right".into())
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.accept_all(Side::Theirs, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .text_color(rgb(0xfbbf24))
                    .when(self.confirming, |d| {
                        d.child(format!(
                            "{open} change{} not processed yet. Apply the result as it is?",
                            if open == 1 { " was" } else { "s were" },
                        ))
                    }),
            )
            .child(
                modal::ghost_button("merge-cancel", "Cancel")
                    .debug_selector(|| "merge-cancel".into())
                    .cursor_pointer()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(MergeViewEvent::Cancel))),
            )
            .child(
                modal::primary_button(
                    "merge-apply",
                    if self.confirming {
                        "Apply anyway"
                    } else {
                        "Apply"
                    },
                )
                .debug_selector(|| "merge-apply".into())
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .key_context("MergeView")
            .on_key_down(cx.listener(Self::key))
            // Shift+Enter in a find field steps back. The field takes the
            // key as its own Newline, so it is caught on the way down.
            .capture_action(cx.listener(|this, _: &input::Newline, window, cx| {
                let field = (0..3).find(|&ix| {
                    this.finds[ix].open && this.finds[ix].field.focus_handle(cx).is_focused(window)
                });
                if let Some(ix) = field {
                    this.step_find(ix, true, cx);
                    cx.stop_propagation();
                }
            }))
            .child(toolbar)
            .child(titles)
            .children(finds)
            .child(body)
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    const BASE: &str = "one\ntwo\nthree\nfour\nfive\nsix\n";
    const OURS: &str = "ONE\ntwo\nthree\nours\nfive\nsix\n";
    const THEIRS: &str = "one\ntwo\nthree\ntheirs\nfive\nSIX\n";

    fn open(cx: &mut TestAppContext) -> gpui::WindowHandle<MergeView> {
        cx.update(|cx| {
            cx.open_window(Default::default(), |window, cx| {
                cx.new(|cx| {
                    MergeView::new(
                        "notes.txt".into(),
                        ["main".into(), "topic".into()],
                        BASE,
                        OURS,
                        THEIRS,
                        window,
                        cx,
                    )
                })
            })
            .unwrap()
        })
    }

    fn click(visual: &mut VisualTestContext, selector: &'static str) {
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not on screen"));
        visual.simulate_click(bounds.center(), Default::default());
        visual.run_until_parked();
    }

    #[gpui::test]
    fn changes_are_taken_by_their_buttons_and_the_result_is_applied(cx: &mut TestAppContext) {
        let window = open(cx);
        let view = window.root(cx).unwrap();
        let visual = &mut VisualTestContext::from_window(window.into(), cx);
        visual.run_until_parked();
        view.read_with(visual, |view, cx| {
            assert_eq!(
                view.result_text(cx),
                BASE,
                "the result starts as the ancestor"
            );
            assert_eq!(view.merge().unresolved(), 3);
            assert_eq!(view.merge().conflicts(), 1);
        });
        // Everything only one side changed goes in at once.
        click(visual, "merge-apply-all");
        view.read_with(visual, |view, cx| {
            assert_eq!(view.result_text(cx), "ONE\ntwo\nthree\nfour\nfive\nSIX\n");
            assert_eq!(view.merge().unresolved(), 1);
        });
        // The conflict: take theirs, leave ours out.
        click(visual, "merge-accept-theirs-1");
        click(visual, "merge-ignore-ours-1");
        view.read_with(visual, |view, cx| {
            assert_eq!(view.result_text(cx), "ONE\ntwo\nthree\ntheirs\nfive\nSIX\n");
            assert_eq!(view.merge().unresolved(), 0);
        });
        let applied = std::rc::Rc::new(std::cell::RefCell::new(None));
        let seen = applied.clone();
        let _subscription = visual.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &MergeViewEvent, _| {
                if let MergeViewEvent::Apply(text) = event {
                    *seen.borrow_mut() = Some(text.clone());
                }
            })
        });
        click(visual, "merge-apply");
        assert_eq!(
            applied.borrow().as_deref(),
            Some("ONE\ntwo\nthree\ntheirs\nfive\nSIX\n")
        );
    }

    #[gpui::test]
    fn applying_with_changes_left_asks_first_and_typing_keeps_the_chunks(cx: &mut TestAppContext) {
        let window = open(cx);
        let view = window.root(cx).unwrap();
        let visual = &mut VisualTestContext::from_window(window.into(), cx);
        visual.run_until_parked();
        let applied = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = applied.clone();
        let _subscription = visual.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &MergeViewEvent, _| {
                if matches!(event, MergeViewEvent::Apply(_)) {
                    seen.set(true);
                }
            })
        });
        click(visual, "merge-apply");
        assert!(!applied.get(), "three changes are still waiting");
        // A line typed at the top moves every change one row down.
        view.update(visual, |view, cx| {
            view.panes[1].update(cx, |input, cx| input.replace_bytes(0..0, "zero\n", 0, cx));
        });
        visual.run_until_parked();
        view.read_with(visual, |view, _| {
            assert_eq!(view.merge().chunks()[0].result, 1..2);
            assert_eq!(view.merge().chunks()[1].result, 4..5);
            assert!(!view.confirming, "an edit withdraws the question");
        });
        click(visual, "merge-accept-ours-1");
        view.read_with(visual, |view, cx| {
            assert_eq!(
                view.result_text(cx),
                "zero\none\ntwo\nthree\nours\nfive\nsix\n"
            );
        });
        click(visual, "merge-apply");
        click(visual, "merge-apply");
        assert!(applied.get(), "the second press confirms");
    }

    #[test]
    fn the_words_that_differ_are_tinted_in_a_changed_line() {
        let base = "let a = one;\nkeep\nlet b = two;\n";
        let ours = "let a = uno;\nkeep\nlet b = two;\n";
        let theirs = "let a = eins;\nkeep\nlet b = zwei;\n";
        let mut merge = Merge::new(base, ours, theirs);
        let ranges = |merge: &Merge| {
            let result = merge.result();
            span_tints(merge, [ours, &result, theirs]).map(|spans| {
                spans
                    .into_iter()
                    .map(|s| (s.range.start, s.range.end))
                    .collect()
            })
        };
        let found: [Vec<(usize, usize)>; 3] = ranges(&merge);
        // The conflict's word in all three, and theirs alone further down.
        assert_eq!(found[0], [(8, 11)]);
        assert_eq!(found[1], [(8, 11), (26, 29)]);
        assert_eq!(found[2], [(8, 12), (27, 31)]);
        // A side that was taken has nothing left to point at.
        merge.accept(1, Side::Theirs);
        merge.ignore(0, Side::Ours);
        let found: [Vec<(usize, usize)>; 3] = ranges(&merge);
        assert_eq!(found, [vec![], vec![(8, 11)], vec![(8, 12)]]);
    }

    #[gpui::test]
    fn each_text_has_its_own_find_bar(cx: &mut TestAppContext) {
        cx.update(input::bind);
        let window = open(cx);
        let view = window.root(cx).unwrap();
        let visual = &mut VisualTestContext::from_window(window.into(), cx);
        visual.run_until_parked();
        assert!(visual.debug_bounds("merge-find-query-ours").is_none());
        // The button in a title opens that text's bar and no other.
        click(visual, "merge-find-ours");
        assert!(visual.debug_bounds("merge-find-query-ours").is_some());
        assert!(visual.debug_bounds("merge-find-query-result").is_none());
        visual.simulate_input("o");
        visual.run_until_parked();
        view.read_with(visual, |view, cx| {
            // In "ONE", "two" and "ours": case does not count yet.
            assert_eq!(view.finds[0].matches, vec![0..1, 6..7, 14..15]);
            assert!(view.finds[1].matches.is_empty());
            assert_eq!(view.panes[0].read(cx).selection_range(), 0..1);
        });
        visual.simulate_keystrokes("enter");
        view.read_with(visual, |view, cx| {
            assert_eq!(view.finds[0].index, 1);
            assert_eq!(view.panes[0].read(cx).selection_range(), 6..7);
        });
        visual.simulate_keystrokes("shift-enter");
        view.read_with(visual, |view, _| assert_eq!(view.finds[0].index, 0));
        click(visual, "merge-find-case-ours");
        view.read_with(visual, |view, _| assert_eq!(view.finds[0].matches.len(), 2));
        // The key opens the bar of the text that has the keyboard.
        view.update_in(visual, |view, window, cx| {
            window.focus(&view.panes[2].focus_handle(cx), cx)
        });
        visual.simulate_keystrokes("cmd-f");
        visual.simulate_input("SIX");
        visual.run_until_parked();
        view.read_with(visual, |view, _| {
            assert!(view.finds[0].open && view.finds[2].open && !view.finds[1].open);
            assert_eq!(view.finds[2].matches.len(), 1);
            assert_eq!(view.finds[0].matches.len(), 2, "the left query is its own");
        });
        // With the bar open, a selection in its text becomes the query.
        view.update_in(visual, |view, window, cx| {
            view.panes[2].update(cx, |pane, cx| pane.select_range(0..3, cx));
            window.focus(&view.panes[2].focus_handle(cx), cx)
        });
        visual.simulate_keystrokes("cmd-f");
        visual.run_until_parked();
        view.read_with(visual, |view, cx| {
            assert_eq!(view.finds[2].field.read(cx).content.as_ref(), "one");
            assert_eq!(
                view.finds[2].matches.as_slice(),
                std::slice::from_ref(&(0..3))
            );
        });
        // The result's matches follow what is taken into it.
        view.update_in(visual, |view, window, cx| view.open_find(1, window, cx));
        visual.simulate_input("six");
        visual.run_until_parked();
        view.read_with(visual, |view, _| assert_eq!(view.finds[1].matches.len(), 1));
        click(visual, "merge-apply-all");
        view.read_with(visual, |view, _| {
            assert_eq!(view.finds[1].matches.len(), 1, "not case sensitive");
        });
        visual.simulate_keystrokes("escape");
        view.read_with(visual, |view, _| {
            assert!(!view.finds[1].open && view.finds[0].open && view.finds[2].open);
        });
        click(visual, "merge-find-close-ours");
        view.read_with(visual, |view, _| assert!(!view.finds[0].open));
        // Escape in a text closes that text's bar as well.
        view.update_in(visual, |view, window, cx| {
            window.focus(&view.panes[2].focus_handle(cx), cx)
        });
        visual.simulate_keystrokes("escape");
        view.read_with(visual, |view, _| assert!(!view.finds[2].open));
    }
}
