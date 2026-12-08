//! The board against a seeded cache and project (no token is ever read in
//! tests, so monday.com counts as not connected and every write fails):
//! the cached sprint shows at once, moves and backlog moves come back when
//! monday.com refuses, filters, the sprint switcher, the drawer's Start,
//! and the board picker of a project without a binding.
use super::{Event, SprintBoardView, model};
use chrono::{Duration, NaiveDate};
use gpui::{AppContext, TestAppContext, VisualTestContext, WindowHandle, px};
use monocode_core::integrations::{
    Account, BoardSchema, BoardSnapshot, Cache, Cell, Column, Container, PeopleCell, Provider,
    StatusCell, StatusOption, WorkItem,
};
use std::path::PathBuf;
use tempfile::TempDir;

/// A data folder with a cached account, board list and boards, and a
/// project whose settings bind them.
pub(crate) struct Seeded {
    pub data: TempDir,
    pub project: TempDir,
}

impl Seeded {
    pub(crate) fn data_dir(&self) -> PathBuf {
        self.data.path().to_path_buf()
    }

    pub(crate) fn project_dir(&self) -> PathBuf {
        self.project.path().to_path_buf()
    }
}

fn sprint_name(number: u32, start: NaiveDate, end: NaiveDate) -> String {
    format!(
        "Sprint {number} ({} - {})",
        start.format("%d/%m/%Y"),
        end.format("%d/%m/%Y")
    )
}

fn column(id: &str, title: &str, kind: &str) -> Column {
    Column {
        id: id.into(),
        title: title.into(),
        kind: kind.into(),
    }
}

fn option(label: &str, color: &str, done: bool) -> StatusOption {
    StatusOption {
        label: label.into(),
        color: Some(color.into()),
        done,
    }
}

fn schema(id: &str, name: &str) -> BoardSchema {
    BoardSchema {
        id: id.into(),
        name: name.into(),
        url: Some(format!("https://team.monday.com/boards/{id}")),
        columns: vec![
            column("status", "Status", "status"),
            column("priority", "Priority", "status"),
            column("person", "Assignee", "people"),
            column("points", "Story Points", "numbers"),
            column("due", "Due date", "date"),
        ],
        statuses: vec![
            (
                "status".into(),
                vec![
                    option("To do", "#c4c4c4", false),
                    option("Working on it", "working_orange", false),
                    option("Done", "done-green", true),
                ],
            ),
            (
                "priority".into(),
                vec![option("High", "red", false), option("Low", "blue", false)],
            ),
        ],
        ..Default::default()
    }
}

struct Item<'a> {
    id: &'a str,
    title: &'a str,
    status: &'a str,
    priority: Option<&'a str>,
    person: Option<(&'a str, &'a str)>,
    points: Option<&'a str>,
}

fn item(board: &str, spec: Item) -> WorkItem {
    let mut cells = Vec::new();
    if let Some(points) = spec.points {
        cells.push(Cell {
            column: "points".into(),
            kind: "numbers".into(),
            text: points.into(),
            ids: vec![],
        });
    }
    let mut statuses = vec![StatusCell {
        column: "status".into(),
        label: spec.status.into(),
        color: None,
    }];
    if let Some(priority) = spec.priority {
        statuses.push(StatusCell {
            column: "priority".into(),
            label: priority.into(),
            color: Some("red".into()),
        });
    }
    WorkItem {
        provider: Provider::Monday,
        id: spec.id.into(),
        board_id: board.into(),
        title: spec.title.into(),
        url: format!("https://team.monday.com/boards/{board}/pulses/{}", spec.id),
        group: None,
        statuses,
        people: spec
            .person
            .map(|(id, name)| PeopleCell {
                column: "person".into(),
                people: vec![id.into()],
                names: vec![name.into()],
            })
            .into_iter()
            .collect(),
        updated_at: None,
        cells,
    }
}

fn snapshot(id: &str, name: &str, items: Vec<WorkItem>) -> BoardSnapshot {
    BoardSnapshot {
        schema: schema(id, name),
        items,
        // Fresh, so nothing would ask monday.com even with a token.
        fetched_at: monocode_core::time::now_ms(),
        truncated: false,
    }
}

