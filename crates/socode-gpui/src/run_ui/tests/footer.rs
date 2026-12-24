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
fn actions_menu_resizes_by_its_left_edge_and_remembers_its_width(cx: &mut TestAppContext) {
    cx.update(crate::popover::bind);
    let mut fx = Fixture::new(&[], cx);
    fx.visual
        .simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    fx.visual.run_until_parked();
    fx.scanned(Scan::default(), false);
    let ids = fx.configure(&[
        ("First", "echo first"),
        (
            "Copilot Workers",
            "/opt/homebrew/bin/python3 -m uvicorn app.main:app --reload --port 8000",
        ),
    ]);
    let row_sel: &'static str = Box::leak(format!("menu-action-go:{}", ids[1]).into_boxed_str());
    let val_sel: &'static str = Box::leak(format!("menu-value-go:{}", ids[1]).into_boxed_str());

    fx.click("footer-action-menu");
    let card_before = (fx.window)
        .update(&mut fx.visual, |shell, _, cx| {
            shell.actions_menu_surface_bounds(cx).unwrap()
        })
        .unwrap();
    let handle = fx
        .visual
        .debug_bounds("actions-menu-resize")
        .expect("Actions menu has a left-edge resize handle");
    assert_eq!(handle.size.width, gpui::px(6.));
    assert!(
        (handle.left() - card_before.left()).abs() <= gpui::px(0.5),
        "handle sits flush inside the card's left edge: handle={handle:?}, card={card_before:?}"
    );
    assert!(
        (handle.top() - card_before.top()).abs() <= gpui::px(0.5)
            && (handle.bottom() - card_before.bottom()).abs() <= gpui::px(0.5),
        "handle spans the card's full height: handle={handle:?}, card={card_before:?}"
    );
    let line = fx.visual.debug_bounds("actions-menu-resize-line").unwrap();
    let corner = gpui::px(crate::popover::RADIUS);
    assert!(
        line.top() >= card_before.top() + corner && line.bottom() <= card_before.bottom() - corner,
        "the line stays between the card's rounded corners: line={line:?}, card={card_before:?}"
    );
    assert_eq!(card_before.size.width, gpui::px(240.));
    let row_before = fx.visual.debug_bounds(row_sel).unwrap();
    let val_before = fx.visual.debug_bounds(val_sel).unwrap();
    assert!(
        val_before.size.width <= gpui::px(96.5),
        "default value width capped at 96 px: {:?}",
        val_before.size.width
    );

    // Drag 100 px left: row widens by 100 px, right edge stays still, value gets more room.
    let start = handle.center();
    let left_100 = start - gpui::point(gpui::px(100.), gpui::px(0.));
    fx.visual
        .simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::default());
    fx.visual
        .simulate_mouse_move(left_100, gpui::MouseButton::Left, Modifiers::default());
    fx.visual.run_until_parked();
    let row_wide = fx.visual.debug_bounds(row_sel).unwrap();
    let val_wide = fx.visual.debug_bounds(val_sel).unwrap();
    assert!(
        (row_wide.size.width - row_before.size.width - gpui::px(100.)).abs() <= gpui::px(1.),
        "dragging 100 px left widens row by 100 px: before={:?}, after={:?}",
        row_before.size.width,
        row_wide.size.width
    );
    assert!(
        (row_wide.right() - row_before.right()).abs() <= gpui::px(1.),
        "right edge stays still: before={:?}, after={:?}",
        row_before.right(),
        row_wide.right()
    );
    assert!(
        val_wide.size.width > val_before.size.width + gpui::px(40.),
        "value uses part of the gained room: before={:?}, after={:?}",
        val_before.size.width,
        val_wide.size.width
    );

    // Drag back right over the inactive row: menu narrows, stays open,
    // nothing starts, and the drag does not reveal that row's buttons.
    let back_50 = left_100 + gpui::point(gpui::px(50.), gpui::px(0.));
    let drag_over = gpui::point(back_50.x, row_wide.center().y);
    fx.visual
        .simulate_mouse_move(drag_over, gpui::MouseButton::Left, Modifiers::default());
    fx.visual.run_until_parked();
    let edit_button_during_drag = fx.visual.debug_bounds(Box::leak(
        format!("menu-button-edit:{}", ids[1]).into_boxed_str(),
    ));
    assert!(
        edit_button_during_drag.is_none(),
        "dragging over a row should not reveal its buttons"
    );
    fx.visual
        .simulate_mouse_up(drag_over, gpui::MouseButton::Left, Modifiers::default());
    fx.visual.run_until_parked();
    let row_mid = fx.visual.debug_bounds(row_sel).expect("menu stays open");
    assert!(
        (row_mid.size.width - row_before.size.width - gpui::px(50.)).abs() <= gpui::px(1.),
        "dragging 50 px back right narrows row: before={:?}, mid={:?}",
        row_before.size.width,
        row_mid.size.width
    );
    assert!(fx.runs().is_empty(), "dragging must not start an action");

    // Dragging past both limits clamps at 720 px and 240 px.
    let handle = fx.visual.debug_bounds("actions-menu-resize").unwrap();
    let far_left = handle.center() - gpui::point(gpui::px(900.), gpui::px(0.));
    fx.visual.simulate_mouse_down(
        handle.center(),
        gpui::MouseButton::Left,
        Modifiers::default(),
    );
    fx.visual
        .simulate_mouse_move(far_left, gpui::MouseButton::Left, Modifiers::default());
    fx.visual
        .simulate_mouse_up(far_left, gpui::MouseButton::Left, Modifiers::default());
    fx.visual.run_until_parked();
    let card_max = (fx.window)
        .update(&mut fx.visual, |shell, _, cx| {
            assert_eq!(shell.actions_menu_saved_width(), 720.);
            shell.actions_menu_surface_bounds(cx).unwrap()
        })
        .unwrap();
    assert_eq!(card_max.size.width, gpui::px(720.));

    let handle = fx.visual.debug_bounds("actions-menu-resize").unwrap();
    let far_right = handle.center() + gpui::point(gpui::px(900.), gpui::px(0.));
    fx.visual.simulate_mouse_down(
        handle.center(),
        gpui::MouseButton::Left,
        Modifiers::default(),
    );
    fx.visual
        .simulate_mouse_move(far_right, gpui::MouseButton::Left, Modifiers::default());
    fx.visual
        .simulate_mouse_up(far_right, gpui::MouseButton::Left, Modifiers::default());
    fx.visual.run_until_parked();
    let card_min = (fx.window)
        .update(&mut fx.visual, |shell, _, cx| {
            assert_eq!(shell.actions_menu_saved_width(), 240.);
            shell.actions_menu_surface_bounds(cx).unwrap()
        })
        .unwrap();
    assert_eq!(card_min.size.width, gpui::px(240.));

    // Drag to 360 px, close and reopen: width is kept.
    let handle = fx.visual.debug_bounds("actions-menu-resize").unwrap();
    let to_360 = handle.center() - gpui::point(gpui::px(120.), gpui::px(0.));
    fx.visual.simulate_mouse_down(
        handle.center(),
        gpui::MouseButton::Left,
        Modifiers::default(),
    );
    fx.visual
        .simulate_mouse_move(to_360, gpui::MouseButton::Left, Modifiers::default());
    fx.visual
        .simulate_mouse_up(to_360, gpui::MouseButton::Left, Modifiers::default());
    fx.visual.run_until_parked();
    fx.visual.simulate_keystrokes("escape");
    fx.visual.run_until_parked();
    assert!(fx.visual.debug_bounds("actions-menu-resize").is_none());
    fx.click("footer-action-menu");
    let card_reopened = (fx.window)
        .update(&mut fx.visual, |shell, _, cx| {
            assert_eq!(shell.actions_menu_saved_width(), 360.);
            shell.actions_menu_surface_bounds(cx).unwrap()
        })
        .unwrap();
    assert_eq!(card_reopened.size.width, gpui::px(360.));

    // Double click resets to the default 240 px width.
    let handle = fx.visual.debug_bounds("actions-menu-resize").unwrap();
    fx.visual.simulate_event(gpui::MouseDownEvent {
        position: handle.center(),
        button: gpui::MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    fx.visual.simulate_event(gpui::MouseUpEvent {
        position: handle.center(),
        button: gpui::MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
    });
    fx.visual.run_until_parked();
    let card_reset = (fx.window)
        .update(&mut fx.visual, |shell, _, cx| {
            assert_eq!(shell.actions_menu_saved_width(), 240.);
            shell.actions_menu_surface_bounds(cx).unwrap()
        })
        .unwrap();
    assert_eq!(card_reset.size.width, gpui::px(240.));
}

#[gpui::test]
fn actions_menu_escape_ends_drag_and_narrow_window_keeps_saved_width(cx: &mut TestAppContext) {
    cx.update(crate::popover::bind);
    let mut fx = Fixture::new(&[], cx);
    fx.visual
        .simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    fx.visual.run_until_parked();
    fx.scanned(Scan::default(), false);
    fx.configure(&[("Short", "true")]);

    // A menu with only short rows still renders at exactly 240 px.
    fx.click("footer-action-menu");
    let card = (fx.window)
        .update(&mut fx.visual, |shell, _, cx| {
            shell.actions_menu_surface_bounds(cx).unwrap()
        })
        .unwrap();
    assert_eq!(card.size.width, gpui::px(240.));

    // Start dragging 200 px left (to 440 px), then press Escape before releasing.
    let handle = fx.visual.debug_bounds("actions-menu-resize").unwrap();
    let left_200 = handle.center() - gpui::point(gpui::px(200.), gpui::px(0.));
    fx.visual.simulate_mouse_down(
        handle.center(),
        gpui::MouseButton::Left,
        Modifiers::default(),
    );
    fx.visual
        .simulate_mouse_move(left_200, gpui::MouseButton::Left, Modifiers::default());
    fx.visual.run_until_parked();
    fx.visual.simulate_keystrokes("escape");
    fx.visual.run_until_parked();
    (fx.window)
        .update(&mut fx.visual, |shell, _, _| {
            assert!(!shell.is_actions_menu_resizing());
            assert_eq!(shell.actions_menu_saved_width(), 440.);
        })
        .unwrap();

    // Reopening and moving the pointer does not resize the menu.
    fx.click("footer-action-menu");
    fx.visual.simulate_mouse_move(
        left_200 - gpui::point(gpui::px(100.), gpui::px(0.)),
        gpui::MouseButton::Left,
        Modifiers::default(),
    );
    fx.visual.run_until_parked();
    let card = (fx.window)
        .update(&mut fx.visual, |shell, _, cx| {
            assert!(!shell.is_actions_menu_resizing());
            assert_eq!(shell.actions_menu_saved_width(), 440.);
            shell.actions_menu_surface_bounds(cx).unwrap()
        })
        .unwrap();
    assert_eq!(card.size.width, gpui::px(440.));

    // Close, drag to 720 px, then shrink window narrower than the saved width:
    // the menu is drawn inside the window while the saved width stays 720 px.
    let handle = fx.visual.debug_bounds("actions-menu-resize").unwrap();
    let far_left = handle.center() - gpui::point(gpui::px(900.), gpui::px(0.));
    fx.visual.simulate_mouse_down(
        handle.center(),
        gpui::MouseButton::Left,
        Modifiers::default(),
    );
    fx.visual
        .simulate_mouse_move(far_left, gpui::MouseButton::Left, Modifiers::default());
    fx.visual
        .simulate_mouse_up(far_left, gpui::MouseButton::Left, Modifiers::default());
    fx.visual.run_until_parked();
    fx.visual.simulate_keystrokes("escape");
    fx.visual.run_until_parked();
    fx.visual
        .simulate_resize(gpui::size(gpui::px(680.), gpui::px(800.)));
    fx.visual.run_until_parked();
    fx.click("footer-action-menu");
    let card_narrow = (fx.window)
        .update(&mut fx.visual, |shell, _, cx| {
            assert_eq!(shell.actions_menu_saved_width(), 720.);
            shell.actions_menu_surface_bounds(cx).unwrap()
        })
        .unwrap();
    assert!(
        card_narrow.left() >= gpui::px(7.5),
        "narrow window keeps left edge inside margin: {card_narrow:?}"
    );
    assert!(
        card_narrow.right() <= gpui::px(672.5),
        "narrow window keeps right edge inside margin: {card_narrow:?}"
    );
    assert!(
        card_narrow.size.width < gpui::px(720.),
        "narrow window draws narrower than saved width: {card_narrow:?}"
    );
}

#[gpui::test]
fn open_actions_menu_follows_the_window_size(cx: &mut TestAppContext) {
    cx.update(crate::popover::bind);
    let mut fx = Fixture::new(&[], cx);
    let wide = gpui::size(gpui::px(1200.), gpui::px(800.));
    fx.visual.simulate_resize(wide);
    fx.visual.run_until_parked();
    fx.scanned(Scan::default(), false);
    let command =
        "/opt/homebrew/bin/python3 -m uvicorn app.main:app --reload --port 8000 ".repeat(3);
    // The first row is active and shows its buttons in place of its value.
    let ids = fx.configure(&[("First", "true"), ("Copilot Workers", command.trim())]);
    let value: &'static str = Box::leak(format!("menu-value-go:{}", ids[1]).into_boxed_str());

    fx.click("footer-action-menu");
    let handle = fx.visual.debug_bounds("actions-menu-resize").unwrap();
    let far_left = handle.center() - gpui::point(gpui::px(900.), gpui::px(0.));
    fx.visual.simulate_mouse_down(
        handle.center(),
        gpui::MouseButton::Left,
        Modifiers::default(),
    );
    fx.visual
        .simulate_mouse_move(far_left, gpui::MouseButton::Left, Modifiers::default());
    fx.visual
        .simulate_mouse_up(far_left, gpui::MouseButton::Left, Modifiers::default());
    fx.visual.run_until_parked();

    // The menu stays open while the window shrinks and grows back.
    let narrow = gpui::size(gpui::px(500.), gpui::px(800.));
    for window in [wide, narrow, wide] {
        fx.visual.simulate_resize(window);
        fx.visual.run_until_parked();
        let card = (fx.window)
            .update(&mut fx.visual, |shell, _, cx| {
                assert_eq!(shell.actions_menu_saved_width(), 720.);
                shell.actions_menu_surface_bounds(cx).unwrap()
            })
            .unwrap();
        assert!(
            card.left() >= gpui::px(7.5) && card.right() <= window.width - gpui::px(7.5),
            "the card stays inside a window of {window:?}: {card:?}"
        );
        assert_eq!(card.size.width < gpui::px(720.), window == narrow);
        let cap = gpui::px(96.) + (card.size.width - gpui::px(240.)) / 2.;
        let drawn = fx.visual.debug_bounds(value).unwrap().size.width;
        assert!(
            (drawn - cap).abs() <= gpui::px(1.),
            "a long value fills its share of a {:?} menu: {drawn:?} of {cap:?}",
            card.size.width
        );
    }
}

#[gpui::test]
fn actions_menu_resizes_by_its_top_edge_and_top_left_corner(cx: &mut TestAppContext) {
    fn card(fx: &mut Fixture) -> gpui::Bounds<gpui::Pixels> {
        (fx.window)
            .update(&mut fx.visual, |shell, _, cx| {
                shell.actions_menu_surface_bounds(cx).unwrap()
            })
            .unwrap()
    }
    /// Drags a handle by whole pixels to the left and up.
    fn drag(fx: &mut Fixture, handle: &'static str, left: f32, up: f32) {
        let from = fx.visual.debug_bounds(handle).unwrap().center();
        let to = from - gpui::point(gpui::px(left), gpui::px(up));
        let button = gpui::MouseButton::Left;
        fx.visual
            .simulate_mouse_down(from, button, Modifiers::default());
        fx.visual
            .simulate_mouse_move(to, button, Modifiers::default());
        fx.visual
            .simulate_mouse_up(to, button, Modifiers::default());
        fx.visual.run_until_parked();
    }
    fn double_click(fx: &mut Fixture, handle: &'static str) {
        let position = fx.visual.debug_bounds(handle).unwrap().center();
        fx.visual.simulate_event(gpui::MouseDownEvent {
            position,
            button: gpui::MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        fx.visual.simulate_event(gpui::MouseUpEvent {
            position,
            button: gpui::MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 2,
        });
        fx.visual.run_until_parked();
    }
    const TOP: &str = "actions-menu-resize-top";
    const CORNER: &str = "actions-menu-resize-corner";

    cx.update(crate::popover::bind);
    let mut fx = Fixture::new(&[], cx);
    let window = gpui::size(gpui::px(1200.), gpui::px(800.));
    fx.visual.simulate_resize(window);
    fx.visual.run_until_parked();
    fx.scanned(Scan::default(), false);
    let names: Vec<String> = (1..=8).map(|n| format!("Action {n}")).collect();
    let configs: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "true")).collect();
    fx.configure(&configs);

    fx.click("footer-action-menu");
    let hugging = card(&mut fx);
    let rows = hugging.size.height;
    let handle = fx.visual.debug_bounds(TOP).unwrap();
    assert_eq!(handle.size.height, gpui::px(6.));
    assert_eq!(handle.top(), hugging.top());
    let line = fx
        .visual
        .debug_bounds("actions-menu-resize-top-line")
        .unwrap();
    let corner = gpui::px(crate::popover::RADIUS);
    assert!(
        line.left() >= hugging.left() + corner && line.right() <= hugging.right() - corner,
        "the line stays between the card's rounded corners: line={line:?}, card={hugging:?}"
    );

    // The top edge changes only the height; the bottom edge stays.
    drag(&mut fx, TOP, 30., 100.);
    let taller = card(&mut fx);
    assert_eq!(taller.size.height, (rows + gpui::px(100.)).round());
    assert_eq!(taller.size.width, hugging.size.width);
    assert!((taller.bottom() - hugging.bottom()).abs() <= gpui::px(0.5));

    // The corner changes both; the opposite corner stays.
    drag(&mut fx, CORNER, 120., -60.);
    let both = card(&mut fx);
    assert_eq!(both.size.width, hugging.size.width + gpui::px(120.));
    assert_eq!(both.size.height, taller.size.height - gpui::px(60.));
    assert_eq!(both.right(), hugging.right());
    assert!((both.bottom() - hugging.bottom()).abs() <= gpui::px(0.5));

    // The left edge leaves the height alone.
    drag(&mut fx, "actions-menu-resize", 40., 50.);
    let wider = card(&mut fx);
    assert_eq!(wider.size.width, both.size.width + gpui::px(40.));
    assert_eq!(wider.size.height, both.size.height);

    // At the lower limit the rows scroll inside the card.
    drag(&mut fx, TOP, 0., -700.);
    let lowest = card(&mut fx);
    assert_eq!(lowest.size.height, gpui::px(80.));
    let last: &'static str = "menu-action-new-action";
    let before = fx.visual.debug_bounds(last).map(|row| row.top());
    fx.visual.simulate_event(gpui::ScrollWheelEvent {
        position: lowest.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-500.))),
        ..Default::default()
    });
    fx.visual.run_until_parked();
    let after = fx.visual.debug_bounds(last).map(|row| row.top());
    assert!(after < before, "rows scroll: {before:?} to {after:?}");

    // At the upper one the card stops at the window's margin, above its button.
    drag(&mut fx, TOP, 0., 900.);
    let highest = card(&mut fx);
    let button = fx.visual.debug_bounds("footer-action-menu").unwrap();
    assert!((highest.top() - gpui::px(8.)).abs() <= gpui::px(1.));
    assert!(highest.bottom() <= button.top());

    // The size survives closing, and a lower window only draws it smaller.
    fx.visual.simulate_keystrokes("escape");
    fx.visual.run_until_parked();
    fx.visual
        .simulate_resize(gpui::size(gpui::px(1200.), gpui::px(400.)));
    fx.visual.run_until_parked();
    fx.click("footer-action-menu");
    let low_window = card(&mut fx);
    assert!(low_window.top() >= gpui::px(7.));
    assert!(low_window.size.height < gpui::px(400.));
    fx.visual.simulate_resize(window);
    fx.visual.run_until_parked();
    assert_eq!(card(&mut fx).size, highest.size);

    // A double click on the top edge follows the rows again and keeps the
    // width; on the corner it resets both.
    double_click(&mut fx, TOP);
    assert_eq!(
        card(&mut fx).size,
        gpui::size(wider.size.width, rows),
        "the top edge resets only the height"
    );
    drag(&mut fx, CORNER, 50., 50.);
    double_click(&mut fx, CORNER);
    assert_eq!(card(&mut fx).size, hugging.size);
    (fx.window)
        .update(&mut fx.visual, |shell, _, _| {
            assert_eq!(shell.actions_menu_saved_height(), None);
        })
        .unwrap();
    assert!(fx.runs().is_empty(), "dragging must not start an action");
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
