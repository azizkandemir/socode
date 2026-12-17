//! Scratch files in the interface: the right panel's Scratches tab (a file
//! tree of the scratch folder whose New File offers the scratch types and
//! whose file menu chooses the folder a scratch runs in), which the panel's
//! tab strip adds and removes, the `New Scratch File` commands of quick
//! open, and the checkout a scratch's run is given.
use crate::{
    code_shell::{
        self,
        commands::{self, Command, Scope},
        context,
        panel_tabs::{self, PanelTab},
    },
    explorer::{self, Explorer},
    git_status::ProjectGit,
    popover::{Anchor, Menu, MenuAction, MenuEvent, MenuItem, menu_popover},
};
use gpui::{
    App, Context, Entity, Focusable, Global, PathPromptOptions, Pixels, Point, Subscription, Task,
    Window, div, prelude::*, px,
};
use socode_core::{
    notes::{self, NoteLanguage},
    scratches::{self, Settings},
};
use std::{
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    rc::Rc,
};

pub(crate) const TAB: &str = "scratches";
/// The ids of the rows this adds to a scratch's menu in the tree.
const RUN_IN_PROJECT: &str = "extra:run-in:project";
const RUN_IN_CHOOSE: &str = "extra:run-in:choose";
const RUN_IN_FOLDER: &str = "extra:run-in:folder:";

struct Scratches {
    data_dir: PathBuf,
    dir: PathBuf,
    settings: Settings,
    pane: Option<Entity<ScratchesPane>>,
    /// The scratch folder could not be made: there is no tab.
    unavailable: bool,
}
impl Global for Scratches {}

pub(crate) fn init(cx: &mut App) {
    // The tests keep out of the user's data folder.
    if !cfg!(test) {
        install(crate::data_dir(), cx);
    }
}

pub(crate) fn install(data_dir: PathBuf, cx: &mut App) {
    let dir = scratches::dir(&data_dir);
    let mut settings = scratches::load_settings(&data_dir);
    settings.prune(&dir);
    cx.set_global(Scratches {
        dir,
        data_dir,
        settings,
        pane: None,
        unavailable: false,
    });
    commands::register_commands("scratches", list_commands, cx);
}

/// The shell's hook, once a frame: the tab needs a window to be built.
pub(crate) fn frame(window: &mut Window, cx: &mut App) {
    let Some(state) = cx.try_global::<Scratches>() else {
        return;
    };
    if !state.settings.show_tab || state.pane.is_some() || state.unavailable {
        return;
    }
    let dir = state.dir.clone();
    if std::fs::create_dir_all(&dir).is_err() {
        cx.global_mut::<Scratches>().unavailable = true;
        return;
    }
    let pane = cx.new(|cx| ScratchesPane::new(dir.to_string_lossy().into_owned(), window, cx));
    let focus = pane.read(cx).explorer.focus_handle(cx);
    cx.global_mut::<Scratches>().pane = Some(pane.clone());
    panel_tabs::show(
        PanelTab {
            id: TAB,
            title: "Scratches",
            icon: "pencil-edit",
            view: pane.into(),
            focus: Some(focus),
            closable: true,
            // A middle click on the tab takes it out for good, as its row
            // in the strip's menu does.
            on_close: Some(Rc::new(forget_tab)),
        },
        cx,
    );
}

fn save(cx: &mut App) -> Result<(), String> {
    let state = cx.global_mut::<Scratches>();
    state.settings.prune(&state.dir);
    scratches::save_settings(&state.data_dir, &state.settings)
}

/// Whether scratches exist here, and whether their tab is in the panel:
/// what the tab strip's menu lists. `None` where there are none.
pub(crate) fn tab_shown(cx: &App) -> Option<bool> {
    (cx.try_global::<Scratches>())
        .filter(|state| !state.unavailable)
        .map(|state| state.settings.show_tab)
}

/// Puts the Scratches tab in the right panel's strip, or takes it out. The
/// tab itself comes with the next frame.
pub(crate) fn set_tab_shown(shown: bool, cx: &mut App) {
    if tab_shown(cx).is_none_or(|now| now == shown) {
        return;
    }
    if shown {
        cx.global_mut::<Scratches>().settings.show_tab = true;
        let _ = save(cx);
        code_shell::refresh(cx);
    } else if panel_tabs::is_shown(TAB, cx) {
        // `forget_tab` hears of it.
        panel_tabs::remove(TAB, cx);
    } else {
        forget_tab(cx);
    }
}