/// Sprint 15 runs now (board 201), Sprint 14 is over (board 200), board
/// 300 is the backlog.
pub(crate) fn seed() -> Seeded {
    let data = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let today = super::today();
    let current = sprint_name(15, today - Duration::days(3), today + Duration::days(10));
    let last = sprint_name(14, today - Duration::days(20), today - Duration::days(4));
    let cache = Cache::new(data.path(), Provider::Monday);
    cache
        .save_account(&Account {
            id: "7".into(),
            name: "Ada Lovelace".into(),
            slug: "team".into(),
            ..Default::default()
        })
        .unwrap();
    cache
        .save_boards(&[
            Container {
                id: "200".into(),
                name: last.clone(),
                workspace: Some("Product".into()),
            },
            Container {
                id: "201".into(),
                name: current.clone(),
                workspace: Some("Product".into()),
            },
            Container {
                id: "300".into(),
                name: "Sprint-Ready".into(),
                workspace: Some("Product".into()),
            },
        ])
        .unwrap();
    let mine = |id, title, status, points| Item {
        id,
        title,
        status,
        priority: Some("High"),
        person: Some(("7", "Ada Lovelace")),
        points,
    };
    cache
        .save_board(&snapshot(
            "201",
            &current,
            vec![
                item("201", mine("1", "Fix login redirect", "To do", Some("3"))),
                item(
                    "201",
                    Item {
                        id: "2",
                        title: "Export CSV",
                        status: "Working on it",
                        priority: None,
                        person: Some(("8", "Grace Hopper")),
                        points: Some("5"),
                    },
                ),
                item("201", mine("3", "Write release notes", "Done", Some("2"))),
            ],
        ))
        .unwrap();
    cache
        .save_board(&snapshot(
            "200",
            &last,
            vec![item("200", mine("4", "Old sprint card", "Done", None))],
        ))
        .unwrap();
    cache
        .save_board(&snapshot(
            "300",
            "Sprint-Ready",
            vec![item(
                "300",
                Item {
                    id: "5",
                    title: "Dark mode",
                    status: "To do",
                    priority: Some("Low"),
                    person: None,
                    points: Some("8"),
                },
            )],
        ))
        .unwrap();
    // A project set up before 2026-12-08: its settings stay in `.monocode/`.
    let settings = project.path().join(".monocode");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(
        settings.join("integrations.json"),
        r#"{"monday":{"board":"201","boardName":"Team board","sprintSource":{"kind":"boardPerSprint","boards":["200","201"],"backlogBoard":"300"}}}"#,
    )
    .unwrap();
    Seeded { data, project }
}

fn open(cx: &mut TestAppContext) -> (WindowHandle<SprintBoardView>, VisualTestContext) {
    cx.update(|cx| {
        crate::input::bind(cx);
        crate::popover::bind(cx);
        super::bind(cx);
        cx.set_reduce_motion(true);
    });
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| SprintBoardView::new(Default::default(), cx))
        })
        .unwrap()
    });
    let visual = VisualTestContext::from_window(window.into(), cx);
    visual.simulate_resize(gpui::size(px(1600.), px(1000.)));
    (window, visual)
}

fn show(
    window: WindowHandle<SprintBoardView>,
    visual: &mut VisualTestContext,
    seeded: &Seeded,
    project: Option<PathBuf>,
) {
    let data = seeded.data_dir();
    window
        .update(visual, |board, _, cx| {
            board.set_context(Some(data), project, cx);
            board.set_visible(true, cx);
        })
        .unwrap();
    visual.run_until_parked();
}

fn click(visual: &mut VisualTestContext, selector: &'static str) {
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is shown"));
    visual.simulate_click(bounds.center(), Default::default());
    visual.run_until_parked();
}

fn lane_of(
    window: WindowHandle<SprintBoardView>,
    visual: &mut VisualTestContext,
    id: &str,
) -> Option<usize> {
    window
        .update(visual, |board, _, _| {
            model::position(&board.data.as_ref().unwrap().board, id).map(|p| p.0)
        })
        .unwrap()
}

