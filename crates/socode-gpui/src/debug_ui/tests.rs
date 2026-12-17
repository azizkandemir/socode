//! The debug interface against the core's scripted adapter, through a real
//! shell and real file editors: the gutter and the store, persistence, a
//! session from its first stop to its end with what each step shows, the
//! debuggee's terminal, an agent's session, and the hover wrapper.
use super::{
    breakpoints,
    evaluate_dialog::{DialogOutcome, EvaluateDialog, JsonState, ResultView},
    hover::DebugHover,
    model::{ConsoleRow, Control, Model, StackRow, Tone, VarKind, WatchRow},
    sessions, watches,
};
use crate::{
    code_editor::{
        self, Breakpoint as MarkState, DocumentInfo, GutterMarkKind, GutterSlot, Hover,
        HoverProvider, LineDecoration, LineStyle, Position,
    },
    code_shell::{context, dock, launch, rail, settings},
    file_editor::FileEditor,
    git_status::ProjectGit,
    popover::MenuItem,
    shell::Shell,
};
use gpui::{
    App, AppContext, Bounds, Entity, Focusable, Modifiers, MouseButton, Task, TestAppContext,
    VisualTestContext, WindowBounds, WindowHandle, WindowOptions, point, px, size,
};
use serde_json::{Value, json};
use socode_core::code::{
    dap::{
        Actor, Breakpoint, DebugRequest, ExceptionFilters, RequestKind, Session, SessionState,
        adapter::DEBUGPY,
        fake::{Peer, fake_listening},
    },
    services::services,
    spawn::Spawn,
};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::Duration,
};

/// An `evaluate` request the scripted adapter got: expression and context.
type EvaluateCall = (String, Option<String>);
/// The same with the frame it named: expression, frame and context.
type FramedEvaluateCall = (String, Option<i64>, Option<String>);

const PROJECT: &str = "/work/monocode";
const SOURCE: &str = "import os\n\n\ndef work(n, items):\n    total = 0\n    for item in items:\n        total += item\n    count = n\n    limit = n + 1\n    return total + n\n\nwork(1, [])\n";

/// What the scripted adapter does besides answering.
#[derive(Clone, Default)]
struct Plan {
    /// The file its one thread is in.
    app: PathBuf,
    /// Stop on line 10 as soon as the debuggee runs.
    stop_at_start: bool,
    /// Make that first stop the `SystemExit: 3` debugpy reports for `sys.exit(3)`.
    system_exit: bool,
    /// What its request for a terminal was answered with.
    terminal: Arc<Mutex<Option<Value>>>,
}

/// An adapter that behaves like debugpy with one thread in `plan.app`. A
/// step moves one line down; `continue` runs to the end.
fn python_like(peer: &mut Peer, plan: Plan) {
    let mut launch = None;
    let mut line = 10;
    let mut n = "1".to_owned();
    let app = plan.app.to_string_lossy().into_owned();
    while let Some(message) = peer.next() {
        if message["type"] != json!("request") {
            continue;
        }
        let arguments = &message["arguments"];
        match message["command"].as_str().unwrap_or_default() {
            "initialize" => peer.respond(
                &message,
                json!({
                    "supportsConfigurationDoneRequest": true,
                    "supportsConditionalBreakpoints": true,
                    "supportsSetVariable": true,
                    "supportsEvaluateForHovers": true,
                    "supportsTerminateRequest": true,
                    "supportsExceptionInfoRequest": true,
                }),
            ),
            "launch" => {
                if arguments["console"] == json!("integratedTerminal") {
                    peer.request(
                        "runInTerminal",
                        json!({
                            "kind": "integrated", "title": "Debuggee",
                            "cwd": plan.app.parent().unwrap(),
                            "args": ["/bin/sh", "-c", "echo from the terminal; sleep 30"],
                            "env": { "DEBUGGEE": "1" },
                        }),
                    );
                    *plan.terminal.lock().unwrap() = peer.next();
                }
                launch = Some(message.clone());
                peer.event("initialized", json!({}));
            }
            "setBreakpoints" => {
                let answers: Vec<Value> = (arguments["breakpoints"].as_array().unwrap().iter())
                    .map(|breakpoint| json!({ "verified": true, "line": breakpoint["line"] }))
                    .collect();
                peer.respond(&message, json!({ "breakpoints": answers }));
            }
            "configurationDone" => {
                peer.respond(&message, json!({}));
                peer.respond(launch.as_ref().unwrap(), json!({}));
                peer.event(
                    "output",
                    json!({ "category": "stdout", "output": "hello\n" }),
                );
                if plan.system_exit {
                    peer.event(
                        "stopped",
                        json!({ "reason": "exception", "threadId": 1, "text": "SystemExit" }),
                    );
                } else if plan.stop_at_start {
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
            }
            "threads" => peer.respond(
                &message,
                json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
            ),
            "stackTrace" => peer.respond(
                &message,
                json!({ "stackFrames": [
                    { "id": 1000 + line, "name": "work", "line": line, "column": 1,
                      "source": { "path": app } },
                    { "id": 1, "name": "<module>", "line": 12, "column": 1,
                      "source": { "path": app } },
                    { "id": 2, "name": "run", "line": 5, "column": 1,
                      "source": { "path": "/lib/runpy.py", "presentationHint": "deemphasize" } },
                ] }),
            ),
            "scopes" => peer.respond(
                &message,
                json!({ "scopes": [
                    { "name": "Locals", "variablesReference": 10, "expensive": false },
                    { "name": "Globals", "variablesReference": 11, "expensive": true },
                ] }),
            ),
            "variables" => {
                let variables = match arguments["variablesReference"].as_i64().unwrap() {
                    10 => json!([
                        { "name": "n", "value": n, "type": "int", "variablesReference": 0 },
                        { "name": "items", "value": "[0, 1, 2, ...]", "type": "list",
                          "variablesReference": 12, "indexedVariables": 250 },
                    ]),
                    12 => (0..250)
                        .map(|index| {
                            json!({ "name": index.to_string(), "value": index.to_string(),
                                    "variablesReference": 0 })
                        })
                        .collect(),
                    11 => json!([{ "name": "os", "value": "<module 'os'>",
                                   "variablesReference": 0 }]),
                    _ => json!([]),
                };
                peer.respond(&message, json!({ "variables": variables }));
            }
            "exceptionInfo" => peer.respond(
                &message,
                json!({ "exceptionId": "SystemExit", "description": "3" }),
            ),
            "evaluate" => {
                let expression = arguments["expression"].as_str().unwrap();
                let result = match expression {
                    "n" => n.clone(),
                    other => format!("<{other}>"),
                };
                peer.respond(
                    &message,
                    json!({ "result": result, "type": "int", "variablesReference": 0 }),
                );
            }
            "setVariable" => {
                n = arguments["value"].as_str().unwrap().to_owned();
                peer.respond(&message, json!({ "value": n }));
            }
            "next" | "stepIn" | "stepOut" => {
                peer.respond(&message, json!({}));
                line += 1;
                peer.event("stopped", json!({ "reason": "step", "threadId": 1 }));
            }
            "pause" => {
                peer.respond(&message, json!({}));
                peer.event("stopped", json!({ "reason": "pause", "threadId": 1 }));
            }
            "continue" => {
                peer.respond(&message, json!({}));
                let code = if plan.system_exit { 3 } else { 0 };
                peer.event("exited", json!({ "exitCode": code }));
                peer.event("terminated", json!({}));
            }
            "terminate" => {
                peer.respond(&message, json!({}));
                peer.event("terminated", json!({}));
            }
            "disconnect" => {
                peer.respond(&message, json!({}));
                break;
            }
            _ => peer.respond(&message, json!({})),
        }
    }
}

/// Lets real time pass until `done`: the adapter answers on its own thread.
fn wait(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..1000 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}

/// Runs `f` outside the window's own update, as a task of the feature runs.
fn app<R>(cx: &mut VisualTestContext, f: impl FnOnce(&mut App) -> R) -> R {
    let cx: &mut TestAppContext = cx;
    cx.update(f)
}

fn bind(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::input::bind(cx);
        crate::file_editor::bind(cx);
        crate::popover::bind(cx);
        super::init(cx);
    });
}

/// A shell with the debug interface installed, and the agent session of
/// its project in front.
fn shell(cx: &mut TestAppContext) -> (WindowHandle<Shell>, VisualTestContext, i64) {
    bind(cx);
    let (window, _, session) = Shell::test_window(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let visual = VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    (window, visual, session)
}

fn app_file() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.py");
    std::fs::write(&path, SOURCE).unwrap();
    (dir, path)
}

fn start(plan: Plan, origin: Actor, console: &str) -> (Arc<Session>, JoinHandle<()>) {
    let mut arguments = serde_json::Map::new();
    arguments.insert("console".into(), json!(console));
    // Told apart from the sessions of other tests, which share the manager.
    arguments.insert("program".into(), json!(plan.app));
    let request = DebugRequest {
        adapter: DEBUGPY,
        kind: RequestKind::Launch,
        label: "app.py".into(),
        cwd: PROJECT.into(),
        arguments,
    };
    services()
        .dap()
        .start_scripted(request, origin, move |peer| python_like(peer, plan))
        .unwrap()
}

/// Ends the session for the manager the tests share. The script's thread
/// is not joined: it reads until the last holder of the session lets go,
/// and the model shown in the tab is one of them.
fn finish(session: &Arc<Session>, script: JoinHandle<()>) {
    services().dap().remove(session.id());
    drop(script);
}

fn model_of(session: &Arc<Session>, cx: &mut VisualTestContext) -> Option<Entity<Model>> {
    cx.update(|_, cx| {
        let models = sessions::debugger(cx)?.read(cx).models();
        (models.into_iter()).find(|model| model.read(cx).root().id() == session.id())
    })
}

fn stopped_on(session: &Arc<Session>, line: u32) -> bool {
    session.state().stop().and_then(|stop| stop.line) == Some(line)
}

fn decorations(path: &Path, cx: &mut VisualTestContext) -> Vec<LineDecoration> {
    cx.update(|_, cx| code_editor::hub(cx).read(cx).line_decorations(path))
}

fn mark_rows(path: &Path, cx: &mut App) -> Vec<(usize, GutterMarkKind)> {
    let hub = code_editor::hub(cx);
    let marks = hub.read(cx).gutter_marks(path, GutterSlot::Breakpoint);
    marks.iter().map(|mark| (mark.row, mark.kind)).collect()
}

fn lines(path: &Path) -> Vec<u32> {
    let breakpoints = breakpoints::store().in_file(path);
    breakpoints
        .iter()
        .map(|breakpoint| breakpoint.line)
        .collect()
}

