//! The action dialog: one card for a new action, an edited one, a new group
//! and an edited one, switched with its Action | Group control. The Action
//! side lists what the project scan found in a bar on its left: Blank (an
//! empty form, chosen at first), then each technology with its suggestions
//! one per row; a click on a suggestion fills the form (icon, name, command,
//! folder, environment, ready check and, for a server, the group). The Group side ticks actions
//! into a group, numbered in start order, with what each waits for. What it
//! saves is the project's `ProjectRuns`, through `settings::save_runs`.
use super::{actions, scan};
use crate::{
    code_shell::settings,
    input::{self, Input},
    modal,
    popover::{Align, Anchor, AnchorSlot, Menu, MenuAction, MenuEvent, MenuItem, menu_popover},
    theme::*,
};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    PathPromptOptions, Role, SharedString, Subscription, Window, div, img, prelude::*, px,
};
use socode_core::{
    code::run::{
        GroupMember, MemberMode, OnMemberExit, ProjectRuns, RunConfig, RunGroup, StartOrder,
        TestRunner, Wait,
    },
    project_scan::{Scan, Suggestion, Technology},
};

/// The width of the left bar of what the scan found.
const FOUND_BAR_WIDTH: f32 = 230.;
/// The dialog's width with the left bar, and without it.
const WIDE_WIDTH: f32 = 780.;
const NARROW_WIDTH: f32 = 500.;

/// Asks the shell to take the dialog away.
pub(crate) struct DialogClosed;

/// What the dialog opens on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Opening {
    NewAction,
    /// An action of the project, by id.
    EditAction(String),
    /// A group of the project by id, or a new one.
    Group(Option<String>),
    /// A new action filled from the scan's suggestion `index` of the
    /// technology with this id.
    Suggestion(String, usize),
}

