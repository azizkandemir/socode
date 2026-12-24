//! The action dialog and Find actions in project: filling the form from the
//! scan, saving an action with its group, making a group on the Group side
//! (from scratch and from the Action side's New group…), editing and
//! deleting, the test runner, and adding what the scan found.
use super::{
    footer::{found, shape},
    *,
};
use crate::run_ui::{
    dialog::{self, ActionDialog, Field, GroupChoice, Opening, ReadyKind, RowKey, Tab},
    find::FindDialog,
};
use gpui::Entity;
use socode_core::{
    code::run::{MemberMode, OnMemberExit, ProjectRuns, RunGroup, StartOrder, Wait},
    project_scan::Scan,
};

impl Fixture {
    fn open_dialog(&mut self, opening: Opening) -> Entity<ActionDialog> {
        let project = self.project.clone();
        self.feature(move |window, cx| dialog::open(&project, opening, window, cx));
        self.visual.run_until_parked();
        self.dialog().expect("the dialog is shown")
    }

    fn edit_dialog(
        &mut self,
        dialog: &Entity<ActionDialog>,
        f: impl FnOnce(&mut ActionDialog, &mut Window, &mut gpui::Context<ActionDialog>),
    ) {
        let dialog = dialog.clone();
        self.feature(move |window, cx| dialog.update(cx, |dialog, cx| f(dialog, window, cx)));
        self.visual.run_until_parked();
    }

    fn saved_runs(&mut self) -> ProjectRuns {
        let project = self.project.clone();
        self.visual.update(|_, cx| settings::runs(&project, cx))
    }
}

#[gpui::test]
fn a_suggestion_fills_the_form_and_a_server_joins_its_group(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(found(), true);
    // An existing group named like the one the scan suggests for the API.
    let project = fx.project.clone();
    let group = fx.feature(move |window, cx| {
        let mut runs = settings::runs(&project, cx);
        let id = runs.add_group(RunGroup::named("Full stack"));
        settings::save_runs(&project, runs, window, cx);
        id
    });
    let dialog = fx.open_dialog(Opening::NewAction);
    // The left bar starts on Blank, an empty form, and lists every
    // technology over its suggestions, one per row.
    let bar = fx
        .visual
        .debug_bounds("action-found")
        .expect("the left bar");
    let form = fx.visual.debug_bounds("action-dialog").unwrap();
    assert!(bar.right() <= form.left(), "the bar is left of the form");
    dialog.read_with(&fx.visual, |dialog, cx| {
        assert_eq!(dialog.used, None);
        assert_eq!(dialog.field_text(Field::Name, cx), "");
    });
    assert!(fx.visual.debug_bounds("action-blank").is_some());
    assert!(fx.visual.debug_bounds("action-tech-vue").is_some());
    assert!(fx.visual.debug_bounds("action-tech-flask").is_some());
    let vue = fx.visual.debug_bounds("action-suggestion-vue-0").unwrap();
    let flask = fx.visual.debug_bounds("action-suggestion-flask-0").unwrap();
    assert!(
        vue.bottom() <= flask.top(),
        "suggestions are rows of one list"
    );
    // Another suggestion switches the form, and Blank empties it again.
    fx.click("action-suggestion-vue-0");
    dialog.read_with(&fx.visual, |dialog, cx| {
        assert_ne!(dialog.field_text(Field::Name, cx), "");
        assert_eq!(dialog.used, Some(("vue".into(), 0)));
    });
    fx.click("action-blank");
    dialog.read_with(&fx.visual, |dialog, cx| {
        assert_eq!(dialog.used, None);
        assert_eq!(dialog.field_text(Field::Name, cx), "");
        assert_eq!(dialog.field_text(Field::Command, cx), "");
        assert_eq!(dialog.ready, ReadyKind::Nothing);
    });
    fx.click("action-suggestion-flask-0");
    dialog.read_with(&fx.visual, |dialog, cx| {
        assert_eq!(dialog.field_text(Field::Name, cx), "API");
        assert_eq!(
            dialog.field_text(Field::Command, cx),
            "$PYTHON -m flask --app app run"
        );
        assert_eq!(dialog.field_text(Field::Folder, cx), "api");
        assert_eq!(
            dialog.field_text(Field::Environment, cx),
            "FLASK_RUN_PORT=5001"
        );
        assert_eq!(dialog.ready, ReadyKind::Port);
        assert_eq!(dialog.field_text(Field::ReadyValue, cx), "5001");
        assert_eq!(dialog.icon, "play");
        assert_eq!(dialog.group, GroupChoice::Group(group.clone()));
    });
    // The Python test runner is in the folded section, open now.
    assert!(fx.visual.debug_bounds("action-test-runner-1").is_some());
    fx.click("action-save");
    assert!(fx.dialog().is_none(), "saving closes it");
    let runs = fx.saved_runs();
    let api = runs.configs[0].clone();
    assert_eq!(
        (api.name.as_str(), api.cwd.as_str(), api.icon.as_str()),
        ("API", "api", "play")
    );
    assert!(api.shell);
    assert_eq!(api.ready, Wait::Port(5001));
    let full = runs.group(&group).unwrap();
    assert_eq!(full.members.len(), 1);
    assert_eq!(full.members[0].config, api.id);
    // A sequential group's member waits for the action's ready check.
    assert_eq!(full.members[0].wait, Wait::Port(5001));
}

