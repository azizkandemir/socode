//! The footer's Actions button and its menu: the sections it lists with and
//! without a file, a group or a run, what the scan found in a project
//! without actions, the rows' own buttons, and what a pick does.
use super::*;
use crate::run_ui::{dialog::ActionDialog, footer, scan};
use gpui::Modifiers;
use socode_core::{
    code::run::{RunGroup, Wait},
    project_scan::{Scan, SuggestedGroup, Suggestion, Technology},
};

const TOOL: [(&str, &str); 2] = [("pkg/__init__.py", ""), ("pkg/tool.py", "print('tool')\n")];

/// A menu as lines: captions in brackets, separators as dashes, a row as its
/// label followed by the tooltips of its buttons, or by its submenu.
pub(super) fn shape(items: &[MenuItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| match item {
            MenuItem::Header(title) => format!("[{title}]"),
            MenuItem::Separator => "-".to_owned(),
            MenuItem::Action(action) if !action.buttons.is_empty() => {
                let inside: Vec<&str> = action.buttons.iter().map(|b| &*b.label).collect();
                format!("{} > {}", action.label, inside.join(", "))
            }
            MenuItem::Action(action) if action.submenu.is_empty() => action.label.to_string(),
            MenuItem::Action(action) => {
                let inside: Vec<&str> = action.submenu.iter().map(|a| &*a.label).collect();
                format!("{} > {}", action.label, inside.join(", "))
            }
            _ => "?".to_owned(),
        })
        .collect()
}

/// The value a row shows on its right, by its label.
pub(super) fn value_of(items: &[MenuItem], label: &str) -> Option<String> {
    items.iter().find_map(|item| match item {
        MenuItem::Action(action) if action.label.as_ref() == label => {
            action.value.as_ref().map(|value| value.to_string())
        }
        _ => None,
    })
}

/// Whether a row is disabled, by its label.
pub(super) fn disabled_of(items: &[MenuItem], label: &str) -> Option<bool> {
    items.iter().find_map(|item| match item {
        MenuItem::Action(action) if action.label.as_ref() == label => Some(action.disabled),
        _ => None,
    })
}

const ADD: [&str; 2] = ["New action\u{2026}", "Find actions in project\u{2026}"];

pub(super) fn suggestion(name: &str, icon: &str, command: &str, folder: &str) -> Suggestion {
    Suggestion {
        name: name.into(),
        icon: icon.into(),
        command: command.into(),
        folder: folder.into(),
        why: format!("{name} found"),
        sure: true,
        ..Suggestion::default()
    }
}

/// What a scan of a Vue frontend and a Flask API finds.
pub(super) fn found() -> Scan {
    Scan {
        technologies: vec![
            Technology {
                id: "vue".into(),
                name: "Vue".into(),
                icon: "vue".into(),
                folder: "frontend".into(),
                source: "frontend/package.json \u{00b7} bun.lockb".into(),
                suggestions: vec![
                    Suggestion {
                        ready: Wait::Port(5173),
                        ..suggestion("Frontend", "globe", "bun run dev", "frontend")
                    },
                    suggestion("Build frontend", "hammer", "bun run build", "frontend"),
                    Suggestion {
                        sure: false,
                        ..suggestion("Lint frontend", "wand", "bun run lint", "frontend")
                    },
                ],
            },
            Technology {
                id: "flask".into(),
                name: "Flask".into(),
                icon: "python".into(),
                folder: "api".into(),
                source: "api/app.py".into(),
                suggestions: vec![
                    Suggestion {
                        env: "FLASK_RUN_PORT=5001".into(),
                        ready: Wait::Port(5001),
                        ..suggestion("API", "play", "$PYTHON -m flask --app app run", "api")
                    },
                    suggestion("API tests", "test-tube", "$PYTHON -m pytest", "api"),
                ],
            },
        ],
        groups: vec![SuggestedGroup {
            name: "Full stack".into(),
            members: vec!["API".into(), "Frontend".into()],
        }],
        ..Scan::default()
    }
}