/// Opens the dialog for `project` in the shell's modal layer, and scans the
/// project again so what it found is fresh.
pub(crate) fn open(project: &str, opening: Opening, window: &mut Window, cx: &mut App) {
    scan::refresh(project, cx);
    let project = project.to_owned();
    let dialog = cx.new(|cx| ActionDialog::new(project, opening, window, cx));
    crate::code_shell::with_shell(window, cx, |shell, window, cx| {
        shell.show_action_dialog(dialog, window, cx)
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    Action,
    Group,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadyKind {
    Nothing,
    Port,
    Seconds,
}

/// The Group select of the Action side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GroupChoice {
    None,
    Group(String),
}

/// A row of the Group side's list: a saved action, or the one the Action
/// side is making, which is saved with the group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RowKey {
    Config(String),
    Draft,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MemberRow {
    pub key: RowKey,
    pub ticked: bool,
    pub mode: MemberMode,
    pub wait: Wait,
    timeout: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Popup {
    Group,
    OnExit,
    Wait(usize),
}

struct OpenPopup {
    kind: Popup,
    menu: Entity<Menu>,
    _event: Subscription,
}

pub(crate) struct ActionDialog {
    project: String,
    pub(crate) tab: Tab,
    /// The Action | Group switch is shown: nothing saved is being edited.
    switchable: bool,
    // The Action side.
    editing: Option<String>,
    pub(crate) icon: &'static str,
    name: Entity<Input>,
    command: Entity<Input>,
    folder: Entity<Input>,
    environment: Entity<Input>,
    ready_value: Entity<Input>,
    pub(crate) ready: ReadyKind,
    pub(crate) group: GroupChoice,
    /// The groups the edited action was in when the dialog opened.
    was_in: Vec<String>,
    more: bool,
    /// The suggestion of the left bar the form was last filled from, as its
    /// technology's id and index; `None` is Blank.
    pub(crate) used: Option<(String, usize)>,
    error: Option<SharedString>,
    // The Group side.
    editing_group: Option<String>,
    group_name: Entity<Input>,
    pub(crate) order: StartOrder,
    pub(crate) rows: Vec<MemberRow>,
    pub(crate) on_exit: OnMemberExit,
    group_error: Option<SharedString>,
    popup: Option<OpenPopup>,
    group_anchor: AnchorSlot,
    exit_anchor: AnchorSlot,
    wait_anchors: Vec<AnchorSlot>,
    focus: FocusHandle,
    _events: Vec<Subscription>,
}

impl EventEmitter<DialogClosed> for ActionDialog {}
impl Focusable for ActionDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn line_field(label: &str, placeholder: &str, cx: &mut App) -> Entity<Input> {
    cx.new(|cx| Input::field(label.to_owned(), placeholder.to_owned(), content(0.3), cx))
}

fn wait_text(wait: Wait) -> String {
    match wait {
        Wait::None => "nothing".into(),
        Wait::Port(port) => format!(":{port}"),
        Wait::Seconds(seconds) => format!("{seconds} s"),
    }
}

impl ActionDialog {
    pub(crate) fn new(
        project: String,
        opening: Opening,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = line_field("Name", "Tests", cx);
        let command = line_field("Command", "bun test", cx);
        let folder = line_field("Folder", "Project root", cx);
        let environment = cx.new(|cx| Input::action_lines("Environment", "DEBUG=1", cx));
        let ready_value = line_field("Ready at", "8000", cx);
        let group_name = line_field("Group name", "Full stack", cx);
        let mut events = Vec::new();
        for field in [&name, &command, &folder, &ready_value] {
            events.push(cx.subscribe_in(
                field,
                window,
                |this, _, _: &input::Submitted, window, cx| this.save_action(window, cx),
            ));
        }
        events.push(cx.subscribe_in(
            &group_name,
            window,
            |this, _, _: &input::Submitted, window, cx| this.save_group(window, cx),
        ));
        for field in [
            &name,
            &command,
            &folder,
            &environment,
            &ready_value,
            &group_name,
        ] {
            events.push(cx.subscribe(field, |this, _, _: &input::Changed, cx| {
                if this.error.take().is_some() | this.group_error.take().is_some() {
                    cx.notify();
                }
            }));
        }
        events.push(cx.observe_global::<scan::Scans>(|_, cx| cx.notify()));
        let mut dialog = Self {
            project,
            tab: Tab::Action,
            switchable: true,
            editing: None,
            icon: actions::ACTION_ICONS[0],
            name,
            command,
            folder,
            environment,
            ready_value,
            ready: ReadyKind::Nothing,
            group: GroupChoice::None,
            was_in: Vec::new(),
            more: false,
            used: None,
            error: None,
            editing_group: None,
            group_name,
            order: StartOrder::Sequential,
            rows: Vec::new(),
            on_exit: OnMemberExit::default(),
            group_error: None,
            popup: None,
            group_anchor: AnchorSlot::default(),
            exit_anchor: AnchorSlot::default(),
            wait_anchors: Vec::new(),
            focus: cx.focus_handle(),
            _events: events,
        };
        let runs = settings::runs(&dialog.project, cx);
        match opening {
            Opening::NewAction => {}
            Opening::EditAction(id) => {
                if let Some(config) = runs.get(&id).cloned() {
                    dialog.switchable = false;
                    dialog.load_action(&config, &runs, cx);
                }
            }
            Opening::Group(id) => {
                dialog.tab = Tab::Group;
                let group = id.and_then(|id| runs.group(&id).cloned());
                dialog.switchable = group.is_none();
                dialog.load_group(group.as_ref(), &runs, cx);
            }
            Opening::Suggestion(tech, index) => {
                dialog.fill(&tech, index, cx);
            }
        }
        let first = match dialog.tab {
            Tab::Action => dialog.name.clone(),
            Tab::Group => dialog.group_name.clone(),
        };
        window.focus(&first.read(cx).focus_handle(cx), cx);
        dialog
    }

    fn set(field: &Entity<Input>, text: &str, cx: &mut Context<Self>) {
        field.update(cx, |input, cx| input.set_text(text.to_owned(), cx));
    }

    fn text(field: &Entity<Input>, cx: &App) -> String {
        field.read(cx).content.trim().to_owned()
    }

    fn set_ready(&mut self, ready: Wait, cx: &mut Context<Self>) {
        let (kind, value) = match ready {
            Wait::None => (ReadyKind::Nothing, String::new()),
            Wait::Port(port) => (ReadyKind::Port, port.to_string()),
            Wait::Seconds(seconds) => (ReadyKind::Seconds, seconds.to_string()),
        };
        self.ready = kind;
        Self::set(&self.ready_value, &value, cx);
    }

    fn load_action(&mut self, config: &RunConfig, runs: &ProjectRuns, cx: &mut Context<Self>) {
        self.editing = Some(config.id.clone());
        self.icon = actions::icon_of(&config.icon);
        let line = match config.args.trim() {
            "" => config.command.clone(),
            args => format!("{} {args}", config.command.trim()),
        };
        Self::set(&self.name, &config.name, cx);
        Self::set(&self.command, &line, cx);
        Self::set(&self.folder, &config.cwd, cx);
        Self::set(&self.environment, &config.env, cx);
        self.set_ready(config.ready, cx);
        self.more = !config.env.trim().is_empty() || config.ready != Wait::None;
        self.was_in = (actions::groups_of(runs, &config.id).iter())
            .map(|group| group.id.clone())
            .collect();
        self.group = match self.was_in.first() {
            Some(id) => GroupChoice::Group(id.clone()),
            None => GroupChoice::None,
        };
    }

    fn load_group(&mut self, group: Option<&RunGroup>, runs: &ProjectRuns, cx: &mut Context<Self>) {
        self.editing_group = group.map(|group| group.id.clone());
        let mut rows: Vec<MemberRow> = Vec::new();
        if let Some(group) = group {
            Self::set(&self.group_name, &group.name, cx);
            self.order = group.order;
            self.on_exit = group.on_member_exit;
            for member in &group.members {
                if runs.get(&member.config).is_some() {
                    rows.push(MemberRow {
                        key: RowKey::Config(member.config.clone()),
                        ticked: true,
                        mode: member.mode,
                        wait: member.wait,
                        timeout: Some(member.timeout),
                    });
                }
            }
        }
        for config in &runs.configs {
            if !rows
                .iter()
                .any(|row| row.key == RowKey::Config(config.id.clone()))
            {
                rows.push(MemberRow {
                    key: RowKey::Config(config.id.clone()),
                    ticked: false,
                    mode: MemberMode::Run,
                    wait: config.ready,
                    timeout: None,
                });
            }
        }
        self.rows = rows;
    }

    /// The suggestion `index` of technology `tech` in the project's scan.
    fn suggestion(&self, tech: &str, index: usize, cx: &App) -> Option<(Scan, Suggestion)> {
        let found = scan::found(&self.project, cx)?;
        let suggestion = (found.scan.technologies.iter())
            .find(|known| known.id == tech)?
            .suggestions
            .get(index)?
            .clone();
        Some(((*found.scan).clone(), suggestion))
    }

    /// Fills the form from a suggestion of the scan.
    pub(crate) fn fill(&mut self, tech: &str, index: usize, cx: &mut Context<Self>) {
        let Some((scan, suggestion)) = self.suggestion(tech, index, cx) else {
            return;
        };
        let config = actions::from_suggestion(&suggestion);
        self.icon = actions::icon_of(&config.icon);
        Self::set(&self.name, &config.name, cx);
        Self::set(&self.command, &config.command, cx);
        Self::set(&self.folder, &config.cwd, cx);
        Self::set(&self.environment, &config.env, cx);
        self.set_ready(config.ready, cx);
        if !config.env.is_empty() || config.ready != Wait::None {
            self.more = true;
        }
        let runs = settings::runs(&self.project, cx);
        if let Some(group) = actions::group_for(&scan, &runs, &suggestion) {
            self.group = GroupChoice::Group(group);
        }
        self.used = Some((tech.to_owned(), index));
        self.error = None;
        cx.notify();
    }

    /// Blank of the left bar: the empty form of a new action.
    pub(crate) fn blank(&mut self, cx: &mut Context<Self>) {
        self.icon = actions::ACTION_ICONS[0];
        for field in [&self.name, &self.command, &self.folder, &self.environment] {
            Self::set(field, "", cx);
        }
        self.set_ready(Wait::None, cx);
        self.group = GroupChoice::None;
        self.more = false;
        self.used = None;
        self.error = None;
        cx.notify();
    }

    pub(crate) fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.popup = None;
        if tab == Tab::Group && self.rows.is_empty() && self.editing_group.is_none() {
            let runs = settings::runs(&self.project, cx);
            self.load_group(None, &runs, cx);
        }
        let first = match tab {
            Tab::Action => self.name.clone(),
            Tab::Group => self.group_name.clone(),
        };
        window.focus(&first.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    /// "New group…" of the Group select: the Group side, with the action
    /// being made ticked in it.
    pub(crate) fn new_group_with_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let runs = settings::runs(&self.project, cx);
        self.editing_group = None;
        Self::set(&self.group_name, "", cx);
        self.load_group(None, &runs, cx);
        let ready = self.typed_ready(cx).unwrap_or(Wait::None);
        let key = match &self.editing {
            Some(id) => RowKey::Config(id.clone()),
            None => RowKey::Draft,
        };
        self.rows.retain(|row| row.key != key);
        self.rows.insert(
            0,
            MemberRow {
                key,
                ticked: true,
                mode: MemberMode::Run,
                wait: ready,
                timeout: None,
            },
        );
        self.group = GroupChoice::None;
        self.switchable = true;
        self.tab = Tab::Action;
        self.set_tab(Tab::Group, window, cx);
    }

    /// The ready check as typed, or why it cannot be saved.
    fn typed_ready(&self, cx: &App) -> Result<Wait, SharedString> {
        let value = Self::text(&self.ready_value, cx);
        match self.ready {
            ReadyKind::Nothing => Ok(Wait::None),
            ReadyKind::Port => match value.parse::<u16>() {
                Ok(port) if port > 0 => Ok(Wait::Port(port)),
                _ => Err("The ready check needs a port from 1 to 65535.".into()),
            },
            ReadyKind::Seconds => match value.parse::<u32>() {
                Ok(seconds) if seconds > 0 => Ok(Wait::Seconds(seconds)),
                _ => Err("The ready check needs a number of seconds.".into()),
            },
        }
    }

    /// The action as the form says, or why it cannot be saved.
    pub(crate) fn typed_action(
        &self,
        runs: &ProjectRuns,
        cx: &App,
    ) -> Result<RunConfig, SharedString> {
        let name = Self::text(&self.name, cx);
        let command = Self::text(&self.command, cx);
        if name.is_empty() || command.is_empty() {
            return Err("Give the action a name and a command.".into());
        }
        let ready = self.typed_ready(cx)?;
        let base = (self.editing.as_ref())
            .and_then(|id| runs.get(id).cloned())
            .unwrap_or_default();
        Ok(RunConfig {
            name,
            command,
            args: String::new(),
            cwd: actions::folder(&Self::text(&self.folder, cx)),
            env: Self::text(&self.environment, cx),
            icon: self.icon.to_owned(),
            shell: true,
            ready,
            ..base
        })
    }

    /// Puts the action in `runs`, new or in place; returns its id.
    fn store_action(&self, config: RunConfig, runs: &mut ProjectRuns) -> String {
        match &self.editing {
            Some(id) if runs.get(id).is_some() => {
                let id = id.clone();
                runs.update(RunConfig {
                    id: id.clone(),
                    ..config
                });
                id
            }
            _ => runs.add(config),
        }
    }

    pub(crate) fn save_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab != Tab::Action {
            return;
        }
        let mut runs = settings::runs(&self.project, cx);
        let config = match self.typed_action(&runs, cx) {
            Ok(config) => config,
            Err(error) => {
                self.error = Some(error);
                self.more |= self.ready != ReadyKind::Nothing;
                cx.notify();
                return;
            }
        };
        let id = self.store_action(config, &mut runs);
        let chosen = match &self.group {
            GroupChoice::Group(group) => Some(group.clone()),
            GroupChoice::None => None,
        };
        for group in &self.was_in {
            if chosen.as_ref() != Some(group)
                && let Some(group) = runs.group_mut(group)
            {
                group.members.retain(|member| member.config != id);
            }
        }
        if let Some(group) = chosen
            && let Some(config) = runs.get(&id).cloned()
            && let Some(group) = runs.group_mut(&group)
        {
            actions::join(group, &config);
        }
        settings::save_runs(&self.project, runs, window, cx);
        cx.emit(DialogClosed);
    }

    pub(crate) fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut runs = settings::runs(&self.project, cx);
        let removed = match self.tab {
            Tab::Action => (self.editing.as_ref()).and_then(|id| runs.remove(id).map(|_| ())),
            Tab::Group => {
                (self.editing_group.as_ref()).and_then(|id| runs.remove_group(id).map(|_| ()))
            }
        };
        if removed.is_some() {
            settings::save_runs(&self.project, runs, window, cx);
        }
        cx.emit(DialogClosed);
    }

    pub(crate) fn toggle_row(&mut self, at: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get_mut(at) {
            row.ticked = !row.ticked;
            self.group_error = None;
            cx.notify();
        }
    }

    /// Whether row `at`'s action can be started under the debugger.
    pub(crate) fn row_debuggable(&self, at: usize, cx: &App) -> bool {
        let Some(row) = self.rows.get(at) else {
            return false;
        };
        let runs = settings::runs(&self.project, cx);
        match &row.key {
            RowKey::Config(id) => runs
                .get(id)
                .is_some_and(|config| actions::debuggable(config).is_some()),
            RowKey::Draft => {
                let command = Self::text(&self.command, cx);
                !command.is_empty()
                    && actions::debuggable(&RunConfig {
                        command,
                        shell: true,
                        ..RunConfig::default()
                    })
                    .is_some()
            }
        }
    }

    pub(crate) fn toggle_mode(&mut self, at: usize, cx: &mut Context<Self>) {
        if !self.row_debuggable(at, cx) {
            if let Some(row) = self.rows.get_mut(at) {
                row.mode = MemberMode::Run;
            }
            return;
        }
        if let Some(row) = self.rows.get_mut(at) {
            row.mode = match row.mode {
                MemberMode::Run => MemberMode::Debug,
                MemberMode::Debug => MemberMode::Run,
            };
            self.group_error = None;
            cx.notify();
        }
    }

    /// The ticked rows' numbers in start order, by row.
    pub(crate) fn numbers(&self) -> Vec<Option<usize>> {
        let mut next = 0;
        (self.rows.iter())
            .map(|row| {
                row.ticked.then(|| {
                    next += 1;
                    next
                })
            })
            .collect()
    }

    pub(crate) fn save_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab != Tab::Group {
            return;
        }
        let mut runs = settings::runs(&self.project, cx);
        // The action the Action side was making goes in with the group.
        let mut draft = None;
        let carries = (self.rows.iter()).any(|row| row.key == RowKey::Draft)
            || (self.editing.is_some() && self.switchable);
        if carries {
            match self.typed_action(&runs, cx) {
                Ok(config) => {
                    let id = self.store_action(config, &mut runs);
                    draft = Some(id);
                }
                Err(error) => {
                    self.error = Some(error);
                    self.tab = Tab::Action;
                    cx.notify();
                    return;
                }
            }
        }
        let existing = (self.editing_group.as_ref()).and_then(|id| runs.group(id).cloned());
        let mut group = existing.clone().unwrap_or_default();
        group.name = Self::text(&self.group_name, cx);
        group.order = self.order;
        group.on_member_exit = self.on_exit;
        group.members = (self.rows.iter())
            .filter(|row| row.ticked)
            .filter_map(|row| {
                let config = match &row.key {
                    RowKey::Config(id) => id.clone(),
                    RowKey::Draft => draft.clone()?,
                };
                let config_ref = runs.get(&config)?;
                let label = config_ref.label();
                let mode = match row.mode {
                    MemberMode::Debug if actions::debuggable(config_ref).is_some() => {
                        MemberMode::Debug
                    }
                    _ => MemberMode::Run,
                };
                Some(GroupMember {
                    config,
                    label,
                    mode,
                    wait: match self.order {
                        StartOrder::Sequential => row.wait,
                        StartOrder::Parallel => Wait::None,
                    },
                    timeout: row.timeout.unwrap_or(GroupMember::default().timeout),
                })
            })
            .collect();
        if let Some(problem) = group.problem() {
            self.group_error = Some(problem.into());
            cx.notify();
            return;
        }
        match existing {
            Some(_) => {
                if let Some(slot) = runs.group_mut(&group.id) {
                    *slot = group;
                }
            }
            None => {
                runs.add_group(group);
            }
        }
        settings::save_runs(&self.project, runs, window, cx);
        cx.emit(DialogClosed);
    }

    fn set_runner(&mut self, runner: TestRunner, window: &mut Window, cx: &mut Context<Self>) {
        let mut runs = settings::runs(&self.project, cx);
        if runs.test_runner == runner {
            return;
        }
        runs.test_runner = runner;
        settings::save_runs(&self.project, runs, window, cx);
        // The gutter's test markers depend on it.
        if let Some(marks) = cx.try_global::<super::RunMarks>().map(|m| m.0.clone()) {
            marks.update(cx, |marks, cx| marks.refresh(cx));
        }
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(DialogClosed);
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = match picker.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next().map(Ok),
                Ok(Err(error)) => Some(Err(format!("Could not choose a folder: {error}"))),
                _ => None,
            };
            let _ = this.update(cx, |this, cx| match picked {
                Some(Ok(path)) => {
                    let text = actions::chosen_folder(&path, &this.project);
                    Self::set(&this.folder, &text, cx);
                    cx.notify();
                }
                Some(Err(error)) => {
                    this.error = Some(error.into());
                    cx.notify();
                }
                None => {}
            });
        })
        .detach();
    }

    // The selects.

    fn popup_items(&self, kind: Popup, cx: &App) -> Vec<MenuItem> {
        let runs = settings::runs(&self.project, cx);
        match kind {
            Popup::Group => {
                let mut items: Vec<MenuItem> = vec![
                    MenuAction::new("none", "None")
                        .icon("x")
                        .checked(self.group == GroupChoice::None)
                        .into(),
                ];
                for group in &runs.groups {
                    let count = group.members.len();
                    items.push(
                        MenuAction::new(format!("group:{}", group.id), group.name.clone())
                            .icon("queue-list")
                            .value(format!(
                                "{count} action{}",
                                if count == 1 { "" } else { "s" }
                            ))
                            .checked(self.group == GroupChoice::Group(group.id.clone()))
                            .into(),
                    );
                }
                items.push(MenuItem::Separator);
                items.push(
                    MenuAction::new("new", "New group\u{2026}")
                        .icon("add-01")
                        .into(),
                );
                items
            }
            Popup::OnExit => vec![
                MenuAction::new("leave", "Keep the others running")
                    .checked(self.on_exit == OnMemberExit::LeaveOthers)
                    .into(),
                MenuAction::new("stop", "Stop the group")
                    .checked(self.on_exit == OnMemberExit::StopGroup)
                    .into(),
            ],
            Popup::Wait(at) => {
                let current = self.rows.get(at).map(|row| row.wait);
                let waits = self.wait_choices(at, cx);
                (waits.into_iter().enumerate())
                    .map(|(ix, wait)| {
                        let label = match wait {
                            Wait::None => "Nothing: start the next at once".to_owned(),
                            Wait::Port(port) => format!("Port {port} to open"),
                            Wait::Seconds(seconds) => format!("{seconds} seconds"),
                        };
                        MenuAction::new(format!("wait:{ix}"), label)
                            .checked(Some(wait) == current)
                            .into()
                    })
                    .collect()
            }
        }
    }

    fn wait_choices(&self, at: usize, cx: &App) -> Vec<Wait> {
        let Some(row) = self.rows.get(at) else {
            return Vec::new();
        };
        let runs = settings::runs(&self.project, cx);
        let own = match &row.key {
            RowKey::Config(id) => runs.get(id).map_or(Wait::None, |c| c.ready),
            RowKey::Draft => self.typed_ready(cx).unwrap_or(Wait::None),
        };
        let mut waits = vec![Wait::None];
        if own != Wait::None {
            waits.push(own);
        }
        waits.extend([2, 5, 10, 30].map(Wait::Seconds));
        if !waits.contains(&row.wait) {
            waits.push(row.wait);
        }
        waits
    }

    fn toggle_popup(&mut self, kind: Popup, window: &mut Window, cx: &mut Context<Self>) {
        if self.popup.as_ref().is_some_and(|open| open.kind == kind) {
            self.popup = None;
            cx.notify();
            return;
        }
        let items = self.popup_items(kind, cx);
        let label = match kind {
            Popup::Group => "Group",
            Popup::OnExit => "If one stops",
            Popup::Wait(_) => "Waits for",
        };
        let menu = cx.new(|cx| Menu::new(label, items, window, cx).width(260.));
        let event = cx.subscribe_in(
            &menu,
            window,
            move |this, _, event: &MenuEvent, window, cx| {
                this.popup = None;
                if let MenuEvent::Picked(id, _) = event {
                    this.picked(kind, id, window, cx);
                }
                cx.notify();
            },
        );
        self.popup = Some(OpenPopup {
            kind,
            menu,
            _event: event,
        });
        cx.notify();
    }

    fn picked(&mut self, kind: Popup, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match kind {
            Popup::Group => match id {
                "none" => self.group = GroupChoice::None,
                "new" => self.new_group_with_action(window, cx),
                _ => {
                    if let Some(group) = id.strip_prefix("group:") {
                        self.group = GroupChoice::Group(group.to_owned());
                    }
                }
            },
            Popup::OnExit => {
                self.on_exit = match id {
                    "stop" => OnMemberExit::StopGroup,
                    _ => OnMemberExit::LeaveOthers,
                }
            }
            Popup::Wait(at) => {
                let choices = self.wait_choices(at, cx);
                let picked = (id.strip_prefix("wait:"))
                    .and_then(|ix| ix.parse::<usize>().ok())
                    .and_then(|ix| choices.get(ix).copied());
                if let (Some(wait), Some(row)) = (picked, self.rows.get_mut(at)) {
                    row.wait = wait;
                }
            }
        }
    }
}