#[gpui::test]
fn the_gutter_edits_the_store_and_an_edit_above_moves_the_breakpoint(cx: &mut TestAppContext) {
    bind(cx);
    let (dir, path) = app_file();
    let (file, root) = (
        path.to_string_lossy().into_owned(),
        dir.path().to_string_lossy().into_owned(),
    );
    let window = cx.update(|cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)),
                    size(px(700.), px(400.)),
                ))),
                ..Default::default()
            },
            |window, cx| {
                let git = cx.new(|cx| ProjectGit::new(root, cx));
                let view = cx.new(|cx| FileEditor::new(file, git, cx));
                window.focus(&view.focus_handle(cx), cx);
                view
            },
        )
        .unwrap()
    });
    let visual = &mut VisualTestContext::from_window(window.into(), cx);
    let center = |row: usize, cx: &mut VisualTestContext| {
        window
            .update(cx, |view, _, cx| {
                (view.input.read(cx)).gutter_slot_center(GutterSlot::Breakpoint, row)
            })
            .unwrap()
    };
    // A Python file has the breakpoint column once it has loaded.
    wait(visual, "the file to load", |cx| center(4, cx).is_some());

    let fifth = center(4, visual).unwrap();
    visual.simulate_click(fifth, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(lines(&path), [5]);
    let enabled = GutterMarkKind::Breakpoint(MarkState::Enabled);
    visual.update(|_, cx| assert_eq!(mark_rows(&path, cx), [(4, enabled)]));

    // A breakpoint set elsewhere (an agent's, over MCP) is drawn as well.
    breakpoints::store().set(&path, Breakpoint::at(9).with_condition("n > 1"));
    visual.run_until_parked();
    let conditional = GutterMarkKind::Breakpoint(MarkState::Conditional);
    visual.update(|_, cx| assert_eq!(mark_rows(&path, cx), [(4, enabled), (8, conditional)]));
    window
        .update(visual, |view, _, cx| {
            let input = view.input.read(cx);
            assert_eq!(input.gutter_marks(GutterSlot::Breakpoint).len(), 2);
        })
        .unwrap();

    // Two lines typed above both: they stay on their statements.
    window
        .update(visual, |view, _, cx| {
            view.input.update(cx, |input, cx| {
                input.replace_bytes(0..0, "# one\n# two\n", 12, cx)
            })
        })
        .unwrap();
    visual.run_until_parked();
    assert_eq!(lines(&path), [7, 11]);
    assert_eq!(
        breakpoints::store().in_file(&path)[1].condition.as_deref(),
        Some("n > 1")
    );
    visual.update(|_, cx| assert_eq!(mark_rows(&path, cx), [(6, enabled), (10, conditional)]));
    // The store's echo of that move does not redraw older rows over an
    // edit made meanwhile.
    window
        .update(visual, |view, _, cx| {
            view.input
                .update(cx, |input, cx| input.replace_bytes(0..6, "", 0, cx));
            let input = view.input.read(cx);
            assert_eq!(input.gutter_marks(GutterSlot::Breakpoint)[0].row, 5);
        })
        .unwrap();
    visual.run_until_parked();
    assert_eq!(lines(&path), [6, 10]);
    // A breakpoint an agent added whose change is not drawn yet survives a
    // line typed above, and the ones that moved keep their conditions.
    breakpoints::store().set(&path, Breakpoint::at(20));
    window
        .update(visual, |view, _, cx| {
            view.input
                .update(cx, |input, cx| input.replace_bytes(0..0, "# new\n", 6, cx))
        })
        .unwrap();
    visual.run_until_parked();
    let kept = lines(&path);
    assert!(kept.contains(&7) && kept.contains(&11), "{kept:?}");
    assert!(kept.iter().any(|line| *line >= 20), "{kept:?}");
    assert_eq!(kept.len(), 3);
    assert_eq!(
        breakpoints::store().in_file(&path)[1].condition.as_deref(),
        Some("n > 1")
    );
    visual.update(|_, cx| assert_eq!(mark_rows(&path, cx).len(), 3));
    window
        .update(visual, |view, _, cx| {
            view.input
                .update(cx, |input, cx| input.replace_bytes(0..6, "", 0, cx))
        })
        .unwrap();
    visual.run_until_parked();
    for line in lines(&path).into_iter().filter(|line| *line > 12) {
        breakpoints::store().remove(&path, line);
    }
    visual.run_until_parked();
    assert_eq!(lines(&path), [6, 10]);

    // A right press opens the breakpoint's form; a left press removes it.
    let first = center(5, visual).unwrap();
    visual.simulate_mouse_down(first, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(first, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    window
        .update(visual, |view, _, cx| {
            assert!(view.input.read(cx).gutter_menu_open())
        })
        .unwrap();
    assert!(visual.debug_bounds("breakpoint-form").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    window
        .update(visual, |view, _, cx| {
            assert!(!view.input.read(cx).gutter_menu_open())
        })
        .unwrap();
    // What that menu holds: the form's texts and the rows act on the store.
    visual.update(|window, cx| {
        let menu = breakpoints::menu(&path, 6, cx);
        let MenuItem::Custom(form, _) = &menu.items[0] else {
            panic!("the form leads the menu");
        };
        let form = form.clone().downcast::<breakpoints::Form>().unwrap();
        form.update(cx, |form, cx| form.set_condition("x > 2", cx));
        (menu.on_pick)("toggle", window, cx);
    });
    visual.run_until_parked();
    let edited = breakpoints::store().in_file(&path)[0].clone();
    assert_eq!(edited.condition.as_deref(), Some("x > 2"));
    assert!(!edited.enabled);
    let disabled = GutterMarkKind::Breakpoint(MarkState::Disabled);
    visual.update(|_, cx| assert_eq!(mark_rows(&path, cx)[0], (5, disabled)));
    let first = center(5, visual).unwrap();
    visual.simulate_click(first, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(lines(&path), [10]);
    breakpoints::store().clear(Some(&path));
}

#[gpui::test]
fn breakpoints_are_saved_with_the_project_and_loaded_again(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let path = PathBuf::from(format!("{PROJECT}/saved_{}.py", std::process::id()));
    let mut detailed = Breakpoint::at(4).with_condition("n == 2");
    detailed.enabled = false;
    breakpoints::store().set(&path, detailed);
    breakpoints::store().toggle(&path, 9);
    visual.run_until_parked();
    app(visual, breakpoints::persist_now);
    let saved = visual
        .update(|_, cx| settings::value(PROJECT, breakpoints::PAGE, cx))
        .expect("the project's breakpoints are saved");
    assert_eq!(
        saved["files"][path.to_string_lossy().as_ref()],
        json!([
            { "line": 4, "enabled": false, "condition": "n == 2" },
            { "line": 9, "enabled": true },
        ])
    );

    // A restart: the store is empty until the project's value is loaded.
    breakpoints::store().clear(Some(&path));
    assert!(lines(&path).is_empty());
    visual.update(|_, cx| breakpoints::restore(PROJECT, cx));
    assert_eq!(lines(&path), [4, 9]);
    assert!(!breakpoints::store().in_file(&path)[0].enabled);

    // Removing the last one forgets the saved value's entry for the file.
    breakpoints::store().clear(Some(&path));
    visual.run_until_parked();
    app(visual, breakpoints::persist_now);
    let saved = visual.update(|_, cx| settings::value(PROJECT, breakpoints::PAGE, cx));
    let listed =
        saved.and_then(|saved| saved["files"].get(path.to_string_lossy().as_ref()).cloned());
    assert_eq!(listed, None);
}

struct Docs;
impl HoverProvider for Docs {
    fn hover(&self, _: Position, _: &mut App) -> Task<Option<Hover>> {
        Task::ready(Some(Hover {
            range: None,
            markdown: "What the language server says.".into(),
        }))
    }
}

fn hover_at(needle: &str, path: &Path, cx: &mut VisualTestContext) -> Option<Hover> {
    let provider = DebugHover {
        inner: Some(Rc::new(Docs)),
    };
    let at = Position {
        doc: Rc::new(DocumentInfo::new(path, PROJECT)),
        text: SOURCE.into(),
        offset: SOURCE.find(needle).unwrap() + needle.len() - 1,
        version: 1,
    };
    let answer: Rc<RefCell<Option<Option<Hover>>>> = Rc::default();
    let slot = answer.clone();
    cx.update(|_, cx| {
        let asked = provider.hover(at, cx);
        cx.spawn(async move |_| *slot.borrow_mut() = Some(asked.await))
            .detach();
    });
    wait(cx, "the hover", |_| answer.borrow().is_some());
    answer.take().flatten()
}

#[gpui::test]
fn a_session_is_shown_from_its_first_stop_to_its_end(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let plan = Plan {
        app: path.clone(),
        stop_at_start: true,
        ..Plan::default()
    };
    let (session, script) = start(plan, Actor::User, "internalConsole");
    wait(visual, "the first stop", |_| stopped_on(&session, 10));
    wait(visual, "the session's tab", |cx| {
        model_of(&session, cx)
            .is_some_and(|model| model.read_with(cx, |model, _| model.tab.is_some()))
    });
    let model = model_of(&session, visual).unwrap();

    // The tab is in front, titled with the program and its state.
    wait(visual, "the tab to be drawn", |cx| {
        cx.debug_bounds("debug-tab").is_some()
    });
    assert!(visual.debug_bounds("debug-controls").is_some());
    assert!(visual.debug_bounds("debug-continue").is_some());
    model.read_with(visual, |model, _| {
        assert_eq!(model.title(), "app.py · paused")
    });

    // The line it stopped on carries the arrow, and its file was opened.
    let execution = LineDecoration {
        row: 9,
        style: LineStyle::Execution,
        arrow: true,
    };
    assert_eq!(decorations(&path, visual), [execution]);
    wait(visual, "the file to open at the stop", |cx| {
        cx.update(|_, cx| code_editor::hub(cx).read(cx).document(&path).is_some())
    });
    let focused = visual.update(|_, cx| context::focused_file(cx));
    assert_eq!(
        focused.map(|file| PathBuf::from(file.path)),
        Some(path.clone())
    );

    // The stack, with the library frame dimmed and the top frame selected.
    model.read_with(visual, |model, _| {
        let frames: Vec<(String, bool, bool)> = (model.stack_rows.iter())
            .filter_map(|row| match row {
                StackRow::Frame {
                    frame,
                    selected,
                    dim,
                    ..
                } => Some((frame.name.clone(), *selected, *dim)),
                _ => None,
            })
            .collect();
        assert_eq!(frames.len(), 3);
        assert_eq!((frames[0].0.as_str(), frames[0].1), ("work", true));
        assert_eq!(frames[2], ("run".to_owned(), false, true));
    });

    // The variables of the frame: the cheap scope open, the costly one closed.
    let names = |model: &Model| -> Vec<(usize, String, String)> {
        (model.var_rows.iter())
            .map(|row| (row.depth, row.name.to_string(), row.value.to_string()))
            .collect()
    };
    wait(visual, "the locals", |cx| {
        model.read_with(cx, |model, _| model.var_rows.len() == 4)
    });
    model.read_with(visual, |model, _| {
        assert_eq!(
            names(model),
            [
                (0, "Locals".to_owned(), String::new()),
                (1, "n".to_owned(), "1".to_owned()),
                (1, "items".to_owned(), "[0, 1, 2, ...]".to_owned()),
                (0, "Globals".to_owned(), String::new()),
            ]
        );
        assert!(model.var_rows[2].expandable && !model.var_rows[3].expanded);
    });
    // The values are written after the lines that name them.
    wait(visual, "the inline values", |cx| {
        cx.update(|_, cx| !code_editor::hub(cx).read(cx).inline_notes(&path).is_empty())
    });
    visual.update(|_, cx| {
        let notes = code_editor::hub(cx).read(cx).inline_notes(&path);
        assert_eq!(notes[0].row, 3);
        assert!(
            notes[0].text.starts_with("n = 1, items = "),
            "{}",
            notes[0].text
        );
        assert!(notes.iter().all(|note| note.row <= 9));
    });

    // A large list opens a page at a time.
    let items = model.read_with(visual, |model, _| model.var_rows[2].path.clone());
    model.update(visual, |model, cx| model.toggle(&items, cx));
    wait(visual, "the first page", |cx| {
        model.read_with(cx, |model, _| model.var_rows.len() == 105)
    });
    model.read_with(visual, |model, _| {
        assert_eq!(model.var_rows[3].name.as_ref(), "0");
        assert_eq!(model.var_rows[102].name.as_ref(), "99");
        assert_eq!(model.var_rows[103].kind, VarKind::More);
        assert_eq!(model.var_rows[103].name.as_ref(), "Show more (100 of 250)");
    });
    model.update(visual, |model, cx| model.show_more(&items, cx));
    wait(visual, "the second page", |cx| {
        model.read_with(cx, |model, _| model.var_rows.len() == 205)
    });
    model.update(visual, |model, cx| model.toggle(&items, cx));

    // The console has what the program printed, and evaluates in the frame.
    model.update(visual, |model, cx| model.evaluate("n + 1".into(), cx));
    wait(visual, "the evaluation", |cx| {
        model.read_with(cx, |model, _| {
            model
                .console
                .last()
                .is_some_and(|line| line.tone == Tone::Result)
        })
    });
    model.read_with(visual, |model, _| {
        let shown: Vec<(Tone, &str)> = (model.console.iter())
            .map(|line| (line.tone, line.text.as_ref()))
            .collect();
        assert_eq!(
            shown,
            [
                (Tone::Stdout, "hello"),
                // Where it stopped, between what it printed and what came after.
                (Tone::Pause, "app.py:10"),
                (Tone::Input, "n + 1"),
                (Tone::Result, "<n + 1>")
            ]
        );
        assert_eq!(model.history, ["n + 1"]);
    });

    // Changing a variable shows its new value.
    model.update(visual, |model, cx| {
        model.set_variable(10, "n".into(), "5".into(), cx)
    });
    wait(visual, "the new value", |cx| {
        model.read_with(cx, |model, _| {
            names(model).get(1).is_some_and(|row| row.2 == "5")
        })
    });

    // While paused, a hover leads with the value and keeps the server's text.
    let hover = hover_at("return total + n", &path, visual).unwrap();
    assert!(
        hover.markdown.starts_with("```python\nn = 5\n```"),
        "{}",
        hover.markdown
    );
    assert!(hover.markdown.ends_with("What the language server says."));
    assert_eq!(hover.range.map(|range| &SOURCE[range]), Some("n"));
    // A keyword has no value: the wrapped provider answers alone.
    let plain = hover_at("return", &path, visual).unwrap();
    assert_eq!(plain.markdown, "What the language server says.");

    // A step moves the arrow.
    assert!(visual.update(|_, cx| sessions::act(Control::StepOver, cx)));
    wait(visual, "the step", |_| stopped_on(&session, 11));
    wait(visual, "the arrow to move", |cx| {
        decorations(&path, cx)
            == [LineDecoration {
                row: 10,
                ..execution
            }]
    });
    // Selecting the caller marks its line as the frame being read.
    model.update(visual, |model, cx| {
        model.select_frame(session.id(), 1, 1, cx)
    });
    assert_eq!(
        decorations(&path, visual),
        [
            LineDecoration {
                row: 10,
                ..execution
            },
            LineDecoration {
                row: 11,
                style: LineStyle::Frame,
                arrow: true
            },
        ]
    );

    // F5 continues; the program runs to its end and nothing stays marked.
    visual.simulate_keystrokes("f5");
    wait(visual, "the end", |_| session.state().is_terminated());
    wait(visual, "the marks to go", |cx| {
        decorations(&path, cx).is_empty()
    });
    visual.update(|_, cx| {
        assert!(code_editor::hub(cx).read(cx).inline_notes(&path).is_empty());
        assert!(!sessions::act(Control::StepOver, cx), "nothing to step");
    });
    model.read_with(visual, |model, _| {
        assert_eq!(model.title(), "app.py · ended");
        assert!(model.stack_rows.is_empty() && model.var_rows.is_empty());
        let last = model.console.last().unwrap();
        assert_eq!(last.text.as_ref(), "The program ended with exit code 0.");
    });
    assert_eq!(
        hover_at("return total + n", &path, visual)
            .unwrap()
            .markdown,
        "What the language server says."
    );
    finish(&session, script);
}

#[gpui::test]
fn the_debuggee_is_started_in_a_terminal_tab_and_ends_with_the_debug_tab(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let plan = Plan {
        app: path,
        ..Plan::default()
    };
    let answered = plan.terminal.clone();
    let (session, script) = start(plan, Actor::User, "integratedTerminal");
    wait(visual, "the terminal's answer", |_| {
        answered.lock().unwrap().is_some()
    });
    let answer = answered.lock().unwrap().clone().unwrap();
    assert_eq!(answer["success"], json!(true), "{answer}");
    let pid = answer["body"]["processId"].as_u64().expect("a process id");
    wait(visual, "the debuggee to run", |_| {
        session.state() == SessionState::Running
    });
    let model = model_of(&session, visual).unwrap();
    let run = model
        .read_with(visual, |model, _| model.terminal())
        .unwrap();
    run.read_with(visual, |run, _| {
        assert!(run.state().running());
        assert_eq!(run.pid().map(u64::from), Some(pid));
    });
    // What the program writes to its terminal is in the tab's console too.
    wait(visual, "the program's output in the console", |cx| {
        model.read_with(cx, |model, _| {
            // The rows the tab draws, not only the lines behind them.
            model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::Line(line)
                    if line.tone == Tone::Stdout && line.text.as_ref() == "from the terminal")
            })
        })
    });

    // Closing the debug tab ends the session and the program in the terminal.
    wait(visual, "the tab", |cx| {
        model.read_with(cx, |model, _| model.tab.is_some())
    });
    let tab = model
        .read_with(visual, |model, _| model.tab.clone())
        .unwrap();
    visual.update(|window, cx| tab.close(window, cx));
    wait(visual, "the debuggee to stop", |cx| {
        !run.read_with(cx, |run, _| run.state().running())
    });
    wait(visual, "the session to end", |_| {
        session.state().is_terminated()
    });
    assert!(model_of(&session, visual).is_none());
    drop(script);
}

#[gpui::test]
fn a_program_that_is_not_python_gets_a_plain_notice(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let checkout = context::Checkout {
        project: PROJECT.into(),
        folder: PROJECT.into(),
    };
    let spawn = Spawn {
        label: "dev server".into(),
        command: "node".into(),
        args: vec!["server.js".into()],
        ..Spawn::default()
    };
    // The run feature's Debug action reaches the launcher installed here.
    let outcome = visual
        .update(|window, cx| launch::debug(spawn, checkout, window, cx))
        .expect("a debugger is installed");
    visual.run_until_parked();
    assert!(outcome.try_recv().is_ok_and(|result| result.is_err()));
    assert!(visual.debug_bounds("debug-start-notice").is_some());
    assert!(visual.debug_bounds("debug-copy-command").is_none());
    let tab = visual.update(|_, cx| dock::find_tab(PROJECT, "debug-notice", cx));
    assert!(tab.is_some());
}

#[gpui::test]
fn an_agents_session_is_shown_quietly_until_the_user_takes_over(cx: &mut TestAppContext) {
    let (_window, mut visual, agent) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let plan = Plan {
        app: path.clone(),
        ..Plan::default()
    };
    let (session, script) = start(plan, Actor::Agent(agent.to_string()), "internalConsole");
    wait(visual, "the agent's tab", |cx| {
        model_of(&session, cx)
            .is_some_and(|model| model.read_with(cx, |model, _| model.tab.is_some()))
    });
    let model = model_of(&session, visual).unwrap();
    wait(visual, "the program to run", |_| {
        session.state() == SessionState::Running
    });
    visual.run_until_parked();
    // The tab is there, but the dock was not raised for it.
    assert!(visual.debug_bounds("debug-tab").is_none());
    let label = visual
        .update(|_, cx| rail::session_label(agent, cx))
        .unwrap();
    model.read_with(visual, |model, _| {
        assert_eq!(model.driven_by(), Some(label.clone()));
        assert!(!model.user_drives());
    });
    wait(visual, "the rail status", |cx| {
        cx.update(|_, cx| rail::status(agent, cx).as_deref() == Some("debugging"))
    });

    // The agent pauses it, as its tools would.
    session.threads().unwrap();
    session.pause(None);
    wait(visual, "the pause", |_| stopped_on(&session, 10));
    wait(visual, "the rail to say where", |cx| {
        cx.update(|_, cx| rail::status(agent, cx).as_deref() == Some("paused at app.py:10"))
    });
    model.read_with(visual, |model, _| {
        // The user's step controls are off; Stop is not.
        for control in [
            Control::Continue,
            Control::StepOver,
            Control::StepInto,
            Control::Restart,
        ] {
            assert!(!model.can(control), "{control:?}");
        }
        assert!(model.can(Control::Stop));
    });
    visual.update(|_, cx| assert!(!sessions::act(Control::StepOver, cx)));
    // Its project is in front, so the stop brought the tab up with the
    // Take over button in the dock's header.
    wait(visual, "the tab to show", |cx| {
        cx.debug_bounds("debug-take-over").is_some()
    });
    assert!(visual.debug_bounds("debug-driver").is_some());

    model.update(visual, |model, cx| model.take_over(cx));
    visual.run_until_parked();
    assert_eq!(session.driver(), Actor::User);
    model.read_with(visual, |model, _| {
        assert!(model.user_drives() && model.driven_by().is_none());
        assert!(model.can(Control::StepOver));
    });
    visual.update(|_, cx| assert_eq!(rail::status(agent, cx), None));
    assert!(visual.debug_bounds("debug-take-over").is_none());
    assert!(visual.update(|_, cx| sessions::act(Control::StepOver, cx)));
    wait(visual, "the user's step", |_| stopped_on(&session, 11));
    finish(&session, script);
}

#[gpui::test]
fn a_stop_on_system_exit_is_the_program_ending_unless_raised_is_on(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let plan = Plan {
        app: path,
        system_exit: true,
        ..Plan::default()
    };
    let (session, script) = start(plan.clone(), Actor::User, "internalConsole");
    // Nobody presses anything: the stop is passed over.
    wait(visual, "the program to end", |_| {
        session.state().is_terminated()
    });
    assert_eq!(
        session.state(),
        SessionState::Terminated { exit_code: Some(3) }
    );
    let model = model_of(&session, visual).unwrap();
    model.read_with(visual, |model, _| assert_eq!(model.notice, None));
    finish(&session, script);

    // With "raised" on, the user asked to see every exception.
    breakpoints::store().set_exceptions(ExceptionFilters {
        raised: true,
        uncaught: true,
    });
    let (session, script) = start(plan, Actor::User, "internalConsole");
    wait(visual, "the stop", |_| session.state().stop().is_some());
    visual.run_until_parked();
    std::thread::sleep(Duration::from_millis(50));
    visual.run_until_parked();
    assert!(session.state().stop().is_some(), "it stays paused");
    // The same program again takes the tab its last run left.
    let again = model_of(&session, visual).unwrap();
    assert_eq!(again.entity_id(), model.entity_id());
    again.read_with(visual, |model, _| {
        assert_eq!(model.notice.as_deref(), Some("SystemExit: 3"));
    });
    wait(visual, "the notice to be drawn", |cx| {
        cx.debug_bounds("debug-notice").is_some()
    });
    breakpoints::store().set_exceptions(ExceptionFilters::default());
    finish(&session, script);
}

#[gpui::test]
fn a_new_start_begins_with_an_empty_console_and_a_restart_goes_on_under_a_divider(
    cx: &mut TestAppContext,
) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let plan = Plan {
        app: path,
        system_exit: true,
        ..Plan::default()
    };
    let ended = |model: &Entity<Model>, cx: &mut VisualTestContext| -> Vec<(Tone, String)> {
        model.read_with(cx, |model, _| {
            (model.console.iter())
                .map(|line| (line.tone, line.text.to_string()))
                .collect()
        })
    };
    let end = "The program ended with exit code 3.".to_string();
    // What one run of the scripted program prints.
    let run = vec![
        (Tone::Stdout, "hello".to_string()),
        (Tone::Info, end.clone()),
    ];

    let (first, script) = start(plan.clone(), Actor::User, "internalConsole");
    wait(visual, "the first run to end", |_| {
        first.state().is_terminated()
    });
    let model = model_of(&first, visual).unwrap();
    wait(visual, "its last line", |cx| {
        ended(&model, cx)
            .last()
            .is_some_and(|(_, text)| *text == end)
    });
    finish(&first, script);

    // Started again from the button: the same tab, an empty console.
    let (second, script) = start(plan.clone(), Actor::User, "internalConsole");
    wait(visual, "the second run to end", |_| {
        second.state().is_terminated()
    });
    wait(visual, "its last line", |cx| {
        model_of(&second, cx)
            .is_some_and(|again| again.entity_id() == model.entity_id() && ended(&again, cx) == run)
    });
    finish(&second, script);

    // A restart: what was printed stays, with a divider before the new run.
    app(visual, |cx| {
        let debugger = sessions::debugger(cx).unwrap();
        debugger.update(cx, |debugger, _| debugger.expect_restart(second.id()));
    });
    let (third, script) = start(plan, Actor::User, "internalConsole");
    wait(visual, "the restarted run's end", |cx| {
        ended(&model, cx).len() == 5
            && ended(&model, cx)
                .last()
                .is_some_and(|(_, text)| *text == end)
    });
    assert_eq!(
        ended(&model, visual),
        [
            run.clone(),
            vec![(Tone::Divider, "Restarted".to_string())],
            run
        ]
        .concat()
    );
    finish(&third, script);
}