impl Fixture {
    pub(super) fn menu(&mut self) -> Vec<MenuItem> {
        let project = self.project.clone();
        self.visual.update(|_, cx| footer::menu_items(&project, cx))
    }

    /// The menu the button opens, as the shell builds it.
    pub(super) fn button_menu(&mut self) -> Vec<MenuItem> {
        (self.window)
            .update(&mut self.visual, |shell, _, cx| shell.actions_menu(cx))
            .unwrap()
    }

    /// Saves configurations and returns their ids.
    pub(super) fn configure(&mut self, configs: &[(&str, &str)]) -> Vec<String> {
        let project = self.project.clone();
        let configs: Vec<RunConfig> = configs.iter().map(|(n, c)| user(n, c)).collect();
        let ids = self.feature(move |window, cx| {
            let mut runs = settings::runs(&project, cx);
            let ids = configs.into_iter().map(|config| runs.add(config)).collect();
            settings::save_runs(&project, runs, window, cx);
            ids
        });
        self.visual.run_until_parked();
        ids
    }

    /// Puts a hand-made scan in place of the project's.
    pub(super) fn scanned(&mut self, scan: Scan, python: bool) {
        let project = self.project.clone();
        self.visual
            .update(|_, cx| scan::set(&project, scan, python, cx));
        self.visual.run_until_parked();
    }

    pub(super) fn click(&mut self, selector: &'static str) {
        let bounds = (self.visual.debug_bounds(selector)).unwrap_or_else(|| panic!("{selector}"));
        self.visual
            .simulate_click(bounds.center(), Modifiers::default());
        self.visual.run_until_parked();
    }

    /// Puts the pointer over what `selector` names, which shows a menu
    /// row's buttons.
    pub(super) fn hover(&mut self, selector: &'static str) {
        let bounds = (self.visual.debug_bounds(selector)).unwrap_or_else(|| panic!("{selector}"));
        self.visual
            .simulate_mouse_move(bounds.center(), None, Modifiers::default());
        self.visual.run_until_parked();
    }

    /// Opens the button's menu and picks a row.
    pub(super) fn pick(&mut self, row: &str) {
        self.click("footer-action-menu");
        // Selectors live as long as the test run.
        self.click(Box::leak(format!("menu-action-{row}").into_boxed_str()));
    }

    /// Opens the button's menu and presses one of a row's buttons.
    pub(super) fn press(&mut self, row: &str, button: &str) {
        self.click("footer-action-menu");
        self.hover(Box::leak(format!("menu-action-{row}").into_boxed_str()));
        self.click(Box::leak(format!("menu-button-{button}").into_boxed_str()));
    }

    /// Presses one of a row's buttons in the menu that is already open.
    pub(super) fn press_open(&mut self, row: &str, button: &str) {
        self.hover(Box::leak(format!("menu-action-{row}").into_boxed_str()));
        self.click(Box::leak(format!("menu-button-{button}").into_boxed_str()));
    }

    /// The items of the Actions menu while it is open.
    pub(super) fn open_menu_items(&mut self) -> Option<Vec<MenuItem>> {
        (self.window)
            .update(&mut self.visual, |shell, _, cx| {
                shell.actions_menu_items(cx)
            })
            .unwrap()
    }

    /// The screen bounds of the open Actions menu card.
    pub(super) fn open_menu_surface(&mut self) -> Option<gpui::Bounds<gpui::Pixels>> {
        (self.window)
            .update(&mut self.visual, |shell, _, cx| {
                shell.actions_menu_surface(cx)
            })
            .unwrap()
    }

    fn click_at(&mut self, position: gpui::Point<gpui::Pixels>, click_count: usize) {
        self.visual.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position,
            modifiers: Modifiers::default(),
            click_count,
            first_mouse: false,
        });
        self.visual.simulate_event(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position,
            modifiers: Modifiers::default(),
            click_count,
        });
        self.visual.run_until_parked();
    }

    pub(super) fn started(&mut self, count: usize) {
        let root = self.root.clone();
        self.wait("the run to start", |_| fx_runs(&root).len() >= count);
    }

    /// The action dialog the shell shows, if it shows one.
    pub(super) fn dialog(&mut self) -> Option<gpui::Entity<ActionDialog>> {
        (self.window)
            .update(&mut self.visual, |shell, _, _| shell.action_dialog_view())
            .unwrap()
            .and_then(|view| view.downcast::<ActionDialog>().ok())
    }
}