// Drawing.

fn label(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(12.))
        .line_height(px(16.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(content(0.8))
        .child(text.into())
}

fn label_with(text: &'static str, note: &'static str) -> gpui::Div {
    label(text).flex().gap(px(4.)).child(
        div()
            .font_weight(FontWeight::NORMAL)
            .text_color(content(0.45))
            .child(format!("\u{00b7} {note}")),
    )
}

fn help(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(11.))
        .line_height(px(16.))
        .text_color(content(0.45))
        .child(text.into())
}

fn field_frame() -> gpui::Div {
    div()
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded_md()
        .border_1()
        .border_color(content(0.1))
        .bg(content(0.05))
        .text_size(px(13.))
        .text_color(content(1.))
}

fn boxed(input: &Entity<Input>, mono: bool) -> gpui::Div {
    field_frame()
        .h(px(32.))
        .when(mono, |d| d.font_family(crate::fonts::mono()))
        .child(div().flex_1().min_w_0().child(input.clone()))
}

fn field(title: impl IntoElement, body: impl IntoElement) -> gpui::Div {
    div().flex().flex_col().gap(px(6.)).child(title).child(body)
}

/// The settings pages' segmented control: equal options in a hairline frame.
fn segmented<T: Copy + PartialEq + 'static>(
    id: &'static str,
    value: T,
    options: &[(T, Option<&'static str>, &'static str)],
    cx: &mut Context<ActionDialog>,
    change: impl Fn(&mut ActionDialog, T, &mut Window, &mut Context<ActionDialog>) + Clone + 'static,
) -> AnyElement {
    div()
        .id(id)
        .role(Role::RadioGroup)
        .flex()
        .flex_shrink_0()
        .gap(px(2.))
        .rounded_md()
        .border_1()
        .border_color(content(0.1))
        .p(px(2.))
        .text_size(px(12.))
        .line_height(px(16.))
        .children(
            options
                .iter()
                .enumerate()
                .map(|(ix, &(option, glyph, text))| {
                    let selected = value == option;
                    let change = change.clone();
                    div()
                        .id((id, ix))
                        .debug_selector(move || format!("{id}-{ix}"))
                        .role(Role::RadioButton)
                        .aria_label(text)
                        .aria_selected(selected)
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap(px(5.))
                        .whitespace_nowrap()
                        .rounded(px(5.))
                        .px(px(10.))
                        .py_1()
                        .cursor_pointer()
                        .map(|d| {
                            if selected {
                                d.bg(content(0.1)).text_color(content(1.))
                            } else {
                                d.text_color(content(0.5))
                                    .hover(|s| s.text_color(content(1.)))
                            }
                        })
                        .when_some(glyph, |d, glyph| {
                            d.child(icon(glyph, 12.).text_color(content(if selected {
                                0.9
                            } else {
                                0.5
                            })))
                        })
                        .child(text)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            change(this, option, window, cx);
                            cx.notify();
                        }))
                }),
        )
        .into_any_element()
}

