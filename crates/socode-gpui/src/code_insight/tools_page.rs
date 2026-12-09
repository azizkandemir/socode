//! The project's "Language tools" settings: the language servers, debug
//! adapters and test runners the code features use, whether each is there
//! for the checkout in front, and a button that installs what is missing.
//! An install is an ordinary run in a terminal tab of the dock, so what it
//! downloads and where it puts it is there to read; nothing is installed
//! without that click.
use crate::{
    code_shell::{
        context::{self, Checkout},
        settings::{self as pages, PageContext, PageHost, SettingsPage, page_frame},
    },
    notifications::tools_notice::{self, Missing, ToolsNoticeEvent},
    project_settings::button,
    theme::*,
};
use gpui::{
    App, AppContext, Context, Entity, Global, SharedString, Subscription, Task, Window, div,
    prelude::*, px, rgb,
};
use serde::{Deserialize, Serialize};
use socode_core::code::{
    run::{RunConfig, RunContext, RunState},
    services::services,
    tools::{self, Base, Group, GroupState, Tool},
};
use std::{collections::HashSet, path::Path, rc::Rc};

pub(crate) const PAGE: &str = "code-tools";
/// What the tabs of the installs are grouped under in the dock.
const TAB_GROUP: &str = "Tools";

pub(crate) fn register(cx: &mut App) {
    pages::register(
        SettingsPage {
            id: PAGE,
            title: "Language tools",
            icon: "terminal",
            build: Rc::new(|page, _, cx| {
                let view = cx.new(|cx| Page::new(page, cx));
                #[cfg(test)]
                cx.set_global(LastPage(view.clone()));
                view.into()
            }),
        },
        cx,
    );
    if !cx.has_global::<Watching>() {
        let watch = cx.new(Watch::new);
        cx.set_global(Watching(watch));
    }
}

/// What a project saved for this page.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Saved {
    /// Missing tools are not announced when the project opens.
    quiet: bool,
}

fn quiet(project: &str, cx: &App) -> bool {
    pages::value(project, PAGE, cx)
        .and_then(|value| serde_json::from_value::<Saved>(value).ok())
        .is_some_and(|saved| saved.quiet)
}

fn save_quiet(project: &str, quiet: bool, window: &mut Window, cx: &mut App) {
    let host = PageHost {
        project: project.to_owned(),
        page: PAGE,
    };
    let value = quiet.then(|| serde_json::json!({ "quiet": true }));
    host.save(value, window, cx);
}

/// Looks at each project once as it opens and has the notification card
/// say which of the tools its code would use are missing, unless the
/// project asked not to be told.
struct Watch {
    seen: HashSet<String>,
    looking: Vec<Task<()>>,
    _events: Vec<Subscription>,
}
struct Watching(Entity<Watch>);
impl Global for Watching {}

/// Looks at a project as if it had just opened.
#[cfg(test)]
pub(crate) fn open_again(project: &str, cx: &mut App) {
    let watch = cx.global::<Watching>().0.clone();
    watch.update(cx, |watch, cx| {
        watch.seen.remove(project);
        watch.check(project, false, cx);
    });
}

#[cfg(test)]
pub(crate) fn looking(cx: &App) -> bool {
    let watch = cx.global::<Watching>().0.read(cx);
    watch.looking.iter().any(|task| !task.is_ready())
}