#[gpui::test]
fn the_menu_lists_every_action_and_the_ways_to_add_one(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&TOOL, cx);
    fx.scanned(Scan::default(), false);
    assert_eq!(shape(&fx.menu()), ADD, "nothing is set up yet");
    fx.configure(&[
        ("Plain", "sh -c 'echo plain'"),
        ("Named", "sh -c 'echo $FILE_NAME'"),
        ("Py", "$PYTHON -m pkg.tool"),
    ]);
    // No file is focused: every action is listed with its command, and no
    // file's tasks; without a debugger nothing has a Debug button.
    let menu = fx.menu();
    assert_eq!(
        shape(&menu),
        [
            "[Actions]",
            "Plain > Edit action, Run",
            "Named > Edit action, Run",
            "Py > Edit action, Run",
            "-",
            ADD[0],
            ADD[1],
        ]
    );
    assert_eq!(
        value_of(&menu, "Plain").as_deref(),
        Some("sh -c 'echo plain'")
    );
    // A Python command can be debugged once there is a debugger.
    fx.visual.update(|_, cx| {
        launch::set_debugger(Rc::new(|_, _, _, _| launch::resolved(Ok(0))), cx);
    });
    assert_eq!(shape(&fx.menu())[3], "Py > Edit action, Debug, Run");
    // The shell's menu is this one.
    assert_eq!(shape(&fx.button_menu()), shape(&fx.menu()));
}

#[gpui::test]
fn with_a_python_file_the_menu_adds_its_tasks_under_its_name(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&TOOL, cx);
    fx.scanned(Scan::default(), true);
    fx.configure(&[("Plain", "sh -c 'echo plain'")]);
    fx.open("pkg/tool.py");
    assert_eq!(
        shape(&fx.menu()),
        [
            "[Actions]",
            "Plain > Edit action, Run",
            "[tool.py]",
            "Run tool.py > Run",
            "Run module pkg.tool > Run",
            "-",
            ADD[0],
            ADD[1],
        ]
    );
    fx.visual.update(|_, cx| {
        launch::set_debugger(Rc::new(|_, _, _, _| launch::resolved(Ok(0))), cx);
    });
    assert_eq!(shape(&fx.menu())[3], "Run tool.py > Debug, Run");
}

#[gpui::test]
fn groups_come_before_actions_and_the_scan_counts_what_is_new(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(found(), false);
    let ids = fx.configure(&[("Frontend", "bun run dev")]);
    let project = fx.project.clone();
    fx.feature(move |window, cx| {
        let mut runs = settings::runs(&project, cx);
        let mut group = RunGroup::named("Full stack");
        group.add_member(&ids[0], "Frontend");
        runs.add_group(group);
        settings::save_runs(&project, runs, window, cx);
    });
    fx.visual.run_until_parked();
    let menu = fx.menu();
    assert_eq!(
        shape(&menu),
        [
            "[Groups]",
            "Full stack > Edit group, Start group",
            "[Actions]",
            "Frontend > Edit action, Run",
            "-",
            ADD[0],
            ADD[1],
        ]
    );
    assert_eq!(value_of(&menu, "Full stack").as_deref(), Some("1 action"));
    // "bun run dev" is saved, but in the project's root, not in frontend/.
    assert_eq!(value_of(&menu, ADD[1]).as_deref(), Some("5 new"));
}

#[gpui::test]
fn a_project_without_actions_lists_what_the_scan_found(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(found(), false);
    let menu = fx.menu();
    assert_eq!(
        shape(&menu),
        [
            "[Found in this project]",
            "Frontend > Add",
            "Build frontend > Add",
            "Lint frontend > Add",
            "API > Add",
            "All 5 found\u{2026}",
            "-",
            ADD[0],
        ]
    );
    assert_eq!(
        value_of(&menu, "API").as_deref(),
        Some("$PYTHON -m flask --app app run")
    );
    // Add opens New action filled in from the suggestion.
    fx.press("suggest:0:flask", "suggest:0:flask");
    let dialog = fx.dialog().expect("the dialog opens");
    dialog.read_with(&fx.visual, |dialog, cx| {
        use crate::run_ui::dialog::Field;
        assert_eq!(dialog.field_text(Field::Name, cx), "API");
        assert_eq!(dialog.field_text(Field::Folder, cx), "api");
    });
}

