//! The footer's Actions button and its menu, the place to start work in the
//! project in front whether or not a file is open. Top to bottom: what is
//! running (a group as one row with its members under it), the project's
//! groups and actions, the focused file's tests and mains, the runs that
//! ended lately, then New action… and Find actions in project… A project
//! without actions lists what the scan found instead. Rows run on a click;
//! their own buttons (shown under the pointer) edit, debug, show output,
//! restart, stop or open a server's address. The shell draws the button
//! and builds the menu from inside its own update, so everything here reads
//! globals and never the shell; what a pick starts waits until that update
//! is over.
use super::{
    actions, chip,
    commands::offered,
    dialog::{self, Opening},
    find, groups, scan, start, targets,
};
use crate::{
    code_shell::{
        self,
        context::{self, Checkout},
        launch, settings,
    },
    popover::{MenuAction, MenuItem, RowButton},
    theme::*,
};
use gpui::{App, Window};
use socode_core::{
    code::{
        dap::SessionState,
        run::{RunConfig, RunId, RunInfo, RunState},
        services::services,
    },
    files::path_key,
};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Mutex, OnceLock},
    time::SystemTime,
};

/// How many of the scan's suggestions a project without actions lists.
const SUGGESTIONS_SHOWN: usize = 4;

/// The checkout the footer starts things in: the one in front when it is
/// this project's, else the project's own folder.
fn checkout_of(project: &str, cx: &App) -> Checkout {
    context::focused_checkout(cx)
        .filter(|focus| path_key(&focus.project) == path_key(project))
        .unwrap_or_else(|| Checkout {
            project: project.to_owned(),
            folder: project.to_owned(),
        })
}

/// The project's runs that are running.
fn running_runs(project: &str, cx: &App) -> Vec<RunInfo> {
    let key = path_key(project);
    (services().runs().list().into_iter())
        .filter(|info| {
            info.state.is_running() && path_key(&chip::checkout_of(info, cx).project) == key
        })
        .collect()
}

/// A debug session belongs to no project here: one that is alive is worth
/// ending from wherever the user is.
fn live_sessions() -> Vec<std::sync::Arc<socode_core::code::dap::Session>> {
    (services().dap().sessions().into_iter())
        .filter(|session| {
            session.parent().is_none()
                && !matches!(session.state(), SessionState::Terminated { .. })
        })
        .collect()
}

/// How many things the menu can stop, for the button's count: a group counts
/// its running members, as the runs they are.
pub(crate) fn running_count(project: &str, cx: &App) -> usize {
    running_runs(project, cx).len() + live_sessions().len()
}

/// Whether picking `id` stops something and leaves the menu open.
pub(crate) fn is_stop(id: &str) -> bool {
    id.starts_with("run:stop:") || id.starts_with("stop-debug:") || id.starts_with("group-stop:")
}

fn is_stopping(handle: start::Handle, infos: &HashMap<RunId, RunInfo>) -> bool {
    match handle {
        start::Handle::Run(id) => infos.get(&id).is_some_and(|info| info.stop_requested),
        start::Handle::Debug(id) => services()
            .dap()
            .get(id)
            .is_some_and(|session| session.stop_requested()),
    }
}

/// "12s", "4m", "2h".
fn short(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3600),
    }
}

fn since(time: SystemTime) -> u64 {
    SystemTime::now()
        .duration_since(time)
        .map_or(0, |took| took.as_secs())
}

/// The local address a run is ready at: its action's port, else the first
/// address its output announced.
fn address(info: &RunInfo, cx: &App) -> Option<String> {
    let project = chip::checkout_of(info, cx).project;
    let port = (start::config_of(info.id, cx)).and_then(|id| {
        settings::runs(&project, cx)
            .get(&id)
            .and_then(actions::port_of)
    });
    match port {
        Some(port) => Some(format!("http://localhost:{port}")),
        None => info.url.clone(),
    }
}

/// What a running row shows on its right: `:8000`, else how long it runs.
fn running_value(info: &RunInfo, cx: &App) -> String {
    match address(info, cx) {
        Some(url) => match url.trim_end_matches('/').rsplit_once(':') {
            Some((_, port)) if port.chars().all(|c| c.is_ascii_digit()) => format!(":{port}"),
            _ => url,
        },
        None => short(since(info.started_at)),
    }
}