fn scripted_session(
    path: &Path,
    label: &str,
    script: impl FnOnce(&mut Peer) + Send + 'static,
) -> (Arc<Session>, JoinHandle<()>) {
    let request = DebugRequest {
        adapter: DEBUGPY,
        kind: RequestKind::Launch,
        label: label.into(),
        cwd: PROJECT.into(),
        arguments: json!({ "program": path, "console": "internalConsole" })
            .as_object()
            .unwrap()
            .clone(),
    };
    services()
        .dap()
        .start_scripted(request, Actor::User, script)
        .unwrap()
}

#[gpui::test]
fn console_evaluation_expands_lazily_paginates_allows_self_refs_and_retries_errors(
    cx: &mut TestAppContext,
) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let flaky_failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flaky_failed_script = flaky_failed.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({
                        "supportsConfigurationDoneRequest": true,
                        "supportsVariablePaging": true,
                    }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => match arguments["expression"].as_str().unwrap() {
                    "response.data" => peer.respond(
                        &message,
                        json!({
                            "result": "Object",
                            "type": "dict",
                            "variablesReference": 300,
                            "namedVariables": 3,
                        }),
                    ),
                    "flaky_obj" => peer.respond(
                        &message,
                        json!({
                            "result": "Flaky",
                            "type": "dict",
                            "variablesReference": 330,
                        }),
                    ),
                    "big_list" => peer.respond(
                        &message,
                        json!({
                            "result": "Array(150)",
                            "type": "list",
                            "variablesReference": 320,
                            "indexedVariables": 150,
                        }),
                    ),
                    _ => peer.respond(
                        &message,
                        json!({ "result": "42", "type": "int", "variablesReference": 0 }),
                    ),
                },
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    10 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "n", "value": "1", "type": "int", "variablesReference": 0 },
                        ] }),
                    ),
                    300 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "status", "value": "200", "type": "int", "variablesReference": 0 },
                            { "name": "user", "value": "Object", "type": "dict", "variablesReference": 301 },
                            { "name": "self_ref", "value": "Object", "type": "dict", "variablesReference": 300 },
                        ] }),
                    ),
                    301 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "name", "value": "\"John\"", "type": "str", "variablesReference": 0 },
                        ] }),
                    ),
                    330 => {
                        if !flaky_failed_script.swap(true, std::sync::atomic::Ordering::SeqCst) {
                            peer.refuse(&message, "Temporary adapter error");
                        } else {
                            peer.respond(
                                &message,
                                json!({ "variables": [
                                    { "name": "recovered", "value": "True", "type": "bool", "variablesReference": 0 },
                                ] }),
                            );
                        }
                    }
                    320 => {
                        let start = arguments["start"].as_u64().unwrap_or(0);
                        let count = arguments["count"].as_u64().unwrap_or(150);
                        let items: Vec<Value> = (start..(start + count).min(150))
                            .map(|i| json!({ "name": i.to_string(), "value": format!("item-{i}"), "variablesReference": 0 }))
                            .collect();
                        peer.respond(&message, json!({ "variables": items }));
                    }
                    _ => peer.refuse(&message, "Unknown reference"),
                },
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let model = model_of(&session, visual).unwrap();

    // Evaluate a structured object and expand root, nested child, and self-referencing node.
    model.update(visual, |model, cx| {
        model.evaluate("response.data".into(), cx)
    });
    wait(visual, "structured eval row", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(
                    row,
                    ConsoleRow::EvalVar { row, expired: false, .. }
                        if row.expandable && row.value.as_ref() == "Object"
                )
            })
        })
    });
    let root_path = model.read_with(visual, |model, _| {
        model
            .console_rows
            .iter()
            .find_map(|row| match row {
                ConsoleRow::EvalVar { row, .. } if row.depth == 0 => Some(row.path.clone()),
                _ => None,
            })
            .unwrap()
    });
    model.update(visual, |model, cx| model.toggle(&root_path, cx));
    wait(visual, "root children", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.name.as_ref() == "status" && row.value.as_ref() == "200")
            })
        })
    });
    let mut user_path = root_path.clone();
    user_path.push("user".into());
    model.update(visual, |model, cx| model.toggle(&user_path, cx));
    wait(visual, "nested user children", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.name.as_ref() == "name" && row.value.as_ref() == "\"John\"")
            })
        })
    });
    let mut cycle_path = root_path.clone();
    cycle_path.push("self_ref".into());
    model.update(visual, |model, cx| model.toggle(&cycle_path, cx));
    wait(visual, "expanded self_ref children", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(
                    row,
                    ConsoleRow::EvalVar { row, .. }
                        if row.depth == 2 && row.name.as_ref() == "status" && row.value.as_ref() == "200"
                )
            })
        })
    });
    model.read_with(visual, |model, _| {
        assert!(
            !model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.name.as_ref() == "Circular reference.")
            }),
            "user-driven tree expansion must not block self-referencing nodes"
        );
    });

    // A failed variable fetch shows an inline error, and collapsing + expanding retries it.
    model.update(visual, |model, cx| model.evaluate("flaky_obj".into(), cx));
    wait(visual, "flaky_obj row", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "Flaky")
            })
        })
    });
    let flaky_path = model.read_with(visual, |model, _| {
        model
            .console_rows
            .iter()
            .find_map(|row| match row {
                ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "Flaky" => {
                    Some(row.path.clone())
                }
                _ => None,
            })
            .unwrap()
    });
    model.update(visual, |model, cx| model.toggle(&flaky_path, cx));
    wait(visual, "temporary variable fetch error", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(
                    row,
                    ConsoleRow::EvalVar { row, .. }
                        if row.kind == VarKind::Error && row.name.as_ref() == "Temporary adapter error"
                )
            })
        })
    });
    model.update(visual, |model, cx| {
        model.toggle(&flaky_path, cx);
        model.toggle(&flaky_path, cx);
    });
    wait(visual, "retried variable fetch succeeded", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(
                    row,
                    ConsoleRow::EvalVar { row, .. }
                        if row.name.as_ref() == "recovered" && row.value.as_ref() == "True"
                )
            })
        })
    });

    // Paged list loads the first 100 items and expands the rest via show_more.
    model.update(visual, |model, cx| model.evaluate("big_list".into(), cx));
    wait(visual, "big_list row", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "Array(150)")
            })
        })
    });
    let list_path = model.read_with(visual, |model, _| {
        model
            .console_rows
            .iter()
            .find_map(|row| match row {
                ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "Array(150)" => {
                    Some(row.path.clone())
                }
                _ => None,
            })
            .unwrap()
    });
    model.update(visual, |model, cx| model.toggle(&list_path, cx));
    wait(visual, "first page of big_list", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.kind == VarKind::More && row.name.as_ref() == "Show more (100 of 150)")
            })
        })
    });
    model.update(visual, |model, cx| model.show_more(&list_path, cx));
    wait(visual, "second page of big_list", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.name.as_ref() == "149" && row.value.as_ref() == "item-149")
            })
        })
    });

    finish(&session, script);
}

#[gpui::test]
fn console_evaluation_survives_repl_cache_reset_and_expires_on_step(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let drop_ref = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let drop_ref_script = drop_ref.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        let mut line = 10;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1000 + line, "name": "work", "line": line, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => match arguments["expression"].as_str().unwrap() {
                    "response.data" => peer.respond(
                        &message,
                        json!({
                            "result": "Object",
                            "type": "dict",
                            "variablesReference": 300,
                        }),
                    ),
                    "kept_list" => peer.respond(
                        &message,
                        json!({
                            "result": "KeptList",
                            "type": "list",
                            "variablesReference": 320,
                        }),
                    ),
                    "mutate()" => {
                        drop_ref_script.store(true, std::sync::atomic::Ordering::SeqCst);
                        peer.respond(
                            &message,
                            json!({ "result": "None", "type": "NoneType", "variablesReference": 0 }),
                        );
                    }
                    _ => peer.respond(
                        &message,
                        json!({ "result": "0", "type": "int", "variablesReference": 0 }),
                    ),
                },
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    300 => {
                        if drop_ref_script.load(std::sync::atomic::Ordering::SeqCst) {
                            peer.refuse(&message, "Reference dropped by adapter");
                        } else {
                            peer.respond(
                                &message,
                                json!({ "variables": [
                                    { "name": "status", "value": "200", "type": "int", "variablesReference": 0 },
                                ] }),
                            );
                        }
                    }
                    320 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "0", "value": "still-here", "type": "str", "variablesReference": 0 },
                        ] }),
                    ),
                    _ => peer.respond(&message, json!({ "variables": [] })),
                },
                "next" => {
                    peer.respond(&message, json!({}));
                    line += 1;
                    peer.event("stopped", json!({ "reason": "step", "threadId": 1 }));
                }
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let model = model_of(&session, visual).unwrap();

    model.update(visual, |model, cx| {
        model.evaluate("response.data".into(), cx);
        model.evaluate("kept_list".into(), cx);
    });
    wait(visual, "both structured rows ready", |cx| {
        model.read_with(cx, |model, _| {
            let has_obj = model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "Object")
            });
            let has_list = model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "KeptList")
            });
            has_obj && has_list
        })
    });
    let (obj_path, list_path) = model.read_with(visual, |model, _| {
        let obj = model
            .console_rows
            .iter()
            .find_map(|row| match row {
                ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "Object" => {
                    Some(row.path.clone())
                }
                _ => None,
            })
            .unwrap();
        let list = model
            .console_rows
            .iter()
            .find_map(|row| match row {
                ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "KeptList" => {
                    Some(row.path.clone())
                }
                _ => None,
            })
            .unwrap();
        (obj, list)
    });
    model.update(visual, |model, cx| {
        model.toggle(&obj_path, cx);
        model.toggle(&list_path, cx);
    });
    wait(visual, "both trees expanded", |cx| {
        model.read_with(cx, |model, _| {
            let obj_child = model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.name.as_ref() == "status")
            });
            let list_child = model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "still-here")
            });
            obj_child && list_child
        })
    });

    // A Repl evaluation clears cached variables: surviving trees stay open and
    // references dropped by the adapter surface an inline error instead of hanging.
    model.update(visual, |model, cx| model.evaluate("mutate()".into(), cx));
    wait(visual, "dropped ref error and surviving list", |cx| {
        model.read_with(cx, |model, _| {
            let dropped_error = model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.kind == VarKind::Error && row.name.as_ref() == "Reference dropped by adapter")
            });
            let list_still_open = model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "still-here")
            });
            dropped_error && list_still_open
        })
    });

    // Stepping expires earlier references while keeping console history intact.
    assert!(visual.update(|_, cx| sessions::act(Control::StepOver, cx)));
    wait(visual, "stepped to 11", |_| stopped_on(&session, 11));
    wait(visual, "expired eval rows", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(
                    row,
                    ConsoleRow::EvalVar { row, expired: true, .. }
                        if row.value.as_ref() == "Object" && !row.expandable && !row.expanded
                )
            })
        })
    });

    finish(&session, script);
}

#[gpui::test]
fn evaluate_dialog_opens_with_shortcut_prefills_selection_and_closes_on_escape(
    cx: &mut TestAppContext,
) {
    let (window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let eval_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let eval_count_script = eval_count.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => {
                    eval_count_script.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    peer.respond(
                        &message,
                        json!({ "result": "0", "type": "int", "variablesReference": 0 }),
                    );
                }
                "continue" => {
                    peer.respond(&message, json!({}));
                    peer.event("exited", json!({ "exitCode": 0 }));
                    peer.event("terminated", json!({}));
                }
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let _model = model_of(&session, visual).unwrap();

    // Select "total + n" in the opened editor before invoking the shortcut.
    wait(visual, "focused editor opened", |cx| {
        app(cx, |cx| context::focused_file(cx).is_some())
    });
    app(visual, |cx| {
        let editor = context::focused_file(cx).unwrap().editor.upgrade().unwrap();
        let needle = "total + n";
        let start = SOURCE.find(needle).unwrap();
        editor.update(cx, |editor, cx| {
            editor.input.update(cx, |input, cx| {
                input.select_range(start..start + needle.len(), cx)
            });
        });
    });

    // Option+F8 / Alt+F8 opens the dialog prefilled without evaluating on open.
    visual.simulate_keystrokes("alt-f8");
    visual.run_until_parked();
    let dialog = window
        .update(visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .expect("evaluate dialog should open")
        .downcast::<EvaluateDialog>()
        .expect("dialog view is EvaluateDialog");
    dialog.read_with(visual, |dialog, cx| {
        assert_eq!(dialog.expression(cx), "total + n");
        assert!(dialog.outcome().is_none());
        assert!(!dialog.is_evaluating());
    });
    assert_eq!(
        eval_count.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "opening the dialog must not evaluate automatically"
    );

    // Escape closes the dialog.
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(
        !window
            .update(visual, |shell, _, _| shell.action_dialog_open())
            .unwrap(),
        "escape should close Evaluate Expression dialog"
    );

    // Once terminated, Alt+F8 does not open the dialog.
    visual.simulate_keystrokes("f5");
    wait(visual, "session terminated", |_| {
        session.state().is_terminated()
    });
    visual.simulate_keystrokes("alt-f8");
    visual.run_until_parked();
    assert!(
        !window
            .update(visual, |shell, _, _| shell.action_dialog_open())
            .unwrap(),
        "dialog must not open without a paused session"
    );

    finish(&session, script);
}

#[gpui::test]
fn evaluate_dialog_evaluates_structured_results_errors_history_and_discards_late_answers(
    cx: &mut TestAppContext,
) {
    let (window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                        { "id": 2, "name": "<module>", "line": 12, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => {
                    let expr = arguments["expression"].as_str().unwrap();
                    match expr {
                        "total + n" => {
                            assert_eq!(arguments["frameId"], json!(1010));
                            peer.respond(
                                &message,
                                json!({
                                    "result": "Object",
                                    "type": "dict",
                                    "variablesReference": 400,
                                    "namedVariables": 2,
                                }),
                            );
                        }
                        "bad_expr" => peer.refuse(
                            &message,
                            "NameError: name 'bad_expr' is not defined",
                        ),
                        "slow_dialog" => peer.respond(
                            &message,
                            json!({ "result": "stale_dialog", "type": "str", "variablesReference": 0 }),
                        ),
                        other => peer.respond(
                            &message,
                            json!({ "result": format!("val({other})"), "type": "str", "variablesReference": 0 }),
                        ),
                    }
                }
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    400 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "status", "value": "200", "type": "int", "variablesReference": 0 },
                            { "name": "ok", "value": "True", "type": "bool", "variablesReference": 0 },
                        ] }),
                    ),
                    _ => peer.respond(&message, json!({ "variables": [] })),
                },
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let model = model_of(&session, visual).unwrap();

    visual.simulate_keystrokes("alt-f8");
    visual.run_until_parked();
    let dialog = window
        .update(visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .expect("evaluate dialog should open")
        .downcast::<EvaluateDialog>()
        .unwrap();

    // Evaluate structured result: auto-expands root, loads children, and copies value/expression.
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("total + n".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "structured dialog result", |cx| {
        dialog.read_with(cx, |dialog, _| {
            dialog
                .rows()
                .iter()
                .any(|row| row.name.as_ref() == "status" && row.value.as_ref() == "200")
        })
    });
    dialog.update(visual, |dialog, cx| dialog.copy_result(cx));
    assert_eq!(
        visual.read_from_clipboard().and_then(|c| c.text()),
        Some("Object".to_owned())
    );
    dialog.update(visual, |dialog, cx| dialog.copy_expression(cx));
    assert_eq!(
        visual.read_from_clipboard().and_then(|c| c.text()),
        Some("total + n".to_owned())
    );

    // Evaluate an error expression and check history recall.
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("bad_expr".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "dialog error outcome", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.outcome(),
                Some(DialogOutcome::Error { message, .. })
                    if message.contains("NameError")
            )
        })
    });
    dialog.update(visual, |dialog, cx| dialog.recall(true, cx));
    assert_eq!(
        dialog.read_with(visual, |dialog, cx| dialog.expression(cx)),
        "bad_expr"
    );
    dialog.update(visual, |dialog, cx| dialog.recall(true, cx));
    assert_eq!(
        dialog.read_with(visual, |dialog, cx| dialog.expression(cx)),
        "total + n"
    );
    dialog.update(visual, |dialog, cx| dialog.recall(false, cx));
    assert_eq!(
        dialog.read_with(visual, |dialog, cx| dialog.expression(cx)),
        "bad_expr"
    );

    // A slow evaluation followed by a frame change clears the previous result and shows Discarded.
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("total + n".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "structured rows restored", |cx| {
        dialog.read_with(cx, |dialog, _| !dialog.rows().is_empty())
    });
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("slow_dialog".into(), cx);
        dialog.evaluate(cx);
    });
    model.update(visual, |model, cx| {
        model.select_frame(session.id(), 1, 2, cx)
    });
    wait(visual, "dialog discarded notice", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.outcome(),
                Some(DialogOutcome::Discarded { reason, .. })
                    if reason.contains("discarded")
            )
        })
    });
    dialog.read_with(visual, |dialog, _| {
        assert!(dialog.rows().is_empty(), "old tree rows must be cleared");
    });

    finish(&session, script);
}