#[gpui::test]
fn picking_an_action_runs_it_in_a_tab(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&TOOL, cx);
    fx.scanned(Scan::default(), false);
    let ids = fx.configure(&[("Plain", "sh -c 'echo plain'")]);
    assert!(fx.visual.debug_bounds("footer-action-menu").is_some());
    fx.pick(&format!("go:{}", ids[0]));
    fx.started(1);
    let info = fx.runs().remove(0);
    assert_eq!(info.label, "Plain");
    assert_eq!(info.spawn.command, "sh");
    assert_eq!(info.spawn.args, ["-c", "echo plain"]);
    fx.wait_for_end(info.id);
    assert_eq!(fx.output_of(info.id).trim(), "plain");
    assert_eq!(fx.tabs(), 1);

    // Its row's Run button runs it again; it ended, so it is listed.
    fx.press(&format!("go:{}", ids[0]), &format!("go:{}", ids[0]));
    fx.started(2);
    let again = fx.runs()[1].id;
    fx.wait_for_end(again);
    let menu = fx.menu();
    let ended = shape(&menu);
    assert_eq!(ended[2], "[Ended]", "{ended:?}");
    assert_eq!(ended[3], "Plain > Show output, Run again");
    let value = value_of(&menu, "Plain").unwrap();
    assert!(value.starts_with("sh -c"), "the action's row: {value}");
}

#[gpui::test]
fn a_built_in_task_is_debugged_from_its_rows_button(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&TOOL, cx);
    fx.scanned(Scan::default(), true);
    let debugged: Rc<RefCell<Vec<Spawn>>> = Rc::default();
    fx.visual.update(|_, cx| {
        let sink = debugged.clone();
        launch::set_debugger(
            Rc::new(move |spawn, _, _, _| {
                sink.borrow_mut().push(spawn);
                launch::resolved(Ok(0))
            }),
            cx,
        );
    });
    fx.open("pkg/tool.py");
    fx.pick("go:builtin:python:module:pkg.tool");
    fx.started(1);
    let info = fx.runs().remove(0);
    assert_eq!(info.label, "Run module pkg.tool");
    assert_eq!(info.spawn.args, ["-m", "pkg.tool"]);

    // The row's buttons show under the pointer; Debug hands it over.
    let row = "go:builtin:python:file:pkg/tool.py";
    fx.press(row, "debug:builtin:python:file:pkg/tool.py");
    fx.wait("the debugger to be handed the file", |_| {
        !debugged.borrow().is_empty()
    });
    assert_eq!(debugged.borrow()[0].args, ["pkg/tool.py"]);
}

#[gpui::test]
fn a_run_in_progress_has_its_buttons_and_the_button_its_count(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(Scan::default(), false);
    let ids = fx.configure(&[("Sleeper", "sleep 30")]);
    fx.pick(&format!("go:{}", ids[0]));
    fx.started(1);
    let first = fx.runs()[0].id;
    fx.wait("the run to be running", |_| {
        (services().runs().get(first)).is_some_and(|info| info.state.is_running())
    });
    fx.visual.run_until_parked();
    assert_eq!(
        shape(&fx.menu())[..4],
        [
            "[Running]",
            "Sleeper > Show output, Restart, Stop",
            "[Actions]",
            "Sleeper > Edit action, Run",
        ]
    );
    // The button counts what runs.
    let project = fx.project.clone();
    assert_eq!(
        fx.visual
            .update(|_, cx| footer::running_count(&project, cx)),
        1
    );

    // Restart starts it again in its tab; Stop ends it.
    fx.press(
        &format!("run:show:{}", first.0),
        &format!("run:rerun:{}", first.0),
    );
    fx.started(2);
    let running = fx.runs().last().map(|info| info.id).unwrap();
    fx.wait("the restart to run", |_| {
        (services().runs().get(running)).is_some_and(|info| info.state.is_running())
    });
    fx.visual.run_until_parked();
    fx.press(
        &format!("run:show:{}", running.0),
        &format!("run:stop:{}", running.0),
    );
    fx.wait("the stop", |_| {
        (services().runs().get(running)).is_some_and(|info| !info.state.is_running())
    });
    fx.visual.run_until_parked();
    assert!(!shape(&fx.menu()).contains(&"[Running]".to_owned()));
}