/// The buttons of a running run's row: open its address, show its output,
/// start it again and stop it.
fn running_buttons(info: &RunInfo, restart: bool, cx: &App) -> Vec<RowButton> {
    let id = info.id.0;
    let mut buttons = Vec::new();
    if let Some(url) = address(info, cx) {
        let shown = url
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        buttons.push(RowButton::icon(
            format!("open-url:{url}"),
            "external-link",
            format!("Open {}", shown.trim_end_matches('/')),
        ));
    }
    buttons.push(RowButton::icon(
        format!("run:show:{id}"),
        "terminal",
        "Show output",
    ));
    if restart {
        buttons.push(
            RowButton::icon(format!("run:rerun:{id}"), "rotate-ccw", "Restart")
                .tinted(run_tint(RunTint::Restart)),
        );
    }
    buttons.push(
        RowButton::icon(format!("run:stop:{id}"), "square", "Stop")
            .tinted(run_tint(RunTint::Stop))
            .keep_open(),
    );
    buttons
}

fn dot(running: bool, failed: bool) -> gpui::Hsla {
    if failed {
        crate::modal::danger(1.)
    } else if running {
        gpui::hsla(142. / 360., 0.6, 0.48, 1.)
    } else {
        content(0.35)
    }
}

/// What is going on in the project: a row for each group that is starting
/// or has members running, its members under it, then the other runs still
/// running and the debug sessions that have not ended.
fn running(project: &str, cx: &App) -> Vec<MenuItem> {
    let mut rows: Vec<MenuItem> = Vec::new();
    let mut grouped: HashSet<start::Handle> = HashSet::new();
    let infos: HashMap<RunId, RunInfo> = (services().runs().list().into_iter())
        .map(|info| (info.id, info))
        .collect();
    for group in groups::running_groups(project, cx) {
        grouped.extend(group.covers.iter().copied());
        let value = (group
            .text
            .strip_prefix(&format!("{} \u{00b7} ", group.name)))
        .unwrap_or(&group.text)
        .to_owned();
        let first = group.members.first().map(|(_, handle)| *handle);
        let stopping = !group.members.is_empty()
            && group
                .members
                .iter()
                .all(|(_, handle)| is_stopping(*handle, &infos));
        let mut row = MenuAction::new(format!("group-show:{}", group.id), group.name.clone())
            .icon("dot")
            .icon_color(dot(true, false));
        if stopping {
            rows.push(row.disabled(true).value("stopping\u{2026}").into());
        } else {
            row = row.value(value);
            if let Some(first) = first {
                let (id, glyph, tip) = match first {
                    start::Handle::Run(id) => {
                        (format!("run:show:{}", id.0), "terminal", "Show output")
                    }
                    start::Handle::Debug(id) => {
                        (format!("debug-show:{id}"), "bug", "Show debugger")
                    }
                };
                let button = RowButton::icon(id, glyph, tip);
                row = row.button(match first {
                    start::Handle::Run(_) => button,
                    start::Handle::Debug(_) => button.tinted(run_tint(RunTint::Debug)),
                });
            }
            rows.push(
                row.button(
                    RowButton::icon(
                        format!("group-restart:{}", group.id),
                        "rotate-ccw",
                        "Restart",
                    )
                    .tinted(run_tint(RunTint::Restart)),
                )
                .button(
                    RowButton::icon(format!("group-stop:{}", group.id), "square", "Stop")
                        .tinted(run_tint(RunTint::Stop))
                        .keep_open(),
                )
                .into(),
            );
        }
        for (label, handle) in &group.members {
            match handle {
                start::Handle::Run(id) => {
                    let Some(info) = infos.get(id) else {
                        continue;
                    };
                    let mut row = MenuAction::new(format!("run:show:{}", id.0), label.clone())
                        .icon(member_icon(info, cx))
                        .indent(22.);
                    if info.stop_requested {
                        row = row.disabled(true).value("stopping\u{2026}");
                    } else {
                        row = row.value(running_value(info, cx));
                        for button in running_buttons(info, false, cx) {
                            row = row.button(button);
                        }
                    }
                    rows.push(row.into());
                }
                start::Handle::Debug(id) => {
                    let Some(session) = services().dap().get(*id) else {
                        continue;
                    };
                    if session.state().is_terminated() {
                        continue;
                    }
                    let mut row = MenuAction::new(format!("debug-show:{id}"), label.clone())
                        .icon("bug")
                        .icon_color(run_tint(RunTint::Debug))
                        .indent(22.);
                    if session.stop_requested() {
                        rows.push(row.disabled(true).value("stopping\u{2026}").into());
                    } else {
                        let port = start::config_of_debug(*id, cx).and_then(|config_id| {
                            settings::runs(project, cx)
                                .get(&config_id)
                                .and_then(actions::port_of)
                        });
                        let state = match session.state() {
                            SessionState::Stopped(_) => "debugging \u{00b7} paused",
                            _ => "debugging",
                        };
                        let value = match port {
                            Some(port) => format!("{state} \u{00b7} :{port}"),
                            None => state.to_owned(),
                        };
                        row = row.value(value);
                        if let Some(port) = port {
                            row = row.button(RowButton::icon(
                                format!("open-url:http://localhost:{port}"),
                                "external-link",
                                format!("Open localhost:{port}"),
                            ));
                        }
                        rows.push(
                            row.button(
                                RowButton::icon(format!("debug-show:{id}"), "bug", "Show debugger")
                                    .tinted(run_tint(RunTint::Debug)),
                            )
                            .button(
                                RowButton::icon(format!("stop-debug:{id}"), "square", "Stop")
                                    .tinted(run_tint(RunTint::Stop))
                                    .keep_open(),
                            )
                            .into(),
                        );
                    }
                }
            }
        }
    }
    for info in running_runs(project, cx) {
        if grouped.contains(&start::Handle::Run(info.id)) {
            continue;
        }
        let item = chip::item(&info, cx);
        let mut row = MenuAction::new(format!("run:show:{}", info.id.0), item.title)
            .icon("dot")
            .icon_color(dot(true, false));
        if info.stop_requested {
            row = row.disabled(true).value("stopping\u{2026}");
        } else {
            row = row.value(running_value(&info, cx));
            for button in running_buttons(&info, true, cx) {
                row = row.button(button);
            }
        }
        rows.push(row.into());
    }
    for session in live_sessions() {
        if grouped.contains(&start::Handle::Debug(session.id())) {
            continue;
        }
        let mut row = MenuAction::new(
            format!("stop-debug:{}", session.id()),
            format!("Debugging {}", session.label()),
        )
        .icon("bug")
        .icon_color(run_tint(RunTint::Debug))
        .keep_open();
        if session.stop_requested() {
            row = row.disabled(true).value("stopping\u{2026}");
        } else {
            row = row.button(
                RowButton::icon(
                    format!("stop-debug:{}", session.id()),
                    "square",
                    "Stop debugging",
                )
                .keep_open(),
            );
        }
        rows.push(row.into());
    }
    rows
}