#[gpui::test]
fn an_action_is_edited_moved_out_of_its_group_and_deleted(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(Scan::default(), true);
    let ids = fx.configure(&[("Lint", "make lint")]);
    let project = fx.project.clone();
    let lint = ids[0].clone();
    let member = lint.clone();
    fx.feature(move |window, cx| {
        let mut runs = settings::runs(&project, cx);
        let mut group = RunGroup::named("Checks");
        group.add_member(&member, "Lint");
        runs.add_group(group);
        settings::save_runs(&project, runs, window, cx);
    });
    let dialog = fx.open_dialog(Opening::EditAction(lint.clone()));
    assert!(fx.visual.debug_bounds("action-delete").is_some());
    assert!(
        fx.visual.debug_bounds("action-kind-0").is_none(),
        "no Action | Group switch while editing"
    );
    fx.edit_dialog(&dialog, |dialog, window, cx| {
        assert_eq!(dialog.field_text(Field::Command, cx), "make lint");
        assert!(matches!(dialog.group, GroupChoice::Group(_)));
        dialog.type_into(Field::Command, "make lint fix", cx);
        dialog.icon = "wand";
        dialog.pick_group("none", window, cx);
        dialog.save_action(window, cx);
    });
    let runs = fx.saved_runs();
    assert_eq!(runs.configs.len(), 1);
    let saved = &runs.configs[0];
    assert_eq!(saved.id, lint, "the id survives the edit");
    assert_eq!(
        (saved.command.as_str(), saved.icon.as_str()),
        ("make lint fix", "wand")
    );
    assert!(saved.shell, "an edited configuration runs in the shell");
    assert!(runs.groups[0].members.is_empty(), "taken out of its group");

    // A form without a command is not saved, and says why.
    let dialog = fx.open_dialog(Opening::NewAction);
    fx.edit_dialog(&dialog, |dialog, window, cx| {
        dialog.type_into(Field::Name, "Nothing", cx);
        dialog.save_action(window, cx);
        assert_eq!(
            dialog.error().as_deref(),
            Some("Give the action a name and a command.")
        );
        dialog.type_into(Field::Command, "true", cx);
        dialog.ready = ReadyKind::Port;
        dialog.type_into(Field::ReadyValue, "70000", cx);
        dialog.save_action(window, cx);
        assert_eq!(
            dialog.error().as_deref(),
            Some("The ready check needs a port from 1 to 65535.")
        );
    });
    fx.click("action-cancel");
    assert_eq!(fx.saved_runs().configs.len(), 1);

    let dialog = fx.open_dialog(Opening::EditAction(lint));
    fx.edit_dialog(&dialog, |dialog, window, cx| dialog.delete(window, cx));
    assert!(fx.dialog().is_none());
    assert!(fx.saved_runs().configs.is_empty());
}