#[gpui::test]
fn evaluate_dialog_builds_json_on_demand_highlights_and_copies_representations(
    cx: &mut TestAppContext,
) {
    use socode_core::code::dap::JsonRepresentation;

    let (window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let nested_fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let nested_fetches_script = nested_fetches.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => peer.respond(
                    &message,
                    json!({
                        "result": "{'status': 200, 'user': {'name': 'Ada'}}",
                        "type": "dict",
                        "variablesReference": 600,
                        "namedVariables": 2,
                    }),
                ),
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    600 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "'status'", "value": "200", "type": "int", "variablesReference": 0 },
                            { "name": "'user'", "value": "{'name': 'Ada'}", "type": "dict", "variablesReference": 601 },
                        ] }),
                    ),
                    601 => {
                        nested_fetches_script.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'name'", "value": "'Ada'", "type": "str", "variablesReference": 0 },
                            ] }),
                        );
                    }
                    _ => peer.respond(&message, json!({ "variables": [] })),
                },
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let _model = model_of(&session, visual).unwrap();

    visual.simulate_keystrokes("alt-f8");
    visual.run_until_parked();
    let dialog = window
        .update(visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .expect("dialog open")
        .downcast::<EvaluateDialog>()
        .unwrap();

    // Plain-data dict: Tree by default, JSON stays Idle (no eager nested walk).
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("response".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "tree rows loaded", |cx| {
        dialog.read_with(cx, |dialog, _| {
            dialog
                .rows()
                .iter()
                .any(|row| row.name.as_ref() == "'status'")
        })
    });
    dialog.read_with(visual, |dialog, cx| {
        assert_eq!(dialog.active_view(), ResultView::Tree);
        assert_eq!(dialog.json_state(), Some(&JsonState::Idle));
        assert!(dialog.view_available(ResultView::Tree));
        assert!(dialog.view_available(ResultView::Json));
        assert!(dialog.view_available(ResultView::Raw));
        assert_eq!(
            dialog.raw_text(cx),
            "{'status': 200, 'user': {'name': 'Ada'}}"
        );
    });
    assert_eq!(
        nested_fetches.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "JSON view must not walk nested variables before the JSON tab is opened"
    );

    // Opening JSON builds it on demand, highlights it, and copies full formatted JSON.
    dialog.update(visual, |dialog, cx| {
        dialog.set_view(ResultView::Json, cx);
    });
    wait(visual, "JSON representation ready", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.json_state(),
                Some(JsonState::Ready(JsonRepresentation::Available { .. }))
            )
        })
    });
    dialog.read_with(visual, |dialog, cx| {
        assert!(
            dialog.json_tokens_count(cx) > 0,
            "JSON view must be syntax highlighted with editor_syntax"
        );
    });
    dialog.update(visual, |dialog, cx| dialog.copy_result(cx));
    let copied_json = visual.read_from_clipboard().and_then(|c| c.text()).unwrap();
    let parsed: Value = serde_json::from_str(&copied_json).unwrap();
    assert_eq!(parsed, json!({ "status": 200, "user": { "name": "Ada" } }));

    // Raw copies the adapter's original result unchanged.
    dialog.update(visual, |dialog, cx| {
        dialog.set_view(ResultView::Raw, cx);
        dialog.copy_result(cx);
    });
    assert_eq!(
        visual.read_from_clipboard().and_then(|c| c.text()),
        Some("{'status': 200, 'user': {'name': 'Ada'}}".to_owned())
    );

    finish(&session, script);
}

#[gpui::test]
fn evaluate_dialog_refuses_non_plain_json_flags_truncation_and_discards_mid_walk_step(
    cx: &mut TestAppContext,
) {
    use socode_core::code::dap::{EvaluateContext, JsonRepresentation, looks_truncated};

    let (window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let step_child_asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let step_child_asked_script = step_child_asked.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        let mut line = 10;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1000 + line, "name": "work", "line": line, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => match arguments["expression"].as_str().unwrap() {
                    "point_obj" => peer.respond(
                        &message,
                        json!({
                            "result": "Point(x=1, y=2)",
                            "type": "Point",
                            "variablesReference": 610,
                        }),
                    ),
                    "step_mid_walk" => peer.respond(
                        &message,
                        json!({
                            "result": "{'nested': {'k': 1}}",
                            "type": "dict",
                            "variablesReference": 620,
                        }),
                    ),
                    "long_str" => peer.respond(
                        &message,
                        json!({
                            "result": "'prefix of a very long value...",
                            "type": "str",
                            "variablesReference": 0,
                        }),
                    ),
                    _ => peer.respond(
                        &message,
                        json!({ "result": "0", "type": "int", "variablesReference": 0 }),
                    ),
                },
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    620 => {
                        line += 1;
                        peer.event("continued", json!({ "threadId": 1 }));
                        peer.event("stopped", json!({ "reason": "step", "threadId": 1 }));
                        peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'nested'", "value": "{'k': 1}", "type": "dict", "variablesReference": 621 },
                            ] }),
                        );
                    }
                    621 => {
                        step_child_asked_script.store(true, std::sync::atomic::Ordering::SeqCst);
                        peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'k'", "value": "1", "type": "int", "variablesReference": 0 },
                            ] }),
                        );
                    }
                    _ => peer.respond(&message, json!({ "variables": [] })),
                },
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let _model = model_of(&session, visual).unwrap();

    visual.simulate_keystrokes("alt-f8");
    visual.run_until_parked();
    let dialog = window
        .update(visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .expect("dialog open")
        .downcast::<EvaluateDialog>()
        .unwrap();

    // Arbitrary class instance: JSON view is refused immediately; Raw unchanged.
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("point_obj".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "non-JSON class instance ready", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.json_state(),
                Some(JsonState::Ready(JsonRepresentation::Unavailable { .. }))
            )
        })
    });
    dialog.read_with(visual, |dialog, cx| {
        assert!(!dialog.view_available(ResultView::Json));
        assert!(dialog.view_available(ResultView::Tree));
        assert!(dialog.view_available(ResultView::Raw));
        assert_eq!(dialog.raw_text(cx), "Point(x=1, y=2)");
    });

    // Truncated non-JSON string: Tree disabled, JSON disabled with truncation reason, Raw unchanged.
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("long_str".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "truncated result ready", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.json_state(),
                Some(JsonState::Ready(JsonRepresentation::Unavailable { reason }))
                    if reason.contains("truncated")
            )
        })
    });
    dialog.read_with(visual, |dialog, cx| {
        assert_eq!(dialog.active_view(), ResultView::Raw);
        assert!(!dialog.view_available(ResultView::Tree));
        assert!(!dialog.view_available(ResultView::Json));
        assert!(looks_truncated(&dialog.raw_text(cx)));
        assert_eq!(dialog.raw_text(cx), "'prefix of a very long value...");
    });

    // Stepping mid-walk discards the JSON result, marks it expired, and sends no further variables request.
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("step_mid_walk".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "step_mid_walk outcome", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(dialog.outcome(), Some(DialogOutcome::Value { expression, .. }) if expression.as_ref() == "step_mid_walk")
        })
    });
    dialog.update(visual, |dialog, cx| {
        dialog.set_view(ResultView::Json, cx);
    });
    wait(visual, "stepped mid walk and JSON expired", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.json_state(),
                Some(JsonState::Ready(JsonRepresentation::Unavailable { reason }))
                    if reason.contains("expired")
            )
        })
    });
    // Flush the adapter loop to be sure no further variables request was queued.
    session
        .evaluate("ping", Some(1011), EvaluateContext::Watch)
        .unwrap();
    visual.run_until_parked();
    assert!(
        !step_child_asked.load(std::sync::atomic::Ordering::SeqCst),
        "mid-walk step must stop the JSON walk without requesting nested variables"
    );

    finish(&session, script);
}

#[gpui::test]
fn evaluate_dialog_cancels_json_walk_on_frame_change_and_labels_incomplete_copy(
    cx: &mut TestAppContext,
) {
    use socode_core::code::dap::{EvaluateContext, JsonRepresentation};

    let (window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let (first_var_tx, first_var_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let frame_child_asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let frame_child_asked_script = frame_child_asked.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                        { "id": 2, "name": "<module>", "line": 12, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => match arguments["expression"].as_str().unwrap() {
                    "complete_dict" => peer.respond(
                        &message,
                        json!({
                            "result": "{'a': 1}",
                            "type": "dict",
                            "variablesReference": 640,
                            "namedVariables": 1,
                        }),
                    ),
                    "incomplete_list" => peer.respond(
                        &message,
                        json!({
                            "result": "[0, 1, ...]",
                            "type": "list",
                            "variablesReference": 641,
                            "indexedVariables": 50,
                        }),
                    ),
                    "frame_mid_walk" => peer.respond(
                        &message,
                        json!({
                            "result": "{'nested': {'k': 1}}",
                            "type": "dict",
                            "variablesReference": 642,
                        }),
                    ),
                    _ => peer.respond(
                        &message,
                        json!({ "result": "0", "type": "int", "variablesReference": 0 }),
                    ),
                },
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    640 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "'a'", "value": "1", "type": "int", "variablesReference": 0 },
                        ] }),
                    ),
                    641 => {
                        let items: Vec<Value> = (0..10)
                            .map(|i| json!({ "name": i.to_string(), "value": i.to_string(), "type": "int", "variablesReference": 0 }))
                            .collect();
                        peer.respond(&message, json!({ "variables": items }));
                    }
                    642 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "'nested'", "value": "{'inner': {'k': 1}}", "type": "dict", "variablesReference": 643 },
                        ] }),
                    ),
                    643 => {
                        let _ = first_var_tx.send(());
                        let _ = release_rx.recv();
                        peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'inner'", "value": "{'k': 1}", "type": "dict", "variablesReference": 644 },
                            ] }),
                        );
                    }
                    644 => {
                        frame_child_asked_script.store(true, std::sync::atomic::Ordering::SeqCst);
                        peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'k'", "value": "1", "type": "int", "variablesReference": 0 },
                            ] }),
                        );
                    }
                    _ => peer.respond(&message, json!({ "variables": [] })),
                },
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let model = model_of(&session, visual).unwrap();

    visual.simulate_keystrokes("alt-f8");
    visual.run_until_parked();
    let dialog = window
        .update(visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .expect("dialog open")
        .downcast::<EvaluateDialog>()
        .unwrap();

    // Complete JSON uses the plain "Copy JSON" label.
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("complete_dict".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "complete_dict ready", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(dialog.outcome(), Some(DialogOutcome::Value { expression, .. }) if expression.as_ref() == "complete_dict")
        })
    });
    dialog.update(visual, |dialog, cx| dialog.set_view(ResultView::Json, cx));
    wait(visual, "complete JSON ready", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.json_state(),
                Some(JsonState::Ready(JsonRepresentation::Available {
                    incomplete: false,
                    ..
                }))
            )
        })
    });
    dialog.read_with(visual, |dialog, cx| {
        assert_eq!(dialog.copy_json_label(), "Copy JSON");
        let root = dialog.rows()[0].clone();
        let labels = dialog.row_menu_labels(&root, cx);
        assert!(
            labels.iter().any(|label| label == "Copy JSON"),
            "{labels:?}"
        );
        assert!(
            !labels.iter().any(|label| label.contains("incomplete")),
            "{labels:?}"
        );
    });

    // Incomplete JSON labels copy actions as "Copy JSON (incomplete)".
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("incomplete_list".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "incomplete_list ready", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(dialog.outcome(), Some(DialogOutcome::Value { expression, .. }) if expression.as_ref() == "incomplete_list")
        })
    });
    dialog.update(visual, |dialog, cx| dialog.set_view(ResultView::Json, cx));
    wait(visual, "incomplete JSON ready", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.json_state(),
                Some(JsonState::Ready(JsonRepresentation::Available {
                    incomplete: true,
                    ..
                }))
            )
        })
    });
    dialog.read_with(visual, |dialog, cx| {
        assert_eq!(dialog.copy_json_label(), "Copy JSON (incomplete)");
        let root = dialog.rows()[0].clone();
        let labels = dialog.row_menu_labels(&root, cx);
        assert!(
            labels.iter().any(|label| label == "Copy JSON (incomplete)"),
            "expected 'Copy JSON (incomplete)' in menu, got {labels:?}"
        );
    });

    // Changing the selected frame mid-walk cancels the walk and sends no further variables request.
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("frame_mid_walk".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "frame_mid_walk outcome and root loaded", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(dialog.outcome(), Some(DialogOutcome::Value { expression, .. }) if expression.as_ref() == "frame_mid_walk")
                && dialog.rows().iter().any(|row| row.name.as_ref() == "'nested'")
        })
    });
    dialog.update(visual, |dialog, cx| dialog.set_view(ResultView::Json, cx));
    wait(
        visual,
        "adapter received initial variables request for walk",
        |_| first_var_rx.try_recv().is_ok(),
    );
    model.update(visual, |model, cx| {
        model.select_frame(session.id(), 1, 2, cx);
    });
    let _ = release_tx.send(());
    wait(visual, "frame change marked JSON expired", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.json_state(),
                Some(JsonState::Ready(JsonRepresentation::Unavailable { reason }))
                    if reason.contains("expired")
            )
        })
    });
    // Give the background walk time to finish after release, then flush the adapter.
    std::thread::sleep(Duration::from_millis(50));
    session
        .evaluate("ping", Some(2), EvaluateContext::Watch)
        .unwrap();
    visual.run_until_parked();
    assert!(
        !frame_child_asked.load(std::sync::atomic::Ordering::SeqCst),
        "frame change mid-walk must cancel the JSON walk before requesting nested variables"
    );

    // Returning to the original frame within the same stop restores Idle so JSON can be built again.
    model.update(visual, |model, cx| {
        model.select_frame(session.id(), 1, 1010, cx);
    });
    visual.run_until_parked();
    dialog.read_with(visual, |dialog, _| {
        assert_eq!(dialog.json_state(), Some(&JsonState::Idle));
        assert!(dialog.view_available(ResultView::Json));
    });
    dialog.update(visual, |dialog, cx| dialog.set_view(ResultView::Json, cx));
    wait(
        visual,
        "JSON rebuilt after returning to original frame",
        |cx| {
            dialog.read_with(cx, |dialog, _| {
                matches!(
                    dialog.json_state(),
                    Some(JsonState::Ready(JsonRepresentation::Available { text, .. }))
                        if text.contains("\"k\": 1")
                )
            })
        },
    );

    finish(&session, script);
}

#[gpui::test]
fn evaluate_dialog_supports_multiline_expressions_and_surfaces_adapter_refusals(
    cx: &mut TestAppContext,
) {
    let (window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let received: Arc<Mutex<Vec<EvaluateCall>>> = Arc::default();
    let received_script = received.clone();
    let request = DebugRequest {
        adapter: DEBUGPY,
        kind: RequestKind::Launch,
        label: "app.py".into(),
        cwd: PROJECT.into(),
        arguments: json!({ "program": path, "console": "internalConsole" })
            .as_object()
            .unwrap()
            .clone(),
    };
    let (session, script) = services()
        .dap()
        .start_scripted(request, Actor::User, move |peer| {
            let mut launch = None;
            while let Some(message) = peer.next() {
                if message["type"] != json!("request") {
                    continue;
                }
                let arguments = &message["arguments"];
                match message["command"].as_str().unwrap_or_default() {
                    "initialize" => peer.respond(
                        &message,
                        json!({ "supportsConfigurationDoneRequest": true }),
                    ),
                    "launch" => {
                        launch = Some(message.clone());
                        peer.event("initialized", json!({}));
                    }
                    "configurationDone" => {
                        peer.respond(&message, json!({}));
                        peer.respond(launch.as_ref().unwrap(), json!({}));
                        peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                    }
                    "threads" => peer.respond(
                        &message,
                        json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                    ),
                    "stackTrace" => peer.respond(
                        &message,
                        json!({ "stackFrames": [
                            { "id": 1010, "name": "work", "line": 10, "column": 1,
                              "source": { "path": app_path } },
                        ] }),
                    ),
                    "scopes" => peer.respond(
                        &message,
                        json!({ "scopes": [
                            { "name": "Locals", "variablesReference": 10, "expensive": false },
                        ] }),
                    ),
                    "evaluate" => {
                        let expr = arguments["expression"].as_str().unwrap().to_owned();
                        let ctx = arguments["context"].as_str().map(ToOwned::to_owned);
                        received_script.lock().unwrap().push((expr.clone(), ctx));
                        if expr.starts_with("for ") {
                            peer.refuse(
                                &message,
                                "Multiline statements are not supported by this adapter",
                            );
                        } else if expr.contains('\n') {
                            peer.respond(
                                &message,
                                json!({ "result": "6", "type": "int", "variablesReference": 0 }),
                            );
                        } else {
                            peer.respond(
                                &message,
                                json!({ "result": "single-ok", "type": "str", "variablesReference": 0 }),
                            );
                        }
                    }
                    "disconnect" => {
                        peer.respond(&message, json!({}));
                        break;
                    }
                    _ => peer.respond(&message, json!({})),
                }
            }
        })
        .unwrap();

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let model = model_of(&session, visual).unwrap();

    visual.simulate_keystrokes("alt-f8");
    visual.run_until_parked();
    let dialog = window
        .update(visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .expect("dialog open")
        .downcast::<EvaluateDialog>()
        .unwrap();

    // Plain Enter inserts a newline without evaluating.
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("sum([".into(), cx);
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_eq!(
        dialog.read_with(visual, |dialog, cx| dialog.expression(cx)),
        "sum([\n"
    );
    assert!(
        received.lock().unwrap().is_empty(),
        "Enter in the dialog must insert a newline, not evaluate"
    );

    // Indentation and newlines are kept verbatim when submitted with Cmd/Ctrl+Enter.
    let multiline = "sum([\n    1,\n    2,\n    3,\n])";
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression(multiline.into(), cx);
    });
    let submit_key = if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    visual.simulate_keystrokes(submit_key);
    wait(visual, "multiline result", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.outcome(),
                Some(DialogOutcome::Value { evaluation, .. }) if evaluation.result == "6"
            )
        })
    });
    assert_eq!(
        received.lock().unwrap().as_slice(),
        &[(multiline.to_owned(), Some("repl".to_owned()))]
    );

    // Adapter refusal of a multiline statement is surfaced without disturbing the session.
    let statement = "for x in items:\n    print(x)";
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression(statement.into(), cx);
    });
    visual.simulate_keystrokes(submit_key);
    wait(visual, "multiline refusal", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.outcome(),
                Some(DialogOutcome::Error { message, .. })
                    if message.contains("not supported")
            )
        })
    });
    assert!(session.state().stop().is_some());

    // History keeps the multiline expression with its newlines and indentation intact.
    dialog.update(visual, |dialog, cx| {
        dialog.recall(true, cx);
        dialog.recall(true, cx);
    });
    assert_eq!(
        dialog.read_with(visual, |dialog, cx| dialog.expression(cx)),
        multiline
    );

    // The single-line Debug Console still evaluates single-line expressions as before.
    model.update(visual, |model, cx| model.evaluate("plain_expr".into(), cx));
    wait(visual, "single-line console result", |cx| {
        model.read_with(cx, |model, _| {
            model
                .console
                .iter()
                .any(|line| line.tone == Tone::Result && line.text.as_ref() == "single-ok")
        })
    });

    finish(&session, script);
}