/// The icon of the action a run was started from.
fn member_icon(info: &RunInfo, cx: &App) -> &'static str {
    let project = chip::checkout_of(info, cx).project;
    (start::config_of(info.id, cx))
        .and_then(|id| settings::runs(&project, cx).get(&id).cloned())
        .map_or("play", |config| actions::icon_of(&config.icon))
}

/// The project's runs that ended lately, newest first: a failure has a red
/// dot, each shows its output and runs again.
fn ended(project: &str, cx: &App) -> Vec<MenuItem> {
    (chip::runs_of(project, cx).iter())
        .filter(|info| !info.state.is_running())
        .map(|info| {
            let failed = !matches!(info.state, RunState::Exited(Some(0)) | RunState::Stopped);
            let state = match info.state {
                RunState::Exited(Some(0)) => "done",
                RunState::Stopped => "stopped",
                _ => "failed",
            };
            let ago = info.ended_at.map_or(0, since);
            let id = info.id.0;
            MenuAction::new(format!("run:show:{id}"), chip::item(info, cx).title)
                .icon("dot")
                .icon_color(dot(false, failed))
                .value(format!("{state} \u{00b7} {} ago", short(ago)))
                .button(RowButton::icon(
                    format!("run:show:{id}"),
                    "terminal",
                    "Show output",
                ))
                .button(
                    RowButton::icon(format!("run:rerun:{id}"), "rotate-ccw", "Run again")
                        .tinted(run_tint(RunTint::Restart)),
                )
                .into()
        })
        .collect()
}

/// A technology's icon path for a menu row, kept for the life of the app;
/// there are only as many as the bundled icons.
fn artwork(icon: &str) -> &'static str {
    static PATHS: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let icon = match crate::file_icons::svg(&format!("mi/{icon}.svg")) {
        Some(_) => icon,
        None => "file",
    };
    let mut paths = PATHS.get_or_init(Default::default).lock().unwrap();
    paths
        .entry(icon.to_owned())
        .or_insert_with(|| Box::leak(format!("mi/{icon}.svg").into_boxed_str()))
}