#[gpui::test]
fn the_button_opens_the_menu_and_new_action_its_dialog(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(Scan::default(), false);
    fx.pick("new-action");
    assert!(
        (fx.window)
            .update(&mut fx.visual, |shell, _, _| shell.action_dialog_open())
            .unwrap(),
        "the dialog opens"
    );
    assert!(fx.visual.debug_bounds("action-dialog").is_some());
    fx.click("action-cancel");
    assert!(fx.dialog().is_none());
}

#[gpui::test]
fn debugging_a_custom_venv_shell_action_matches_across_footer_and_header(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[("hydra_aziz.py", "print('hello')\n")], cx);
    fx.scanned(Scan::default(), true);
    let venv = fx.root.join("venv3.14");
    std::fs::create_dir_all(venv.join("bin")).unwrap();
    std::fs::write(venv.join("pyvenv.cfg"), "version = 3.14.0\n").unwrap();
    std::fs::write(venv.join("bin/python"), "#!/bin/sh\n").unwrap();

    let project = fx.project.clone();
    let config = RunConfig {
        name: "Flask".into(),
        command: "./venv3.14/bin/python -m flask run --host=0.0.0.0 --port=5000".into(),
        env: "FLASK_APP=hydra_aziz.py\nFLASK_ENV=development\nFLASK_DEBUG=0".into(),
        shell: true,
        ..RunConfig::default()
    };
    let id = fx.feature({
        let project = project.clone();
        let config = config.clone();
        move |window, cx| {
            let mut runs = settings::runs(&project, cx);
            let id = runs.add(config);
            settings::save_runs(&project, runs, window, cx);
            id
        }
    });
    fx.visual.run_until_parked();

    let debugged: Rc<RefCell<Vec<Spawn>>> = Rc::new(RefCell::new(Vec::new()));
    let capture = debugged.clone();
    fx.feature(move |_, cx| {
        launch::set_debugger(
            Rc::new(move |spawn, _, _, _| {
                capture.borrow_mut().push(spawn);
                launch::resolved(Ok(0))
            }),
            cx,
        );
    });

    // Footer menu offers Debug on the custom-venv shell action and resolves it.
    assert!(
        shape(&fx.menu()).contains(&"Flask > Edit action, Debug, Run".to_owned()),
        "footer menu should offer Debug on the custom-venv action: {:?}",
        shape(&fx.menu())
    );
    fx.press(&format!("go:{id}"), &format!("debug:{id}"));
    fx.wait("footer debug to hand the spawn to the debugger", |_| {
        !debugged.borrow().is_empty()
    });

    // Starting the same saved shell action via start::debug (used by Header)
    // yields the exact same resolved Spawn.
    let checkout = Checkout {
        project: fx.project.clone(),
        folder: fx.project.clone(),
    };
    let context = socode_core::code::run::RunContext::new(&fx.root, &fx.root);
    fx.feature(move |_, cx| {
        start::debug(config, context, checkout, cx);
    });
    fx.wait("header debug to hand the spawn to the debugger", |_| {
        debugged.borrow().len() >= 2
    });

    let recorded = debugged.borrow();
    assert_eq!(recorded[0], recorded[1]);
    let spawn = &recorded[0];
    assert_eq!(PathBuf::from(&spawn.command), venv.join("bin/python"));
    assert_eq!(
        spawn.args,
        ["-m", "flask", "run", "--host=0.0.0.0", "--port=5000"]
    );
    assert_eq!(spawn.cwd, fx.root);
    let env: std::collections::HashMap<_, _> = spawn.env.iter().cloned().collect();
    assert_eq!(env["FLASK_APP"], "hydra_aziz.py");
    assert_eq!(env["FLASK_ENV"], "development");
    assert_eq!(env["FLASK_DEBUG"], "0");
    assert_eq!(PathBuf::from(&env["VIRTUAL_ENV"]), venv);
    assert_eq!(
        std::env::split_paths(&env["PATH"]).next(),
        Some(venv.join("bin"))
    );
}