#[gpui::test]
fn the_group_side_ticks_actions_in_start_order_with_their_waits(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(Scan::default(), false);
    let project = fx.project.clone();
    let ids = fx.feature(move |window, cx| {
        let mut runs = settings::runs(&project, cx);
        let ids: Vec<String> = [
            ("Postgres", Wait::Port(5432)),
            ("Backend", Wait::Port(8000)),
            ("Worker", Wait::None),
        ]
        .into_iter()
        .map(|(name, ready)| {
            runs.add(RunConfig {
                name: name.into(),
                command: format!("run {name}"),
                shell: true,
                ready,
                ..RunConfig::default()
            })
        })
        .collect();
        settings::save_runs(&project, runs, window, cx);
        ids
    });
    let dialog = fx.open_dialog(Opening::NewAction);
    fx.click("action-kind-1");
    dialog.read_with(&fx.visual, |dialog, _| {
        assert_eq!(dialog.tab, Tab::Group);
        assert_eq!(dialog.rows.len(), 3);
        assert!(dialog.rows.iter().all(|row| !row.ticked));
    });
    // Ticked: Postgres and Worker, then Backend: numbered in list order.
    fx.click("group-member-0");
    fx.click("group-member-2");
    dialog.read_with(&fx.visual, |dialog, _| {
        assert_eq!(dialog.numbers(), [Some(1), None, Some(2)]);
    });
    assert!(fx.visual.debug_bounds("group-wait-0").is_some());
    // What Postgres waits for is chosen from a menu: five seconds.
    fx.click("group-wait-0");
    fx.click("menu-action-wait:3");
    fx.edit_dialog(&dialog, |dialog, window, cx| {
        dialog.type_into(Field::GroupName, "Dev", cx);
        dialog.on_exit = OnMemberExit::StopGroup;
        dialog.save_group(window, cx);
    });
    assert!(fx.dialog().is_none());
    let runs = fx.saved_runs();
    let group = &runs.groups[0];
    assert_eq!(group.name, "Dev");
    assert_eq!(group.order, StartOrder::Sequential);
    assert_eq!(group.on_member_exit, OnMemberExit::StopGroup);
    let members: Vec<(&str, Wait)> = (group.members.iter())
        .map(|member| (member.config.as_str(), member.wait))
        .collect();
    assert_eq!(
        members,
        [
            (ids[0].as_str(), Wait::Seconds(5)),
            (ids[2].as_str(), Wait::None)
        ]
    );

    // Edited: its members first, in their order; all at once has no waits.
    let dialog = fx.open_dialog(Opening::Group(Some(group.id.clone())));
    assert!(fx.visual.debug_bounds("action-delete").is_some());
    dialog.read_with(&fx.visual, |dialog, _| {
        let keys: Vec<&RowKey> = dialog.rows.iter().map(|row| &row.key).collect();
        assert_eq!(
            keys,
            [
                &RowKey::Config(ids[0].clone()),
                &RowKey::Config(ids[2].clone()),
                &RowKey::Config(ids[1].clone()),
            ]
        );
    });
    fx.click("group-member-2");
    fx.click("group-order-1");
    assert!(fx.visual.debug_bounds("group-wait-0").is_none());
    fx.click("action-save");
    let runs = fx.saved_runs();
    let group = &runs.groups[0];
    assert_eq!(runs.groups.len(), 1);
    assert_eq!(group.order, StartOrder::Parallel);
    assert_eq!(group.members.len(), 3);
    assert!(group.members.iter().all(|member| member.wait == Wait::None));
    // The footer lists it.
    assert_eq!(shape(&fx.menu())[1], "Dev > Edit group, Start group");
}