/// One line per language: "Python: basedpyright, ruff".
fn lines(missing: &[&'static Tool]) -> Vec<String> {
    (Group::ALL.iter())
        .filter_map(|group| {
            let names: Vec<&str> = (missing.iter())
                .filter(|tool| tool.group == *group)
                .map(|tool| tool.name)
                .collect();
            (!names.is_empty()).then(|| format!("{}: {}", group.title(), names.join(", ")))
        })
        .collect()
}

impl Watch {
    fn new(cx: &mut Context<Self>) -> Self {
        let shell = context::events(cx);
        let projects = cx.subscribe(
            &shell,
            |this, _, event: &context::CodeEvent, cx| match event {
                context::CodeEvent::ProjectOpened(project) => this.check(project, false, cx),
                context::CodeEvent::ProjectClosed(project) => {
                    this.seen.remove(project);
                    tools_notice::entity(cx).update(cx, |notice, cx| notice.clear(project, cx));
                }
                _ => {}
            },
        );
        let notice = tools_notice::entity(cx);
        let answers = cx.subscribe(&notice, |_, _, event: &ToolsNoticeEvent, cx| {
            let (project, mute) = match event {
                ToolsNoticeEvent::Show(project) => (project.clone(), false),
                ToolsNoticeEvent::Mute(project) => (project.clone(), true),
            };
            // After the card's own update: both reach into the shell.
            cx.defer(move |cx| {
                crate::code_shell::in_window(cx, |window, cx| match mute {
                    true => save_quiet(&project, true, window, cx),
                    false => {
                        pages::open(&project, PAGE, window, cx);
                    }
                });
            });
        });
        let mut this = Self {
            seen: HashSet::new(),
            looking: Vec::new(),
            _events: vec![projects, answers],
        };
        for project in context::snapshot(cx).projects {
            this.check(&project, false, cx);
        }
        this
    }

    /// Looks at a project: the first time it opens, or `again` after its
    /// tools changed, when the card is only corrected, never raised anew.
    fn check(&mut self, project: &str, again: bool, cx: &mut Context<Self>) {
        let first = self.seen.insert(project.to_owned());
        if (!first && !again) || quiet(project, cx) {
            return;
        }
        let checkout = Checkout {
            project: project.to_owned(),
            folder: project.to_owned(),
        };
        let toolchain = context::toolchain(&checkout, cx);
        let folder = project.to_owned();
        let found = cx
            .background_executor()
            .spawn(async move { tools::missing(&toolchain, Path::new(&folder)) });
        let project = project.to_owned();
        self.looking.retain(|task| !task.is_ready());
        self.looking.push(cx.spawn(async move |_, cx| {
            let missing = found.await;
            cx.update(|cx| {
                let notice = tools_notice::entity(cx);
                let lines = lines(&missing);
                notice.update(cx, |notice, cx| match (again, lines.is_empty()) {
                    (_, true) => notice.clear(&project, cx),
                    (true, false) if !notice.tells_about(&project) => {}
                    _ => notice.show(Missing { project, lines }, cx),
                });
            });
        }));
    }
}

/// The page built last, where the tests find it.
#[cfg(test)]
struct LastPage(gpui::Entity<Page>);
#[cfg(test)]
impl gpui::Global for LastPage {}

#[cfg(test)]
pub(crate) fn last_page(cx: &App) -> Option<gpui::Entity<Page>> {
    cx.try_global::<LastPage>().map(|page| page.0.clone())
}

pub(crate) struct Page {
    project: String,
    host: PageHost,
    /// Missing tools are not announced when the project opens.
    quiet: bool,
    /// The checkout the tools are looked for in: a virtual environment and
    /// a `node_modules` belong to one checkout, not to the project.
    checkout: Checkout,
    /// `None` until the first look has come back.
    groups: Option<Vec<GroupState>>,
    /// The tools an install is running for, and the environment's making.
    installing: HashSet<&'static str>,
    creating: bool,
    /// Why the last install did not start or did not succeed.
    problem: Option<SharedString>,
    looking: Option<Task<()>>,
    installs: Vec<Task<()>>,
}

/// A path as the user knows it, the home folder as `~`.
fn shown(path: &Path) -> String {
    let text = path.to_string_lossy();
    let home = std::env::var("HOME").unwrap_or_default();
    match text.strip_prefix(&home) {
        Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
        _ => text.into_owned(),
    }
}

impl Page {
    fn new(page: PageContext, cx: &mut Context<Self>) -> Self {
        let checkout = context::focused_checkout(cx)
            .filter(|checkout| checkout.project == page.project)
            .unwrap_or_else(|| Checkout {
                project: page.project.clone(),
                folder: page.project.clone(),
            });
        let quiet = (page.value)
            .and_then(|value| serde_json::from_value::<Saved>(value).ok())
            .is_some_and(|saved| saved.quiet);
        let mut this = Self {
            project: page.project,
            host: page.host,
            quiet,
            checkout,
            groups: None,
            installing: HashSet::new(),
            creating: false,
            problem: None,
            looking: None,
            installs: Vec::new(),
        };
        this.look(cx);
        this
    }

    /// Looks for every tool again, off the interface thread: it runs the
    /// interpreter and reads the disk.
    pub(crate) fn look(&mut self, cx: &mut Context<Self>) {
        let toolchain = context::toolchain(&self.checkout, cx);
        let folder = self.checkout.folder.clone();
        let found = cx
            .background_executor()
            .spawn(async move { tools::survey(&toolchain, Path::new(&folder)) });
        self.looking = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.groups = Some(found);
                cx.notify();
            });
        }));
    }

    #[cfg(test)]
    pub(crate) fn groups(&self) -> Option<&[GroupState]> {
        self.groups.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn busy(&self) -> bool {
        self.creating || !self.installing.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Installs `wanted`, each installer's share in a terminal tab of its
    /// own, and looks again when they have ended.
    pub(crate) fn install(&mut self, wanted: Vec<&'static Tool>, cx: &mut Context<Self>) {
        let wanted: Vec<&'static Tool> = (wanted.into_iter())
            .filter(|tool| !self.installing.contains(tool.id))
            .collect();
        if wanted.is_empty() {
            return;
        }
        self.problem = None;
        self.installing.extend(wanted.iter().map(|tool| tool.id));
        cx.notify();
        let toolchain = context::toolchain(&self.checkout, cx);
        let asked = wanted.clone();
        // Whether the environment has pip is asked of its interpreter.
        let planned = cx
            .background_executor()
            .spawn(async move { tools::install(&asked, &toolchain) });
        let ids: Vec<&'static str> = wanted.iter().map(|tool| tool.id).collect();
        self.installs.push(cx.spawn(async move |this, cx| {
            let planned = planned.await;
            let failure = match planned {
                Ok(runs) => Self::run_all(&this, runs, cx).await,
                Err(why) => Some(why),
            };
            let _ = this.update(cx, |this, cx| {
                for id in &ids {
                    this.installing.remove(id);
                }
                this.finished(failure, cx);
            });
        }));
    }

    /// Makes the checkout's virtual environment.
    pub(crate) fn create_environment(&mut self, cx: &mut Context<Self>) {
        if self.creating {
            return;
        }
        let toolchain = context::toolchain(&self.checkout, cx);
        let run = match tools::create_environment(&toolchain) {
            Ok(run) => run,
            Err(why) => {
                self.problem = Some(why.into());
                cx.notify();
                return;
            }
        };
        self.problem = None;
        self.creating = true;
        cx.notify();
        self.installs.push(cx.spawn(async move |this, cx| {
            let failure = Self::run_all(&this, vec![run], cx).await;
            let _ = this.update(cx, |this, cx| {
                this.creating = false;
                this.finished(failure, cx);
            });
        }));
    }

    /// Starts the runs together and waits for all of them. The sentence
    /// about the first that did not succeed, if one did not.
    async fn run_all(
        this: &gpui::WeakEntity<Self>,
        runs: Vec<RunConfig>,
        cx: &mut gpui::AsyncApp,
    ) -> Option<String> {
        let mut started = Vec::new();
        for run in runs {
            let name = run.label();
            let outcome = this
                .update(cx, |this, cx| {
                    let context = RunContext::new(&this.checkout.folder, &this.checkout.project);
                    let checkout = this.checkout.clone();
                    crate::run_ui::start_for_plugin(
                        TAB_GROUP.into(),
                        run,
                        context,
                        checkout,
                        true,
                        cx,
                    )
                })
                .ok()?;
            started.push((name, outcome));
        }
        let mut failure = None;
        for (name, outcome) in started {
            let ended = match outcome.recv().await {
                Ok(Ok(id)) => {
                    // Asked for before the state is read, so that the end
                    // cannot fall between the two.
                    let events = services().runs().subscribe();
                    loop {
                        match services().runs().get(id).map(|info| info.state) {
                            Some(RunState::Running) => {
                                if events.recv().await.is_err() {
                                    break None;
                                }
                            }
                            state => break state,
                        }
                    }
                }
                Ok(Err(why)) => {
                    failure.get_or_insert(why);
                    continue;
                }
                // The shell went away before the run began.
                Err(_) => continue,
            };
            let why = match ended {
                Some(RunState::Exited(Some(0))) => continue,
                Some(RunState::Exited(Some(code))) => format!("ended with exit code {code}"),
                Some(RunState::Stopped) => "was stopped".into(),
                // Its tab was closed, which takes the run from the list.
                _ => "did not finish".into(),
            };
            failure.get_or_insert(format!(
                "\u{201c}{name}\u{201d} {why}. Its output is in the terminal dock."
            ));
        }
        failure
    }

    /// After an install: what is there is looked for again, and the
    /// project's files are opened afresh so that a server that just
    /// arrived starts without the app being restarted.
    fn finished(&mut self, failure: Option<String>, cx: &mut Context<Self>) {
        self.problem = failure.map(Into::into);
        self.installs.retain(|task| !task.is_ready());
        self.look(cx);
        // The card about this project says what is still missing, if any.
        if let Some(watching) = cx
            .try_global::<Watching>()
            .map(|watching| watching.0.clone())
        {
            let project = self.project.clone();
            watching.update(cx, |watch, cx| watch.check(&project, true, cx));
        }
        if let Some(sync) = super::sync(cx) {
            let project = self.project.clone();
            sync.update(cx, |sync, cx| sync.settings_changed(&project, cx));
        }
        cx.notify();
    }

    fn base_line(&self, state: &GroupState, cx: &mut Context<Self>) -> gpui::Div {
        let line = |text: String| {
            div()
                .px_2()
                .text_size(px(11.))
                .line_height(px(16.5))
                .text_color(content(0.45))
                .child(text)
        };
        match (&state.base, state.group) {
            (Base::Ready(python), Group::Python) => line(format!(
                "Installed into the checkout's virtual environment: {}",
                shown(python)
            )),
            (Base::Ready(program), Group::Go) => line(format!(
                "Installed with {} into Go's bin folder, for every project.",
                shown(program)
            )),
            (Base::Ready(program), Group::Node) => line(format!(
                "Installed with {} -g, for every project. A project's own node_modules is used first.",
                shown(program)
            )),
            (Base::NoEnvironment(python), _) => div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    line(format!(
                        "This checkout has no virtual environment (.venv), so nothing can be installed for it: {} is not the project's.",
                        shown(python)
                    ))
                    .flex_1(),
                )
                .child(match self.creating {
                    true => line("Creating\u{2026}".into()),
                    false => div().child(button("code-tools-venv", "Create .venv").on_click(
                        cx.listener(|this, _, _, cx| this.create_environment(cx)),
                    )),
                }),
            (Base::Missing, Group::Python) => line(
                "No Python was found on the PATH of the project's terminals. Install Python, then create a virtual environment here.".into(),
            ),
            (Base::Missing, Group::Go) => line(
                "Go was not found on the PATH of the project's terminals. Install it from https://go.dev/dl first.".into(),
            ),
            (Base::Missing, Group::Node) => line(
                "npm was not found on the PATH of the project's terminals. Install Node.js from https://nodejs.org first.".into(),
            ),
        }
    }

    fn group(&self, n: usize, state: &GroupState, cx: &mut Context<Self>) -> gpui::Div {
        let can_install = matches!(state.base, Base::Ready(_));
        let missing: Vec<&'static Tool> = (state.missing().into_iter())
            .filter(|tool| !self.installing.contains(tool.id))
            // js-debug needs neither Node's package manager nor Go.
            .filter(|tool| can_install || tool.id == "js-debug")
            .collect();
        let base = self.base_line(state, cx);
        let rows = state.tools.iter().enumerate().map(|(row, tool_state)| {
            let tool = tool_state.tool;
            let installable = can_install || tool.id == "js-debug";
            let status: gpui::AnyElement = match &tool_state.found {
                Some(_) => div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_size(px(12.))
                    .text_color(rgb(0x34d399))
                    .child(icon("check", 13.).text_color(rgb(0x34d399)))
                    .child("Installed")
                    .into_any_element(),
                None if self.installing.contains(tool.id) => div()
                    .text_size(px(12.))
                    .text_color(content(0.6))
                    .child("Installing\u{2026}")
                    .into_any_element(),
                None if installable => button(("code-tools-install", n * 100 + row), "Install")
                    .on_click(cx.listener(move |this, _, _, cx| this.install(vec![tool], cx)))
                    .into_any_element(),
                None => div()
                    .text_size(px(12.))
                    .text_color(content(0.45))
                    .child("Not installed")
                    .into_any_element(),
            };
            let small = || div().text_size(px(11.)).line_height(px(16.));
            div()
                .debug_selector(move || format!("code-tools-row-{}", tool.id))
                .min_h(px(44.))
                .px_3()
                .py_2()
                .flex()
                .items_center()
                .gap_3()
                .when(row > 0, |d| d.border_t_1().border_color(content(0.06)))
                .child(
                    // The text gives way, never the status beside it.
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .truncate()
                                .child(tool.name),
                        )
                        .child(
                            small()
                                .text_color(content(0.5))
                                .child(format!("Needed for {}", tool.purpose)),
                        )
                        .children(tool_state.found.as_ref().map(|path| {
                            small()
                                .font_family(crate::fonts::mono())
                                .text_color(content(0.35))
                                .truncate()
                                .child(shown(path))
                        })),
                )
                .child(div().flex_shrink_0().child(status))
        });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(section_label(state.group.title()).flex_1())
                    .when(missing.len() > 1, |d| {
                        let label = format!("Install the {} missing", missing.len());
                        d.child(button(("code-tools-install-all", n), label).on_click(
                            cx.listener(move |this, _, _, cx| this.install(missing.clone(), cx)),
                        ))
                    }),
            )
            .child(base)
            .child(
                div()
                    .mt_1()
                    .flex()
                    .flex_col()
                    .rounded_md()
                    .border_1()
                    .border_color(content(0.08))
                    .bg(content(0.03))
                    .children(rows.collect::<Vec<_>>()),
            )
    }
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hint = |text: String| {
            div()
                .text_size(px(11.))
                .line_height(px(16.5))
                .text_color(content(0.45))
                .child(text)
        };
        let mut body = div().flex().flex_col().gap_3().child(hint(format!(
            "What code insight, Run and Debug use in {}. An install runs in a terminal tab of the dock, where its output stays; nothing is installed until you press its button.",
            shown(Path::new(&self.checkout.folder))
        )));
        body = match &self.groups {
            None => body.child(hint("Looking for the tools\u{2026}".into())),
            Some(groups) => {
                let groups: Vec<gpui::Div> = (groups.iter().enumerate())
                    .map(|(n, state)| self.group(n, state, cx))
                    .collect();
                body.children(groups)
            }
        };
        let footer = div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        super::settings::check(
                            "code-tools-announce",
                            "Tell me when this project's tools are missing".into(),
                            !self.quiet,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.quiet = !this.quiet;
                            let value = this.quiet.then(|| serde_json::json!({ "quiet": true }));
                            this.host.save(value, window, cx);
                            cx.notify();
                        })),
                    )
                    .children(self.problem.clone().map(|problem| {
                        div()
                            .text_size(px(12.))
                            .text_color(content(0.7))
                            .child(problem)
                    })),
            )
            .child(
                button("code-tools-look", "Check again")
                    .on_click(cx.listener(|this, _, _, cx| this.look(cx))),
            );
        page_frame("code-tools-settings", body, Some(footer))
    }
}