fn forget_tab(cx: &mut App) {
    let state = cx.global_mut::<Scratches>();
    state.pane = None;
    if state.settings.show_tab {
        state.settings.show_tab = false;
        let _ = save(cx);
    }
}

/// The folder a scratch's runs happen in when one was chosen for it; `None`
/// for any other file, and for a scratch that runs in the project of the
/// pane it is open in.
pub(crate) fn run_folder(path: &Path, cx: &App) -> Option<String> {
    let state = cx.try_global::<Scratches>()?;
    (state.settings.run_root(path, &state.dir)).map(str::to_owned)
}

/// What `run_folder` depends on besides the path.
pub(crate) fn stamp(hasher: &mut impl Hasher, cx: &App) {
    if let Some(state) = cx.try_global::<Scratches>() {
        state.settings.run_roots.hash(hasher);
    }
}

/// Gives a scratch the folder it runs in, or with `None` lets it run in the
/// project it is open in again.
pub(crate) fn set_run_folder(
    path: &Path,
    folder: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(state) = cx.try_global::<Scratches>() else {
        return;
    };
    let dir = state.dir.clone();
    (cx.global_mut::<Scratches>().settings).set_run_root(path, &dir, folder);
    if let Err(error) = save(cx) {
        context::notice(
            format!("Could not save the scratch settings: {error}"),
            window,
            cx,
        );
    }
    // The focused file's checkout is worked out again.
    code_shell::refresh(cx);
}

fn open(path: String, preview: bool, window: &mut Window, cx: &mut App) {
    code_shell::with_shell(window, cx, |shell, window, cx| {
        shell.plugin_open_file(None, path, None, preview, window, cx)
    });
}

/// Makes an empty scratch with `extension`, opens it and shows its row.
/// Not from inside an update of the Scratches tab or the shell.
pub(crate) fn new_scratch(extension: &str, window: &mut Window, cx: &mut App) {
    let Some(state) = cx.try_global::<Scratches>() else {
        return;
    };
    let (dir, pane) = (state.dir.clone(), state.pane.clone());
    match scratches::create(&dir, extension) {
        Ok(path) => {
            let path = path.to_string_lossy().into_owned();
            if let Some(pane) = pane {
                pane.update(cx, |pane, cx| {
                    pane.explorer.update(cx, |explorer, cx| {
                        explorer.resume(cx);
                        explorer.show(&path, cx);
                    })
                });
            }
            open(path, false, window, cx);
        }
        Err(error) => {
            context::notice(
                format!("Could not create the scratch file: {error}"),
                window,
                cx,
            );
        }
    }
}

/// The common languages first, then the rest as the catalogue has them.
fn languages() -> Vec<&'static NoteLanguage> {
    let common = scratches::COMMON_LANGUAGES;
    (common.iter().map(|id| notes::language(id)))
        .chain((notes::LANGUAGES.iter()).filter(|language| !common.contains(&language.id)))
        .collect()
}

fn list_commands(_: &Scope, _: &App) -> Vec<Command> {
    let mut list = vec![Command {
        title: "Scratches: Show scratch files".into(),
        subtitle: "Right panel".into(),
        run: Rc::new(|window, cx| {
            set_tab_shown(true, cx);
            frame(window, cx);
            // The right panel learns of the tab once the registry settles.
            window.defer(cx, |window, cx| {
                panel_tabs::reveal(TAB, window, cx);
            });
        }),
    }];
    for language in languages() {
        list.push(Command {
            title: format!("New Scratch File: {}", language.label).into(),
            subtitle: format!("{}.{}", scratches::STEM, language.extension).into(),
            run: Rc::new(|window, cx| new_scratch(language.extension, window, cx)),
        });
    }
    list
}

fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

