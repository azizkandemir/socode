//! What the interface knows about one top-level debug session and the
//! sessions of its subprocesses: which frame is selected, which variables
//! are open, the console's lines, and the rows the tab draws. It follows the
//! sessions' events on a task and reads only their caches, and it does what
//! a stop asks of the rest of the app: the execution line in the editor,
//! the file opened at it, the debuggee's terminal, the agent's rail status.
pub(super) use super::tree::{VarKind, VarPath, VarRow};
use super::{breakpoints, tree::VarTree, values, watches};
use crate::{
    code_editor::{self, DocumentEvent, InlineNote, LineDecoration, LineStyle, Location},
    code_shell::{
        self,
        context::{self, Checkout},
        dock::{self, DockTabHandle, Run, RunEvent, RunRequest},
        rail,
    },
};
use gpui::{Context, Entity, EventEmitter, FocusHandle, SharedString, Subscription, Task};
use socode_core::code::dap::{
    Actor, EvaluateContext, Evaluation, Frame, OutputCategory, Refresh, Session, SessionEvent,
    SessionId, SessionState, StepKind, Stop, TerminalRequest,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

/// The console keeps this many lines; the oldest go first.
const CONSOLE_KEPT: usize = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Stdout,
    Stderr,
    /// The debugger's own messages and this module's.
    Info,
    /// An expression the user evaluated.
    Input,
    Result,
    Error,
    /// A rule with a word in it, between one run's lines and the next's.
    Divider,
    /// A rule with where the program stopped, between the output before
    /// the stop and the output after it.
    Pause,
}

/// Structured metadata for an expandable console evaluation result.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ConsoleEvaluation {
    pub id: u64,
    pub expression: SharedString,
    pub session: SessionId,
    pub stop_epoch: u64,
    pub evaluation: Evaluation,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ConsoleLine {
    pub tone: Tone,
    pub text: SharedString,
    pub evaluation: Option<ConsoleEvaluation>,
}

