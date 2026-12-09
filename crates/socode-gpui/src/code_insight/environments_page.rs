//! The project's "Python environments" dialog: the virtual environments of
//! the checkout in front, which of them is in use, and making, filling,
//! remaking and deleting one. It is listed only for a project written in
//! Python (`SettingsPage::languages`).
//!
//! The environment in use is not kept here: "Use" writes it into the
//! project's terminal setup, which is where terminals, agents, code
//! insight, Run and Debug already read it. As on the "Language tools"
//! page, whatever runs (uv, `python -m venv`, pip) runs in a terminal tab
//! of the dock, and only after its button was pressed.
use super::tools_page::{run_all, shown};
use crate::{
    code_shell::{
        context::{self, Checkout},
        settings::{self as pages, PageContext, SettingsPage, page_frame},
    },
    input::{self, Input},
    project_settings::button,
    theme::*,
};
use gpui::{
    App, AppContext, Context, Entity, SharedString, Subscription, Task, Window, div, prelude::*,
    px, rgb,
};
use socode_core::{
    code::{
        environments::{self, Environment, Interpreter},
        languages::ProjectLanguage,
        run::RunConfig,
        toolchain::Toolchain,
    },
    terminal_setup::{Venv, find_venv},
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::Rc,
};

pub(crate) const PAGE: &str = "python-environments";
/// The folder a new environment gets when none is typed.
const DEFAULT_NAME: &str = ".venv";

pub(crate) fn register(cx: &mut App) {
    pages::register(
        SettingsPage {
            id: PAGE,
            title: "Python environments",
            icon: "package",
            languages: &[ProjectLanguage::Python],
            build: Rc::new(|page, _, cx| {
                let view = cx.new(|cx| Page::new(page, cx));
                #[cfg(test)]
                cx.set_global(LastPage(view.clone()));
                view.into()
            }),
        },
        cx,
    );
}

/// The page built last, where the tests find it.
#[cfg(test)]
struct LastPage(Entity<Page>);
#[cfg(test)]
impl gpui::Global for LastPage {}

#[cfg(test)]
pub(crate) fn last_page(cx: &App) -> Option<Entity<Page>> {
    cx.try_global::<LastPage>().map(|page| page.0.clone())
}

/// What one look at the checkout found.
#[derive(Clone, Debug, Default)]
struct Found {
    environments: Vec<Environment>,
    /// The environment the checkout's tools use.
    in_use: Option<PathBuf>,
    interpreters: Vec<Interpreter>,
    uv: bool,
    /// The dependency files an environment can be filled from.
    sources: Vec<String>,
}

/// What a row asks about before it does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Confirm {
    Delete,
    Recreate,
}

pub(crate) struct Page {
    project: String,
    /// Environments belong to a checkout: a worktree may have its own.
    checkout: Checkout,
    /// `None` until the first look has come back.
    found: Option<Found>,
    /// The dependency files ticked.
    chosen: BTreeSet<String>,
    name: Entity<Input>,
    python: Entity<Input>,
    confirming: Option<(PathBuf, Confirm)>,
    /// What is running: "Creating .venv".
    busy: Option<SharedString>,
    /// Why the last thing asked for did not happen.
    problem: Option<SharedString>,
    looking: Option<Task<()>>,
    work: Vec<Task<()>>,
    _events: Vec<Subscription>,
}