/// A scratch's own rows in the tree's menu: the folder it runs in.
fn run_in_items(path: &str, is_dir: bool, cx: &App) -> Vec<MenuItem> {
    if is_dir {
        return Vec::new();
    }
    let chosen = run_folder(Path::new(path), cx);
    let projects = context::snapshot(cx).projects;
    let folder = |folder: &str| {
        MenuAction::new(
            format!("{RUN_IN_FOLDER}{folder}"),
            basename(folder).to_owned(),
        )
        .description(folder.to_owned())
        .checked(chosen.as_deref() == Some(folder))
    };
    let mut choices = vec![
        MenuAction::new(RUN_IN_PROJECT, "Current project")
            .description("The project the scratch is open in")
            .checked(chosen.is_none()),
    ];
    choices.extend(projects.iter().map(|project| folder(project)));
    if let Some(chosen) = &chosen
        && !projects.contains(chosen)
    {
        choices.push(folder(chosen));
    }
    choices.push(MenuAction::new(RUN_IN_CHOOSE, "Choose folder\u{2026}").icon("folder-open"));
    let now = chosen.as_deref().map_or("Current project", basename);
    vec![
        MenuAction::new("extra:run-in", "Run In")
            .icon("play")
            .value(now.to_owned())
            .submenu(choices)
            .into(),
    ]
}

struct OpenMenu {
    at: Point<Pixels>,
    menu: Entity<Menu>,
    _events: Subscription,
}

pub(crate) struct ScratchesPane {
    explorer: Entity<Explorer>,
    /// The scratch types, open from the tree's New File.
    menu: Option<OpenMenu>,
    error: Option<String>,
    _watch: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ScratchesPane {
    fn new(dir: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let git = cx.new(|cx| ProjectGit::new(dir.clone(), cx));
        let explorer = cx.new(|cx| {
            Explorer::new(git, window, cx)
                .without_git_tools()
                .with_new_file_menu()
                .with_menu_items(Rc::new(run_in_items))
        });
        explorer.update(cx, |explorer, cx| explorer.set_enabled(true, cx));
        let subscriptions = vec![
            cx.subscribe_in(
                &explorer,
                window,
                |_, _, event: &explorer::OpenFile, window, cx| {
                    let (path, preview) = (event.path.clone(), event.preview);
                    window.defer(cx, move |window, cx| open(path, preview, window, cx));
                },
            ),
            cx.subscribe_in(
                &explorer,
                window,
                |_, _, event: &explorer::OpenSearchMatch, window, cx| {
                    let path = event.matched.path.clone();
                    let at = (event.matched.line as usize, event.matched.column as usize);
                    window.defer(cx, move |window, cx| {
                        context::open_file(&path, Some(at), window, cx);
                    });
                },
            ),
            cx.subscribe_in(
                &explorer,
                window,
                |_, _, event: &explorer::SendFileToDatabase, window, cx| {
                    let (path, source) = (event.path.clone(), event.source.clone());
                    window.defer(cx, move |window, cx| {
                        code_shell::with_shell(window, cx, |shell, _, cx| {
                            shell.send_file_to_database(path, source, cx)
                        });
                    });
                },
            ),
            cx.subscribe(
                &explorer,
                |this, _, event: &explorer::FileActionError, cx| {
                    this.error = event.0.clone();
                    cx.notify();
                },
            ),
            cx.subscribe_in(
                &explorer,
                window,
                |this, _, event: &explorer::NewFilePressed, window, cx| {
                    this.open_new_menu(event.0, window, cx)
                },
            ),
            cx.subscribe_in(
                &explorer,
                window,
                |this, _, event: &explorer::ExtraAction, window, cx| {
                    this.run_in(&event.id, PathBuf::from(&event.path), window, cx)
                },
            ),
        ];
        // The tree has no Git status to follow: it reads again when the
        // folder changes on disk. The watcher's thread has no place in the
        // tests' scheduler.
        let watching = (!cfg!(test))
            .then(|| crate::fs_watch::watch(&[PathBuf::from(&dir)]))
            .flatten();
        let watch = watching.map(|(watch, changes)| {
            cx.spawn(async move |this, cx| {
                let _watch = watch;
                while changes.recv().await.is_ok() {
                    let read = this.update(cx, |this, cx| {
                        this.explorer.update(cx, |explorer, cx| explorer.resume(cx))
                    });
                    if read.is_err() {
                        return;
                    }
                }
            })
        });
        Self {
            explorer,
            menu: None,
            error: None,
            _watch: watch,
            _subscriptions: subscriptions,
        }
    }

    fn open_new_menu(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let common = scratches::COMMON_LANGUAGES.len();
        let mut items = vec![MenuItem::Header("New scratch file".into())];
        for (ix, language) in languages().into_iter().enumerate() {
            if ix == common {
                items.push(MenuItem::Separator);
            }
            items.push(
                MenuAction::new(format!("new:{}", language.id), language.label)
                    .value(format!(".{}", language.extension))
                    .into(),
            );
        }
        let menu = cx.new(|cx| Menu::new("New scratch file", items, window, cx));
        let events = cx.subscribe_in(&menu, window, |this, _, event: &MenuEvent, window, cx| {
            if this.menu.take().is_none() {
                return;
            }
            if let MenuEvent::Picked(id, _) = event
                && let Some(language) = id.strip_prefix("new:").map(notes::language)
            {
                // It updates this pane and the shell; this update ends first.
                window.defer(cx, |window, cx| new_scratch(language.extension, window, cx));
            }
            cx.notify();
        });
        self.menu = Some(OpenMenu {
            at,
            menu,
            _events: events,
        });
        cx.notify();
    }

    fn run_in(&mut self, id: &str, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let folder = match id {
            RUN_IN_PROJECT => None,
            RUN_IN_CHOOSE => {
                let picker = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some("Run the scratch here".into()),
                });
                cx.spawn_in(window, async move |_, cx| {
                    if let Ok(Ok(Some(folders))) = picker.await
                        && let Some(folder) = folders.first()
                    {
                        let folder = folder.to_string_lossy().into_owned();
                        let _ =
                            cx.update(|window, cx| set_run_folder(&path, Some(folder), window, cx));
                    }
                })
                .detach();
                return;
            }
            id => match id.strip_prefix(RUN_IN_FOLDER) {
                Some(folder) => Some(folder.to_owned()),
                None => return,
            },
        };
        window.defer(cx, move |window, cx| {
            set_run_folder(&path, folder, window, cx)
        });
    }
}