/// The settings pages' select trigger: a bordered field with its value and a
/// chevron, which opens a menu below it.
fn select(
    id: &'static str,
    slot: &AnchorSlot,
    glyph: &'static str,
    text: impl Into<SharedString>,
    open: bool,
) -> gpui::Stateful<gpui::Div> {
    let text = text.into();
    field_frame()
        .id(id)
        .debug_selector(move || id.to_owned())
        .role(Role::ComboBox)
        .aria_label(text.clone())
        .aria_expanded(open)
        .relative()
        .h(px(32.))
        .cursor_pointer()
        .hover(|s| s.border_color(content(0.2)))
        .child(slot.probe())
        .child(icon(glyph, 14.).text_color(content(0.55)))
        .child(div().flex_1().min_w_0().truncate().child(text))
        .child(icon("chevron-down-2", 12.).text_color(content(0.5)))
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

/// A technology's file icon from the bundled Material icons.
pub(crate) fn tech_icon(name: &str, side: f32) -> AnyElement {
    let name = match crate::file_icons::svg(&format!("mi/{name}.svg")) {
        Some(_) => name,
        None => "file",
    };
    img(format!("mi/{name}.svg"))
        .size(px(side))
        .flex_shrink_0()
        .into_any_element()
}

/// A small folder tag such as `frontend/`.
pub(crate) fn tag(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .flex_shrink_0()
        .px(px(6.))
        .h(px(18.))
        .flex()
        .items_center()
        .rounded(px(5.))
        .bg(content(0.06))
        .text_size(px(11.))
        .text_color(content(0.6))
        .font_family(crate::fonts::mono())
        .child(text.into())
}

/// A list row with an icon, a title over a monospaced command, and more.
pub(crate) fn list_row(
    lead: Option<AnyElement>,
    glyph: AnyElement,
    title: impl Into<SharedString>,
    command: &str,
) -> gpui::Div {
    div()
        .min_h(px(40.))
        .px(px(10.))
        .py(px(5.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(px(8.))
        .children(lead)
        .child(glyph)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(17.))
                        .truncate()
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(15.))
                        .text_color(content(0.5))
                        .font_family(crate::fonts::mono())
                        .truncate()
                        .child(command.to_owned()),
                ),
        )
}