#[gpui::test]
fn console_evaluation_stays_available_while_running_and_prints_late_answers_flat(
    cx: &mut TestAppContext,
) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let slow_eval = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let slow_eval_script = slow_eval.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                }
                "pause" => {
                    peer.respond(&message, json!({}));
                    peer.event("stopped", json!({ "reason": "pause", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                        { "id": 2, "name": "<module>", "line": 12, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => match arguments["expression"].as_str().unwrap() {
                    "running_obj" => peer.respond(
                        &message,
                        json!({
                            "result": "{'running': True}",
                            "type": "dict",
                            "variablesReference": 900,
                        }),
                    ),
                    "slow_expr" => {
                        slow_eval_script.store(true, std::sync::atomic::Ordering::SeqCst);
                        peer.respond(
                            &message,
                            json!({
                                "result": "late-answer",
                                "type": "dict",
                                "variablesReference": 399,
                            }),
                        );
                    }
                    _ => peer.respond(
                        &message,
                        json!({ "result": "ok", "type": "str", "variablesReference": 0 }),
                    ),
                },
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "running session", |_| {
        session.state() == SessionState::Running
    });
    wait(visual, "model ready", |cx| model_of(&session, cx).is_some());
    let model = model_of(&session, visual).unwrap();

    // Console input remains available while running, and results stay flat (not expandable).
    model.read_with(visual, |model, _| {
        assert!(model.can_console_evaluate());
        assert!(!model.can_evaluate());
    });
    model.update(visual, |model, cx| model.evaluate("running_obj".into(), cx));
    wait(visual, "running console result", |cx| {
        model.read_with(cx, |model, _| {
            model
                .console
                .iter()
                .any(|line| line.tone == Tone::Result && line.text.as_ref() == "{'running': True}")
        })
    });
    model.read_with(visual, |model, _| {
        let line = model
            .console
            .iter()
            .find(|line| line.text.as_ref() == "{'running': True}")
            .unwrap();
        assert!(
            line.evaluation.is_none(),
            "console results arriving while running must stay flat and non-expandable"
        );
    });

    // Pause, evaluate slow_expr, and switch frames immediately: late answer prints flat.
    session.threads().unwrap();
    assert!(visual.update(|_, cx| sessions::act(Control::Pause, cx)));
    wait(visual, "paused", |_| stopped_on(&session, 10));
    model.update(visual, |model, cx| model.evaluate("slow_expr".into(), cx));
    model.update(visual, |model, cx| {
        model.select_frame(session.id(), 1, 2, cx)
    });
    wait(visual, "slow_expr answered by adapter", |_| {
        slow_eval.load(std::sync::atomic::Ordering::SeqCst)
    });
    wait(visual, "late answer printed flat", |cx| {
        model.read_with(cx, |model, _| {
            model
                .console
                .iter()
                .any(|line| line.tone == Tone::Result && line.text.as_ref() == "late-answer")
        })
    });
    model.read_with(visual, |model, _| {
        let late = model
            .console
            .iter()
            .find(|line| line.text.as_ref() == "late-answer")
            .unwrap();
        assert!(
            late.evaluation.is_none(),
            "late console answer must be flat text without a variable reference"
        );
    });

    finish(&session, script);
}

#[gpui::test]
fn watches_wait_for_pause_avoid_repeats_expand_and_refresh_on_step_and_frame(
    cx: &mut TestAppContext,
) {
    let (window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        assert!(watches::add(PROJECT, "counter".into(), cx));
    });

    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let watch_calls: Arc<Mutex<Vec<FramedEvaluateCall>>> = Arc::default();
    let watch_calls_script = watch_calls.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        let mut line = 10;
        let mut step = 0;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                }
                "pause" => {
                    peer.respond(&message, json!({}));
                    peer.event("stopped", json!({ "reason": "pause", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1000 + line, "name": "work", "line": line, "column": 1,
                          "source": { "path": app_path } },
                        { "id": 2, "name": "<module>", "line": 12, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => {
                    let expr = arguments["expression"].as_str().unwrap().to_owned();
                    let frame_id = arguments["frameId"].as_i64();
                    let ctx = arguments["context"].as_str().map(ToOwned::to_owned);
                    if ctx.as_deref() == Some("watch") {
                        watch_calls_script
                            .lock()
                            .unwrap()
                            .push((expr.clone(), frame_id, ctx));
                    }
                    match expr.as_str() {
                        "counter" => peer.respond(
                            &message,
                            json!({
                                "result": format!("{}", if frame_id == Some(2) { 99 } else { step + 1 }),
                                "type": "int",
                                "variablesReference": 0,
                            }),
                        ),
                        "payload" => peer.respond(
                            &message,
                            json!({
                                "result": "{'ok': True}",
                                "type": "dict",
                                "variablesReference": 700,
                                "namedVariables": 1,
                            }),
                        ),
                        _ => peer.respond(
                            &message,
                            json!({ "result": "0", "type": "int", "variablesReference": 0 }),
                        ),
                    }
                }
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    700 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "'ok'", "value": "True", "type": "bool", "variablesReference": 0 },
                        ] }),
                    ),
                    _ => peer.respond(&message, json!({ "variables": [] })),
                },
                "next" => {
                    peer.respond(&message, json!({}));
                    step += 1;
                    line += 1;
                    peer.event("stopped", json!({ "reason": "step", "threadId": 1 }));
                }
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "running session", |_| {
        session.state() == SessionState::Running
    });
    wait(visual, "model ready", |cx| model_of(&session, cx).is_some());
    let model = model_of(&session, visual).unwrap();
    visual.run_until_parked();
    assert!(
        watch_calls.lock().unwrap().is_empty(),
        "watches must never evaluate while running"
    );

    // Pause: watches evaluate once with EvaluateContext::Watch in the selected frame.
    session.threads().unwrap();
    assert!(visual.update(|_, cx| sessions::act(Control::Pause, cx)));
    wait(visual, "paused", |_| stopped_on(&session, 10));
    wait(visual, "counter watch evaluated", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { expression, row, expired: false, .. }
                        if expression.as_ref() == "counter" && row.value.as_ref() == "1"
                )
            })
        })
    });
    assert_eq!(
        watch_calls.lock().unwrap().as_slice(),
        &[("counter".to_owned(), Some(1010), Some("watch".to_owned()))]
    );

    // Repeated refreshes at the same stop & frame must not re-evaluate watches.
    model.update(visual, |model, cx| model.refresh(cx));
    visual.run_until_parked();
    assert_eq!(
        watch_calls.lock().unwrap().len(),
        1,
        "watch must not be evaluated repeatedly on the same stop and frame"
    );

    // Add a structured watch from the dialog and expand it.
    visual.simulate_keystrokes("alt-f8");
    visual.run_until_parked();
    let dialog = window
        .update(visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .expect("dialog open")
        .downcast::<EvaluateDialog>()
        .unwrap();
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("payload".into(), cx);
        assert!(dialog.add_to_watch(cx));
        dialog.close(cx);
    });
    wait(visual, "payload watch evaluated", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { expression, row, expired: false, .. }
                        if expression.as_ref() == "payload" && row.expandable
                )
            })
        })
    });
    let payload_path = model.read_with(visual, |model, _| {
        model
            .watch_rows
            .iter()
            .find_map(|row| match row {
                WatchRow::Tree {
                    expression, row, ..
                } if expression.as_ref() == "payload" && row.depth == 0 => Some(row.path.clone()),
                _ => None,
            })
            .unwrap()
    });
    model.update(visual, |model, cx| model.toggle(&payload_path, cx));
    wait(visual, "expanded watch child", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { row, .. }
                        if row.name.as_ref() == "'ok'" && row.value.as_ref() == "True"
                )
            })
        })
    });

    // Step and frame switch both refresh watches.
    assert!(visual.update(|_, cx| sessions::act(Control::StepOver, cx)));
    wait(visual, "stepped to 11", |_| stopped_on(&session, 11));
    wait(visual, "counter refreshed after step", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { expression, row, .. }
                        if expression.as_ref() == "counter" && row.value.as_ref() == "2"
                )
            })
        })
    });
    model.update(visual, |model, cx| {
        model.select_frame(session.id(), 1, 2, cx)
    });
    wait(visual, "counter refreshed after frame switch", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { expression, row, .. }
                        if expression.as_ref() == "counter" && row.value.as_ref() == "99"
                )
            })
        })
    });

    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        watches::persist_now(cx);
    });
    finish(&session, script);
}

#[gpui::test]
fn watches_handle_errors_manual_refresh_and_late_answers(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        assert!(watches::add(PROJECT, "counter".into(), cx));
    });

    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let watch_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let watch_calls_script = watch_calls.clone();
    let old_watch_answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let old_watch_answered_script = old_watch_answered.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        let mut mutated = false;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                        { "id": 2, "name": "<module>", "line": 12, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => {
                    let expr = arguments["expression"].as_str().unwrap();
                    let frame_id = arguments["frameId"].as_i64();
                    if arguments["context"].as_str() == Some("watch") {
                        watch_calls_script.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    match expr {
                        "counter = 500" => {
                            mutated = true;
                            peer.respond(
                                &message,
                                json!({ "result": "None", "type": "NoneType", "variablesReference": 0 }),
                            );
                        }
                        "counter" => peer.respond(
                            &message,
                            json!({
                                "result": if mutated { "500" } else { "1" },
                                "type": "int",
                                "variablesReference": 0,
                            }),
                        ),
                        "missing_var" => {
                            peer.refuse(&message, "NameError: name 'missing_var' is not defined")
                        }
                        "watch_expr" if frame_id == Some(1010) => {
                            old_watch_answered_script
                                .store(true, std::sync::atomic::Ordering::SeqCst);
                            peer.respond(
                                &message,
                                json!({ "result": "from_frame_1010", "type": "str", "variablesReference": 0 }),
                            );
                        }
                        "watch_expr" => peer.respond(
                            &message,
                            json!({ "result": "from_frame_2", "type": "str", "variablesReference": 0 }),
                        ),
                        _ => peer.respond(
                            &message,
                            json!({ "result": "ok", "type": "str", "variablesReference": 0 }),
                        ),
                    }
                }
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let model = model_of(&session, visual).unwrap();
    wait(visual, "initial counter watch", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(row, WatchRow::Tree { expression, row, .. } if expression.as_ref() == "counter" && row.value.as_ref() == "1")
            })
        })
    });

    // Error watch surfaces inline without setting notice or disturbing the session.
    model.update(visual, |model, cx| {
        assert!(model.add_watch("missing_var".into(), cx));
    });
    wait(visual, "watch error row", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Status { expression, text, is_error: true, .. }
                        if expression.as_ref() == "missing_var" && text.contains("NameError")
                )
            })
        })
    });
    model.read_with(visual, |model, _| assert!(model.notice.is_none()));
    assert!(session.state().stop().is_some());

    // Repl mutation does not auto-re-evaluate watches; manual refresh updates them.
    let before_repl = watch_calls.load(std::sync::atomic::Ordering::SeqCst);
    model.update(visual, |model, cx| {
        model.evaluate("counter = 500".into(), cx)
    });
    wait(visual, "repl mutation done", |cx| {
        model.read_with(cx, |model, _| {
            model
                .console
                .iter()
                .any(|line| line.tone == Tone::Result && line.text.as_ref() == "None")
        })
    });
    visual.run_until_parked();
    assert_eq!(
        watch_calls.load(std::sync::atomic::Ordering::SeqCst),
        before_repl,
        "Repl evaluation must not automatically re-evaluate watches"
    );
    model.update(visual, |model, cx| model.force_refresh_watches(cx));
    wait(visual, "manual watch refresh updated counter", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { expression, row, .. }
                        if expression.as_ref() == "counter" && row.value.as_ref() == "500"
                )
            })
        })
    });

    // Late watch answer from frame 1010 arriving after switching to frame 2 does not overwrite frame 2.
    model.update(visual, |model, cx| {
        assert!(model.add_watch("watch_expr".into(), cx));
    });
    model.update(visual, |model, cx| {
        model.select_frame(session.id(), 1, 2, cx);
    });
    wait(visual, "old watch answered by adapter", |_| {
        old_watch_answered.load(std::sync::atomic::Ordering::SeqCst)
    });
    wait(visual, "new frame watch value", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { expression, row, .. }
                        if expression.as_ref() == "watch_expr" && row.value.as_ref() == "from_frame_2"
                )
            })
        })
    });
    visual.run_until_parked();
    model.read_with(visual, |model, _| {
        assert!(
            !model.watch_rows.iter().any(|row| {
                matches!(row, WatchRow::Tree { row, .. } if row.value.as_ref() == "from_frame_1010")
            }),
            "late watch answer from old frame must not overwrite new frame"
        );
    });

    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        watches::persist_now(cx);
    });
    finish(&session, script);
}

#[gpui::test]
fn watches_persist_with_multiline_indentation_and_isolate_projects(cx: &mut TestAppContext) {
    const OTHER_PROJECT: &str = "/work/another-project";

    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        watches::clear(OTHER_PROJECT, cx);
        assert!(watches::add(PROJECT, "counter".into(), cx));
        assert!(watches::add(PROJECT, "removable".into(), cx));
        assert!(watches::add(PROJECT, "to_edit".into(), cx));
        assert!(watches::add(OTHER_PROJECT, "secret_other".into(), cx));
    });

    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => {
                    let expr = arguments["expression"].as_str().unwrap();
                    assert_ne!(expr, "secret_other", "other project's watch must not run");
                    peer.respond(
                        &message,
                        json!({ "result": format!("val({expr})"), "type": "str", "variablesReference": 0 }),
                    );
                }
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let model = model_of(&session, visual).unwrap();
    wait(visual, "initial watches evaluated", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(row, WatchRow::Tree { expression, .. } if expression.as_ref() == "counter")
            })
        })
    });
    model.read_with(visual, |model, _| {
        assert!(!model.watch_rows.iter().any(|row| match row {
            WatchRow::Tree { expression, .. } | WatchRow::Status { expression, .. } => {
                expression.as_ref() == "secret_other"
            }
        }));
    });

    let multiline_watch = "    sum([\n        1,\n        2,\n    ])";
    model.update(visual, |model, cx| {
        assert!(model.edit_watch(2, "edited_expr".into(), cx));
        assert!(model.remove_watch(1, cx));
        assert!(model.add_watch(multiline_watch.into(), cx));
    });
    wait(visual, "edited watch evaluated", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { expression, row, .. }
                        if expression.as_ref() == "edited_expr" && row.value.as_ref() == "val(edited_expr)"
                )
            })
        })
    });

    app(visual, watches::persist_now);
    let saved = visual
        .update(|_, cx| settings::value(PROJECT, watches::PAGE, cx))
        .expect("project watches persisted");
    assert_eq!(
        saved,
        json!({ "version": 1, "expressions": ["counter", "edited_expr", multiline_watch] })
    );
    let saved_other = visual
        .update(|_, cx| settings::value(OTHER_PROJECT, watches::PAGE, cx))
        .expect("other project watches persisted separately");
    assert_eq!(
        saved_other,
        json!({ "version": 1, "expressions": ["secret_other"] })
    );

    // Clear in-memory state and restore from workspace settings (keeping leading indentation).
    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        watches::restore(PROJECT, cx);
        assert_eq!(
            watches::list(PROJECT, cx),
            ["counter", "edited_expr", multiline_watch]
        );
        assert_eq!(watches::list(OTHER_PROJECT, cx), ["secret_other"]);
        watches::clear(PROJECT, cx);
        watches::clear(OTHER_PROJECT, cx);
        watches::persist_now(cx);
    });

    finish(&session, script);
}