#[gpui::test]
fn new_group_from_the_action_side_saves_the_action_in_it(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(Scan::default(), false);
    let ids = fx.configure(&[("Tunnel", "ssh -N tunnel")]);
    let dialog = fx.open_dialog(Opening::NewAction);
    fx.edit_dialog(&dialog, |dialog, window, cx| {
        dialog.type_into(Field::Name, "Backend", cx);
        dialog.type_into(Field::Command, "make serve", cx);
        dialog.ready = ReadyKind::Port;
        dialog.type_into(Field::ReadyValue, "8000", cx);
        dialog.pick_group("new", window, cx);
        assert_eq!(dialog.tab, Tab::Group);
        assert_eq!(dialog.rows[0].key, RowKey::Draft);
        assert!(dialog.rows[0].ticked);
        assert_eq!(dialog.rows[0].wait, Wait::Port(8000));
        dialog.toggle_row(1, cx);
        dialog.type_into(Field::GroupName, "Full stack", cx);
        dialog.save_group(window, cx);
    });
    assert!(fx.dialog().is_none());
    let runs = fx.saved_runs();
    assert_eq!(runs.configs.len(), 2);
    let backend = runs.configs.iter().find(|c| c.name == "Backend").unwrap();
    assert!(backend.shell);
    let group = &runs.groups[0];
    let members: Vec<(&str, Wait)> = (group.members.iter())
        .map(|member| (member.config.as_str(), member.wait))
        .collect();
    assert_eq!(
        members,
        [
            (backend.id.as_str(), Wait::Port(8000)),
            (ids[0].as_str(), Wait::None)
        ]
    );
}

#[gpui::test]
fn the_test_runner_is_set_from_the_dialog_of_a_python_project(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(Scan::default(), true);
    fx.open_dialog(Opening::NewAction);
    assert!(
        fx.visual.debug_bounds("action-test-runner-1").is_none(),
        "folded"
    );
    fx.click("action-more");
    fx.click("action-test-runner-1");
    assert_eq!(fx.saved_runs().test_runner, TestRunner::Unittest);
    fx.click("action-test-runner-0");
    assert_eq!(fx.saved_runs().test_runner, TestRunner::Pytest);

    // A project that is not Python has no such choice.
    fx.click("action-cancel");
    fx.scanned(Scan::default(), false);
    fx.open_dialog(Opening::NewAction);
    fx.click("action-more");
    assert!(fx.visual.debug_bounds("action-test-runner-1").is_none());
}