/// What a press on an action row runs: the action, or its debug.
fn action_row(config: &RunConfig, can_debug: bool) -> MenuItem {
    let mut row = MenuAction::new(format!("go:{}", config.id), config.label())
        .icon(actions::icon_of(&config.icon))
        .value(config.command.clone())
        .button(RowButton::icon(
            format!("edit:{}", config.id),
            "pencil-edit-02",
            "Edit action",
        ));
    if can_debug && actions::debuggable(config).is_some() {
        row = row.button(
            RowButton::icon(format!("debug:{}", config.id), "bug", "Debug")
                .tinted(run_tint(RunTint::Debug)),
        );
    }
    row.button(
        RowButton::icon(format!("go:{}", config.id), "play", "Run").tinted(run_tint(RunTint::Run)),
    )
    .into()
}

/// The whole menu, top to bottom.
pub(crate) fn menu_items(project: &str, cx: &App) -> Vec<MenuItem> {
    let checkout = checkout_of(project, cx);
    let (context, offered) = offered(&checkout, targets::TOOLCHAIN_AGE, cx);
    let saved = settings::runs(project, cx);
    let can_debug = launch::can_debug(cx);
    let mut items: Vec<MenuItem> = Vec::new();
    let running = running(project, cx);
    if !running.is_empty() {
        items.push(MenuItem::Header("Running".into()));
        items.extend(running);
    }
    let fresh = scan::found(project, cx)
        .map(|found| {
            (actions::new_suggestions(&found.scan, &saved).into_iter())
                .map(|(tech, suggestion)| (tech.clone(), suggestion.clone()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let empty = saved.configs.is_empty() && saved.groups.is_empty();
    if !saved.groups.is_empty() {
        items.push(MenuItem::Header("Groups".into()));
        for group in &saved.groups {
            let count = group.members.len();
            items.push(
                MenuAction::new(format!("group-go:{}", group.id), group.name.clone())
                    .icon("queue-list")
                    .value(format!(
                        "{count} action{}",
                        if count == 1 { "" } else { "s" }
                    ))
                    .button(RowButton::icon(
                        format!("edit-group:{}", group.id),
                        "pencil-edit-02",
                        "Edit group",
                    ))
                    .button(
                        RowButton::icon(format!("group-go:{}", group.id), "play", "Start group")
                            .tinted(run_tint(RunTint::Run)),
                    )
                    .into(),
            );
        }
    }
    if !saved.configs.is_empty() {
        items.push(MenuItem::Header("Actions".into()));
        for config in &saved.configs {
            items.push(action_row(config, can_debug));
        }
    }
    if empty && !fresh.is_empty() {
        items.push(MenuItem::Header("Found in this project".into()));
        for (tech, suggestion) in fresh.iter().take(SUGGESTIONS_SHOWN) {
            let index = tech.suggestions.iter().position(|s| s == suggestion);
            let id = format!("suggest:{}:{}", index.unwrap_or_default(), tech.id);
            items.push(
                MenuAction::new(id.clone(), suggestion.name.clone())
                    .icon_artwork(artwork(&tech.icon))
                    .value(suggestion.command.clone())
                    .button(RowButton::text(id, "Add"))
                    .into(),
            );
        }
        items.push(
            MenuAction::new("find-actions", format!("All {} found\u{2026}", fresh.len()))
                .icon("more-horizontal")
                .into(),
        );
    }
    if !offered.builtin.is_empty() {
        let file = (context.file.as_ref())
            .and_then(|path| Path::new(path).file_name())
            .map_or_else(
                || "This file".to_owned(),
                |name| name.to_string_lossy().into_owned(),
            );
        items.push(MenuItem::Header(file.into()));
        for config in &offered.builtin {
            let mut row = MenuAction::new(format!("go:{}", config.id), config.label()).icon(
                if config.id.contains(":test") {
                    "test-tube"
                } else {
                    "play"
                },
            );
            if can_debug {
                row = row.button(
                    RowButton::icon(format!("debug:{}", config.id), "bug", "Debug")
                        .tinted(run_tint(RunTint::Debug)),
                );
            }
            items.push(
                row.button(
                    RowButton::icon(format!("go:{}", config.id), "play", "Run")
                        .tinted(run_tint(RunTint::Run)),
                )
                .into(),
            );
        }
    }
    let ended = ended(project, cx);
    if !ended.is_empty() {
        items.push(MenuItem::Header("Ended".into()));
        items.extend(ended);
    }
    if !items.is_empty() {
        items.push(MenuItem::Separator);
    }
    items.push(
        MenuAction::new("new-action", "New action\u{2026}")
            .icon("add-01")
            .into(),
    );
    if !(empty && !fresh.is_empty()) {
        let mut find =
            MenuAction::new("find-actions", "Find actions in project\u{2026}").icon("search-01");
        if !fresh.is_empty() {
            find = find.value(format!("{} new", fresh.len()));
        }
        items.push(find.into());
    }
    items
}

/// Handles a pick of the menu: a row or one of its buttons. Called inside
/// the shell's update, so the work waits until it is over.
pub(crate) fn pick(id: &str, project: &str, window: &mut Window, cx: &mut App) {
    let (id, project) = (id.to_owned(), project.to_owned());
    window.defer(cx, move |window, cx| {
        let (verb, rest) = id.split_once(':').unwrap_or((id.as_str(), ""));
        match verb {
            "new-action" => dialog::open(&project, Opening::NewAction, window, cx),
            "find-actions" => find::open(&project, window, cx),
            "edit" => dialog::open(&project, Opening::EditAction(rest.to_owned()), window, cx),
            "edit-group" => {
                dialog::open(&project, Opening::Group(Some(rest.to_owned())), window, cx)
            }
            "suggest" => {
                if let Some((index, tech)) = rest.split_once(':')
                    && let Ok(index) = index.parse()
                {
                    let opening = Opening::Suggestion(tech.to_owned(), index);
                    dialog::open(&project, opening, window, cx);
                }
            }
            "run" => chip::pick(rest, window, cx),
            "open-url" => {
                crate::shell::browser_links::open_link(rest, window.modifiers().shift, window, cx)
            }
            "debug-show" => {
                if let Ok(session) = rest.parse() {
                    launch::reveal(session, cx);
                }
            }
            "stop-debug" => {
                if let Ok(session) = rest.parse() {
                    launch::stop_debug(session);
                    code_shell::refresh(cx);
                }
            }
            "group-go" => {
                let checkout = checkout_of(&project, cx);
                let (context, _) = offered(&checkout, targets::TOOLCHAIN_AGE, cx);
                groups::press(rest, checkout, context, window, cx);
            }
            "group-stop" => groups::stop_all(&project, rest, window, cx),
            "group-restart" => {
                groups::stop_all(&project, rest, window, cx);
                let checkout = checkout_of(&project, cx);
                let (context, _) = offered(&checkout, targets::TOOLCHAIN_AGE, cx);
                groups::press(rest, checkout, context, window, cx);
            }
            "group-show" => {
                let shown = (groups::running_groups(&project, cx).into_iter())
                    .find(|group| group.id == rest)
                    .and_then(|group| group.members.first().map(|(_, handle)| *handle));
                if let Some(handle) = shown {
                    match handle {
                        start::Handle::Run(run) => {
                            chip::pick(&format!("show:{}", run.0), window, cx)
                        }
                        start::Handle::Debug(session) => launch::reveal(session, cx),
                    }
                }
            }
            "go" => go(rest, &project, false, window, cx),
            "debug" => go(rest, &project, true, window, cx),
            _ => {}
        }
    });
}

/// Starts or debugs the offered target `id` where the project is in front.
fn go(id: &str, project: &str, debug: bool, window: &mut Window, cx: &mut App) {
    let checkout = checkout_of(project, cx);
    let (context, offered) = offered(&checkout, targets::TOOLCHAIN_AGE, cx);
    let saved = settings::runs(project, cx);
    let config = (offered.get(id).cloned()).or_else(|| saved.get(id).cloned());
    match config {
        Some(config) if debug => match actions::debuggable(&config) {
            Some(plain) => {
                start::debug(plain, context, checkout, cx);
            }
            None if config.is_builtin() => {
                start::debug(config, context, checkout, cx);
            }
            None => start::notice("Only a Python command can be debugged.", window, cx),
        },
        Some(config) if config.is_builtin() => {
            start::start(config, context, checkout, cx);
        }
        Some(config) => {
            start::start_action(config, context, checkout, cx);
        }
        None => start::notice("This can no longer be run here.", window, cx),
    }
}