#[gpui::test]
fn stopping_runs_keeps_the_menu_open_shows_stopping_and_moves_them_to_ended(
    cx: &mut TestAppContext,
) {
    let mut fx = Fixture::new(&[], cx);
    fx.visual.update(|_, cx| crate::popover::bind(cx));
    fx.scanned(Scan::default(), false);
    let ids = fx.configure(&[
        ("First", "sh -c 'sleep 30'"),
        ("Second", "sh -c 'sleep 30'"),
    ]);
    fx.pick(&format!("go:{}", ids[0]));
    fx.started(1);
    let first = fx.runs()[0].id;
    fx.pick(&format!("go:{}", ids[1]));
    fx.started(2);
    let second = fx.runs()[1].id;
    fx.wait("both runs to be running", |_| {
        [first, second].iter().all(|id| {
            services()
                .runs()
                .get(*id)
                .is_some_and(|info| info.state.is_running())
        })
    });
    fx.visual.run_until_parked();

    let prior_focus = fx
        .window
        .update(&mut fx.visual, |_, window, cx| window.focused(cx))
        .unwrap();

    // Open the menu once.
    fx.click("footer-action-menu");
    let first_row: &'static str =
        Box::leak(format!("menu-action-run:show:{}", first.0).into_boxed_str());
    let second_row: &'static str =
        Box::leak(format!("menu-action-run:show:{}", second.0).into_boxed_str());
    assert!(fx.visual.debug_bounds(first_row).is_some());
    assert!(fx.visual.debug_bounds(second_row).is_some());

    // Stop the first run: menu must stay open and show "stopping…", then move it to Ended.
    fx.press_open(
        &format!("run:show:{}", first.0),
        &format!("run:stop:{}", first.0),
    );
    assert!(
        fx.open_menu_items().is_some(),
        "Stop must leave the Actions menu open"
    );
    assert!(
        fx.visual.debug_bounds(second_row).is_some(),
        "the second row must still be in the open menu"
    );
    assert!(
        fx.window
            .update(&mut fx.visual, |_, window, cx| window.focused(cx)
                != prior_focus)
            .unwrap(),
        "focus must stay in the menu after Stop"
    );

    // Stop the second run from the SAME open menu without clicking footer-action-menu again.
    fx.press_open(
        &format!("run:show:{}", second.0),
        &format!("run:stop:{}", second.0),
    );
    assert!(
        fx.open_menu_items().is_some(),
        "second Stop must also leave the Actions menu open"
    );

    // Wait until both runs finish and verify the OPEN menu's own items updated.
    fx.wait("both runs to stop", |_| {
        [first, second].iter().all(|id| {
            services()
                .runs()
                .get(*id)
                .is_some_and(|info| !info.state.is_running())
        })
    });
    fx.visual.run_until_parked();
    let open = fx
        .open_menu_items()
        .expect("Actions menu must still be open after runs end");
    let open_shape = shape(&open);
    assert!(
        !open_shape.contains(&"[Running]".to_owned()),
        "Running section must disappear in the open menu: {open_shape:?}"
    );
    let ended_ix = open_shape
        .iter()
        .position(|row| row == "[Ended]")
        .expect("Ended section must appear in the open menu");
    let ended_rows = &open_shape[ended_ix + 1..];
    assert!(
        ended_rows.iter().any(|row| row.starts_with("First > ")),
        "First must appear under Ended in the open menu: {open_shape:?}"
    );
    assert!(
        ended_rows.iter().any(|row| row.starts_with("Second > ")),
        "Second must appear under Ended in the open menu: {open_shape:?}"
    );

    // Escape closes the menu and restores focus.
    fx.visual.simulate_keystrokes("escape");
    fx.visual.run_until_parked();
    assert!(fx.open_menu_items().is_none(), "Esc must close the menu");
    assert_eq!(
        fx.window
            .update(&mut fx.visual, |_, window, cx| window.focused(cx))
            .unwrap(),
        prior_focus,
        "Esc must return focus to where it was before the menu opened"
    );
}