#[gpui::test]
fn session_restart_resets_watches_keeps_console_history_and_expires_references(
    cx: &mut TestAppContext,
) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        assert!(watches::add(PROJECT, "counter".into(), cx));
    });

    let (_dir, path) = app_file();
    let start_run = |run_number: i64, path: &Path| {
        let app_path = path.to_string_lossy().into_owned();
        scripted_session(path, "app.py", move |peer| {
            let mut launch = None;
            while let Some(message) = peer.next() {
                if message["type"] != json!("request") {
                    continue;
                }
                let arguments = &message["arguments"];
                match message["command"].as_str().unwrap_or_default() {
                    "initialize" => peer.respond(
                        &message,
                        json!({
                            "supportsConfigurationDoneRequest": true,
                            "supportsTerminateRequest": true,
                        }),
                    ),
                    "launch" => {
                        launch = Some(message.clone());
                        peer.event("initialized", json!({}));
                    }
                    "configurationDone" => {
                        peer.respond(&message, json!({}));
                        peer.respond(launch.as_ref().unwrap(), json!({}));
                        peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                    }
                    "threads" => peer.respond(
                        &message,
                        json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                    ),
                    "stackTrace" => peer.respond(
                        &message,
                        json!({ "stackFrames": [
                            { "id": 1010, "name": "work", "line": 10, "column": 1,
                              "source": { "path": app_path } },
                        ] }),
                    ),
                    "scopes" => peer.respond(
                        &message,
                        json!({ "scopes": [
                            { "name": "Locals", "variablesReference": 10, "expensive": false },
                        ] }),
                    ),
                    "evaluate" => match arguments["expression"].as_str().unwrap() {
                        "counter" => peer.respond(
                            &message,
                            json!({
                                "result": run_number.to_string(),
                                "type": "int",
                                "variablesReference": 0,
                            }),
                        ),
                        "response.data" => peer.respond(
                            &message,
                            json!({
                                "result": "Object",
                                "type": "dict",
                                "variablesReference": 300,
                            }),
                        ),
                        _ => peer.respond(
                            &message,
                            json!({ "result": "0", "type": "int", "variablesReference": 0 }),
                        ),
                    },
                    "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                        300 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "status", "value": "200", "type": "int", "variablesReference": 0 },
                            ] }),
                        ),
                        _ => peer.respond(&message, json!({ "variables": [] })),
                    },
                    "terminate" => {
                        peer.respond(&message, json!({}));
                        peer.event("exited", json!({ "exitCode": 0 }));
                        peer.event("terminated", json!({}));
                    }
                    "disconnect" => {
                        peer.respond(&message, json!({}));
                        break;
                    }
                    _ => peer.respond(&message, json!({})),
                }
            }
        })
    };

    let (first, first_script) = start_run(1, &path);
    wait(visual, "first run stopped", |_| stopped_on(&first, 10));
    let model = model_of(&first, visual).unwrap();
    wait(visual, "first run watch value", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(row, WatchRow::Tree { expression, row, .. } if expression.as_ref() == "counter" && row.value.as_ref() == "1")
            })
        })
    });
    model.update(visual, |model, cx| {
        model.evaluate("response.data".into(), cx)
    });
    wait(visual, "first run structured eval", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(
                    row,
                    ConsoleRow::EvalVar { row, expired: false, .. }
                        if row.expandable && row.value.as_ref() == "Object"
                )
            })
        })
    });
    let old_path = model.read_with(visual, |model, _| {
        model
            .console_rows
            .iter()
            .find_map(|row| match row {
                ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "Object" => {
                    Some(row.path.clone())
                }
                _ => None,
            })
            .unwrap()
    });
    model.update(visual, |model, cx| model.toggle(&old_path, cx));
    wait(visual, "first run expanded eval", |cx| {
        model.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.name.as_ref() == "status")
            })
        })
    });

    // Restart into a second run reusing the tab.
    visual.update(|_, cx| {
        let debugger = sessions::debugger(cx).unwrap();
        debugger.update(cx, |debugger, _| debugger.expect_restart(first.id()));
    });
    first.terminate();
    wait(visual, "first run terminated", |_| {
        first.state().is_terminated()
    });
    let (second, second_script) = start_run(2, &path);
    wait(visual, "second run stopped", |_| stopped_on(&second, 10));
    wait(visual, "watch refreshed in restarted session", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(row, WatchRow::Tree { expression, row, expired: false, .. } if expression.as_ref() == "counter" && row.value.as_ref() == "2")
            })
        })
    });
    model.read_with(visual, |model, _| {
        assert!(
            model
                .console
                .iter()
                .any(|line| line.tone == Tone::Divider && line.text.as_ref() == "Restarted"),
            "restart should keep console history under a Restarted divider"
        );
        assert!(
            model
                .console
                .iter()
                .any(|line| line.tone == Tone::Input && line.text.as_ref() == "response.data"),
            "console history before restart must be preserved"
        );
        assert!(
            model.console_rows.iter().any(|row| matches!(
                row,
                ConsoleRow::EvalVar { row, expired: true, .. }
                    if row.value.as_ref() == "Object" && !row.expandable && !row.expanded
            )),
            "pre-restart evaluation references must be marked expired and collapsed"
        );
        assert!(
            !model.console_rows.iter().any(|row| matches!(
                row,
                ConsoleRow::EvalVar { row, .. } if row.name.as_ref() == "status"
            )),
            "expired pre-restart children must not remain expanded"
        );
    });

    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        watches::persist_now(cx);
    });
    finish(&first, first_script);
    finish(&second, second_script);
}

#[gpui::test]
fn separate_sessions_and_child_session_stay_isolated(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        assert!(watches::add(PROJECT, "who".into(), cx));
    });

    let (_dir1, path1) = app_file();
    let app_path1 = path1.to_string_lossy().into_owned();
    let child_app_path = app_path1.clone();
    let (child_port, child_adapter) = fake_listening(move |peer| {
        let mut attach = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "attach" => {
                    attach = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(attach.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "ChildThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 2010, "name": "child_fn", "line": 10, "column": 1,
                          "source": { "path": child_app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => match arguments["expression"].as_str().unwrap() {
                    "who" => peer.respond(
                        &message,
                        json!({ "result": "child_val", "type": "str", "variablesReference": 0 }),
                    ),
                    "child_obj" => peer.respond(
                        &message,
                        json!({ "result": "ChildObj", "type": "dict", "variablesReference": 500 }),
                    ),
                    _ => peer.respond(
                        &message,
                        json!({ "result": "0", "type": "int", "variablesReference": 0 }),
                    ),
                },
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    500 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "role", "value": "child", "type": "str", "variablesReference": 0 },
                        ] }),
                    ),
                    _ => peer.respond(&message, json!({ "variables": [] })),
                },
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    let (parent, parent_script) = scripted_session(&path1, "parent.py", move |peer| {
        let mut launch = None;
        let mut spawn_child = Some(child_port);
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => {
                    peer.respond(
                        &message,
                        json!({ "threads": [{ "id": 1, "name": "ParentThread" }] }),
                    );
                    if let Some(port) = spawn_child.take() {
                        peer.request(
                            "startDebugging",
                            json!({
                                "request": "attach",
                                "configuration": {
                                    "name": "Subprocess 77",
                                    "subProcessId": 77,
                                    "connect": { "host": "127.0.0.1", "port": port },
                                }
                            }),
                        );
                    }
                }
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "parent_fn", "line": 10, "column": 1,
                          "source": { "path": app_path1 } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => match arguments["expression"].as_str().unwrap() {
                    "who" => peer.respond(
                        &message,
                        json!({ "result": "parent_val", "type": "str", "variablesReference": 0 }),
                    ),
                    "parent_obj" => peer.respond(
                        &message,
                        json!({ "result": "ParentObj", "type": "dict", "variablesReference": 500 }),
                    ),
                    _ => peer.respond(
                        &message,
                        json!({ "result": "0", "type": "int", "variablesReference": 0 }),
                    ),
                },
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    500 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "role", "value": "parent", "type": "str", "variablesReference": 0 },
                        ] }),
                    ),
                    _ => peer.respond(&message, json!({ "variables": [] })),
                },
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    // Second independent top-level session on a separate program.
    let (_dir2, path2) = app_file();
    let app_path2 = path2.to_string_lossy().into_owned();
    let (second, second_script) = scripted_session(&path2, "worker.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "WorkerThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 3010, "name": "worker_fn", "line": 10, "column": 1,
                          "source": { "path": app_path2 } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => match arguments["expression"].as_str().unwrap() {
                    "who" => peer.respond(
                        &message,
                        json!({ "result": "second_val", "type": "str", "variablesReference": 0 }),
                    ),
                    _ => peer.respond(
                        &message,
                        json!({ "result": "0", "type": "int", "variablesReference": 0 }),
                    ),
                },
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "parent stopped", |_| stopped_on(&parent, 10));
    wait(visual, "child session attached", |_| {
        !parent.children().is_empty()
    });
    let child = parent.children().remove(0);
    wait(visual, "child stopped", |_| stopped_on(&child, 10));
    wait(visual, "second session stopped", |_| {
        stopped_on(&second, 10)
    });

    let model1 = model_of(&parent, visual).unwrap();
    let model2 = model_of(&second, visual).unwrap();

    // Select the parent explicitly (the newly stopped child auto-focuses in model1).
    model1.update(visual, |model, cx| model.select_session(parent.id(), cx));

    // Parent and second top-level session have independent watch values and consoles.
    wait(visual, "parent watch evaluated", |cx| {
        model1.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(row, WatchRow::Tree { expression, row, .. } if expression.as_ref() == "who" && row.value.as_ref() == "parent_val")
            })
        })
    });
    wait(visual, "second session watch evaluated", |cx| {
        model2.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(row, WatchRow::Tree { expression, row, .. } if expression.as_ref() == "who" && row.value.as_ref() == "second_val")
            })
        })
    });

    model1.update(visual, |model, cx| model.evaluate("parent_obj".into(), cx));
    wait(visual, "parent_obj evaluated", |cx| {
        model1.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "ParentObj")
            })
        })
    });
    let parent_obj_path = model1.read_with(visual, |model, _| {
        model
            .console_rows
            .iter()
            .find_map(|row| match row {
                ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "ParentObj" => {
                    Some(row.path.clone())
                }
                _ => None,
            })
            .unwrap()
    });
    model1.update(visual, |model, cx| model.toggle(&parent_obj_path, cx));
    wait(visual, "parent_obj expanded", |cx| {
        model1.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.name.as_ref() == "role" && row.value.as_ref() == "parent")
            })
        })
    });
    model2.read_with(visual, |model, _| {
        assert!(
            !model
                .console
                .iter()
                .any(|line| line.text.as_ref() == "parent_obj"),
            "separate top-level session must not share console evaluations"
        );
    });

    // Switching model1 to its child subprocess isolates watches and variable references (both use ref 500).
    model1.update(visual, |model, cx| model.select_session(child.id(), cx));
    wait(visual, "child watch evaluated", |cx| {
        model1.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(row, WatchRow::Tree { expression, row, .. } if expression.as_ref() == "who" && row.value.as_ref() == "child_val")
            })
        })
    });
    model1.update(visual, |model, cx| model.evaluate("child_obj".into(), cx));
    wait(visual, "child_obj evaluated", |cx| {
        model1.read_with(cx, |model, _| {
            model.console_rows.iter().any(|row| {
                matches!(row, ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "ChildObj")
            })
        })
    });
    let child_obj_path = model1.read_with(visual, |model, _| {
        model
            .console_rows
            .iter()
            .find_map(|row| match row {
                ConsoleRow::EvalVar { row, .. } if row.value.as_ref() == "ChildObj" => {
                    Some(row.path.clone())
                }
                _ => None,
            })
            .unwrap()
    });
    model1.update(visual, |model, cx| model.toggle(&child_obj_path, cx));
    wait(
        visual,
        "child_obj expanded without clobbering parent_obj",
        |cx| {
            model1.read_with(cx, |model, _| {
                let has_parent_role = model.console_rows.iter().any(|row| {
                    matches!(
                        row,
                        ConsoleRow::EvalVar { row, .. }
                            if row.name.as_ref() == "role" && row.value.as_ref() == "parent"
                    )
                });
                let has_child_role = model.console_rows.iter().any(|row| {
                    matches!(
                        row,
                        ConsoleRow::EvalVar { row, .. }
                            if row.name.as_ref() == "role" && row.value.as_ref() == "child"
                    )
                });
                has_parent_role && has_child_role
            })
        },
    );

    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        watches::persist_now(cx);
    });
    parent.disconnect();
    drop(child);
    finish(&parent, parent_script);
    finish(&second, second_script);
    drop(child_adapter);
}

#[gpui::test]
fn hover_evaluation_unchanged_for_structured_results(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let hover_calls: Arc<Mutex<Vec<EvaluateCall>>> = Arc::default();
    let hover_calls_script = hover_calls.clone();
    let expanded_hover_ref = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let expanded_hover_ref_script = expanded_hover_ref.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({
                        "supportsConfigurationDoneRequest": true,
                        "supportsEvaluateForHovers": true,
                    }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => {
                    let expr = arguments["expression"].as_str().unwrap().to_owned();
                    let ctx = arguments["context"].as_str().map(ToOwned::to_owned);
                    hover_calls_script.lock().unwrap().push((expr, ctx));
                    peer.respond(
                        &message,
                        json!({
                            "result": "{'id': 1, 'name': 'Ada'}",
                            "type": "dict",
                            "variablesReference": 800,
                            "namedVariables": 2,
                        }),
                    );
                }
                "variables" => {
                    if arguments["variablesReference"].as_i64() == Some(800) {
                        expanded_hover_ref_script.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    peer.respond(&message, json!({ "variables": [] }));
                }
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let _model = model_of(&session, visual).unwrap();

    let hover = hover_at("return total + n", &path, visual).unwrap();
    assert_eq!(
        hover.markdown,
        "```python\nn = {'id': 1, 'name': 'Ada'}\n```\n`dict`, while paused\n\n---\n\nWhat the language server says."
    );
    assert_eq!(
        hover_calls.lock().unwrap().as_slice(),
        &[("n".to_owned(), Some("hover".to_owned()))]
    );
    assert!(
        !expanded_hover_ref.load(std::sync::atomic::Ordering::SeqCst),
        "hover must not eagerly expand returned variable references"
    );

    finish(&session, script);
}

#[gpui::test]
fn console_late_answer_after_restart_prints_as_flat_text(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path_first = path.to_string_lossy().into_owned();
    let app_path_second = app_path_first.clone();
    let eval_answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let eval_answered_script = eval_answered.clone();

    let (first, first_script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({
                        "supportsConfigurationDoneRequest": true,
                        "supportsTerminateRequest": true,
                    }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path_first } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => {
                    if arguments["expression"].as_str() == Some("late_after_restart") {
                        eval_answered_script.store(true, std::sync::atomic::Ordering::SeqCst);
                        peer.respond(
                            &message,
                            json!({
                                "result": "after-restart-value",
                                "type": "dict",
                                "variablesReference": 999,
                            }),
                        );
                    } else {
                        peer.respond(
                            &message,
                            json!({ "result": "0", "type": "int", "variablesReference": 0 }),
                        );
                    }
                }
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "first run stopped", |_| stopped_on(&first, 10));
    let model = model_of(&first, visual).unwrap();

    // Prepare the replacement session before triggering the in-flight evaluation
    // so adopt runs immediately on the UI thread before the first answer lands.
    let (second, second_script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path_second } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });
    wait(visual, "second run stopped", |_| stopped_on(&second, 10));

    // Start evaluation on `first`, then immediately restart-adopt `second` before the answer lands.
    model.update(visual, |model, cx| {
        model.evaluate("late_after_restart".into(), cx);
        model.adopt(second.clone(), true, cx);
    });
    model.read_with(visual, |model, _| {
        assert_eq!(model.root().id(), second.id());
        assert!(model.find_session(first.id()).is_none());
        assert!(
            model
                .console
                .iter()
                .any(|line| line.tone == Tone::Divider && line.text.as_ref() == "Restarted")
        );
    });

    wait(visual, "pre-restart evaluate answered", |_| {
        eval_answered.load(std::sync::atomic::Ordering::SeqCst)
    });
    wait(visual, "late post-restart answer printed flat", |cx| {
        model.read_with(cx, |model, _| {
            model.console.iter().any(|line| {
                line.tone == Tone::Result && line.text.as_ref() == "after-restart-value"
            })
        })
    });
    model.read_with(visual, |model, _| {
        let late = model
            .console
            .iter()
            .find(|line| line.text.as_ref() == "after-restart-value")
            .unwrap();
        assert!(
            late.evaluation.is_none(),
            "console answer arriving after restart must print as flat text with no live reference"
        );
    });

    finish(&first, first_script);
    finish(&second, second_script);
}