#[gpui::test]
fn the_cached_sprint_shows_with_its_lanes_summary_and_an_offline_note(cx: &mut TestAppContext) {
    let seeded = seed();
    let (window, mut visual) = open(cx);
    show(window, &mut visual, &seeded, Some(seeded.project_dir()));
    window
        .update(&mut visual, |board, _, _| {
            let data = board.data.as_ref().expect("the cached board");
            let sprint = data.board.sprint.as_ref().unwrap();
            assert!(sprint.name.starts_with("Sprint 15"), "{}", sprint.name);
            let lanes: Vec<&str> = data.board.lanes.iter().map(|l| l.title()).collect();
            assert_eq!(lanes, ["To do", "Working on it", "Done", "No status"]);
            assert_eq!(data.board.summary.points_total, 10.);
            assert_eq!(board.connected, Some(false));
            assert!(board.bound);
            assert_eq!(board.me(), Some("7"));
        })
        .unwrap();
    visual.refresh().unwrap();
    for selector in [
        "sprint-board",
        "sprint-switcher",
        "sprint-summary",
        "sprint-progress",
        "sprint-offline",
        "sprint-lane-0",
        "sprint-card-1",
        "sprint-card-2",
        "sprint-open-board",
    ] {
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    // A bound project has no "Change board".
    assert!(visual.debug_bounds("sprint-change-board").is_none());
}

#[gpui::test]
fn a_move_shows_at_once_and_goes_back_when_monday_refuses(cx: &mut TestAppContext) {
    let seeded = seed();
    let (window, mut visual) = open(cx);
    show(window, &mut visual, &seeded, Some(seeded.project_dir()));
    window
        .update(&mut visual, |board, _, cx| {
            board.set_status("1", 2, Some(0), cx);
            let data = board.data.as_ref().unwrap();
            assert_eq!(model::position(&data.board, "1"), Some((2, 0)));
            assert!(data.board.card("1").unwrap().done);
            assert_eq!(data.board.summary.done, 2);
        })
        .unwrap();
    visual.run_until_parked();
    assert_eq!(lane_of(window, &mut visual, "1"), Some(0));
    window
        .update(&mut visual, |board, _, _| {
            let toast = board.toast.as_ref().expect("a note says why");
            assert!(
                toast.text.starts_with("Moving the card failed."),
                "{}",
                toast.text
            );
            assert_eq!(board.data.as_ref().unwrap().board.summary.done, 1);
            assert_eq!(board.pending, 0);
        })
        .unwrap();
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("sprint-toast").is_some());
}

#[gpui::test]
fn backlog_cards_come_in_and_go_back_when_monday_refuses(cx: &mut TestAppContext) {
    let seeded = seed();
    let (window, mut visual) = open(cx);
    show(window, &mut visual, &seeded, Some(seeded.project_dir()));
    click(&mut visual, "sprint-backlog-toggle");
    window
        .update(&mut visual, |board, _, cx| {
            assert!(board.prefs.backlog);
            let backlog = board.backlog.as_ref().expect("the backlog loads");
            assert_eq!(backlog.len(), 1);
            board.move_from_backlog("5", 1, None, cx);
            assert!(board.backlog.as_ref().unwrap().is_empty());
            let card = board.data.as_ref().unwrap().board.card("5").unwrap();
            assert_eq!(card.status.as_ref().unwrap().label, "Working on it");
        })
        .unwrap();
    visual.run_until_parked();
    window
        .update(&mut visual, |board, _, cx| {
            assert!(board.data.as_ref().unwrap().board.card("5").is_none());
            assert_eq!(board.backlog.as_ref().unwrap()[0].id, "5");
            // And a board card to the backlog, back on the board after.
            board.move_to_backlog("2", cx);
            assert_eq!(board.backlog.as_ref().unwrap()[0].id, "2");
        })
        .unwrap();
    visual.run_until_parked();
    assert_eq!(lane_of(window, &mut visual, "2"), Some(1));
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("sprint-backlog").is_some());
    assert!(visual.debug_bounds("sprint-card-5").is_some());
}