pub(crate) fn list_frame() -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .p(px(3.))
        .rounded(px(10.))
        .border_1()
        .border_color(content(0.08))
}

fn error_line(id: &'static str, error: &SharedString) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::Alert)
        .text_size(px(11.5))
        .text_color(modal::danger(1.))
        .child(error.clone())
}

impl ActionDialog {
    /// The technologies of the scan that have suggestions, for the left
    /// bar of a new action; `None` when there is no bar to show.
    fn found_techs(&self, cx: &App) -> Option<Vec<Technology>> {
        if self.tab != Tab::Action || self.editing.is_some() {
            return None;
        }
        let found = scan::found(&self.project, cx)?;
        let techs: Vec<Technology> = (found.scan.technologies.iter())
            .filter(|tech| !tech.suggestions.is_empty())
            .cloned()
            .collect();
        (!techs.is_empty()).then_some(techs)
    }

    /// The left bar: Blank, then each technology over its suggestions, one
    /// per row; the chosen row fills the form.
    fn found_bar(&self, techs: Vec<Technology>, cx: &mut Context<Self>) -> AnyElement {
        let row = |on: bool| {
            div()
                .w_full()
                .px(px(8.))
                .py(px(5.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(7.))
                .cursor_pointer()
                .map(move |d| {
                    if on {
                        d.bg(content(0.08)).text_color(content(1.))
                    } else {
                        d.text_color(content(0.75))
                            .hover(|s| s.bg(content(0.05)).text_color(content(1.)))
                    }
                })
        };
        let blank_on = self.used.is_none();
        let blank = row(blank_on)
            .id("action-blank")
            .debug_selector(|| "action-blank".into())
            .role(Role::RadioButton)
            .aria_label("Blank")
            .aria_selected(blank_on)
            .min_h(px(32.))
            .text_size(px(13.))
            .child(icon("plus", 14.).text_color(content(if blank_on { 1. } else { 0.6 })))
            .child("Blank")
            .on_click(cx.listener(|this, _, _, cx| this.blank(cx)));
        let mut list = div().flex().flex_col().gap(px(2.)).child(blank).child(
            div()
                .mt(px(12.))
                .mb(px(2.))
                .px(px(8.))
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(content(0.45))
                .child("Found in this project"),
        );
        let mut row_ix = 0usize;
        for tech in techs {
            let header = div()
                .id(SharedString::from(format!("action-tech-{}", tech.id)))
                .debug_selector({
                    let id = tech.id.clone();
                    move || format!("action-tech-{id}")
                })
                .mt(px(8.))
                .px(px(8.))
                .h(px(22.))
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(px(12.))
                .text_color(content(0.6))
                .child(tech_icon(&tech.icon, 13.))
                .child(div().flex_shrink_0().child(tech.name.clone()))
                .when(!tech.folder.is_empty(), |d| {
                    d.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(content(0.4))
                            .child(format!("{}/", tech.folder)),
                    )
                });
            list = list.child(header);
            for (ix, suggestion) in tech.suggestions.iter().enumerate() {
                let on = self
                    .used
                    .as_ref()
                    .is_some_and(|(t, i)| *t == tech.id && *i == ix);
                let id = tech.id.clone();
                row_ix += 1;
                list = list.child(
                    row(on)
                        .id(("action-suggestion", row_ix))
                        .debug_selector({
                            let id = id.clone();
                            move || format!("action-suggestion-{id}-{ix}")
                        })
                        .role(Role::RadioButton)
                        .aria_label(format!("Fill in {}", suggestion.name))
                        .aria_selected(on)
                        .pl(px(14.))
                        .child(
                            icon(actions::icon_of(&suggestion.icon), 13.)
                                .text_color(content(if on { 1. } else { 0.55 })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .line_height(px(16.))
                                        .truncate()
                                        .child(suggestion.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .line_height(px(14.))
                                        .text_color(content(0.45))
                                        .font_family(crate::fonts::mono())
                                        .truncate()
                                        .child(suggestion.command.clone()),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.fill(&id, ix, cx))),
                );
            }
        }
        div()
            .id("action-found")
            .debug_selector(|| "action-found".into())
            .role(Role::RadioGroup)
            .aria_label("Found in this project")
            .w(px(FOUND_BAR_WIDTH))
            .flex_shrink_0()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(10.))
            .border_r_1()
            .border_color(content(0.08))
            .child(list)
            .into_any_element()
    }