#[gpui::test]
fn manual_watch_refresh_ignores_older_in_flight_answer(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        assert!(watches::add(PROJECT, "racy".into(), cx));
    });

    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let (first_req_tx, first_req_rx) = std::sync::mpsc::channel::<()>();
    let first_answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let first_answered_script = first_answered.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        let mut first_eval = None;
        let mut racy_calls = 0usize;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" if arguments["expression"].as_str() == Some("racy") => {
                    racy_calls += 1;
                    if racy_calls == 1 {
                        first_eval = Some(message.clone());
                        let _ = first_req_tx.send(());
                    } else {
                        // Answer the newer manual refresh first, then deliver the older
                        // in-flight answer afterwards.
                        peer.respond(
                            &message,
                            json!({ "result": "fresh-value", "type": "str", "variablesReference": 0 }),
                        );
                        std::thread::sleep(Duration::from_millis(50));
                        if let Some(older) = first_eval.take() {
                            peer.respond(
                                &older,
                                json!({ "result": "stale-value", "type": "str", "variablesReference": 0 }),
                            );
                            first_answered_script.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                }
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let model = model_of(&session, visual).unwrap();
    wait(visual, "adapter received initial watch request", |_| {
        first_req_rx.try_recv().is_ok()
    });

    // Trigger manual "Refresh watches" while the first watch evaluation is still in flight.
    model.update(visual, |model, cx| model.force_refresh_watches(cx));
    wait(visual, "older watch answer delivered by adapter", |_| {
        first_answered.load(std::sync::atomic::Ordering::SeqCst)
    });
    wait(visual, "newer refresh answer landed", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { expression, row, .. }
                        if expression.as_ref() == "racy" && row.value.as_ref() == "fresh-value"
                )
            })
        })
    });
    visual.run_until_parked();
    model.read_with(visual, |model, _| {
        assert!(
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { expression, row, .. }
                        if expression.as_ref() == "racy" && row.value.as_ref() == "fresh-value"
                )
            }),
            "newer watch answer must remain displayed"
        );
        assert!(
            !model.watch_rows.iter().any(|row| {
                matches!(row, WatchRow::Tree { row, .. } if row.value.as_ref() == "stale-value")
            }),
            "older in-flight watch answer must not overwrite a newer manual refresh"
        );
    });

    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        watches::persist_now(cx);
    });
    finish(&session, script);
}

#[gpui::test]
fn evaluate_dialog_blocks_json_walk_during_eval_and_cancels_on_reeval_and_drop(
    cx: &mut TestAppContext,
) {
    use socode_core::code::dap::{EvaluateContext, JsonRepresentation};

    let (window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();

    let a_child_asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let a_child_asked_script = a_child_asked.clone();
    let reeval_child_asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reeval_child_asked_script = reeval_child_asked.clone();
    let drop_child_asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let drop_child_asked_script = drop_child_asked.clone();

    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" => match arguments["expression"].as_str().unwrap() {
                    "expr_a" => peer.respond(
                        &message,
                        json!({
                            "result": "{'from': {'tag': 'a'}}",
                            "type": "dict",
                            "variablesReference": 650,
                        }),
                    ),
                    "expr_b_slow" => {
                        std::thread::sleep(Duration::from_millis(30));
                        peer.respond(
                            &message,
                            json!({
                                "result": "{'from': 'b'}",
                                "type": "dict",
                                "variablesReference": 652,
                            }),
                        );
                    }
                    "expr_b_fast" => peer.respond(
                        &message,
                        json!({
                            "result": "{'from': 'b'}",
                            "type": "dict",
                            "variablesReference": 652,
                        }),
                    ),
                    "reeval_walk" => peer.respond(
                        &message,
                        json!({
                            "result": "{'nested': {'v': 1}}",
                            "type": "dict",
                            "variablesReference": 654,
                        }),
                    ),
                    "drop_walk" => peer.respond(
                        &message,
                        json!({
                            "result": "{'nested': {'v': 2}}",
                            "type": "dict",
                            "variablesReference": 656,
                        }),
                    ),
                    _ => peer.respond(
                        &message,
                        json!({ "result": "0", "type": "int", "variablesReference": 0 }),
                    ),
                },
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    650 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "'from'", "value": "{'tag': 'a'}", "type": "dict", "variablesReference": 651 },
                        ] }),
                    ),
                    651 => {
                        std::thread::sleep(Duration::from_millis(60));
                        a_child_asked_script.store(true, std::sync::atomic::Ordering::SeqCst);
                        peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'tag'", "value": "'a'", "type": "str", "variablesReference": 0 },
                            ] }),
                        );
                    }
                    652 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "'from'", "value": "'b'", "type": "str", "variablesReference": 0 },
                        ] }),
                    ),
                    654 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "'nested'", "value": "{'v': 1}", "type": "dict", "variablesReference": 655 },
                        ] }),
                    ),
                    655 => {
                        reeval_child_asked_script.store(true, std::sync::atomic::Ordering::SeqCst);
                        peer.respond(&message, json!({ "variables": [] }));
                    }
                    656 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "'nested'", "value": "{'v': 2}", "type": "dict", "variablesReference": 657 },
                        ] }),
                    ),
                    657 => {
                        drop_child_asked_script.store(true, std::sync::atomic::Ordering::SeqCst);
                        peer.respond(&message, json!({ "variables": [] }));
                    }
                    _ => peer.respond(&message, json!({ "variables": [] })),
                },
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let model = model_of(&session, visual).unwrap();

    visual.simulate_keystrokes("alt-f8");
    visual.run_until_parked();
    let dialog = window
        .update(visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .expect("dialog open")
        .downcast::<EvaluateDialog>()
        .unwrap();

    // 1. Opening the JSON tab while a new evaluation (`expr_b_slow`) is in flight
    // must not start a walk of the previous result (`expr_a`) or show `a`'s JSON under `b`.
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("expr_a".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "expr_a ready", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(dialog.outcome(), Some(DialogOutcome::Value { expression, .. }) if expression.as_ref() == "expr_a")
                && dialog.json_state() == Some(&JsonState::Idle)
        })
    });
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("expr_b_slow".into(), cx);
        dialog.evaluate(cx);
        assert!(dialog.is_evaluating());
        dialog.set_view(ResultView::Json, cx);
    });
    wait(visual, "expr_b_slow outcome", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(dialog.outcome(), Some(DialogOutcome::Value { expression, .. }) if expression.as_ref() == "expr_b_slow")
        })
    });
    visual.run_until_parked();
    assert!(
        !a_child_asked.load(std::sync::atomic::Ordering::SeqCst),
        "opening JSON during an in-flight evaluation must not walk the previous expression"
    );
    dialog.read_with(visual, |dialog, _| {
        assert_eq!(dialog.json_state(), Some(&JsonState::Idle));
    });
    dialog.update(visual, |dialog, cx| dialog.set_view(ResultView::Json, cx));
    wait(visual, "expr_b JSON ready", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.json_state(),
                Some(JsonState::Ready(JsonRepresentation::Available { text, .. }))
                    if text.contains("\"from\": \"b\"")
            )
        })
    });

    // 2. Re-evaluating cancels a pending/running walk and sends no further variables request.
    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("reeval_walk".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "reeval_walk outcome and root loaded", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(dialog.outcome(), Some(DialogOutcome::Value { expression, .. }) if expression.as_ref() == "reeval_walk")
                && dialog.rows().iter().any(|row| row.name.as_ref() == "'nested'")
        })
    });
    dialog.update(visual, |dialog, cx| {
        dialog.set_view(ResultView::Json, cx);
        dialog.set_expression("expr_b_fast".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "expr_b_fast outcome after re-eval", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(dialog.outcome(), Some(DialogOutcome::Value { expression, .. }) if expression.as_ref() == "expr_b_fast")
        })
    });
    session
        .evaluate("ping", Some(1010), EvaluateContext::Watch)
        .unwrap();
    visual.run_until_parked();
    assert!(
        !reeval_child_asked.load(std::sync::atomic::Ordering::SeqCst),
        "re-evaluating mid-walk must cancel the JSON walk before requesting nested variables"
    );

    // 3. Dropping the dialog cancels a pending/running walk and sends no further variables request.
    let drop_dialog = window
        .update(visual, |_, window, cx| {
            cx.new(|cx| EvaluateDialog::new(model.clone(), None, window, cx))
        })
        .unwrap();
    let weak_dialog = drop_dialog.downgrade();
    drop_dialog.update(visual, |dialog, cx| {
        dialog.set_expression("drop_walk".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "drop_walk outcome and root loaded", |cx| {
        drop_dialog.read_with(cx, |dialog, _| {
            matches!(dialog.outcome(), Some(DialogOutcome::Value { expression, .. }) if expression.as_ref() == "drop_walk")
                && dialog.rows().iter().any(|row| row.name.as_ref() == "'nested'")
        })
    });
    drop_dialog.update(visual, |dialog, cx| dialog.set_view(ResultView::Json, cx));
    drop(drop_dialog);
    visual.update(|_, _| {});
    assert!(
        weak_dialog.upgrade().is_none(),
        "dialog entity must be dropped"
    );
    visual.run_until_parked();
    session
        .evaluate("ping", Some(1010), EvaluateContext::Watch)
        .unwrap();
    assert!(
        !drop_child_asked.load(std::sync::atomic::Ordering::SeqCst),
        "dropping the dialog mid-walk must cancel the JSON walk before requesting nested variables"
    );

    finish(&session, script);
}

#[gpui::test]
fn evaluate_dialog_cancels_json_walk_on_session_change(cx: &mut TestAppContext) {
    use socode_core::code::dap::{EvaluateContext, JsonRepresentation};

    let (window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let child_app = app_path.clone();

    let session_child_asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let session_child_asked_script = session_child_asked.clone();

    let (child_port, child_adapter) = fake_listening(move |peer| {
        let mut attach = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "attach" => {
                    attach = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(attach.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "ChildThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 2010, "name": "child_fn", "line": 10, "column": 1,
                          "source": { "path": child_app } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 20, "expensive": false },
                    ] }),
                ),
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    let (parent, parent_script) = scripted_session(&path, "parent.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                    peer.request(
                        "startDebugging",
                        json!({
                            "request": "attach",
                            "configuration": {
                                "name": "child.py",
                                "connect": { "host": "127.0.0.1", "port": child_port },
                            },
                        }),
                    );
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "ParentThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "parent_fn", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" if arguments["expression"].as_str() == Some("session_walk") => peer
                    .respond(
                        &message,
                        json!({
                            "result": "{'nested': {'k': 1}}",
                            "type": "dict",
                            "variablesReference": 670,
                        }),
                    ),
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    670 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "'nested'", "value": "{'k': 1}", "type": "dict", "variablesReference": 671 },
                        ] }),
                    ),
                    671 => {
                        session_child_asked_script.store(true, std::sync::atomic::Ordering::SeqCst);
                        peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'k'", "value": "1", "type": "int", "variablesReference": 0 },
                            ] }),
                        );
                    }
                    _ => peer.respond(&message, json!({ "variables": [] })),
                },
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "parent stopped", |_| stopped_on(&parent, 10));
    wait(visual, "child session attached and stopped", |_| {
        parent
            .children()
            .first()
            .is_some_and(|child| stopped_on(child, 10))
    });
    let child = parent.children()[0].clone();
    let model = model_of(&parent, visual).unwrap();
    model.update(visual, |model, cx| model.select_session(parent.id(), cx));
    visual.run_until_parked();

    visual.simulate_keystrokes("alt-f8");
    visual.run_until_parked();
    let dialog = window
        .update(visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .expect("dialog open")
        .downcast::<EvaluateDialog>()
        .unwrap();

    dialog.update(visual, |dialog, cx| {
        dialog.set_expression("session_walk".into(), cx);
        dialog.evaluate(cx);
    });
    wait(visual, "session_walk outcome and root loaded", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(dialog.outcome(), Some(DialogOutcome::Value { expression, .. }) if expression.as_ref() == "session_walk")
                && dialog.rows().iter().any(|row| row.name.as_ref() == "'nested'")
        })
    });
    dialog.update(visual, |dialog, cx| dialog.set_view(ResultView::Json, cx));

    // Switch selected session while parent remains paused at the same stop epoch.
    model.update(visual, |model, cx| model.select_session(child.id(), cx));
    wait(visual, "session change marked JSON expired", |cx| {
        dialog.read_with(cx, |dialog, _| {
            matches!(
                dialog.json_state(),
                Some(JsonState::Ready(JsonRepresentation::Unavailable { reason }))
                    if reason.contains("expired")
            )
        })
    });
    std::thread::sleep(Duration::from_millis(50));
    parent
        .evaluate("ping", Some(1010), EvaluateContext::Watch)
        .unwrap();
    visual.run_until_parked();
    assert!(
        !session_child_asked.load(std::sync::atomic::Ordering::SeqCst),
        "changing the selected session mid-walk must cancel the JSON walk before requesting nested variables"
    );

    // Switching back to the original session within the same stop restores Idle.
    model.update(visual, |model, cx| model.select_session(parent.id(), cx));
    visual.run_until_parked();
    dialog.read_with(visual, |dialog, _| {
        assert_eq!(dialog.json_state(), Some(&JsonState::Idle));
        assert!(dialog.view_available(ResultView::Json));
    });

    parent.disconnect();
    drop(child);
    finish(&parent, parent_script);
    drop(child_adapter);
}

#[gpui::test]
fn watch_remove_and_readd_within_stop_ignores_older_in_flight_answer(cx: &mut TestAppContext) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        assert!(watches::add(PROJECT, "readded".into(), cx));
    });

    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let (first_req_tx, first_req_rx) = std::sync::mpsc::channel::<()>();
    let first_answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let first_answered_script = first_answered.clone();
    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        let mut first_eval = None;
        let mut calls = 0usize;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1010, "name": "work", "line": 10, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "evaluate" if arguments["expression"].as_str() == Some("readded") => {
                    calls += 1;
                    if calls == 1 {
                        first_eval = Some(message.clone());
                        let _ = first_req_tx.send(());
                    } else {
                        peer.respond(
                            &message,
                            json!({ "result": "new-after-readd", "type": "str", "variablesReference": 0 }),
                        );
                        std::thread::sleep(Duration::from_millis(50));
                        if let Some(older) = first_eval.take() {
                            peer.respond(
                                &older,
                                json!({ "result": "old-before-remove", "type": "str", "variablesReference": 0 }),
                            );
                            first_answered_script.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                }
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let model = model_of(&session, visual).unwrap();
    wait(visual, "adapter received initial watch request", |_| {
        first_req_rx.try_recv().is_ok()
    });

    // Remove and re-add the same watch expression within the same stop while the first request is in flight.
    model.update(visual, |model, cx| {
        assert!(model.remove_watch(0, cx));
    });
    model.update(visual, |model, cx| {
        assert!(model.add_watch("readded".into(), cx));
    });
    wait(visual, "older watch answer delivered by adapter", |_| {
        first_answered.load(std::sync::atomic::Ordering::SeqCst)
    });
    wait(visual, "re-added watch answer landed", |cx| {
        model.read_with(cx, |model, _| {
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { expression, row, .. }
                        if expression.as_ref() == "readded" && row.value.as_ref() == "new-after-readd"
                )
            })
        })
    });
    visual.run_until_parked();
    model.read_with(visual, |model, _| {
        assert!(
            model.watch_rows.iter().any(|row| {
                matches!(
                    row,
                    WatchRow::Tree { expression, row, .. }
                        if expression.as_ref() == "readded" && row.value.as_ref() == "new-after-readd"
                )
            }),
            "re-added watch answer must remain displayed"
        );
        assert!(
            !model.watch_rows.iter().any(|row| {
                matches!(row, WatchRow::Tree { row, .. } if row.value.as_ref() == "old-before-remove")
            }),
            "older in-flight watch answer from before removal must not match after re-adding"
        );
    });

    app(visual, |cx| {
        watches::clear(PROJECT, cx);
        watches::persist_now(cx);
    });
    finish(&session, script);
}

#[test]
fn explain_extracts_install_command_for_action_venv_and_surfaces_interpreter_errors() {
    use socode_core::code::dap::DapError;

    let missing_debugpy = DapError::ToolMissing {
        tool: "debugpy".into(),
        hint: "Install it in the action's environment: '/work/my project/venv3.14/bin/python' -m pip install debugpy".into(),
    };
    let (message, command) = super::launch::explain(&missing_debugpy);
    assert!(message.contains("debugpy was not found"), "{message}");
    assert!(message.contains("action's environment"), "{message}");
    assert_eq!(
        command.as_deref(),
        Some("'/work/my project/venv3.14/bin/python' -m pip install debugpy")
    );

    let missing_interpreter = DapError::Start(
        "The Python interpreter /work/project/venv3.14/bin/python was not found.".into(),
    );
    let (message, command) = super::launch::explain(&missing_interpreter);
    assert!(message.contains("venv3.14/bin/python"), "{message}");
    assert!(message.contains("not found"), "{message}");
    assert_eq!(command, None);
}

#[test]
fn console_values_are_told_apart_by_their_text() {
    use super::columns::{ValueKind, value_kind};
    for (value, kind) in [
        ("42", ValueKind::Number),
        ("-3.5", ValueKind::Number),
        ("1e-9", ValueKind::Number),
        ("0x1f", ValueKind::Number),
        ("2j", ValueKind::Number),
        ("'widget'", ValueKind::Text),
        ("\"widget\"", ValueKind::Text),
        ("b'raw'", ValueKind::Text),
        ("''", ValueKind::Text),
        ("None", ValueKind::Constant),
        ("True", ValueKind::Constant),
        ("undefined", ValueKind::Constant),
        ("Order(item='widget', quantity=3)", ValueKind::Object),
        ("shop.models.Order()", ValueKind::Object),
        ("<function total at 0x10f2a3b80>", ValueKind::Object),
        ("[1, 2, 3]", ValueKind::Plain),
        ("{'a': 1}", ValueKind::Plain),
        ("(1+2j)", ValueKind::Plain),
        ("'unbalanced", ValueKind::Plain),
        ("Nonesuch", ValueKind::Plain),
        ("-", ValueKind::Plain),
    ] {
        assert_eq!(value_kind(value), kind, "{value}");
    }
}