impl Render for ScratchesPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let menu = (self.menu.as_ref())
            .map(|open| menu_popover(&open.menu, Anchor::Point(open.at), cx).max_height(420.));
        div()
            .id("scratches-pane")
            .debug_selector(|| "scratches-pane".into())
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .children(self.error.clone().map(|error| {
                div()
                    .px_3()
                    .py_1()
                    .text_size(px(11.))
                    .text_color(gpui::rgb(crate::right_panel::RED_400))
                    .child(error)
            }))
            .child(div().flex_1().min_h_0().child(self.explorer.clone()))
            .children(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn a_scratch_runs_in_its_own_folder_and_other_files_are_left_alone(
        cx: &mut gpui::TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let data_dir = data.path().to_path_buf();
        cx.update(|cx| install(data_dir.clone(), cx));
        let dir = scratches::dir(&data_dir);
        let scratch = scratches::create(&dir, "py").unwrap();
        let second = scratches::create(&dir, "py").unwrap();
        let other = data_dir.join("elsewhere.py");
        cx.update(|cx| {
            // No tab until it is asked for.
            assert_eq!(tab_shown(cx), Some(false));
            // In the project it is open in, until a folder is chosen.
            assert_eq!(run_folder(&scratch, cx), None);
            let settings = &mut cx.global_mut::<Scratches>().settings;
            settings.set_run_root(&scratch, &dir, Some("/work/api".into()));
            assert_eq!(run_folder(&scratch, cx).as_deref(), Some("/work/api"));
            assert_eq!(run_folder(&second, cx), None);
            assert_eq!(run_folder(&other, cx), None);
        });
    }

    #[test]
    fn the_common_languages_lead_and_every_language_is_offered_once() {
        let offered = languages();
        assert_eq!(offered.len(), notes::LANGUAGES.len());
        assert_eq!(offered[0].id, "python");
        assert_eq!(offered[1].id, "json");
        assert_eq!(offered[2].id, "sql");
        let mut ids: Vec<&str> = offered.iter().map(|language| language.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), notes::LANGUAGES.len());
    }
}