    /// The files the technology of the chosen suggestion was recognized by.
    fn used_source(&self, cx: &App) -> Option<String> {
        let (tech, _) = self.used.as_ref()?;
        let found = scan::found(&self.project, cx)?;
        (found.scan.technologies.iter())
            .find(|known| known.id == *tech)
            .map(|known| known.source.clone())
            .filter(|source| !source.is_empty())
    }

    fn action_side(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let runs = settings::runs(&self.project, cx);
        let python = scan::found(&self.project, cx).is_some_and(|found| found.python)
            || runs.test_runner != TestRunner::Pytest;
        let icons =
            div()
                .flex()
                .gap(px(6.))
                .children(actions::ACTION_ICONS.iter().enumerate().map(|(ix, name)| {
                    let selected = *name == self.icon;
                    div()
                        .id(("action-icon", ix))
                        .debug_selector(move || format!("action-icon-{name}"))
                        .role(Role::RadioButton)
                        .aria_label(SharedString::from(*name))
                        .tooltip(tip(*name))
                        .aria_selected(selected)
                        .size(px(32.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .border_1()
                        .cursor_pointer()
                        .map(|d| {
                            if selected {
                                d.border_color(accent_color()).bg(content(0.08))
                            } else {
                                d.border_color(content(0.1)).hover(|s| s.bg(content(0.06)))
                            }
                        })
                        .child(icon(name, 15.).text_color(content(if selected { 1. } else { 0.6 })))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.icon = name;
                            cx.notify();
                        }))
                }));
        let group_text: SharedString = match &self.group {
            GroupChoice::None => "None".into(),
            GroupChoice::Group(id) => runs
                .group(id)
                .map_or_else(|| "None".into(), |group| group.name.clone().into()),
        };
        let group_open = self.popup.as_ref().is_some_and(|p| p.kind == Popup::Group);
        let choose_folder = icon_button("action-folder-choose", "Choose folder", "folder-open")
            .debug_selector(|| "action-folder-choose".into())
            .on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx)));
        let folder = field_frame()
            .h(px(32.))
            .pr(px(4.))
            .font_family(crate::fonts::mono())
            .child(icon("folder-01", 14.).text_color(content(0.55)))
            .child(div().flex_1().min_w_0().child(self.folder.clone()))
            .child(choose_folder);
        let more_toggle = div()
            .id("action-more")
            .debug_selector(|| "action-more".into())
            .role(Role::Button)
            .aria_expanded(self.more)
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .text_size(px(12.5))
            .text_color(content(0.6))
            .hover(|s| s.text_color(content(1.)))
            .child(icon(
                if self.more {
                    "chevron-down-2"
                } else {
                    "chevron-right"
                },
                12.,
            ))
            .child(if python {
                "Environment, ready check and tests"
            } else {
                "Environment and ready check"
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.more = !this.more;
                cx.notify();
            }));
        let ready = segmented(
            "action-ready",
            self.ready,
            &[
                (ReadyKind::Nothing, None, "Nothing"),
                (ReadyKind::Port, None, "Port"),
                (ReadyKind::Seconds, None, "Seconds"),
            ],
            cx,
            |this, kind, window, cx| {
                this.ready = kind;
                if kind != ReadyKind::Nothing {
                    window.focus(&this.ready_value.read(cx).focus_handle(cx), cx);
                }
            },
        );
        let runner = runs.test_runner;
        let more = div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(field(
                label_with("Environment", "KEY=value, one per line"),
                field_frame().py(px(6.)).font_family(crate::fonts::mono()).child(
                    div().flex_1().min_w_0().child(self.environment.clone()),
                ),
            ))
            .child(field(
                label("Ready when"),
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(ready)
                            .when(self.ready != ReadyKind::Nothing, |d| {
                                d.child(boxed(&self.ready_value, true).w(px(96.))).child(help(
                                    if self.ready == ReadyKind::Port {
                                        "accepts connections"
                                    } else {
                                        "have passed"
                                    },
                                ))
                            }),
                    )
                    .child(help(
                        "Groups wait for it before starting the next action; a port becomes a link in the menu.",
                    )),
            ))
            .when(python, |d| {
                d.child(field(
                    label("Python tests run with"),
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(div().w(px(220.)).child(segmented(
                            "action-test-runner",
                            runner,
                            &[
                                (TestRunner::Pytest, None, "pytest"),
                                (TestRunner::Unittest, None, "unittest"),
                            ],
                            cx,
                            |this, runner, window, cx| this.set_runner(runner, window, cx),
                        )))
                        .child(help("For the whole project: its test markers and This file's tests.")),
                ))
            });
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(field(label("Icon"), icons))
            .child(field(label("Name"), boxed(&self.name, false)))
            .child(field(
                label("Command"),
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(boxed(&self.command, true))
                    .child(help(
                        "Runs in a terminal like you typed it. $FILE, $SYMBOL, $PYTHON and the other variables work.",
                    )),
            ))
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(div().flex_1().min_w_0().child(field(label("Folder"), folder)))
                    .child(
                        div().flex_1().min_w_0().child(field(
                            label("Group"),
                            select("action-group", &self.group_anchor, "queue-list", group_text, group_open)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_popup(Popup::Group, window, cx)
                                })),
                        )),
                    ),
            )
            .children(self.used_source(cx).map(|source| help(format!("From {source}"))))
            .child(more_toggle)
            .when(self.more, |d| d.child(more))
            .children(self.error.as_ref().map(|error| error_line("action-error", error)))
    }

    fn group_side(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let runs = settings::runs(&self.project, cx);
        let sequential = self.order == StartOrder::Sequential;
        let numbers = self.numbers();
        self.wait_anchors
            .resize_with(self.rows.len(), AnchorSlot::default);
        let draft_name = Self::text(&self.name, cx);
        let draft_command = Self::text(&self.command, cx);
        let open_wait = match self.popup.as_ref().map(|p| p.kind) {
            Some(Popup::Wait(at)) => Some(at),
            _ => None,
        };
        let rows: Vec<AnyElement> = (self.rows.iter().enumerate())
            .filter_map(|(at, row)| {
                let (glyph, name, command, debuggable) = match &row.key {
                    RowKey::Config(id) => {
                        let config = runs.get(id)?;
                        (
                            actions::icon_of(&config.icon),
                            config.label(),
                            config.command.clone(),
                            actions::debuggable(config).is_some(),
                        )
                    }
                    RowKey::Draft => (
                        self.icon,
                        if draft_name.is_empty() {
                            "New action".to_owned()
                        } else {
                            draft_name.clone()
                        },
                        draft_command.clone(),
                        !draft_command.is_empty()
                            && actions::debuggable(&RunConfig {
                                command: draft_command.clone(),
                                shell: true,
                                ..RunConfig::default()
                            })
                            .is_some(),
                    ),
                };
                let number = numbers[at];
                let slot = self.wait_anchors[at].clone();
                let wait = row.wait;
                let is_debug = debuggable && row.mode == MemberMode::Debug;
                // The checkbox and the number come first.
                let lead = div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(checkbox(row.ticked))
                    .child(
                        div()
                            .size(px(18.))
                            .flex_shrink_0()
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.5))
                            .when_some(number, |d, n| {
                                d.bg(content(0.1))
                                    .text_color(content(0.8))
                                    .child(n.to_string())
                            }),
                    )
                    .into_any_element();
                Some(
                    list_row(
                        Some(lead),
                        icon(glyph, 15.).text_color(content(0.7)).into_any_element(),
                        name.clone(),
                        &command,
                    )
                    .id(("group-member", at))
                    .debug_selector(move || format!("group-member-{at}"))
                    .role(Role::CheckBox)
                    .aria_label(name)
                    .aria_toggled(if row.ticked {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                    .cursor_pointer()
                    .hover(|s| s.bg(content(0.05)))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_row(at, cx)))
                    .when(row.ticked, |d| {
                        let (mode_glyph, mode_label, mode_tip) = match (debuggable, is_debug) {
                            (false, _) => ("play", "Run", "Only a Python command can be debugged."),
                            (true, false) => {
                                ("play", "Run", "Start normally (click to switch to Debug)")
                            }
                            (true, true) => (
                                "bug",
                                "Debug",
                                "Start under the debugger (click to switch to Run)",
                            ),
                        };
                        d.child(
                            div()
                                .id(("group-mode", at))
                                .debug_selector(move || format!("group-mode-{at}"))
                                .role(Role::Button)
                                .aria_label(format!("{mode_label} mode"))
                                .tooltip(tip(mode_tip))
                                .flex_shrink_0()
                                .h(px(22.))
                                .px(px(7.))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .rounded(px(6.))
                                .border_1()
                                .text_size(px(11.5))
                                .whitespace_nowrap()
                                .map(|d| {
                                    if !debuggable {
                                        d.border_color(content(0.06))
                                            .text_color(content(0.35))
                                            .cursor_default()
                                    } else if is_debug {
                                        d.border_color(accent_color())
                                            .bg(content(0.08))
                                            .text_color(content(1.))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(content(0.12)))
                                    } else {
                                        d.border_color(content(0.1))
                                            .text_color(content(0.65))
                                            .cursor_pointer()
                                            .hover(|s| {
                                                s.border_color(content(0.2)).text_color(content(1.))
                                            })
                                    }
                                })
                                .child(icon(mode_glyph, 11.).text_color(if !debuggable {
                                    content(0.35)
                                } else if is_debug {
                                    accent_color()
                                } else {
                                    content(0.6)
                                }))
                                .child(mode_label)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if debuggable {
                                        this.toggle_mode(at, cx);
                                    }
                                })),
                        )
                    })
                    .when(row.ticked && sequential, |d| {
                        d.child(
                            div()
                                .id(("group-wait", at))
                                .debug_selector(move || format!("group-wait-{at}"))
                                .role(Role::ComboBox)
                                .aria_label(format!("Waits for {}", wait_text(wait)))
                                .aria_expanded(open_wait == Some(at))
                                .tooltip(tip("What the next action waits for"))
                                .relative()
                                .flex_shrink_0()
                                .h(px(22.))
                                .px(px(7.))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(content(0.1))
                                .text_size(px(11.5))
                                .text_color(content(0.65))
                                .whitespace_nowrap()
                                .cursor_pointer()
                                .hover(|s| s.border_color(content(0.2)).text_color(content(1.)))
                                .child(slot.probe())
                                .child(format!("waits for {}", wait_text(wait)))
                                .child(icon("chevron-down-2", 10.).text_color(content(0.5)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.toggle_popup(Popup::Wait(at), window, cx)
                                })),
                        )
                    })
                    .into_any_element(),
                )
            })
            .collect();
        let exit_open = self.popup.as_ref().is_some_and(|p| p.kind == Popup::OnExit);
        let exit_text = match self.on_exit {
            OnMemberExit::LeaveOthers => "Keep the others running",
            OnMemberExit::StopGroup => "Stop the group",
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(field(label("Name"), boxed(&self.group_name, false)))
            .child(field(
                label("Start them"),
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().w(px(300.)).child(segmented(
                        "group-order",
                        self.order,
                        &[
                            (StartOrder::Sequential, None, "One after another"),
                            (StartOrder::Parallel, None, "All at once"),
                        ],
                        cx,
                        |this, order, _, _| this.order = order,
                    )))
                    .child(help(if sequential {
                        "Each waits until the one before is ready."
                    } else {
                        "All start together; nothing waits."
                    })),
            ))
            .child(field(
                label_with("Actions", "tick to add, in start order"),
                if rows.is_empty() {
                    help("No actions yet: make one on the Action side first.").into_any_element()
                } else {
                    list_frame().children(rows).into_any_element()
                },
            ))
            .child(field(
                label("If one stops"),
                div().w(px(240.)).child(
                    select(
                        "group-on-exit",
                        &self.exit_anchor,
                        "square",
                        exit_text,
                        exit_open,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_popup(Popup::OnExit, window, cx)
                    })),
                ),
            ))
            .children(
                self.group_error
                    .as_ref()
                    .map(|error| error_line("group-error", error)),
            )
    }

    fn popup_layer(&self, cx: &App) -> Option<AnyElement> {
        let popup = self.popup.as_ref()?;
        let slot = match popup.kind {
            Popup::Group => self.group_anchor.clone(),
            Popup::OnExit => self.exit_anchor.clone(),
            Popup::Wait(at) => self.wait_anchors.get(at)?.clone(),
        };
        Some(
            menu_popover(&popup.menu, Anchor::Slot(slot), cx)
                .gap(4.)
                .max_height(320.)
                .align(Align::Start)
                .into_any_element(),
        )
    }
}