#[gpui::test]
fn filters_keep_mine_matches_and_people(cx: &mut TestAppContext) {
    let seeded = seed();
    let (window, mut visual) = open(cx);
    show(window, &mut visual, &seeded, Some(seeded.project_dir()));
    click(&mut visual, "sprint-mine");
    let shown = |window: WindowHandle<SprintBoardView>, visual: &mut VisualTestContext| {
        window
            .update(visual, |board, _, _| board.visible_columns().concat())
            .unwrap()
    };
    assert_eq!(shown(window, &mut visual), ["1", "3"]);
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("sprint-card-2").is_none());
    click(&mut visual, "sprint-mine");
    window
        .update(&mut visual, |board, _, cx| {
            board
                .inputs
                .search
                .update(cx, |input, cx| input.set_text("export".into(), cx));
        })
        .unwrap();
    visual.run_until_parked();
    assert_eq!(shown(window, &mut visual), ["2"]);
    window
        .update(&mut visual, |board, _, cx| {
            board
                .inputs
                .search
                .update(cx, |input, cx| input.set_text(String::new(), cx));
        })
        .unwrap();
    visual.run_until_parked();
    // The facepile's first face is the busiest person.
    click(&mut visual, "sprint-person-0");
    assert_eq!(shown(window, &mut visual), ["1", "3"]);
    // Swimlanes by assignee draw a band per person.
    click(&mut visual, "sprint-person-0");
    click(&mut visual, "sprint-swimlane-assignee");
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("sprint-swimlane-0").is_some());
    assert!(visual.debug_bounds("sprint-swimlane-1").is_some());
}

#[gpui::test]
fn the_switcher_lists_sprints_and_shows_the_one_picked(cx: &mut TestAppContext) {
    let seeded = seed();
    let (window, mut visual) = open(cx);
    show(window, &mut visual, &seeded, Some(seeded.project_dir()));
    click(&mut visual, "sprint-switcher");
    assert!(visual.debug_bounds("sprint-menu").is_some());
    assert!(visual.debug_bounds("sprint-menu-201").is_some());
    click(&mut visual, "sprint-menu-200");
    window
        .update(&mut visual, |board, _, _| {
            assert!(board.menu.is_none());
            let data = board.data.as_ref().unwrap();
            assert!(
                data.board
                    .sprint
                    .as_ref()
                    .unwrap()
                    .name
                    .starts_with("Sprint 14")
            );
            assert!(data.board.card("4").is_some());
            assert_eq!(data.sprints.len(), 2);
        })
        .unwrap();
}

#[gpui::test]
fn the_drawer_opens_on_click_and_start_hands_the_card_over(cx: &mut TestAppContext) {
    let seeded = seed();
    let (window, mut visual) = open(cx);
    show(window, &mut visual, &seeded, Some(seeded.project_dir()));
    let started = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = started.clone();
    window
        .update(&mut visual, |_, _, cx| {
            let me = cx.entity();
            cx.subscribe(&me, move |_, _, event: &Event, _| {
                if let Event::StartCard { item_id, board_id } = event {
                    seen.borrow_mut().push((item_id.clone(), board_id.clone()));
                }
            })
            .detach();
        })
        .unwrap();
    click(&mut visual, "sprint-card-1");
    assert!(visual.debug_bounds("sprint-detail").is_some());
    assert!(visual.debug_bounds("sprint-detail-status").is_some());
    assert!(visual.debug_bounds("sprint-detail-status-note").is_some());
    click(&mut visual, "sprint-detail-start");
    assert_eq!(*started.borrow(), [("1".to_owned(), "201".to_owned())]);
    // Arrow keys move the selection; Escape closes the drawer.
    visual.simulate_keystrokes("escape");
    window
        .update(&mut visual, |board, _, _| {
            assert!(board.detail.is_none());
            assert_eq!(board.selected.as_deref(), Some("1"));
        })
        .unwrap();
    visual.simulate_keystrokes("right");
    window
        .update(&mut visual, |board, _, _| {
            assert_eq!(board.selected.as_deref(), Some("2"))
        })
        .unwrap();
}

#[gpui::test]
fn a_status_picked_in_the_drawer_moves_the_card_and_comes_back_when_monday_refuses(
    cx: &mut TestAppContext,
) {
    let seeded = seed();
    let (window, mut visual) = open(cx);
    show(window, &mut visual, &seeded, Some(seeded.project_dir()));
    click(&mut visual, "sprint-card-1");
    click(&mut visual, "sprint-detail-status");
    assert!(visual.debug_bounds("sprint-menu").is_some());
    // The drawer's statuses are the lanes, in the order shown.
    click(&mut visual, "sprint-menu-lane:1");
    // No token in tests: the write fails, the card goes back with a note.
    assert_eq!(lane_of(window, &mut visual, "1"), Some(0));
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("sprint-toast").is_some());
    assert!(visual.debug_bounds("sprint-detail").is_some());
}