fn look_at(toolchain: &Toolchain, checkout: &Checkout) -> Found {
    let folder = Path::new(&checkout.folder);
    Found {
        environments: environments::find(folder, Path::new(&checkout.project)),
        in_use: toolchain.venv.clone(),
        interpreters: environments::interpreters(toolchain),
        uv: toolchain.tool(None, "uv").is_some(),
        sources: environments::sources(folder),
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
        let field = |label: &str, placeholder: &str, cx: &mut Context<Self>| {
            cx.new(|cx| Input::field(label.to_owned(), placeholder.to_owned(), content(0.35), cx))
        };
        let name = field("Environment folder", DEFAULT_NAME, cx);
        let python = field("Python version or interpreter", "default", cx);
        let mut events = Vec::new();
        for input in [&name, &python] {
            events.push(cx.subscribe(input, |this, _, _: &input::Submitted, cx| {
                this.create(cx);
            }));
        }
        let mut this = Self {
            project: page.project,
            checkout,
            found: None,
            chosen: BTreeSet::new(),
            name,
            python,
            confirming: None,
            busy: None,
            problem: None,
            looking: None,
            work: Vec::new(),
            _events: events,
        };
        this.look(cx);
        this
    }

    fn toolchain(&self, cx: &App) -> Toolchain {
        context::toolchain(&self.checkout, cx)
    }

    /// Looks at the checkout again, off the interface thread.
    pub(crate) fn look(&mut self, cx: &mut Context<Self>) {
        let toolchain = self.toolchain(cx);
        let checkout = self.checkout.clone();
        let found = cx
            .background_executor()
            .spawn(async move { look_at(&toolchain, &checkout) });
        self.looking = Some(cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                if this.found.is_none() && found.sources.iter().any(|s| s == "requirements.txt") {
                    // The file most projects mean starts ticked.
                    this.chosen.insert("requirements.txt".into());
                }
                this.chosen.retain(|source| found.sources.contains(source));
                this.found = Some(found);
                cx.notify();
            });
        }));
    }

    #[cfg(test)]
    pub(crate) fn environments(&self) -> Option<Vec<PathBuf>> {
        let found = self.found.as_ref()?;
        Some(found.environments.iter().map(|e| e.path.clone()).collect())
    }

    #[cfg(test)]
    pub(crate) fn in_use(&self) -> Option<PathBuf> {
        self.found.as_ref()?.in_use.clone()
    }

    #[cfg(test)]
    pub(crate) fn busy(&self) -> bool {
        self.busy.is_some() || self.looking.as_ref().is_some_and(|task| !task.is_ready())
    }

    #[cfg(test)]
    pub(crate) fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn type_new(&mut self, name: &str, python: &str, cx: &mut Context<Self>) {
        (self.name).update(cx, |field, cx| field.set_text(name.to_owned(), cx));
        (self.python).update(cx, |field, cx| field.set_text(python.to_owned(), cx));
    }

    #[cfg(test)]
    pub(crate) fn choose_sources(&mut self, sources: &[&str]) {
        self.chosen = sources.iter().map(|source| (*source).to_owned()).collect();
    }

    fn refuse(&mut self, why: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.problem = Some(why.into());
        cx.notify();
    }

    /// Has the project's terminals, agents and code features use
    /// `environment`: the one place that says which is its terminal setup.
    pub(crate) fn use_environment(
        &mut self,
        environment: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let venv = environments::setting(environment, Path::new(&self.checkout.folder));
        let project = self.project.clone();
        crate::code_shell::with_shell(window, cx, |shell, _, cx| {
            shell.set_project_venv(&project, venv, cx)
        });
        self.problem = None;
        self.changed(cx);
    }

    /// After the environments changed: the list is read again, and the
    /// project's servers start over with the interpreter they now have.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.work.retain(|task| !task.is_ready());
        self.look(cx);
        super::tools_page::recheck(&self.project, cx);
        if let Some(sync) = super::sync(cx) {
            let project = self.project.clone();
            sync.update(cx, |sync, cx| sync.settings_changed(&project, cx));
        }
        cx.notify();
    }

    /// `changed`, once what was deferred before it has run: a save into the
    /// shell made from a task has to wait for the page's own update to end.
    fn changed_later(&self, cx: &mut Context<Self>) {
        let page = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = page.update(cx, |page, cx| page.changed(cx));
        });
    }

    /// Makes the environment typed under "New environment", and fills it
    /// from the ticked dependency files.
    pub(crate) fn create(&mut self, cx: &mut Context<Self>) {
        let typed = self.name.read(cx).content.trim().to_owned();
        let name = match typed.is_empty() {
            true => DEFAULT_NAME.to_owned(),
            false => typed,
        };
        let python = self.python.read(cx).content.trim().to_owned();
        self.make(name, python, None, cx);
    }

    /// Deletes the environment and makes it again in the same folder with
    /// the same Python.
    pub(crate) fn recreate(&mut self, environment: &Path, cx: &mut Context<Self>) {
        self.confirming = None;
        let Ok(name) = environment.strip_prefix(&self.checkout.folder) else {
            return self.refuse(
                "Only an environment inside this checkout can be made again from here.",
                cx,
            );
        };
        let python = (environments::read(environment))
            .and_then(|known| known.minor_version())
            .unwrap_or_default();
        let name = name.to_string_lossy().into_owned();
        self.make(name, python, Some(environment.to_path_buf()), cx);
    }

    fn make(
        &mut self,
        name: String,
        python: String,
        replacing: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let folder = PathBuf::from(&self.checkout.folder);
        let project = PathBuf::from(&self.checkout.project);
        if replacing.is_none()
            && let Err(why) = environments::checked_name(&name, &folder)
        {
            return self.refuse(why, cx);
        }
        let toolchain = self.toolchain(cx);
        // Refused before anything is deleted for it.
        let run = match environments::create(&toolchain, &name, &python) {
            Ok(run) => run,
            Err(why) => return self.refuse(why, cx),
        };
        let sources: Vec<String> = self.chosen.iter().cloned().collect();
        let nothing_in_use = (self.found.as_ref()).is_none_or(|found| found.in_use.is_none());
        let checkout = self.checkout.clone();
        let made = folder.join(&name);
        self.problem = None;
        self.busy = Some(format!("Creating {name}\u{2026}").into());
        cx.notify();
        self.work.push(cx.spawn(async move |this, cx| {
            let failure = async {
                if let Some(old) = replacing {
                    let removed = cx
                        .background_executor()
                        .spawn(async move { environments::remove(&old, &folder, &project) });
                    removed.await?;
                }
                match run_all(checkout.clone(), vec![run], cx).await {
                    Some(why) => return Err(why),
                    None if sources.is_empty() => return Ok(()),
                    None => {}
                }
                let _ = this.update(cx, |this, cx| {
                    this.busy = Some("Installing the dependencies\u{2026}".into());
                    cx.notify();
                });
                let filled = fill(toolchain, made.clone(), sources, checkout, cx).await;
                filled.map_or(Ok(()), Err)
            }
            .await
            .err();
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.problem = failure.map(Into::into);
                // The first environment of a checkout is the one to use.
                if nothing_in_use && environments::is_environment(&made) {
                    let venv = environments::setting(&made, Path::new(&this.checkout.folder));
                    let project = this.project.clone();
                    cx.defer(move |cx| {
                        crate::code_shell::in_window(cx, |window, cx| {
                            crate::code_shell::with_shell(window, cx, |shell, _, cx| {
                                shell.set_project_venv(&project, venv, cx)
                            })
                        });
                    });
                }
                (this.name).update(cx, |field, cx| field.set_text(String::new(), cx));
                this.changed_later(cx);
            });
        }));
    }

    /// Installs what the ticked dependency files list into `environment`.
    pub(crate) fn install(&mut self, environment: &Path, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let sources: Vec<String> = self.chosen.iter().cloned().collect();
        if sources.is_empty() {
            return self.refuse("Tick what to install from first.", cx);
        }
        let toolchain = self.toolchain(cx);
        let checkout = self.checkout.clone();
        let environment = environment.to_path_buf();
        self.problem = None;
        self.busy = Some("Installing the dependencies\u{2026}".into());
        cx.notify();
        self.work.push(cx.spawn(async move |this, cx| {
            let failure = fill(toolchain, environment, sources, checkout, cx).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.problem = failure.map(Into::into);
                this.changed(cx);
            });
        }));
    }

    /// Deletes the environment with everything installed in it. A setup
    /// that named it goes back to finding `.venv` by itself.
    pub(crate) fn delete(&mut self, environment: &Path, cx: &mut Context<Self>) {
        self.confirming = None;
        if self.busy.is_some() {
            return;
        }
        let folder = PathBuf::from(&self.checkout.folder);
        let project = PathBuf::from(&self.checkout.project);
        let setup = context::terminal_setup(&self.project, cx);
        let named = matches!(setup.venv, Venv::Path(_))
            && find_venv(&setup.venv, &folder, &project).as_deref() == Some(environment);
        let environment = environment.to_path_buf();
        let name = environment
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        self.problem = None;
        self.busy = Some(format!("Deleting {name}\u{2026}").into());
        cx.notify();
        let removed = cx
            .background_executor()
            .spawn(async move { environments::remove(&environment, &folder, &project) });
        self.work.push(cx.spawn(async move |this, cx| {
            let removed = removed.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.problem = removed.as_ref().err().map(|why| why.clone().into());
                if removed.is_ok() && named {
                    let project = this.project.clone();
                    cx.defer(move |cx| {
                        crate::code_shell::in_window(cx, |window, cx| {
                            crate::code_shell::with_shell(window, cx, |shell, _, cx| {
                                shell.set_project_venv(&project, Venv::Auto, cx)
                            })
                        });
                    });
                }
                this.changed_later(cx);
            });
        }));
    }
}