#[gpui::test]
fn stopping_a_slow_run_shows_stopping_and_ignores_a_second_click(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(Scan::default(), false);
    // Register a run directly without a process so stop_requested stays Running
    // until we explicitly finish it.
    let spawn = Spawn {
        label: "Slow".into(),
        command: "sleep".into(),
        args: vec!["30".into()],
        cwd: fx.root.clone(),
        env: Vec::new(),
    };
    let id = services()
        .runs()
        .register(spawn, &fx.root, socode_core::code::run::StartedBy::User);
    fx.visual.run_until_parked();

    fx.click("footer-action-menu");
    fx.press_open(&format!("run:show:{}", id.0), &format!("run:stop:{}", id.0));
    let items = fx
        .open_menu_items()
        .expect("Actions menu must stay open while stopping");
    assert_eq!(disabled_of(&items, "Slow"), Some(true));
    assert_eq!(
        value_of(&items, "Slow").as_deref(),
        Some("stopping\u{2026}")
    );
    assert_eq!(shape(&items)[..2], ["[Running]", "Slow"]);

    // Clicking the disabled row does nothing and keeps the menu open.
    let row: &'static str = Box::leak(format!("menu-action-run:show:{}", id.0).into_boxed_str());
    fx.click(row);
    assert!(fx.open_menu_items().is_some());
    assert!(
        !fx.window
            .update(&mut fx.visual, |shell, _, _| shell
                .workspace
                .docks
                .get(&fx.project)
                .is_some_and(|d| d.open))
            .unwrap(),
        "clicking a stopping row must not open output"
    );

    // Finishing the run moves it from Running to Ended in the open menu.
    services().runs().finish(id, None);
    fx.visual.run_until_parked();
    let items = fx
        .open_menu_items()
        .expect("Actions menu must stay open when the stopped run finishes");
    assert!(!shape(&items).contains(&"[Running]".to_owned()));
    assert!(shape(&items).contains(&"[Ended]".to_owned()));
    assert!(shape(&items).contains(&"Slow > Show output, Run again".to_owned()));
}

#[gpui::test]
fn restart_and_show_output_still_close_the_actions_menu(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(Scan::default(), false);
    let ids = fx.configure(&[("Sleeper", "sleep 30")]);
    fx.pick(&format!("go:{}", ids[0]));
    fx.started(1);
    let first = fx.runs()[0].id;
    fx.wait("the run to be running", |_| {
        services()
            .runs()
            .get(first)
            .is_some_and(|info| info.state.is_running())
    });
    fx.visual.run_until_parked();

    // Show output closes the menu.
    fx.press(
        &format!("run:show:{}", first.0),
        &format!("run:show:{}", first.0),
    );
    assert!(
        fx.open_menu_items().is_none(),
        "Show output must close the menu"
    );

    // Restart closes the menu.
    fx.press(
        &format!("run:show:{}", first.0),
        &format!("run:rerun:{}", first.0),
    );
    assert!(
        fx.open_menu_items().is_none(),
        "Restart must close the menu"
    );

    // Clean up.
    let root = fx.root.clone();
    for info in fx.runs() {
        services().runs().stop(info.id);
    }
    fx.wait("cleanup", |_| {
        fx_runs(&root).iter().all(|info| !info.state.is_running())
    });
}