#[gpui::test]
fn a_project_without_a_binding_picks_a_board_and_keeps_it(cx: &mut TestAppContext) {
    let seeded = seed();
    let loose = tempfile::tempdir().unwrap();
    let (window, mut visual) = open(cx);
    show(
        window,
        &mut visual,
        &seeded,
        Some(loose.path().to_path_buf()),
    );
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("sprint-board-picker").is_some());
    assert!(visual.debug_bounds("sprint-pick-201").is_some());
    click(&mut visual, "sprint-pick-201");
    window
        .update(&mut visual, |board, _, _| {
            let key = loose.path().to_string_lossy().into_owned();
            assert_eq!(board.prefs.boards[&key].id, "201");
            assert!(!board.bound);
            // Detected from the board names: both sprints, Sprint 15 active.
            let data = board.data.as_ref().expect("the picked board's sprint");
            assert!(
                data.board
                    .sprint
                    .as_ref()
                    .unwrap()
                    .name
                    .starts_with("Sprint 15")
            );
        })
        .unwrap();
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("sprint-change-board").is_some());
}

/// Board 201 with three monday views: "My work" (assigned to me), "Not
/// done" (status is not Done) and "This week" (a relative date, which
/// stays on monday.com).
fn seed_views(seeded: &Seeded) {
    use monocode_core::integrations::views::parse_views;
    let cache = Cache::new(&seeded.data_dir(), Provider::Monday);
    let mut snapshot = cache.board("201").unwrap();
    snapshot.schema.status_ids = vec![(
        "status".into(),
        vec![
            ("0".into(), "To do".into()),
            ("1".into(), "Working on it".into()),
            ("2".into(), "Done".into()),
        ],
    )];
    snapshot.schema.views = Some(parse_views(&serde_json::json!({ "views": [
        { "id": "11", "name": "My work", "type": "TableBoardView",
          "filter": { "rules": [ { "column_id": "person", "compare_value": ["assigned_to_me"], "operator": "any_of" } ] } },
        { "id": "12", "name": "Not done", "type": "KanbanBoardView",
          "filter": { "rules": [ { "column_id": "status", "compare_value": [2], "operator": "not_any_of" } ] } },
        { "id": "13", "name": "This week", "type": "TableBoardView",
          "filter": { "rules": [ { "column_id": "due", "compare_value": ["TODAY"], "operator": "within_the_next" } ] } },
        { "id": "14", "name": "Intake", "type": "FormBoardView", "settings_str": "{}" }
    ] })));
    cache.save_board(&snapshot).unwrap();
}

fn shown_cards(
    window: WindowHandle<SprintBoardView>,
    visual: &mut VisualTestContext,
) -> Vec<String> {
    window
        .update(visual, |board, _, _| board.visible_columns().concat())
        .unwrap()
}

fn lane_titles(
    window: WindowHandle<SprintBoardView>,
    visual: &mut VisualTestContext,
) -> Vec<String> {
    window
        .update(visual, |board, _, _| {
            let lanes = &board.data.as_ref().unwrap().board.lanes;
            (board.shown_lanes().into_iter())
                .map(|ix| lanes[ix].title().to_owned())
                .collect()
        })
        .unwrap()
}