impl Render for ActionDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let group = self.tab == Tab::Group;
        let editing = match self.tab {
            Tab::Action => self.editing.is_some(),
            Tab::Group => self.editing_group.is_some(),
        };
        let title = match (group, editing) {
            (false, false) => "New action",
            (false, true) => "Edit action",
            (true, false) => "New group",
            (true, true) => "Edit group",
        };
        let body_text = if group {
            "Start several actions together, each in its own terminal."
        } else {
            "Save a project command to run with one click."
        };
        let side = if group {
            self.group_side(cx)
        } else {
            self.action_side(cx)
        };
        let switch = self.switchable.then(|| {
            segmented(
                "action-kind",
                self.tab,
                &[
                    (Tab::Action, Some("play"), "Action"),
                    (Tab::Group, Some("queue-list"), "Group"),
                ],
                cx,
                |this, tab, window, cx| this.set_tab(tab, window, cx),
            )
        });
        let primary = match (group, editing) {
            (_, true) => "Save",
            (false, false) => "Add action",
            (true, false) => "Add group",
        };
        let height = window.viewport_size().height.as_f32();
        let techs = self.found_techs(cx);
        let wanted = if techs.is_some() {
            WIDE_WIDTH
        } else {
            NARROW_WIDTH
        };
        let width = wanted.min(window.viewport_size().width.as_f32() - 24.);
        let bar = techs.map(|techs| self.found_bar(techs, cx));
        let weak = cx.weak_entity();
        let main = div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("action-dialog")
                    .debug_selector(|| "action-dialog".into())
                    .role(Role::Dialog)
                    .aria_label(title)
                    .track_focus(&self.focus)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(20.))
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(12.))
                                    .child(modal::title(title).flex_1())
                                    .children(switch.map(|s| div().w(px(200.)).child(s))),
                            )
                            .child(modal::body(body_text)),
                    )
                    .child(side),
            )
            .child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .px(px(20.))
                    .pb(px(20.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        modal::primary_button("action-save", primary)
                            .debug_selector(|| "action-save".into())
                            .w_full()
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| match this.tab {
                                Tab::Action => this.save_action(window, cx),
                                Tab::Group => this.save_group(window, cx),
                            })),
                    )
                    .when(editing, |d| {
                        d.child(
                            modal::danger_ghost_button(
                                "action-delete",
                                if group {
                                    "Delete group"
                                } else {
                                    "Delete action"
                                },
                            )
                            .debug_selector(|| "action-delete".into())
                            .w_full()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| this.delete(window, cx))),
                        )
                    })
                    .child(
                        modal::ghost_button("action-cancel", "Cancel")
                            .debug_selector(|| "action-cancel".into())
                            .w_full()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    ),
            );
        let card = modal::card()
            .w(px(width))
            .max_h(px(height - 48.))
            .flex()
            .children(bar)
            .child(main);
        div()
            .size_full()
            .child(modal::overlay("action", card, move |_, cx| {
                let _ = weak.update(cx, |this, cx| this.close(cx));
            }))
            .children(self.popup_layer(cx))
    }
}

/// Which inputs the tests type into.
#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum Field {
    Name,
    Command,
    Folder,
    Environment,
    ReadyValue,
    GroupName,
}

#[cfg(test)]
impl ActionDialog {
    pub(crate) fn field_text(&self, field: Field, cx: &App) -> String {
        Self::text(self.field(field), cx)
    }
    fn field(&self, field: Field) -> &Entity<Input> {
        match field {
            Field::Name => &self.name,
            Field::Command => &self.command,
            Field::Folder => &self.folder,
            Field::Environment => &self.environment,
            Field::ReadyValue => &self.ready_value,
            Field::GroupName => &self.group_name,
        }
    }
    pub(crate) fn type_into(&mut self, field: Field, text: &str, cx: &mut Context<Self>) {
        Self::set(&self.field(field).clone(), text, cx);
    }
    pub(crate) fn pick_group(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.picked(Popup::Group, id, window, cx);
    }
    pub(crate) fn error(&self) -> Option<SharedString> {
        self.error.clone().or_else(|| self.group_error.clone())
    }
}