/// One visual row in the Debug Console: either a plain line or a variable-tree
/// row belonging to an expandable evaluation result.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ConsoleRow {
    Line(ConsoleLine),
    EvalVar {
        expression: SharedString,
        row: VarRow,
        expired: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum WatchValue {
    Pending,
    Evaluating,
    Value {
        session: SessionId,
        stop_epoch: u64,
        evaluation: Evaluation,
    },
    Error(SharedString),
}

#[derive(Clone, Debug)]
struct WatchEntry {
    expression: String,
    value: WatchValue,
    /// `(session_id, stop_epoch, frame_id)` this watch was last requested for,
    /// so we never repeat side-effecting evaluations on the same stop and frame.
    evaluated_at: Option<(SessionId, u64, Option<i64>)>,
    /// Monotonic counter bumped on every evaluation request so an older
    /// in-flight answer can never overwrite a newer refresh for the same key.
    generation: u64,
}

/// One visual row in the Watch section.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum WatchRow {
    Tree {
        watch_index: usize,
        expression: SharedString,
        row: VarRow,
        expired: bool,
    },
    Status {
        watch_index: usize,
        expression: SharedString,
        text: SharedString,
        is_error: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum StackRow {
    /// A process, shown once the debuggee has started others.
    Session {
        id: SessionId,
        label: SharedString,
        state: SharedString,
        selected: bool,
    },
    Thread {
        session: SessionId,
        id: i64,
        name: SharedString,
        selected: bool,
    },
    Frame {
        session: SessionId,
        thread: i64,
        frame: Frame,
        selected: bool,
        /// Library code, or a file outside the checkout.
        dim: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    Continue,
    Pause,
    StepOver,
    StepInto,
    StepOut,
    Restart,
    Stop,
}

pub(super) enum ModelEvent {
    /// The debuggee paused; this session is the one the keys now act on.
    Stopped,
    /// The user asked for the session to be started again.
    Restart,
}

pub(super) struct Model {
    root: Arc<Session>,
    children: Vec<Arc<Session>>,
    pub(super) checkout: Checkout,
    /// The session, thread and frame the columns show.
    session: SessionId,
    thread: Option<i64>,
    frame: Option<i64>,
    /// Expansion, paging and in-flight requests shared across variable trees.
    tree: VarTree,
    /// Bumped whenever variable caches are invalidated (Repl eval, stop, adopt).
    pub(super) variables_invalidated: u64,
    requested_scopes: HashSet<(SessionId, i64)>,
    /// A stop read from a session's state when it was first followed; its
    /// event, if it is still on its way, is the same stop.
    initial: HashMap<SessionId, Stop>,
    pub(super) console: Vec<ConsoleLine>,
    console_epoch: u64,
    next_eval_id: u64,
    /// The last console line has no line end yet; more of it may follow.
    open_line: Option<Tone>,
    pub(super) history: Vec<String>,
    /// An exception's text or a failure, shown across the top of the tab.
    pub(super) notice: Option<SharedString>,
    /// The agent session that drives, and its title.
    agent: Option<(i64, SharedString)>,
    /// The rail row carrying a status of this session.
    rail: Option<i64>,
    /// The line decorations and inline values this session has in the hub,
    /// to change them only when they differ.
    decorated: HashMap<PathBuf, Vec<LineDecoration>>,
    noted: Option<(PathBuf, Vec<InlineNote>)>,
    /// What the tab was last titled and whether closing it asks first.
    titled: (String, bool),
    source: SharedString,
    terminal: Option<Entity<Run>>,
    /// The debuggee's output in its terminal, copied into the console.
    terminal_output: Option<Subscription>,
    terminal_asked: bool,
    pub(super) tab: Option<DockTabHandle>,
    /// What has the keyboard while the user types in the tab's console.
    pub(super) console_focus: Option<FocusHandle>,
    pub(super) stack_rows: Rc<Vec<StackRow>>,
    pub(super) var_rows: Rc<Vec<VarRow>>,
    pub(super) watch_rows: Rc<Vec<WatchRow>>,
    pub(super) console_rows: Rc<Vec<ConsoleRow>>,
    watches: Vec<WatchEntry>,
    watches_project: String,
    /// Monotonic counter shared by all watch entries so removing and re-adding
    /// an expression within one stop never reuses an older generation.
    next_watch_generation: u64,
    tasks: Vec<Task<()>>,
    _hub: Subscription,
    _watches: Subscription,
}
impl EventEmitter<ModelEvent> for Model {}

fn is_system_exit(stop: &Stop) -> bool {
    stop.reason == "exception"
        && (stop.exception.as_deref()).is_some_and(|text| text.starts_with("SystemExit"))
}

fn agent_id(actor: &Actor) -> Option<i64> {
    match actor {
        Actor::Agent(id) => id.parse().ok(),
        Actor::User => None,
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy())
        .into_owned()
}

impl Model {
    pub(super) fn new(root: Arc<Session>, checkout: Checkout, cx: &mut Context<Self>) -> Self {
        let hub = code_editor::hub(cx);
        let watch_hub = watches::hub(cx);
        let mut this = Self {
            session: root.id(),
            root: root.clone(),
            children: Vec::new(),
            checkout,
            thread: None,
            frame: None,
            tree: VarTree::default(),
            variables_invalidated: 0,
            requested_scopes: HashSet::new(),
            initial: HashMap::new(),
            console: Vec::new(),
            console_epoch: 0,
            next_eval_id: 0,
            open_line: None,
            history: Vec::new(),
            notice: None,
            agent: None,
            rail: None,
            decorated: HashMap::new(),
            noted: None,
            titled: (String::new(), false),
            source: format!("debug-{}", cx.entity_id().as_u64()).into(),
            terminal: None,
            terminal_output: None,
            terminal_asked: false,
            tab: None,
            console_focus: None,
            stack_rows: Rc::default(),
            var_rows: Rc::default(),
            watch_rows: Rc::default(),
            console_rows: Rc::default(),
            watches: Vec::new(),
            watches_project: String::new(),
            next_watch_generation: 0,
            tasks: Vec::new(),
            // A file opened at a stop gets its inline values once it is there.
            _hub: cx.subscribe(&hub, |this, _, event: &DocumentEvent, cx| {
                if let DocumentEvent::Opened { doc, .. } = event
                    && this.selected_frame().and_then(|frame| frame.path).as_ref()
                        == Some(&doc.path)
                {
                    this.note_values(cx);
                }
            }),
            _watches: cx.subscribe(
                &watch_hub,
                |this, _, event: &watches::WatchesChanged, cx| {
                    if !this.checkout.project.is_empty()
                        && socode_core::files::path_key(&event.project)
                            == socode_core::files::path_key(&this.checkout.project)
                    {
                        this.sync_watches(cx);
                        this.refresh(cx);
                    }
                },
            ),
        };
        this.sync_watches(cx);
        this.follow(root, cx);
        this.refresh(cx);
        this
    }

    /// Takes the session that follows this one in its tab. After a restart
    /// the console goes on under a divider; a new start begins with an empty one.
    pub(super) fn adopt(&mut self, root: Arc<Session>, restart: bool, cx: &mut Context<Self>) {
        self.tasks.clear();
        self.children.clear();
        self.session = root.id();
        self.root = root.clone();
        (self.thread, self.frame, self.notice) = (None, None, None);
        self.tree.clear_requests();
        self.variables_invalidated = self.variables_invalidated.wrapping_add(1);
        self.requested_scopes.clear();
        self.initial.clear();
        self.terminal_asked = false;
        for entry in &mut self.watches {
            self.next_watch_generation = self.next_watch_generation.wrapping_add(1);
            entry.value = WatchValue::Pending;
            entry.evaluated_at = None;
            entry.generation = self.next_watch_generation;
        }
        if restart {
            self.line(Tone::Divider, "Restarted");
        } else {
            self.console.clear();
            self.console_epoch = self.console_epoch.wrapping_add(1);
            self.open_line = None;
        }
        self.follow(root, cx);
        self.refresh(cx);
    }

    /// Hears the session from now on. Nothing is replayed, so where it is
    /// already is read once.
    fn follow(&mut self, session: Arc<Session>, cx: &mut Context<Self>) {
        let events = session.subscribe();
        let id = session.id();
        self.tasks.push(cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let mut batch = vec![event];
                while let Ok(more) = events.try_recv() {
                    batch.push(more);
                }
                let heard = this.update(cx, |this, cx| {
                    for event in batch {
                        this.heard(id, event, cx);
                    }
                    this.refresh(cx);
                });
                if heard.is_err() {
                    break;
                }
            }
        }));
        if session.parent().is_none() {
            for output in session.output() {
                self.print(output.category, &output.text);
            }
        }
        match session.state() {
            SessionState::Stopped(stop) => {
                self.initial.insert(id, stop.clone());
                self.stopped(&session, stop, cx);
            }
            SessionState::Terminated { exit_code } => self.ended(&session, exit_code, cx),
            SessionState::Starting | SessionState::Running => {}
        }
        if let Some(request) = session.pending_terminal() {
            self.run_in_terminal(request, cx);
        }
        for child in session.children() {
            self.add_child(child, cx);
        }
    }

    fn add_child(&mut self, child: Arc<Session>, cx: &mut Context<Self>) {
        if self.sessions().iter().any(|known| known.id() == child.id()) {
            return;
        }
        self.children.retain(|known| !known.state().is_terminated());
        self.children.push(child.clone());
        self.follow(child, cx);
    }

    // Reading.

    pub(super) fn root(&self) -> &Arc<Session> {
        &self.root
    }
    /// The root and its subprocesses.
    pub(super) fn sessions(&self) -> Vec<Arc<Session>> {
        std::iter::once(self.root.clone())
            .chain(self.children.iter().cloned())
            .collect()
    }
    fn find(&self, id: SessionId) -> Option<Arc<Session>> {
        self.sessions()
            .into_iter()
            .find(|session| session.id() == id)
    }
    pub(super) fn find_session(&self, id: SessionId) -> Option<Arc<Session>> {
        self.find(id)
    }
    /// A short human-readable description of the selected frame for dialogs.
    pub(super) fn selected_frame_label(&self) -> Option<SharedString> {
        let frame = self.selected_frame()?;
        let label = match frame.path.as_deref() {
            Some(path) => format!("{} · {}:{}", frame.name, file_name(path), frame.line),
            None => frame.name,
        };
        Some(label.into())
    }
    /// The session the columns show and the controls steer. Where the
    /// debugger only launches the program (Node's), that is the session of
    /// the process that runs, before it has stopped once too.
    pub(super) fn selected(&self) -> Arc<Session> {
        let session = self.find(self.session).unwrap_or_else(|| self.root.clone());
        match session.is_launcher() {
            true => session.lead().unwrap_or(session),
            false => session,
        }
    }
    pub(super) fn selected_frame_id(&self) -> Option<i64> {
        self.frame
    }
    fn selected_frame(&self) -> Option<Frame> {
        let stack = self.selected().cached_stack(self.thread?)?;
        stack.into_iter().find(|frame| Some(frame.id) == self.frame)
    }
    /// Where the selected frame is, when its session is paused there.
    pub(super) fn selected_location(&self) -> Option<(PathBuf, u32)> {
        self.selected().state().stop()?;
        let frame = self.selected_frame()?;
        Some((frame.path?, frame.line))
    }
    /// The terminal tab the debuggee runs in.
    #[cfg(any(test, feature = "selftest"))]
    pub(super) fn terminal(&self) -> Option<Entity<Run>> {
        self.terminal.clone()
    }
    pub(super) fn user_drives(&self) -> bool {
        self.root.driver() == Actor::User
    }
    /// The title of the agent session that drives, if one does.
    pub(super) fn driven_by(&self) -> Option<SharedString> {
        self.agent.as_ref().map(|(_, label)| label.clone())
    }
    pub(super) fn live(&self) -> bool {
        !self.root.state().is_terminated()
    }
    pub(super) fn state_word(state: &SessionState) -> &'static str {
        match state {
            SessionState::Starting => "starting",
            SessionState::Running => "running",
            SessionState::Stopped(_) => "paused",
            SessionState::Terminated { .. } => "ended",
        }
    }
    pub(super) fn title(&self) -> String {
        format!(
            "{} · {}",
            self.root.label(),
            Self::state_word(&self.root.state())
        )
    }
    /// Whether a control can be used now. While an agent steers, the user's
    /// are Stop and taking over.
    pub(super) fn can(&self, control: Control) -> bool {
        let state = self.selected().state();
        let user = self.user_drives();
        match control {
            Control::Stop => self.live(),
            Control::Restart => user,
            Control::Pause => user && state == SessionState::Running,
            Control::Continue | Control::StepOver | Control::StepInto | Control::StepOut => {
                user && state.stop().is_some()
            }
        }
    }
    pub(super) fn can_set_variables(&self) -> bool {
        self.user_drives() && self.selected().supports("supportsSetVariable")
    }
    pub(super) fn can_evaluate(&self) -> bool {
        self.user_drives() && self.selected().state().stop().is_some()
    }
    /// Master's gate for the single-line Debug Console input: available whenever
    /// the user drives a live session (paused or running).
    pub(super) fn can_console_evaluate(&self) -> bool {
        self.user_drives() && self.live()
    }

    // Acting.

    pub(super) fn act(&mut self, control: Control, cx: &mut Context<Self>) {
        if !self.can(control) {
            return;
        }
        let session = self.selected();
        match control {
            Control::Continue => session.resume(self.thread),
            Control::Pause => session.pause(self.thread),
            Control::StepOver => session.step(StepKind::Over, self.thread),
            Control::StepInto => session.step(StepKind::In, self.thread),
            Control::StepOut => session.step(StepKind::Out, self.thread),
            Control::Restart => cx.emit(ModelEvent::Restart),
            // A debuggee that has not come up yet cannot be asked to end.
            Control::Stop if self.root.state() == SessionState::Starting => self.root.disconnect(),
            Control::Stop => self.root.terminate(),
        }
    }

    pub(super) fn take_over(&mut self, cx: &mut Context<Self>) {
        self.root.take_over(Actor::User);
        self.refresh(cx);
    }

    pub(super) fn select_thread(
        &mut self,
        session: SessionId,
        thread: i64,
        cx: &mut Context<Self>,
    ) {
        let Some(found) = self.find(session) else {
            return;
        };
        (self.session, self.thread) = (session, Some(thread));
        match found.cached_stack(thread) {
            Some(frames) => self.frame = frames.first().map(|frame| frame.id),
            None => {
                self.frame = None;
                if found.state().stop().is_some() {
                    found.refresh(Refresh::Stack(thread));
                }
            }
        }
        self.refresh(cx);
    }

    pub(super) fn select_session(&mut self, session: SessionId, cx: &mut Context<Self>) {
        let Some(found) = self.find(session) else {
            return;
        };
        let thread = (found.state().stop().and_then(|stop| stop.thread_id))
            .or_else(|| found.cached_threads().first().map(|thread| thread.id));
        match thread {
            Some(thread) => self.select_thread(session, thread, cx),
            None => {
                (self.session, self.thread, self.frame) = (session, None, None);
                self.refresh(cx);
            }
        }
    }

    pub(super) fn select_frame(
        &mut self,
        session: SessionId,
        thread: i64,
        frame: i64,
        cx: &mut Context<Self>,
    ) {
        (self.session, self.thread, self.frame) = (session, Some(thread), Some(frame));
        self.refresh(cx);
    }

    pub(super) fn toggle(&mut self, path: &VarPath, cx: &mut Context<Self>) {
        if let Some((session, reference)) = self.reference_for_path(path) {
            self.tree.forget_reference(&session, reference);
        }
        self.tree.toggle(path);
        self.refresh(cx);
    }

    fn reference_for_path(&self, path: &VarPath) -> Option<(Arc<Session>, i64)> {
        if let Some(row) = self.var_rows.iter().find(|row| &row.path == path)
            && row.variables_reference > 0
        {
            return Some((self.selected(), row.variables_reference));
        }
        if let Some(reference) = self.console_rows.iter().find_map(|entry| match entry {
            ConsoleRow::EvalVar { row, .. } if &row.path == path && row.variables_reference > 0 => {
                Some(row.variables_reference)
            }
            _ => None,
        }) {
            let session = path
                .first()
                .and_then(|root| root.as_ref().strip_prefix("$eval:"))
                .and_then(|id| id.parse::<u64>().ok())
                .and_then(|id| {
                    self.console.iter().find_map(|line| {
                        line.evaluation
                            .as_ref()
                            .filter(|eval| eval.id == id)
                            .and_then(|eval| self.find(eval.session))
                    })
                })
                .unwrap_or_else(|| self.selected());
            return Some((session, reference));
        }
        if let Some((watch_index, reference)) = self.watch_rows.iter().find_map(|entry| match entry
        {
            WatchRow::Tree {
                watch_index, row, ..
            } if &row.path == path && row.variables_reference > 0 => {
                Some((*watch_index, row.variables_reference))
            }
            _ => None,
        }) {
            let session = self
                .watches
                .get(watch_index)
                .and_then(|entry| match &entry.value {
                    WatchValue::Value { session, .. } => self.find(*session),
                    _ => None,
                })
                .unwrap_or_else(|| self.selected());
            return Some((session, reference));
        }
        None
    }

    pub(super) fn show_more(&mut self, path: &VarPath, cx: &mut Context<Self>) {
        self.tree.show_more(path);
        self.refresh(cx);
    }

    pub(super) fn add_watch(&mut self, expression: String, cx: &mut Context<Self>) -> bool {
        watches::add(&self.checkout.project, expression, cx)
    }

    pub(super) fn edit_watch(
        &mut self,
        index: usize,
        expression: String,
        cx: &mut Context<Self>,
    ) -> bool {
        watches::edit(&self.checkout.project, index, expression, cx)
    }

    pub(super) fn remove_watch(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        watches::remove(&self.checkout.project, index, cx)
    }

    /// Re-evaluates all watch expressions on demand without waiting for the
    /// next stop (for example after a Repl evaluation or `set_variable`).
    pub(super) fn force_refresh_watches(&mut self, cx: &mut Context<Self>) {
        if !self.can_evaluate() || self.watches.is_empty() || self.frame.is_none() {
            return;
        }
        for entry in &mut self.watches {
            self.next_watch_generation = self.next_watch_generation.wrapping_add(1);
            entry.evaluated_at = None;
            entry.generation = self.next_watch_generation;
        }
        self.refresh(cx);
    }

    fn sync_watches(&mut self, cx: &gpui::App) {
        self.watches_project = self.checkout.project.clone();
        let desired = watches::list(&self.checkout.project, cx);
        let mut previous: HashMap<String, WatchEntry> = self
            .watches
            .drain(..)
            .map(|entry| (entry.expression.clone(), entry))
            .collect();
        let mut updated = Vec::with_capacity(desired.len());
        for expression in desired {
            if let Some(existing) = previous.remove(&expression) {
                updated.push(existing);
            } else {
                self.next_watch_generation = self.next_watch_generation.wrapping_add(1);
                updated.push(WatchEntry {
                    expression,
                    value: WatchValue::Pending,
                    evaluated_at: None,
                    generation: self.next_watch_generation,
                });
            }
        }
        for removed in previous.into_keys() {
            self.tree.remove_prefix(&format!("$watch:{removed}"));
        }
        self.watches = updated;
    }

    fn refresh_watches(&mut self, cx: &mut Context<Self>) {
        if !self.can_evaluate() || self.watches.is_empty() || self.frame.is_none() {
            return;
        }
        let session = self.selected();
        let session_id = session.id();
        let stop_epoch = session.stop_epoch();
        let frame = self.frame;
        let key = (session_id, stop_epoch, frame);
        for entry in &mut self.watches {
            if entry.evaluated_at == Some(key) {
                continue;
            }
            entry.evaluated_at = Some(key);
            self.next_watch_generation = self.next_watch_generation.wrapping_add(1);
            let generation = self.next_watch_generation;
            entry.generation = generation;
            entry.value = WatchValue::Evaluating;
            let expr = entry.expression.clone();
            let eval_expr = expr.clone();
            let eval_session = session.clone();
            cx.spawn(async move |this, cx| {
                let (tx, rx) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    let answer = eval_session.evaluate(&eval_expr, frame, EvaluateContext::Watch);
                    let _ = tx.send_blocking(answer);
                });
                let Ok(answer) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    let current = this.selected();
                    let still_matches = current.id() == session_id
                        && this.frame == frame
                        && current.state().stop().is_some()
                        && current.stop_epoch() == stop_epoch;
                    if !still_matches {
                        return;
                    }
                    if let Some(slot) = this.watches.iter_mut().find(|entry| {
                        entry.expression == expr
                            && entry.evaluated_at == Some(key)
                            && entry.generation == generation
                    }) {
                        slot.value = match answer {
                            Ok(evaluation) => WatchValue::Value {
                                session: session_id,
                                stop_epoch,
                                evaluation,
                            },
                            Err(error) => WatchValue::Error(error.to_string().into()),
                        };
                        this.refresh(cx);
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn record_history(&mut self, expression: &str) {
        if expression.trim().is_empty() {
            return;
        }
        let stored = if expression.contains('\n') {
            expression
        } else {
            expression.trim()
        };
        if self.history.last().map(String::as_str) != Some(stored) {
            self.history.push(stored.to_owned());
        }
    }

    /// Evaluates in the selected frame and prints the answer in the console.
    pub(super) fn evaluate(&mut self, expression: String, cx: &mut Context<Self>) {
        let expression = expression.trim().to_owned();
        if expression.is_empty() || !self.can_console_evaluate() {
            return;
        }
        self.record_history(&expression);
        self.line(Tone::Input, &expression);
        let session = self.selected();
        let was_paused = session.state().stop().is_some();
        let (session_id, stop_epoch, frame) = (session.id(), session.stop_epoch(), self.frame);
        let console_epoch = self.console_epoch;
        let asked_expr = expression.clone();
        let asked = cx
            .background_executor()
            .spawn(async move { session.evaluate(&expression, frame, EvaluateContext::Repl) });
        cx.spawn(async move |this, cx| {
            let answer = asked.await;
            let _ = this.update(cx, |this, cx| {
                // Only drop answers if a non-restart start cleared the console.
                if this.console_epoch != console_epoch {
                    return;
                }
                let current = this.selected();
                let live_expandable = was_paused
                    && current.id() == session_id
                    && this.frame == frame
                    && current.state().stop().is_some()
                    && current.stop_epoch() == stop_epoch;
                match answer {
                    Ok(value) if live_expandable && value.is_expandable() => {
                        this.open_line = None;
                        this.next_eval_id += 1;
                        let id = this.next_eval_id;
                        this.console.push(ConsoleLine {
                            tone: Tone::Result,
                            text: value.result.clone().into(),
                            evaluation: Some(ConsoleEvaluation {
                                id,
                                expression: asked_expr.into(),
                                session: session_id,
                                stop_epoch,
                                evaluation: value,
                            }),
                        });
                        this.trim_console();
                    }
                    // Running or late answers (including after a restart) stay visible as flat text.
                    Ok(value) => this.line(Tone::Result, &value.result),
                    Err(error) => this.line(Tone::Error, &error.to_string()),
                }
                this.refresh(cx);
            });
        })
        .detach();
        self.refresh(cx);
    }

    /// Assigns to a child of `parent`; the lists that showed it are fetched again.
    pub(super) fn set_variable(
        &mut self,
        parent: i64,
        name: String,
        value: String,
        cx: &mut Context<Self>,
    ) {
        let session = self.selected();
        let asked = cx
            .background_executor()
            .spawn(async move { session.set_variable(parent, &name, &value) });
        cx.spawn(async move |this, cx| {
            let answer = asked.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = answer {
                    this.line(Tone::Error, &error.to_string());
                }
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Something asked of the session from here could not be done.
    pub(super) fn fail(&mut self, message: &str, cx: &mut Context<Self>) {
        self.line(Tone::Error, message);
        self.notice = Some(message.to_owned().into());
        self.refresh(cx);
    }

    /// The tab is gone: nothing of the session stays in the editor, the
    /// rail or the dock.
    pub(super) fn closed(&mut self, cx: &mut Context<Self>) {
        self.tasks.clear();
        self.tab = None;
        self.clear_marks(cx);
        if let Some(session) = self.rail.take() {
            rail::clear_status(session, cx);
        }
        self.terminal_output = None;
        if let Some(run) = self.terminal.take() {
            run.update(cx, |run, cx| run.stop(cx));
        }
    }

    // The sessions' events.

    fn heard(&mut self, id: SessionId, event: SessionEvent, cx: &mut Context<Self>) {
        let Some(session) = self.find(id) else {
            return;
        };
        match event {
            SessionEvent::StateChanged(state) => {
                if !matches!(state, SessionState::Stopped(_)) {
                    self.initial.remove(&id);
                }
                if state == SessionState::Running && id == self.session {
                    self.notice = None;
                }
            }
            SessionEvent::Stopped(stop) => {
                if self.initial.remove(&id).as_ref() != Some(&stop) {
                    self.stopped(&session, stop, cx);
                }
            }
            SessionEvent::Terminated { exit_code } => self.ended(&session, exit_code, cx),
            SessionEvent::Stack { thread_id } => {
                if id == self.session && self.thread == Some(thread_id) && self.frame.is_none() {
                    self.frame = (session.cached_stack(thread_id))
                        .and_then(|frames| frames.first().map(|frame| frame.id));
                }
            }
            SessionEvent::Variables { reference } => {
                // A list the session dropped is asked for again when shown.
                self.tree.invalidate_reference(&session, reference);
                if session.cached_variables(reference, None).is_none()
                    && session.cached_variable_error(reference, None).is_none()
                {
                    self.variables_invalidated = self.variables_invalidated.wrapping_add(1);
                }
            }
            SessionEvent::Threads | SessionEvent::Scopes { .. } => {}
            SessionEvent::Output(output) => self.print(output.category, &output.text),
            SessionEvent::RunInTerminal(request) => self.run_in_terminal(request, cx),
            SessionEvent::ChildStarted(child) => {
                let child = (session.children().into_iter()).find(|known| known.id() == child);
                if let Some(child) = child {
                    self.add_child(child, cx);
                }
            }
            SessionEvent::DriverChanged(_) => {}
            SessionEvent::Failed { action, message } => {
                self.line(Tone::Error, &message);
                if action == "start" {
                    self.notice = Some(message.into());
                }
            }
        }
    }

    fn stopped(&mut self, session: &Arc<Session>, stop: Stop, cx: &mut Context<Self>) {
        // debugpy reports `sys.exit(n)` as an uncaught exception. Unless the
        // user asked to stop on every raise, that is the program ending.
        if is_system_exit(&stop)
            && !breakpoints::store().exceptions().raised
            && session.driver() == Actor::User
        {
            session.resume(stop.thread_id);
            return;
        }
        (self.session, self.thread, self.frame) = (session.id(), stop.thread_id, stop.frame_id);
        self.tree.clear_requests();
        self.variables_invalidated = self.variables_invalidated.wrapping_add(1);
        self.requested_scopes.clear();
        self.notice = stop.exception.clone().map(Into::into);
        self.mark_pause(&stop);
        if let Some(exception) = &stop.exception {
            self.line(Tone::Error, &format!("Paused on {exception}"));
        }
        cx.emit(ModelEvent::Stopped);
        self.show_stop(&stop, cx);
    }

    fn ended(&mut self, session: &Arc<Session>, exit_code: Option<i32>, cx: &mut Context<Self>) {
        if session.parent().is_some() {
            return;
        }
        if session.stop_requested()
            && let Some(run) = &self.terminal
            && run.read(cx).state().running()
        {
            run.update(cx, |run, cx| run.stop(cx));
        }
        match (session.failure(), exit_code) {
            (Some(failure), _) => {
                self.notice = Some(failure.into());
            }
            (None, Some(code)) => self.line(
                Tone::Info,
                &format!("The program ended with exit code {code}."),
            ),
            (None, None) => self.line(Tone::Info, "The debug session ended."),
        }
        code_shell::refresh(cx);
    }

    /// Opens the file at the stop and brings the tab forward. While an
    /// agent steers, the keyboard stays where the user has it and their
    /// project stays in front.
    fn show_stop(&self, stop: &Stop, cx: &mut Context<Self>) {
        let quiet = !self.user_drives();
        let console = self.console_focus.clone();
        let target = (stop.path.clone()).zip(stop.line);
        let (tab, project) = (self.tab.clone(), self.checkout.project.clone());
        cx.defer(move |cx| {
            code_shell::in_window(cx, |window, cx| {
                let keyboard = window.focused(cx);
                let front =
                    context::focused_checkout(cx).is_some_and(|focus| focus.project == project);
                if let Some(tab) = tab.filter(|_| !quiet || front) {
                    tab.reveal(window, cx);
                }
                if let Some((path, line)) = target {
                    let hub = code_editor::hub(cx);
                    let open = hub.read(cx).document(&path).is_some();
                    if quiet && open {
                        let row = line.saturating_sub(1) as usize;
                        hub.update(cx, |hub, cx| hub.reveal(&path, row, cx));
                    } else if !quiet || front {
                        open_at(&path, line, window, cx);
                    }
                }
                // Stepping while typing in the console leaves the keyboard there.
                let typing = keyboard.is_some() && keyboard == console;
                if let Some(keyboard) = keyboard.filter(|_| quiet || typing) {
                    window.focus(&keyboard, cx);
                }
            });
        });
    }

    fn run_in_terminal(&mut self, request: TerminalRequest, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.terminal_asked, true) {
            return;
        }
        let old = self.terminal.take();
        let run = RunRequest {
            agent: self.driven_by(),
            reveal: self.user_drives(),
            ..RunRequest::new(request.spawn.clone(), self.checkout.clone())
        };
        cx.spawn(async move |this, cx| {
            let started = cx.update(|cx| {
                code_shell::in_window(cx, |window, cx| {
                    // The terminal of the run before a restart has had its day.
                    if let Some(old) = old {
                        DockTabHandle::of_run(&old, cx).close(window, cx);
                    }
                    dock::run(run, window, cx)
                })
            });
            let started = started.unwrap_or_else(|| Err("The window is not ready yet.".to_owned()));
            let _ = this.update(cx, |this, cx| match started {
                Ok(run) => {
                    request.started(run.read(cx).pid());
                    // The program writes to its terminal, not to the adapter
                    // (`redirectOutput` is off there): its output is copied
                    // into the console, beside the stack and the variables,
                    // so reading it needs no other tab. The terminal tab
                    // stays for typing into the program.
                    this.terminal_output = Some(cx.subscribe(&run, |this, _, event, cx| {
                        if let RunEvent::Output(text) = event {
                            this.print(OutputCategory::Stdout, text);
                            // The console alone: output changes nothing else,
                            // and a full refresh could evaluate the watches.
                            this.console_rows = Rc::new(this.build_console_rows());
                            cx.notify();
                        }
                    }));
                    this.terminal = Some(run);
                }
                Err(error) => {
                    request.failed(&error);
                    this.line(Tone::Error, &error);
                    this.refresh(cx);
                }
            });
        })
        .detach();
    }

    // The console.

    /// Marks where the program stopped, so that what it printed before the
    /// stop and after it read apart. A stop with nothing in the console
    /// since the last one moves that marker instead of stacking another.
    fn mark_pause(&mut self, stop: &Stop) {
        let file = (stop.path.as_ref())
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let place = match (file, stop.line) {
            (Some(file), Some(line)) => format!("{file}:{line}"),
            (Some(file), None) => file,
            (None, _) => "Paused".to_owned(),
        };
        if self
            .console
            .last()
            .is_some_and(|line| line.tone == Tone::Pause)
        {
            self.console.pop();
        }
        self.line(Tone::Pause, &place);
    }

    fn line(&mut self, tone: Tone, text: &str) {
        self.open_line = None;
        for line in text.trim_end_matches('\n').split('\n') {
            self.console.push(ConsoleLine {
                tone,
                text: line.trim_end_matches('\r').to_owned().into(),
                evaluation: None,
            });
        }
        self.trim_console();
    }

    fn print(&mut self, category: OutputCategory, text: &str) {
        // Nothing was written: the line being written stays open as it was.
        if text.is_empty() {
            return;
        }
        let tone = match category {
            OutputCategory::Stdout => Tone::Stdout,
            OutputCategory::Stderr => Tone::Stderr,
            OutputCategory::Console => Tone::Info,
        };
        let mut pieces = text.split('\n');
        if self.open_line == Some(tone)
            && let (Some(first), Some(last)) = (pieces.next(), self.console.last_mut())
        {
            last.text = format!("{}{}", last.text, first.trim_end_matches('\r')).into();
        }
        let pieces: Vec<&str> = pieces.collect();
        let ends_open = !text.ends_with('\n');
        let count = pieces.len();
        for (n, piece) in pieces.into_iter().enumerate() {
            // What follows the last line end is empty when the text ends with one.
            if n + 1 == count && piece.is_empty() {
                break;
            }
            self.console.push(ConsoleLine {
                tone,
                text: piece.trim_end_matches('\r').to_owned().into(),
                evaluation: None,
            });
        }
        self.open_line = ends_open.then_some(tone);
        self.trim_console();
    }

    fn trim_console(&mut self) {
        if self.console.len() > CONSOLE_KEPT {
            let extra = self.console.len() - CONSOLE_KEPT * 4 / 5;
            for dropped in self.console.drain(..extra) {
                if let Some(eval) = dropped.evaluation {
                    self.tree.remove_prefix(&format!("$eval:{}", eval.id));
                }
            }
        }
    }

    // What is drawn.

    /// Rebuilds the rows from the sessions' caches and brings everything
    /// outside the tab up to date. Called after every change.
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.find(self.session).is_none() {
            (self.session, self.thread, self.frame) = (self.root.id(), None, None);
        }
        if self.watches_project != self.checkout.project {
            self.sync_watches(cx);
        }
        self.refresh_watches(cx);
        self.stack_rows = Rc::new(self.build_stack());
        self.var_rows = Rc::new(self.build_variables());
        self.watch_rows = Rc::new(self.build_watch_rows());
        self.console_rows = Rc::new(self.build_console_rows());
        self.decorate(cx);
        self.note_values(cx);
        self.follow_driver(cx);
        let titled = (self.title(), self.live());
        if let Some(tab) = &self.tab
            && titled != self.titled
        {
            tab.set_title(titled.0.clone(), cx);
            tab.set_busy(titled.1.then(|| "the debug session".to_owned()), cx);
            self.titled = titled;
        }
        cx.notify();
    }

    fn build_stack(&self) -> Vec<StackRow> {
        let mut rows = Vec::new();
        let sessions = self.sessions();
        let several = sessions.len() > 1;
        for session in &sessions {
            let state = session.state();
            let selected = session.id() == self.session;
            if several {
                rows.push(StackRow::Session {
                    id: session.id(),
                    label: session.label().to_owned().into(),
                    state: Self::state_word(&state).into(),
                    selected,
                });
            }
            let Some(stop) = state.stop() else {
                continue;
            };
            let threads = session.cached_threads();
            let shown = if selected {
                self.thread
            } else {
                stop.thread_id
            };
            for thread in &threads {
                if threads.len() > 1 {
                    rows.push(StackRow::Thread {
                        session: session.id(),
                        id: thread.id,
                        name: thread.name.clone().into(),
                        selected: selected && self.thread == Some(thread.id),
                    });
                }
                if shown != Some(thread.id) {
                    continue;
                }
                for frame in session.cached_stack(thread.id).unwrap_or_default() {
                    let inside = (frame.path.as_ref())
                        .is_some_and(|path| path.starts_with(&self.checkout.folder));
                    rows.push(StackRow::Frame {
                        session: session.id(),
                        thread: thread.id,
                        selected: selected && self.frame == Some(frame.id),
                        dim: frame.subtle || !inside,
                        frame,
                    });
                }
            }
        }
        rows
    }

    fn build_variables(&mut self) -> Vec<VarRow> {
        let session = self.selected();
        let mut rows = Vec::new();
        let (Some(frame), true) = (self.frame, session.state().stop().is_some()) else {
            return rows;
        };
        let Some(scopes) = session.cached_scopes(frame) else {
            if self.requested_scopes.insert((session.id(), frame)) {
                session.refresh(Refresh::Scopes(frame));
            }
            return rows;
        };
        for scope in scopes {
            let path: VarPath = vec![scope.name.clone().into()];
            // A cheap scope is open unless it was closed; a costly one
            // (the globals of a large module) only once it is asked for.
            let expanded = self.tree.is_toggled(&path) == scope.expensive;
            rows.push(VarRow {
                kind: VarKind::Scope,
                depth: 0,
                name: scope.name.into(),
                value: "".into(),
                type_name: None,
                expandable: true,
                expanded,
                parent: 0,
                variables_reference: scope.variables_reference,
                evaluate_name: None,
                path: path.clone(),
            });
            if expanded {
                self.tree.push_children(
                    &session,
                    scope.variables_reference,
                    None,
                    &path,
                    1,
                    &mut rows,
                );
            }
        }
        rows
    }

    fn build_console_rows(&mut self) -> Vec<ConsoleRow> {
        let mut rows = Vec::new();
        let count = self.console.len();
        for ix in 0..count {
            let line = self.console[ix].clone();
            let Some(eval) = line.evaluation else {
                rows.push(ConsoleRow::Line(line));
                continue;
            };
            let session = self.find(eval.session);
            let live = session.as_ref().is_some_and(|session| {
                session.state().stop().is_some() && session.stop_epoch() == eval.stop_epoch
            });
            let mut tree_rows = Vec::new();
            self.tree.push_evaluation(
                session.as_ref(),
                live,
                format!("$eval:{}", eval.id).into(),
                "".into(),
                &eval.evaluation,
                false,
                0,
                &mut tree_rows,
            );
            for row in tree_rows {
                rows.push(ConsoleRow::EvalVar {
                    expression: eval.expression.clone(),
                    row,
                    expired: !live,
                });
            }
        }
        rows
    }

    fn build_watch_rows(&mut self) -> Vec<WatchRow> {
        let paused = self.can_evaluate();
        let entries = self.watches.clone();
        let mut rows = Vec::new();
        for (watch_index, entry) in entries.into_iter().enumerate() {
            let expression: SharedString = entry.expression.clone().into();
            match entry.value {
                WatchValue::Pending => rows.push(WatchRow::Status {
                    watch_index,
                    expression,
                    text: if paused {
                        "Evaluating…".into()
                    } else {
                        "Not available while running".into()
                    },
                    is_error: false,
                }),
                WatchValue::Evaluating => rows.push(WatchRow::Status {
                    watch_index,
                    expression,
                    text: "Evaluating…".into(),
                    is_error: false,
                }),
                WatchValue::Error(message) => rows.push(WatchRow::Status {
                    watch_index,
                    expression,
                    text: message,
                    is_error: true,
                }),
                WatchValue::Value {
                    session: session_id,
                    stop_epoch,
                    evaluation,
                } => {
                    let session = self.find(session_id);
                    let live = session.as_ref().is_some_and(|session| {
                        session.state().stop().is_some() && session.stop_epoch() == stop_epoch
                    });
                    let mut tree_rows = Vec::new();
                    self.tree.push_evaluation(
                        session.as_ref(),
                        live,
                        format!("$watch:{}", entry.expression).into(),
                        expression.clone(),
                        &evaluation,
                        false,
                        0,
                        &mut tree_rows,
                    );
                    for row in tree_rows {
                        rows.push(WatchRow::Tree {
                            watch_index,
                            expression: expression.clone(),
                            row,
                            expired: !live,
                        });
                    }
                }
            }
        }
        rows
    }

    /// The execution line of every paused process, and the line of the
    /// selected frame when it is another.
    fn decorate(&mut self, cx: &mut Context<Self>) {
        let mut lines: HashMap<PathBuf, Vec<LineDecoration>> = HashMap::new();
        for session in self.sessions() {
            let state = session.state();
            let Some((path, line)) =
                (state.stop()).and_then(|stop| stop.path.clone().zip(stop.line))
            else {
                continue;
            };
            lines.entry(path).or_default().push(LineDecoration {
                row: line.saturating_sub(1) as usize,
                style: LineStyle::Execution,
                arrow: true,
            });
        }
        if let Some((path, line)) = self.selected_location() {
            let row = line.saturating_sub(1) as usize;
            let list = lines.entry(path).or_default();
            if !list.iter().any(|known| known.row == row) {
                list.push(LineDecoration {
                    row,
                    style: LineStyle::Frame,
                    arrow: true,
                });
            }
        }
        for list in lines.values_mut() {
            list.sort_by_key(|line| line.row);
        }
        if lines == self.decorated {
            return;
        }
        let hub = code_editor::hub(cx);
        let source = self.source.clone();
        let before = std::mem::replace(&mut self.decorated, lines.clone());
        hub.update(cx, |hub, cx| {
            for path in before.keys().filter(|path| !lines.contains_key(*path)) {
                hub.set_line_decorations(path, source.clone(), Vec::new(), cx);
            }
            for (path, list) in lines {
                if before.get(&path) != Some(&list) {
                    hub.set_line_decorations(&path, source.clone(), list, cx);
                }
            }
        });
    }

    /// The selected frame's simple locals, written after the lines that
    /// name them. Only from what is cached, and only in an open file.
    fn note_values(&mut self, cx: &mut Context<Self>) {
        let hub = code_editor::hub(cx);
        let session = self.selected();
        let notes = self.selected_location().and_then(|(path, line)| {
            let scopes = session.cached_scopes(self.frame?)?;
            let scope = scopes.iter().find(|scope| !scope.expensive)?;
            let locals = session.cached_variables(scope.variables_reference, None)?;
            let text = hub.read(cx).document(&path)?.text.clone();
            Some((path, values::inline_notes(&text, line, &locals)))
        });
        let notes = notes.filter(|(_, notes)| !notes.is_empty());
        if notes == self.noted {
            return;
        }
        let source = self.source.clone();
        let before = std::mem::replace(&mut self.noted, notes.clone());
        hub.update(cx, |hub, cx| {
            if let Some((stale, _)) = &before
                && notes.as_ref().is_none_or(|(path, _)| path != stale)
            {
                hub.set_inline_notes(stale, source.clone(), Vec::new(), cx);
            }
            if let Some((path, notes)) = notes {
                hub.set_inline_notes(&path, source.clone(), notes, cx);
            }
        });
    }

    fn clear_marks(&mut self, cx: &mut Context<Self>) {
        let hub = code_editor::hub(cx);
        let source = self.source.clone();
        let paths: Vec<PathBuf> = (self.decorated.drain().map(|(path, _)| path))
            .chain(self.noted.take().map(|(path, _)| path))
            .collect();
        hub.update(cx, |hub, cx| {
            for path in paths {
                hub.set_line_decorations(&path, source.clone(), Vec::new(), cx);
                hub.set_inline_notes(&path, source.clone(), Vec::new(), cx);
            }
        });
    }

    /// Who steers, and what the agent's rail row says of it.
    fn follow_driver(&mut self, cx: &mut Context<Self>) {
        let driver = agent_id(&self.root.driver());
        if self.agent.as_ref().map(|(id, _)| *id) != driver {
            self.agent = driver.map(|id| {
                let label = rail::session_label(id, cx).unwrap_or_else(|| "an agent".into());
                (id, label)
            });
        }
        let state = self.root.state();
        let status = driver.filter(|_| !state.is_terminated()).map(|id| {
            let paused = (self.sessions().iter())
                .find_map(|session| session.state().stop().cloned())
                .map(|stop| match stop.path.zip(stop.line) {
                    Some((path, line)) => format!("paused at {}:{line}", file_name(&path)),
                    None => "paused".to_owned(),
                });
            (id, paused.unwrap_or_else(|| "debugging".to_owned()))
        });
        if let Some(old) = self.rail
            && status.as_ref().map(|(id, _)| *id) != Some(old)
        {
            rail::clear_status(old, cx);
        }
        self.rail = status.as_ref().map(|(id, _)| *id);
        if let Some((id, text)) = status {
            rail::set_status(id, text, cx);
        }
    }
}

/// Opens a file at a line through the app's file route, and records the
/// jump so Back returns to where the user was.
pub(super) fn open_at(path: &Path, line: u32, window: &mut gpui::Window, cx: &mut gpui::App) {
    let from = context::focused_file(cx).and_then(|focused| {
        let editor = focused.editor.upgrade()?;
        let input = editor.read(cx).input.read(cx);
        Some(Location::of(
            Path::new(&focused.path),
            &input.content,
            input.caret(),
        ))
    });
    let to = Location {
        path: path.to_owned(),
        line: line.max(1) as usize,
        column: 1,
    };
    if let Some(from) = from.filter(|from| from.path != to.path || from.line != to.line) {
        code_editor::hub(cx).update(cx, |hub, cx| hub.jump(from, to.clone(), cx));
    }
    context::open_file(&path.to_string_lossy(), Some((to.line, 1)), window, cx);
}