#[gpui::test]
fn monday_views_filter_the_board_and_a_pinned_view_opens_by_default(cx: &mut TestAppContext) {
    let seeded = seed();
    seed_views(&seeded);
    let (window, mut visual) = open(cx);
    show(window, &mut visual, &seeded, Some(seeded.project_dir()));
    visual.refresh().unwrap();
    for selector in [
        "sprint-views",
        "sprint-view-all",
        "sprint-view-11",
        "sprint-view-13",
    ] {
        assert!(visual.debug_bounds(selector).is_some(), "{selector}");
    }
    assert!(
        visual.debug_bounds("sprint-view-14").is_none(),
        "a form shows no items"
    );
    assert_eq!(shown_cards(window, &mut visual), ["1", "2", "3"], "All");
    click(&mut visual, "sprint-view-11");
    assert_eq!(
        shown_cards(window, &mut visual),
        ["1", "3"],
        "assigned to me"
    );
    click(&mut visual, "sprint-view-12");
    assert_eq!(shown_cards(window, &mut visual), ["1", "2"], "not done");
    assert!(visual.debug_bounds("sprint-view-partial").is_none());
    click(&mut visual, "sprint-view-13");
    assert_eq!(shown_cards(window, &mut visual), ["1", "2", "3"]);
    assert!(
        visual.debug_bounds("sprint-view-partial").is_some(),
        "a rule left to monday.com is said"
    );
    // Pin "Not done" from its tab's menu.
    window
        .update(&mut visual, |board, _, cx| {
            board.open_menu_at(
                super::menus::Kind::View("12".into()),
                gpui::point(px(300.), px(120.)),
                cx,
            )
        })
        .unwrap();
    visual.run_until_parked();
    click(&mut visual, "sprint-menu-pin");
    let prefs = window
        .update(&mut visual, |board, _, _| board.prefs.clone())
        .unwrap();
    assert_eq!(prefs.pinned_views["201"].id, "12");
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("sprint-view-pinned").is_some());
    // Opened again with the saved choices, the board shows the pinned view.
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            cx.new(|cx| SprintBoardView::new(prefs.clone(), cx))
        })
        .unwrap()
    });
    let mut again = VisualTestContext::from_window(window.into(), cx);
    again.simulate_resize(gpui::size(px(1600.), px(1000.)));
    show(window, &mut again, &seeded, Some(seeded.project_dir()));
    window
        .update(&mut again, |board, _, _| {
            assert_eq!(board.shown_view(), Some("12"))
        })
        .unwrap();
    assert_eq!(shown_cards(window, &mut again), ["1", "2"]);
    // Unpinned, the board opens on All.
    window
        .update(&mut again, |board, _, cx| {
            board.toggle_pin("12", cx);
            assert!(board.prefs.pinned_views.is_empty());
            board.choose_view(None, cx);
        })
        .unwrap();
    assert_eq!(shown_cards(window, &mut again), ["1", "2", "3"]);
}

#[gpui::test]
fn lanes_reorder_hide_and_reset_and_the_order_is_saved(cx: &mut TestAppContext) {
    let seeded = seed();
    let (window, mut visual) = open(cx);
    show(window, &mut visual, &seeded, Some(seeded.project_dir()));
    assert_eq!(
        lane_titles(window, &mut visual),
        ["To do", "Working on it", "Done", "No status"]
    );
    // "Done" one step left from its menu.
    click(&mut visual, "sprint-lane-menu-2");
    click(&mut visual, "sprint-menu-left");
    assert_eq!(
        lane_titles(window, &mut visual),
        ["To do", "Done", "Working on it", "No status"]
    );
    // Arrow keys follow the order shown: Done holds card 3.
    window
        .update(&mut visual, |board, _, _| {
            assert_eq!(board.visible_columns()[1], ["3"]);
            let layout = &board.prefs.lanes["201"];
            assert_eq!(
                layout.order,
                ["To do", "Done", "Working on it", "No status"]
            );
        })
        .unwrap();
    // Hidden, then shown again from the strip after the lanes.
    click(&mut visual, "sprint-lane-menu-0");
    click(&mut visual, "sprint-menu-hide");
    assert_eq!(
        lane_titles(window, &mut visual),
        ["Done", "Working on it", "No status"]
    );
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("sprint-lane-0").is_none());
    click(&mut visual, "sprint-hidden-lanes");
    click(&mut visual, "sprint-menu-show:To do");
    assert_eq!(
        lane_titles(window, &mut visual),
        ["To do", "Done", "Working on it", "No status"]
    );
    // A drop of one lane header on another takes its place.
    window
        .update(&mut visual, |board, _, cx| {
            board.move_lane("No status", 0, cx)
        })
        .unwrap();
    assert_eq!(
        lane_titles(window, &mut visual),
        ["No status", "To do", "Done", "Working on it"]
    );
    // Back to monday's order, and nothing left saved.
    click(&mut visual, "sprint-lane-menu-1");
    click(&mut visual, "sprint-menu-reset");
    assert_eq!(
        lane_titles(window, &mut visual),
        ["To do", "Working on it", "Done", "No status"]
    );
    window
        .update(&mut visual, |board, _, _| {
            assert!(board.prefs.lanes.is_empty())
        })
        .unwrap();
}