#[gpui::test]
fn double_click_on_stop_leaves_other_runs_and_menu_alone(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(Scan::default(), false);
    let root = fx.root.clone();
    let make_spawn = |label: &str| Spawn {
        label: label.into(),
        command: "sleep".into(),
        args: vec!["30".into()],
        cwd: root.clone(),
        env: Vec::new(),
    };
    let registry = services().runs();
    let by = socode_core::code::run::StartedBy::User;

    // One finished run already under Ended, plus two running runs.
    let prior = registry.register(make_spawn("Prior"), &root, by);
    registry.finish(prior, Some(0));
    let first = registry.register(make_spawn("First"), &root, by);
    let second = registry.register(make_spawn("Second"), &root, by);
    fx.visual.run_until_parked();

    // (a) Stop First; it ends before the second click of a double click lands at the same point.
    fx.click("footer-action-menu");
    fx.hover(Box::leak(
        format!("menu-action-run:show:{}", first.0).into_boxed_str(),
    ));
    let stop_pos = fx
        .visual
        .debug_bounds(Box::leak(
            format!("menu-button-run:stop:{}", first.0).into_boxed_str(),
        ))
        .expect("First stop button is drawn")
        .center();
    fx.click_at(stop_pos, 1);
    registry.finish(first, None);
    fx.visual.run_until_parked();

    // The second click of the double click lands on Second (which slid up) and must do nothing.
    fx.click_at(stop_pos, 2);
    assert!(
        fx.open_menu_items().is_some(),
        "second click of double click must leave the menu open"
    );
    let second_info = registry.get(second).expect("Second exists");
    assert!(second_info.state.is_running());
    assert!(
        !second_info.stop_requested,
        "second click of double click must not stop Second"
    );
    assert!(
        !fx.window
            .update(&mut fx.visual, |shell, _, _| shell
                .workspace
                .docks
                .get(&fx.project)
                .is_some_and(|d| d.open))
            .unwrap(),
        "second click of double click must not open output"
    );

    // (c) A fresh click (click_count == 1) on Second's Stop works immediately.
    fx.hover(Box::leak(
        format!("menu-action-run:show:{}", second.0).into_boxed_str(),
    ));
    let second_stop = fx
        .visual
        .debug_bounds(Box::leak(
            format!("menu-button-run:stop:{}", second.0).into_boxed_str(),
        ))
        .expect("Second stop button is drawn")
        .center();
    fx.click_at(second_stop, 1);
    let second_info = registry.get(second).expect("Second exists");
    assert!(
        second_info.stop_requested,
        "fresh click on Second's Stop must stop it"
    );
    registry.finish(second, None);
    fx.visual.run_until_parked();
    fx.click("footer-action-menu");
    assert!(fx.open_menu_items().is_none());

    // (b) Five runs already under Ended and one last running row: after it stops and leaves,
    // the card shrinks so its top edge moves below the pointer, and click_count == 2 must not dismiss.
    for n in 0..5 {
        let ended = registry.register(make_spawn(&format!("Ended {n}")), &fx.root, by);
        registry.finish(ended, Some(0));
    }
    let last = registry.register(make_spawn("Last"), &fx.root, by);
    fx.visual.run_until_parked();

    fx.click("footer-action-menu");
    fx.hover(Box::leak(
        format!("menu-action-run:show:{}", last.0).into_boxed_str(),
    ));
    let last_stop = fx
        .visual
        .debug_bounds(Box::leak(
            format!("menu-button-run:stop:{}", last.0).into_boxed_str(),
        ))
        .expect("Last stop button is drawn")
        .center();
    fx.click_at(last_stop, 1);
    registry.finish(last, None);
    fx.visual.run_until_parked();

    let open = fx
        .open_menu_items()
        .expect("menu stays open after Last ends");
    assert!(!shape(&open).contains(&"[Running]".to_owned()));
    let surface = fx.open_menu_surface().expect("menu surface bounds");
    assert!(
        !surface.contains(&last_stop),
        "expected shrunken menu {surface:?} to no longer contain {last_stop:?}"
    );
    fx.click_at(last_stop, 2);
    assert!(
        fx.open_menu_items().is_some(),
        "continuation of double click outside shrunken menu must not dismiss it"
    );

    // A fresh click outside still dismisses the menu.
    fx.click_at(last_stop, 1);
    assert!(
        fx.open_menu_items().is_none(),
        "fresh click outside must dismiss the menu"
    );
}