/// Plans and runs the install of `sources` into `environment`. The
/// sentence about why it did not succeed, if it did not.
async fn fill(
    toolchain: Toolchain,
    environment: PathBuf,
    sources: Vec<String>,
    checkout: Checkout,
    cx: &mut gpui::AsyncApp,
) -> Option<String> {
    // Whether the environment has pip is asked of its interpreter.
    let planned: Task<Result<RunConfig, String>> = cx
        .background_executor()
        .spawn(async move { environments::install(&toolchain, &environment, &sources) });
    match planned.await {
        Ok(run) => run_all(checkout, vec![run], cx).await,
        Err(why) => Some(why),
    }
}

fn hint(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(11.))
        .line_height(px(16.5))
        .text_color(content(0.45))
        .child(text.into())
}

fn boxed(field: &Entity<Input>) -> gpui::Div {
    div()
        .h(px(32.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded_md()
        .border_1()
        .border_color(content(0.1))
        .bg(content(0.04))
        .child(div().flex_1().min_w_0().child(field.clone()))
}

fn card() -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .rounded_md()
        .border_1()
        .border_color(content(0.08))
        .bg(content(0.03))
}

impl Page {
    /// An environment's folder as shown: inside the checkout by its
    /// relative path, else whole.
    fn label(&self, environment: &Path) -> String {
        match environment.strip_prefix(&self.checkout.folder) {
            Ok(inside) => inside.to_string_lossy().into_owned(),
            Err(_) => shown(environment),
        }
    }

    /// A click that asks before `what` is done to the environment.
    fn asks(
        what: Confirm,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + use<> {
        let path = path.to_path_buf();
        let page = cx.weak_entity();
        move |_, _, cx| {
            let _ = page.update(cx, |this, cx| {
                this.confirming = Some((path.clone(), what));
                cx.notify();
            });
        }
    }

    /// A click that puts the environment in use.
    fn uses(
        path: &Path,
        cx: &mut Context<Self>,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + use<> {
        let path = path.to_path_buf();
        let page = cx.weak_entity();
        move |_, window, cx| {
            let _ = page.update(cx, |this, cx| this.use_environment(&path, window, cx));
        }
    }

    fn row(
        &self,
        n: usize,
        environment: &Environment,
        found: &Found,
        terminals_off: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let path = environment.path.clone();
        let in_use = found.in_use.as_deref() == Some(path.as_path());
        let idle = self.busy.is_none();
        let mut about: Vec<String> = Vec::new();
        about.push(match &environment.version {
            Some(version) => format!("Python {version}"),
            None => "Python of an unknown version".into(),
        });
        if environment.uv {
            about.push("made by uv".into());
        }
        if let Some(base) = &environment.base {
            about.push(format!("from {}", shown(Path::new(base))));
        }
        let small = || div().text_size(px(11.)).line_height(px(16.));
        let confirming = (self.confirming.as_ref())
            .filter(|(asked, _)| *asked == path)
            .map(|(_, what)| *what);
        let actions: gpui::Div = match confirming {
            Some(what) => {
                let (question, answer) = match what {
                    Confirm::Delete => ("Delete it with everything installed in it?", "Delete"),
                    Confirm::Recreate => (
                        "Make it again? What is installed in it is deleted.",
                        "Recreate",
                    ),
                };
                let target = path.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(small().text_color(content(0.7)).child(question))
                    .child(button(("py-env-confirm", n), answer).on_click(cx.listener(
                        move |this, _, _, cx| match what {
                            Confirm::Delete => this.delete(&target, cx),
                            Confirm::Recreate => this.recreate(&target, cx),
                        },
                    )))
                    .child(button(("py-env-cancel", n), "Cancel").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.confirming = None;
                            cx.notify();
                        },
                    )))
            }
            None => {
                let ask = Self::asks;
                let use_it = Self::uses;
                let inside = path.starts_with(&self.checkout.folder);
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(in_use, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_size(px(12.))
                                .text_color(rgb(0x34d399))
                                .child(icon("check", 13.).text_color(rgb(0x34d399)))
                                .child("In use"),
                        )
                    })
                    .when(idle && in_use && terminals_off, |d| {
                        d.child(
                            button(("py-env-terminals", n), "Activate in terminals")
                                .on_click(use_it(&path, cx)),
                        )
                    })
                    .when(idle && !in_use && environment.python.is_some(), |d| {
                        d.child(button(("py-env-use", n), "Use").on_click(use_it(&path, cx)))
                    })
                    .when(idle && inside, |d| {
                        d.child(button(("py-env-recreate", n), "Recreate").on_click(ask(
                            Confirm::Recreate,
                            &path,
                            cx,
                        )))
                    })
                    .when(idle, |d| {
                        d.child(button(("py-env-delete", n), "Delete").on_click(ask(
                            Confirm::Delete,
                            &path,
                            cx,
                        )))
                    })
            }
        };
        let label = self.label(&path);
        let selector = label.clone();
        // The dialog is narrow: what the environment is gets the whole
        // width, and what can be done with it a line of its own.
        div()
            .debug_selector(move || format!("py-env-row-{selector}"))
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_2()
            .when(n > 0, |d| d.border_t_1().border_color(content(0.06)))
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .truncate()
                            .child(label),
                    )
                    .child(
                        small()
                            .text_color(content(0.5))
                            .truncate()
                            .child(about.join(" \u{b7} ")),
                    )
                    .when(environment.python.is_none(), |d| {
                        d.child(small().text_color(rgb(0xfbbf24)).child(
                            "Its interpreter is missing: the Python it was made from is gone. Make it again.",
                        ))
                    })
                    .child(
                        small()
                            .font_family(crate::fonts::mono())
                            .text_color(content(0.35))
                            .truncate()
                            .child(shown(&path)),
                    ),
            )
            .child(actions.flex_wrap())
    }

    fn new_environment(&self, found: &Found, cx: &mut Context<Self>) -> gpui::Div {
        let versions = found.interpreters.iter().enumerate().map(|(n, known)| {
            let version = known.version.clone();
            button(("py-env-version", n), known.version.clone()).on_click(cx.listener(
                move |this, _, _, cx| {
                    let version = version.clone();
                    (this.python).update(cx, |field, cx| field.set_text(version, cx));
                    cx.notify();
                },
            ))
        });
        let how = match found.uv {
            true => {
                "Made with uv. Leave Python empty for uv's choice, or give a version (3.12) or an interpreter's path; uv downloads a version this machine does not have."
            }
            false => {
                "Made with python -m venv. Leave Python empty for the python3 on the PATH of the project's terminals, or give a version found there (3.12) or an interpreter's path."
            }
        };
        let field = |title: &'static str, input: &Entity<Input>| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(16.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(content(0.8))
                        .child(title),
                )
                .child(boxed(input))
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(section_label("New environment"))
            .child(
                card()
                    .p_3()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap_2()
                            .child(field("Folder", &self.name))
                            .child(field("Python", &self.python))
                            .when(self.busy.is_none(), |d| {
                                d.child(
                                    button("py-env-create", "Create")
                                        .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
                                )
                            }),
                    )
                    .when(!found.interpreters.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(hint("On this machine:"))
                                .children(versions.collect::<Vec<_>>()),
                        )
                    })
                    .child(hint(how)),
            )
    }

    fn dependencies(&self, found: &Found, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if found.sources.is_empty() {
            return None;
        }
        let files = found.sources.iter().enumerate().map(|(n, source)| {
            let (on, source) = (self.chosen.contains(source), source.clone());
            let label: SharedString = match source.as_str() {
                "pyproject.toml" => "pyproject.toml (the project itself, editable)".into(),
                file => file.to_owned().into(),
            };
            super::settings::check(("py-env-source", n), label, on).on_click(cx.listener(
                move |this, _, _, cx| {
                    if !this.chosen.remove(&source) {
                        this.chosen.insert(source.clone());
                    }
                    cx.notify();
                },
            ))
        });
        let target =
            (found.in_use.clone()).filter(|_| self.busy.is_none() && !self.chosen.is_empty());
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(section_label("Dependencies"))
                .child(
                    card()
                        .p_3()
                        .gap_2()
                        .children(files.collect::<Vec<_>>())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    hint("What is ticked is installed into a new environment once it is made.")
                                        .flex_1()
                                        .min_w_0(),
                                )
                                .when_some(target, |d, target| {
                                    let label = format!("Install into {}", self.label(&target));
                                    // The sentence gives way, never the button.
                                    d.child(
                                        button("py-env-install", label)
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.install(&target, cx)
                                            })),
                                    )
                                }),
                        ),
                ),
        )
    }
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div().flex().flex_col().gap_3().child(hint(format!(
            "The virtual environments of {}. The one in use is what the project's terminals, agents, code insight, Run and Debug work with. Whatever is made or installed runs in a terminal tab of the dock.",
            shown(Path::new(&self.checkout.folder))
        )));
        body = match self.found.clone() {
            None => body.child(hint("Looking for environments\u{2026}")),
            Some(found) => {
                let terminals_off = context::terminal_setup(&self.project, cx).venv == Venv::Off;
                let rows: Vec<gpui::Div> = (found.environments.iter().enumerate())
                    .map(|(n, environment)| self.row(n, environment, &found, terminals_off, cx))
                    .collect();
                let list = match rows.is_empty() {
                    true => card().p_3().child(hint(
                        "This checkout has no virtual environment yet. Make one below.",
                    )),
                    false => card().children(rows),
                };
                let outside = (found.in_use.as_ref())
                    .filter(|used| !found.environments.iter().any(|known| known.path == **used))
                    .map(|used| {
                        hint(format!(
                            "In use: {}, which the project's terminal setup names.",
                            shown(used)
                        ))
                        .px_2()
                    });
                let off = (terminals_off && found.in_use.is_some()).then(|| {
                    hint("Code insight, Run and Debug use it, but the project's terminal setup has the virtual environment off, so terminals and agents start without it.").px_2()
                });
                body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(section_label("Environments"))
                        .child(list.debug_selector(|| "py-env-list".into()))
                        .children(outside)
                        .children(off),
                )
                .child(self.new_environment(&found, cx))
                .children(self.dependencies(&found, cx))
            }
        };
        let status: SharedString = match (&self.busy, &self.problem) {
            (Some(busy), _) => busy.clone(),
            (None, Some(problem)) => problem.clone(),
            (None, None) => "".into(),
        };
        let footer = div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .text_color(content(0.7))
                    .child(status),
            )
            .child(
                button("py-env-look", "Check again")
                    .on_click(cx.listener(|this, _, _, cx| this.look(cx))),
            );
        page_frame("python-environments", body, Some(footer))
    }
}