#[gpui::test]
fn debugpy_groups_helper_rows_under_protected_attributes_and_moves_len_to_parent(
    cx: &mut TestAppContext,
) {
    let (_window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let (_dir, path) = app_file();
    let app_path = path.to_string_lossy().into_owned();
    let group_fetches: Arc<Mutex<Vec<i64>>> = Arc::default();
    let group_fetches_script = group_fetches.clone();

    let (session, script) = scripted_session(&path, "app.py", move |peer| {
        let mut launch = None;
        let mut line = 10;
        let mut count = 2;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            let arguments = &message["arguments"];
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                    peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1000 + line, "name": "work", "line": line, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                    10 => peer.respond(
                        &message,
                        json!({ "variables": [
                            { "name": "checks", "value": "{'database': True, 'redis': True}",
                              "type": "dict", "variablesReference": 300 },
                        ] }),
                    ),
                    300 => {
                        let mut vars = vec![
                            json!({ "name": "special variables", "value": "", "variablesReference": 301 }),
                            json!({ "name": "function variables", "value": "", "variablesReference": 302 }),
                            json!({ "name": "class variables", "value": "", "variablesReference": 303 }),
                            json!({ "name": "protected variables", "value": "", "variablesReference": 304 }),
                            json!({ "name": "'database'", "value": "True", "type": "bool", "variablesReference": 0 }),
                            json!({ "name": "'redis'", "value": "True", "type": "bool", "variablesReference": 0 }),
                        ];
                        if count == 3 {
                            vars.push(json!({ "name": "'cache'", "value": "True", "type": "bool", "variablesReference": 0 }));
                        }
                        vars.push(json!({ "name": "len()", "value": count.to_string(), "type": "int", "variablesReference": 0 }));
                        peer.respond(&message, json!({ "variables": vars }));
                    }
                    reference @ 301..=304 => {
                        group_fetches_script.lock().unwrap().push(reference);
                        peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "__class__", "value": "<class 'dict'>", "type": "type", "variablesReference": 0 },
                            ] }),
                        );
                    }
                    _ => peer.respond(&message, json!({ "variables": [] })),
                },
                "next" => {
                    peer.respond(&message, json!({}));
                    line += 1;
                    count = 3;
                    peer.event("stopped", json!({ "reason": "step", "threadId": 1 }));
                }
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });

    wait(visual, "stopped", |_| stopped_on(&session, 10));
    let model = model_of(&session, visual).unwrap();
    wait(visual, "locals loaded", |cx| {
        model.read_with(cx, |model, _| {
            model
                .var_rows
                .iter()
                .any(|row| row.name.as_ref() == "checks")
        })
    });

    // Expand `checks`: real entries appear first, followed by one collapsed "Protected Attributes"
    // row, no `len()` row, and `dict: 2` on the parent row.
    let checks_path = model.read_with(visual, |model, _| {
        model
            .var_rows
            .iter()
            .find(|row| row.name.as_ref() == "checks")
            .unwrap()
            .path
            .clone()
    });
    model.update(visual, |model, cx| model.toggle(&checks_path, cx));
    wait(visual, "checks expanded", |cx| {
        model.read_with(cx, |model, _| {
            model
                .var_rows
                .iter()
                .any(|row| row.name.as_ref() == "'database'")
        })
    });
    model.read_with(visual, |model, _| {
        let checks = model
            .var_rows
            .iter()
            .find(|row| row.name.as_ref() == "checks")
            .unwrap();
        assert_eq!(checks.type_name.as_deref(), Some("dict: 2"));
        let children: Vec<(&str, VarKind, usize, bool)> = model
            .var_rows
            .iter()
            .filter(|row| row.depth >= 2)
            .map(|row| (row.name.as_ref(), row.kind.clone(), row.depth, row.expanded))
            .collect();
        assert_eq!(
            children,
            [
                ("'database'", VarKind::Variable, 2, false),
                ("'redis'", VarKind::Variable, 2, false),
                ("Protected Attributes", VarKind::Group, 2, false),
            ]
        );
        assert!(
            !model
                .var_rows
                .iter()
                .any(|row| row.name.as_ref() == "len()"),
            "len() row must be removed and shown on the parent type"
        );
    });
    assert!(
        group_fetches.lock().unwrap().is_empty(),
        "helper groups must not be fetched while Protected Attributes is collapsed"
    );

    // Expanding "Protected Attributes" reveals the debugpy groups without fetching their contents yet.
    let group_path = model.read_with(visual, |model, _| {
        model
            .var_rows
            .iter()
            .find(|row| row.name.as_ref() == "Protected Attributes")
            .unwrap()
            .path
            .clone()
    });
    model.update(visual, |model, cx| model.toggle(&group_path, cx));
    visual.run_until_parked();
    model.read_with(visual, |model, _| {
        let nested: Vec<(&str, usize, bool)> = model
            .var_rows
            .iter()
            .filter(|row| row.depth == 3)
            .map(|row| (row.name.as_ref(), row.depth, row.expanded))
            .collect();
        assert_eq!(
            nested,
            [
                ("special variables", 3, false),
                ("function variables", 3, false),
                ("class variables", 3, false),
                ("protected variables", 3, false),
            ]
        );
    });
    assert!(
        group_fetches.lock().unwrap().is_empty(),
        "expanding Protected Attributes must not fetch individual debugpy groups until expanded"
    );

    // Expanding "special variables" fetches only that group's children.
    let special_path = model.read_with(visual, |model, _| {
        model
            .var_rows
            .iter()
            .find(|row| row.name.as_ref() == "special variables")
            .unwrap()
            .path
            .clone()
    });
    model.update(visual, |model, cx| model.toggle(&special_path, cx));
    wait(visual, "special variables loaded", |cx| {
        model.read_with(cx, |model, _| {
            model
                .var_rows
                .iter()
                .any(|row| row.name.as_ref() == "__class__" && row.depth == 4)
        })
    });
    assert_eq!(*group_fetches.lock().unwrap(), [301]);

    // Stepping keeps the expansion path open across stops and updates the parent length to `dict: 3`.
    assert!(visual.update(|_, cx| sessions::act(Control::StepOver, cx)));
    wait(visual, "stepped to line 11", |_| stopped_on(&session, 11));
    wait(visual, "expanded path restored after step", |cx| {
        model.read_with(cx, |model, _| {
            model
                .var_rows
                .iter()
                .any(|row| row.name.as_ref() == "'cache'")
                && model
                    .var_rows
                    .iter()
                    .any(|row| row.name.as_ref() == "__class__" && row.depth == 4)
        })
    });
    model.read_with(visual, |model, _| {
        let checks = model
            .var_rows
            .iter()
            .find(|row| row.name.as_ref() == "checks")
            .unwrap();
        assert_eq!(checks.type_name.as_deref(), Some("dict: 3"));
    });

    // A non-debugpy session leaves rows with those names untouched.
    let (_go_dir, go_path) = app_file();
    let go_app = go_path.to_string_lossy().into_owned();
    let go_request = DebugRequest {
        adapter: "delve",
        kind: RequestKind::Launch,
        label: "main.go".into(),
        cwd: PROJECT.into(),
        arguments: json!({ "program": go_path, "console": "internalConsole" })
            .as_object()
            .unwrap()
            .clone(),
    };
    let (go_session, go_script) = services()
        .dap()
        .start_scripted(go_request, Actor::User, move |peer| {
            let mut launch = None;
            while let Some(message) = peer.next() {
                if message["type"] != json!("request") {
                    continue;
                }
                let arguments = &message["arguments"];
                match message["command"].as_str().unwrap_or_default() {
                    "initialize" => peer.respond(
                        &message,
                        json!({ "supportsConfigurationDoneRequest": true }),
                    ),
                    "launch" => {
                        launch = Some(message.clone());
                        peer.event("initialized", json!({}));
                    }
                    "configurationDone" => {
                        peer.respond(&message, json!({}));
                        peer.respond(launch.as_ref().unwrap(), json!({}));
                        peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                    }
                    "threads" => peer.respond(
                        &message,
                        json!({ "threads": [{ "id": 1, "name": "Goroutine 1" }] }),
                    ),
                    "stackTrace" => peer.respond(
                        &message,
                        json!({ "stackFrames": [
                            { "id": 1010, "name": "main", "line": 10, "column": 1,
                              "source": { "path": go_app } },
                        ] }),
                    ),
                    "scopes" => peer.respond(
                        &message,
                        json!({ "scopes": [
                            { "name": "Locals", "variablesReference": 10, "expensive": false },
                        ] }),
                    ),
                    "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                        10 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "checks", "value": "map[string]bool", "type": "map[string]bool", "variablesReference": 400 },
                            ] }),
                        ),
                        400 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "special variables", "value": "", "variablesReference": 401 },
                                { "name": "database", "value": "true", "type": "bool", "variablesReference": 0 },
                                { "name": "len()", "value": "2", "type": "int", "variablesReference": 0 },
                            ] }),
                        ),
                        _ => peer.respond(&message, json!({ "variables": [] })),
                    },
                    "disconnect" => {
                        peer.respond(&message, json!({}));
                        break;
                    }
                    _ => peer.respond(&message, json!({})),
                }
            }
        })
        .unwrap();
    wait(visual, "go session stopped", |_| {
        stopped_on(&go_session, 10)
    });
    let go_model = model_of(&go_session, visual).unwrap();
    wait(visual, "go locals loaded", |cx| {
        go_model.read_with(cx, |model, _| {
            model
                .var_rows
                .iter()
                .any(|row| row.name.as_ref() == "checks")
        })
    });
    let go_checks_path = go_model.read_with(visual, |model, _| {
        model
            .var_rows
            .iter()
            .find(|row| row.name.as_ref() == "checks")
            .unwrap()
            .path
            .clone()
    });
    go_model.update(visual, |model, cx| model.toggle(&go_checks_path, cx));
    wait(visual, "go checks expanded", |cx| {
        go_model.read_with(cx, |model, _| {
            model
                .var_rows
                .iter()
                .any(|row| row.name.as_ref() == "database")
        })
    });
    go_model.read_with(visual, |model, _| {
        let checks = model
            .var_rows
            .iter()
            .find(|row| row.name.as_ref() == "checks")
            .unwrap();
        assert_eq!(checks.type_name.as_deref(), Some("map[string]bool"));
        let children: Vec<&str> = model
            .var_rows
            .iter()
            .filter(|row| row.depth == 2)
            .map(|row| row.name.as_ref())
            .collect();
        assert_eq!(children, ["special variables", "database", "len()"]);
        assert!(
            !model
                .var_rows
                .iter()
                .any(|row| row.name.as_ref() == "Protected Attributes")
        );
    });

    finish(&go_session, go_script);
    finish(&session, script);
}

#[gpui::test]
fn editor_context_menu_offers_evaluate_expression_only_while_paused_and_prefills(
    cx: &mut TestAppContext,
) {
    use gpui::MouseDownEvent;

    let (window, mut visual, _) = shell(cx);
    let visual = &mut visual;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ctx_menu.py");
    let source = "def work(self, total):\n    return self.items.count + total\n";
    std::fs::write(&path, source).unwrap();
    let app_path = path.to_string_lossy().into_owned();

    // Open the file in the shell before any debug session exists.
    visual.update(|window, cx| {
        context::open_file(&app_path, Some((2, 1)), window, cx);
    });
    wait(visual, "editor focused", |cx| {
        app(cx, |cx| context::focused_file(cx).is_some())
    });

    let right_click_at = |offset: usize,
                          selection: Option<std::ops::Range<usize>>,
                          visual: &mut VisualTestContext| {
        let editor = app(visual, |cx| {
            context::focused_file(cx).unwrap().editor.upgrade().unwrap()
        });
        let has_selection = selection.is_some();
        let at = visual.update(|window, cx| {
            window.focus(&editor.read(cx).input.focus_handle(cx), cx);
            editor.update(cx, |editor, cx| {
                editor.input.update(cx, |input, cx| {
                    if let Some(range) = selection {
                        input.select_range(range, cx);
                    } else {
                        input.select_range(offset..offset, cx);
                    }
                });
            });
            editor.read(cx).input.read(cx).cursor_anchor()
        });
        visual.run_until_parked();
        let anchor = at
            .or_else(|| app(visual, |cx| editor.read(cx).input.read(cx).cursor_anchor()))
            .expect("editor cursor anchor");
        // For a selection, `cursor_anchor` sits at its right edge; step well inside it
        // so the right-click keeps the selection (matching `file_editor::context_menu` tests).
        let dx = if has_selection { px(-20.) } else { px(2.) };
        let pos = anchor.origin + point(dx, px(4.));
        visual.simulate_event(MouseDownEvent {
            button: MouseButton::Right,
            position: pos,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        visual.run_until_parked();
    };

    let count_offset = source.find("count").unwrap() + 2;

    // 1. With no debug session, the context menu opens without "Evaluate Expression…".
    right_click_at(count_offset, None, visual);
    assert!(
        visual.debug_bounds("menu-action-find").is_some(),
        "code context menu should open"
    );
    assert!(
        visual
            .debug_bounds("menu-action-evaluate-expression")
            .is_none(),
        "Evaluate Expression must be absent with no debug session"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // 2. Start a debug session that begins Running (not paused yet): row is still absent.
    let (session, script) = scripted_session(&path, "ctx_menu.py", move |peer| {
        let mut launch = None;
        while let Some(message) = peer.next() {
            if message["type"] != json!("request") {
                continue;
            }
            match message["command"].as_str().unwrap_or_default() {
                "initialize" => peer.respond(
                    &message,
                    json!({ "supportsConfigurationDoneRequest": true }),
                ),
                "launch" => {
                    launch = Some(message.clone());
                    peer.event("initialized", json!({}));
                }
                "configurationDone" => {
                    peer.respond(&message, json!({}));
                    peer.respond(launch.as_ref().unwrap(), json!({}));
                }
                "pause" => {
                    peer.respond(&message, json!({}));
                    peer.event("stopped", json!({ "reason": "pause", "threadId": 1 }));
                }
                "threads" => peer.respond(
                    &message,
                    json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                ),
                "stackTrace" => peer.respond(
                    &message,
                    json!({ "stackFrames": [
                        { "id": 1002, "name": "work", "line": 2, "column": 1,
                          "source": { "path": app_path } },
                    ] }),
                ),
                "scopes" => peer.respond(
                    &message,
                    json!({ "scopes": [
                        { "name": "Locals", "variablesReference": 10, "expensive": false },
                    ] }),
                ),
                "continue" => {
                    peer.respond(&message, json!({}));
                    peer.event("continued", json!({ "threadId": 1 }));
                }
                "disconnect" => {
                    peer.respond(&message, json!({}));
                    break;
                }
                _ => peer.respond(&message, json!({})),
            }
        }
    });
    wait(visual, "running session", |_| {
        session.state() == SessionState::Running
    });
    wait(visual, "model ready", |cx| model_of(&session, cx).is_some());

    right_click_at(count_offset, None, visual);
    assert!(visual.debug_bounds("menu-action-find").is_some());
    assert!(
        visual
            .debug_bounds("menu-action-evaluate-expression")
            .is_none(),
        "Evaluate Expression must be absent while the debug session is running"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // 3. Pause the session: right-clicking on `count` without a selection shows the row
    // and choosing it opens EvaluateDialog prefilled with `self.items.count`.
    session.threads().unwrap();
    assert!(visual.update(|_, cx| sessions::act(Control::Pause, cx)));
    wait(visual, "session paused", |_| stopped_on(&session, 2));

    right_click_at(count_offset, None, visual);
    let eval_row = visual
        .debug_bounds("menu-action-evaluate-expression")
        .expect("Evaluate Expression row must appear while paused");
    visual.simulate_click(eval_row.center(), Modifiers::default());
    visual.run_until_parked();
    let dialog = window
        .update(visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .expect("Evaluate Expression dialog should open")
        .downcast::<EvaluateDialog>()
        .unwrap();
    dialog.read_with(visual, |dialog, cx| {
        assert_eq!(dialog.expression(cx), "self.items.count");
        assert!(dialog.outcome().is_none());
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // 4. Right-clicking inside a selection prefills from the selection verbatim.
    let expr = "self.items.count + total";
    let start = source.find(expr).unwrap();
    right_click_at(start, Some(start..start + expr.len()), visual);
    let eval_row = visual
        .debug_bounds("menu-action-evaluate-expression")
        .expect("Evaluate Expression row must appear for a selection while paused");
    visual.simulate_click(eval_row.center(), Modifiers::default());
    visual.run_until_parked();
    let dialog = window
        .update(visual, |shell, _, _| shell.action_dialog_view())
        .unwrap()
        .expect("Evaluate Expression dialog should open for selection")
        .downcast::<EvaluateDialog>()
        .unwrap();
    dialog.read_with(visual, |dialog, cx| {
        assert_eq!(dialog.expression(cx), expr);
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // 5. Resuming hides the row again.
    visual.simulate_keystrokes("f5");
    wait(visual, "session resumed", |_| {
        session.state() == SessionState::Running
    });
    right_click_at(count_offset, None, visual);
    assert!(visual.debug_bounds("menu-action-find").is_some());
    assert!(
        visual
            .debug_bounds("menu-action-evaluate-expression")
            .is_none(),
        "Evaluate Expression must disappear once the session resumes"
    );

    finish(&session, script);
}