#[gpui::test]
fn find_actions_adds_the_ticked_suggestions_and_their_group(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(found(), false);
    // Build frontend is saved already, so it is not offered again.
    let project = fx.project.clone();
    fx.feature(move |window, cx| {
        let mut runs = settings::runs(&project, cx);
        runs.add(RunConfig {
            name: "Build".into(),
            command: "bun run build".into(),
            cwd: "frontend".into(),
            shell: true,
            ..RunConfig::default()
        });
        settings::save_runs(&project, runs, window, cx);
    });
    let project = fx.project.clone();
    fx.feature(move |window, cx| crate::run_ui::find::open(&project, window, cx));
    fx.visual.run_until_parked();
    let find = (fx.window)
        .update(&mut fx.visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .and_then(|view| view.downcast::<FindDialog>().ok())
        .expect("the dialog is shown");
    assert!(fx.visual.debug_bounds("find-actions-dialog").is_some());
    // Lint is a guess: unticked. The rest are ticked.
    let chosen = |fx: &mut Fixture| -> Vec<String> {
        let find = find.clone();
        fx.visual.update(|_, cx| {
            (find.read(cx).chosen(cx).into_iter())
                .map(|suggestion| suggestion.name)
                .collect()
        })
    };
    assert_eq!(chosen(&mut fx), ["Frontend", "API", "API tests"]);
    // Rows: Frontend, Lint frontend, API, API tests.
    fx.click("find-suggestion-3");
    assert_eq!(chosen(&mut fx), ["Frontend", "API"]);
    assert!(fx.visual.debug_bounds("find-group-0").is_some());
    fx.click("find-actions-add");
    let open = (fx.window)
        .update(&mut fx.visual, |shell, _, _| shell.action_dialog_open())
        .unwrap();
    assert!(!open, "adding closes it");
    let runs = fx.saved_runs();
    let names: Vec<&str> = runs.configs.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Build", "Frontend", "API"]);
    let group = &runs.groups[0];
    assert_eq!(group.name, "Full stack");
    let members: Vec<(&str, Wait)> = (group.members.iter())
        .map(|member| (member.label.as_str(), member.wait))
        .collect();
    assert_eq!(
        members,
        [("API", Wait::Port(5001)), ("Frontend", Wait::Port(5173))]
    );
}

#[gpui::test]
fn the_group_editor_switches_debuggable_members_and_reloads_saved_modes(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(Scan::default(), true);
    let project = fx.project.clone();
    let ids = fx.feature(move |window, cx| {
        let mut runs = settings::runs(&project, cx);
        let ids: Vec<String> = [
            ("API", "$PYTHON -m flask --app app run", Wait::Port(5001)),
            ("Worker", "python worker.py", Wait::None),
            ("Frontend", "bun run dev", Wait::Port(5173)),
        ]
        .into_iter()
        .map(|(name, command, ready)| {
            runs.add(RunConfig {
                name: name.into(),
                command: command.into(),
                shell: true,
                ready,
                ..RunConfig::default()
            })
        })
        .collect();
        settings::save_runs(&project, runs, window, cx);
        ids
    });

    let dialog = fx.open_dialog(Opening::Group(None));
    fx.click("group-member-0");
    fx.click("group-member-1");
    fx.click("group-member-2");
    dialog.read_with(&fx.visual, |dialog, cx| {
        assert!(dialog.row_debuggable(0, cx));
        assert!(dialog.row_debuggable(1, cx));
        assert!(!dialog.row_debuggable(2, cx));
        assert!(dialog.rows.iter().all(|row| row.mode == MemberMode::Run));
    });
    assert!(fx.visual.debug_bounds("group-mode-0").is_some());
    assert!(fx.visual.debug_bounds("group-mode-1").is_some());
    assert!(fx.visual.debug_bounds("group-mode-2").is_some());

    // Clicking mode on a Python action switches to Debug without unticking it.
    fx.click("group-mode-0");
    // Clicking mode on a non-debuggable action does nothing and keeps it Run.
    fx.click("group-mode-2");
    dialog.read_with(&fx.visual, |dialog, _| {
        assert!(dialog.rows.iter().all(|row| row.ticked));
        assert_eq!(dialog.rows[0].mode, MemberMode::Debug);
        assert_eq!(dialog.rows[1].mode, MemberMode::Run);
        assert_eq!(dialog.rows[2].mode, MemberMode::Run);
    });

    fx.edit_dialog(&dialog, |dialog, window, cx| {
        dialog.type_into(Field::GroupName, "Dev", cx);
        dialog.save_group(window, cx);
    });
    assert!(fx.dialog().is_none());

    let runs = fx.saved_runs();
    let group = &runs.groups[0];
    let saved_modes: Vec<(&str, MemberMode)> = (group.members.iter())
        .map(|member| (member.config.as_str(), member.mode))
        .collect();
    assert_eq!(
        saved_modes,
        [
            (ids[0].as_str(), MemberMode::Debug),
            (ids[1].as_str(), MemberMode::Run),
            (ids[2].as_str(), MemberMode::Run),
        ]
    );

    // Reopening the group reloads each member's saved mode, and the mode
    // control remains available in parallel order too.
    let dialog = fx.open_dialog(Opening::Group(Some(group.id.clone())));
    dialog.read_with(&fx.visual, |dialog, _| {
        assert_eq!(dialog.rows[0].mode, MemberMode::Debug);
        assert_eq!(dialog.rows[1].mode, MemberMode::Run);
        assert_eq!(dialog.rows[2].mode, MemberMode::Run);
    });
    fx.click("group-order-1");
    assert!(fx.visual.debug_bounds("group-wait-0").is_none());
    assert!(fx.visual.debug_bounds("group-mode-0").is_some());
    fx.click("group-mode-0");
    fx.click("group-mode-1");
    fx.click("action-save");

    let runs = fx.saved_runs();
    let updated: Vec<MemberMode> = (runs.groups[0].members.iter())
        .map(|member| member.mode)
        .collect();
    assert_eq!(
        updated,
        [MemberMode::Run, MemberMode::Debug, MemberMode::Run]
    );
}

#[gpui::test]
fn choosing_a_folder_fills_the_folder_field_and_cancelling_keeps_it(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    fx.scanned(Scan::default(), false);
    let outside_dir = tempfile::tempdir().unwrap();
    let outside = outside_dir.path().canonicalize().unwrap();
    let api = fx.root.join("api");
    std::fs::create_dir_all(&api).unwrap();

    let dialog = fx.open_dialog(Opening::NewAction);
    assert!(fx.visual.debug_bounds("action-folder-choose").is_some());

    // Cancelling leaves a typed folder unchanged.
    fx.edit_dialog(&dialog, |dialog, _, cx| {
        dialog.type_into(Field::Folder, "typed/dir", cx);
    });
    // Trigger an error after the typed folder's Changed event has flushed,
    // to confirm cancelling keeps it and choosing clears it like typing.
    fx.edit_dialog(&dialog, |dialog, window, cx| {
        dialog.save_action(window, cx);
        assert!(dialog.error().is_some());
    });
    fx.click("action-folder-choose");
    assert!(fx.visual.did_prompt_for_paths());
    fx.visual.simulate_path_prompt_response(|options| {
        assert!(options.directories);
        assert!(!options.files);
        assert!(!options.multiple);
        assert_eq!(options.prompt.as_deref(), Some("Choose"));
        None
    });
    fx.visual.run_until_parked();
    dialog.read_with(&fx.visual, |dialog, cx| {
        assert_eq!(dialog.field_text(Field::Folder, cx), "typed/dir");
        assert!(dialog.error().is_some());
    });

    // Picking a folder outside the project stores its absolute path and clears error.
    fx.click("action-folder-choose");
    assert!(fx.visual.did_prompt_for_paths());
    let outside_pick = outside.clone();
    fx.visual
        .simulate_path_prompt_response(move |_| Some(vec![outside_pick]));
    fx.visual.run_until_parked();
    dialog.read_with(&fx.visual, |dialog, cx| {
        assert_eq!(
            dialog.field_text(Field::Folder, cx),
            outside.to_string_lossy()
        );
        assert_eq!(dialog.error(), None);
    });

    // Picking the project's own folder empties the field.
    fx.click("action-folder-choose");
    let root_pick = fx.root.clone();
    fx.visual
        .simulate_path_prompt_response(move |_| Some(vec![root_pick]));
    fx.visual.run_until_parked();
    dialog.read_with(&fx.visual, |dialog, cx| {
        assert_eq!(dialog.field_text(Field::Folder, cx), "");
    });

    // Picking a folder inside the project fills its relative path and saves as cwd.
    fx.click("action-folder-choose");
    let api_pick = api.clone();
    fx.visual
        .simulate_path_prompt_response(move |_| Some(vec![api_pick]));
    fx.visual.run_until_parked();
    dialog.read_with(&fx.visual, |dialog, cx| {
        assert_eq!(dialog.field_text(Field::Folder, cx), "api");
    });
    fx.edit_dialog(&dialog, |dialog, window, cx| {
        dialog.type_into(Field::Name, "API", cx);
        dialog.type_into(Field::Command, "make serve", cx);
        dialog.save_action(window, cx);
    });
    assert!(fx.dialog().is_none());
    let runs = fx.saved_runs();
    assert_eq!(runs.configs.len(), 1);
    assert_eq!(runs.configs[0].cwd, "api");

    // Editing an action also shows the chooser button.
    let id = runs.configs[0].id.clone();
    fx.open_dialog(Opening::EditAction(id));
    assert!(fx.visual.debug_bounds("action-folder-choose").is_some());
}
