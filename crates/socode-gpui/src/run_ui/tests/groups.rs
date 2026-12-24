//! Run groups through a real shell: members started in order with a delay and
//! a port wait, the three answers to a failed start, a member that ends later,
//! members that run already, Stop all and the footer's rows. The processes are
//! short `sh -c` scripts.
use super::{
    footer::{disabled_of, shape, value_of},
    *,
};
use serde_json::{Value, json};
use socode_core::code::{
    dap::{Actor, Console, LaunchOptions, Session, SessionId, SessionState, derive, fake::Peer},
    run::{
        GroupMember, MemberMode, OnFailedStart, OnMemberExit, RunEvent, RunGroup, StartOrder, Wait,
    },
};
use std::{net::TcpListener, thread::JoinHandle};

const GROUP: &str = "Dev environment";

fn free_port() -> u16 {
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    probe.local_addr().unwrap().port()
}

fn member(config: &str, label: &str, wait: Wait) -> GroupMember {
    GroupMember {
        config: config.into(),
        label: label.into(),
        wait,
        ..GroupMember::default()
    }
}

impl Fixture {
    /// Saves `group` with the project's runs and returns its id.
    fn define(&mut self, group: RunGroup) -> String {
        let project = self.project.clone();
        let id = self.feature(move |window, cx| {
            let mut runs = settings::runs(&project, cx);
            let id = runs.add_group(group);
            settings::save_runs(&project, runs, window, cx);
            id
        });
        self.visual.run_until_parked();
        id
    }

    /// Three configurations that run until stopped, and a group of them in
    /// list order. `tune` changes the group before it is saved.
    fn dev_group(&mut self, tune: impl FnOnce(&mut RunGroup)) -> String {
        let ids = self.configure(&[
            ("Tunnel", "sh -c 'echo tunnel; sleep 30'"),
            ("Backend", "sh -c 'echo backend; sleep 30'"),
            ("Frontend", "sh -c 'echo frontend; sleep 30'"),
        ]);
        let mut group = RunGroup::named(GROUP);
        for (id, name) in ids.iter().zip(["Tunnel", "Backend", "Frontend"]) {
            group.add_member(id, name);
        }
        tune(&mut group);
        self.define(group)
    }

    fn press_group(&mut self, id: &str) {
        self.pick(&format!("group-go:{id}"));
    }

    /// As `wait`, and time moves on: delays and port checks happen on the
    /// executor's clock, which a test has to push.
    fn wait_ticking(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        for _ in 0..1500 {
            self.visual.run_until_parked();
            if done(self) {
                return;
            }
            let step = Duration::from_millis(300);
            self.visual.cx.executor().advance_clock(step);
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
    }

    /// Lets real time pass until `done`, which sees the fixture.
    fn wait_for(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        for _ in 0..1500 {
            self.visual.run_until_parked();
            if done(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
    }

    /// Lets the executor settle for a moment of real time, for something that
    /// must not happen.
    fn settle(&mut self) {
        for _ in 0..20 {
            self.visual.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn labels(&self) -> Vec<String> {
        self.runs().into_iter().map(|info| info.label).collect()
    }

    fn running_labels(&self) -> Vec<String> {
        (self.runs().into_iter())
            .filter(|info| info.state.is_running())
            .map(|info| info.label)
            .collect()
    }

    fn state_of(&self, label: &str) -> RunState {
        let info = self.runs().into_iter().find(|info| info.label == label);
        info.unwrap_or_else(|| panic!("no run {label}")).state
    }

    fn notice(&mut self) -> String {
        self.visual
            .update(|_, cx| start::last_notice(cx).unwrap_or_default())
    }

    /// Ends whatever of this project still runs, so no test leaves a process.
    fn end_all(&mut self) {
        for info in self.runs() {
            services().runs().stop(info.id);
        }
        self.wait_for("every run to end", |fx| {
            fx.runs().iter().all(|info| !info.state.is_running())
        });
        for session in services().dap().sessions() {
            services().dap().remove(session.id());
        }
    }
}

/// How the scripted debug adapter behaves for a group test.
#[derive(Clone, Default)]
struct DebugScript {
    /// Pause at a breakpoint right after configuration.
    pause_at_start: bool,
    /// Exit code sent when the session is resumed.
    exit_code: i32,
    /// If set, refuse `initialize` with this sentence so the start fails.
    fail_initialize: Option<&'static str>,
    /// If set, wait for a message here before emitting `terminated` after `terminate`.
    terminate_gate: Option<async_channel::Receiver<()>>,
}

fn run_script(peer: &mut Peer, script: DebugScript) {
    let mut launch_req: Option<Value> = None;
    while let Some(message) = peer.next() {
        if message["type"] != json!("request") {
            continue;
        }
        match message["command"].as_str().unwrap_or_default() {
            "initialize" => {
                if let Some(reason) = script.fail_initialize {
                    peer.refuse(&message, reason);
                    return;
                }
                peer.respond(
                    &message,
                    json!({
                        "supportsConfigurationDoneRequest": true,
                        "supportsTerminateRequest": true,
                    }),
                );
            }
            "launch" => {
                launch_req = Some(message.clone());
                peer.event("initialized", json!({}));
            }
            "configurationDone" => {
                peer.respond(&message, json!({}));
                if let Some(req) = launch_req.take() {
                    peer.respond(&req, json!({}));
                }
                if script.pause_at_start {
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
                    { "id": 1, "name": "main", "line": 1, "column": 1 }
                ] }),
            ),
            "continue" => {
                peer.respond(&message, json!({}));
                peer.event("exited", json!({ "exitCode": script.exit_code }));
                peer.event("terminated", json!({}));
                return;
            }
            "terminate" => {
                peer.respond(&message, json!({}));
                if let Some(gate) = &script.terminate_gate {
                    let _ = gate.recv_blocking();
                }
                peer.event("terminated", json!({}));
                return;
            }
            "disconnect" => {
                peer.respond(&message, json!({}));
                return;
            }
            _ => peer.respond(&message, json!({})),
        }
    }
}

/// What was started under the debugger, with how each start ended.
type Launches = Rc<RefCell<Vec<(Spawn, Result<SessionId, String>)>>>;

struct ScriptedDebugger {
    launches: Launches,
    threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl ScriptedDebugger {
    fn install(fx: &mut Fixture, script: DebugScript) -> Self {
        let launches: Launches = Rc::default();
        let threads: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::default();
        let recorded = launches.clone();
        let handles = threads.clone();
        fx.visual.update(|_, cx| {
            launch::set_debugger(
                Rc::new(move |spawn, _checkout, _window, _cx| {
                    let options = LaunchOptions {
                        console: Console::InternalConsole,
                        ..LaunchOptions::default()
                    };
                    let request = match derive(&spawn, &options) {
                        Some(request) => request,
                        None => {
                            let err = format!("\"{}\" cannot be debugged.", spawn.label);
                            recorded.borrow_mut().push((spawn, Err(err.clone())));
                            return launch::resolved(Err(err));
                        }
                    };
                    let script = script.clone();
                    let result =
                        services()
                            .dap()
                            .start_scripted(request, Actor::User, move |peer| {
                                run_script(peer, script)
                            });
                    let outcome = match result {
                        Ok((session, thread)) => {
                            handles.lock().unwrap().push(thread);
                            Ok(session.id())
                        }
                        Err(error) => Err(error.to_string()),
                    };
                    recorded.borrow_mut().push((spawn, outcome.clone()));
                    launch::resolved(outcome)
                }),
                cx,
            );
        });
        Self { launches, threads }
    }

    fn session(&self, index: usize) -> Arc<Session> {
        let id = self.launches.borrow()[index]
            .1
            .clone()
            .expect("the scripted session started");
        services().dap().get(id).expect("session in manager")
    }

    fn finish(self, fx: &mut Fixture) {
        fx.end_all();
        for thread in std::mem::take(&mut *self.threads.lock().unwrap()) {
            let _ = thread.join();
        }
    }
}

fn debug_member(config: &str, label: &str, wait: Wait) -> GroupMember {
    GroupMember {
        config: config.into(),
        label: label.into(),
        mode: MemberMode::Debug,
        wait,
        ..GroupMember::default()
    }
}

#[gpui::test]
fn a_sequential_group_starts_in_order_waiting_a_delay_and_then_a_port(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    let port = free_port();
    let group = fx.dev_group(|group| {
        group.members[0].wait = Wait::Seconds(1);
        group.members[1].wait = Wait::Port(port);
    });
    let events = services().runs().subscribe();
    fx.press_group(&group);
    fx.started(1);
    assert_eq!(fx.labels(), ["Dev environment: Tunnel"]);
    // A second press while it starts is refused, not a second sequence.
    fx.press_group(&group);
    fx.settle();
    assert_eq!(fx.runs().len(), 1);
    assert_eq!(
        fx.notice(),
        "\u{201c}Dev environment\u{201d} is still starting."
    );
    // The footer says what the group waits for, as one row with its
    // running members under it.
    let menu = fx.menu();
    assert_eq!(
        shape(&menu)[..3],
        [
            "[Running]",
            "Dev environment > Show output, Restart, Stop",
            "Tunnel > Show output, Stop",
        ]
    );
    assert_eq!(
        value_of(&menu, "Dev environment").as_deref(),
        Some("waiting for Tunnel")
    );
    fx.settle();
    assert_eq!(fx.labels().len(), 1, "the delay has not passed");

    fx.wait_ticking("the second member", |fx| fx.runs().len() == 2);
    assert_eq!(fx.labels()[1], "Dev environment: Backend");
    for _ in 0..8 {
        fx.visual.run_until_parked();
        fx.visual
            .cx
            .executor()
            .advance_clock(Duration::from_millis(300));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fx.runs().len(), 2, "the port is not open yet");
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("the port is free");
    fx.wait_ticking("the third member", |fx| fx.runs().len() == 3);
    assert_eq!(
        fx.labels(),
        [
            "Dev environment: Tunnel",
            "Dev environment: Backend",
            "Dev environment: Frontend"
        ]
    );
    assert_eq!(fx.tabs(), 3);
    assert_eq!(fx.running_labels().len(), 3);

    // The menu lists the group as one row, and its members under it.
    let menu = shape(&fx.menu());
    assert_eq!(
        menu[..5],
        [
            "[Running]",
            "Dev environment > Show output, Restart, Stop",
            "Tunnel > Show output, Stop",
            "Backend > Show output, Stop",
            "Frontend > Show output, Stop",
        ]
    );
    assert_eq!(
        menu[5..11],
        [
            "[Groups]",
            "Dev environment > Edit group, Start group",
            "[Actions]",
            "Tunnel > Edit action, Run",
            "Backend > Edit action, Run",
            "Frontend > Edit action, Run",
        ]
    );
    let project = fx.project.clone();
    assert_eq!(
        fx.visual
            .update(|_, cx| crate::run_ui::footer::running_count(&project, cx)),
        3
    );

    // Stop all ends the members last first.
    fx.press(
        &format!("group-show:{group}"),
        &format!("group-stop:{group}"),
    );
    fx.wait_for("every member to stop", |fx| fx.running_labels().is_empty());
    let asked: Vec<String> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            RunEvent::StopRequested(id) => services().runs().get(id).map(|info| info.label),
            _ => None,
        })
        .collect();
    assert_eq!(
        asked,
        [
            "Dev environment: Frontend",
            "Dev environment: Backend",
            "Dev environment: Tunnel"
        ]
    );
    for label in fx.labels() {
        assert_eq!(fx.state_of(&label), RunState::Stopped, "{label}");
    }
    assert!(!shape(&fx.menu()).contains(&"[Running]".to_owned()));
    drop(listener);
    fx.end_all();
}

#[gpui::test]
fn a_member_that_ends_before_its_wait_leaves_the_first_running_and_the_third_unstarted(
    cx: &mut TestAppContext,
) {
    let mut fx = Fixture::new(&[], cx);
    let ids = fx.configure(&[
        ("Tunnel", "sh -c 'sleep 30'"),
        ("Backend", "sh -c 'exit 3'"),
        ("Frontend", "sh -c 'sleep 30'"),
    ]);
    let mut spec = RunGroup::named("Dev");
    spec.members = vec![
        member(&ids[0], "Tunnel", Wait::None),
        member(&ids[1], "Backend", Wait::Seconds(30)),
        member(&ids[2], "Frontend", Wait::None),
    ];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.wait_for("the failure", |fx| {
        fx.runs()
            .iter()
            .any(|info| info.state == RunState::Exited(Some(3)))
    });
    fx.settle();
    assert_eq!(
        fx.labels(),
        ["Dev: Tunnel", "Dev: Backend"],
        "the third never starts"
    );
    assert_eq!(fx.running_labels(), ["Dev: Tunnel"]);
    assert_eq!(
        fx.notice(),
        "\u{201c}Dev\u{201d} did not start the rest. \u{201c}Backend\u{201d} exited with code 3 before it was ready."
    );
    fx.end_all();
}

#[gpui::test]
fn the_same_failure_stops_the_first_member_when_the_group_says_so(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    let ids = fx.configure(&[
        ("Tunnel", "sh -c 'sleep 30'"),
        ("Backend", "sh -c 'exit 3'"),
    ]);
    let mut spec = RunGroup::named("Dev");
    spec.on_failed_start = OnFailedStart::StopGroup;
    spec.members = vec![
        member(&ids[0], "Tunnel", Wait::None),
        member(&ids[1], "Backend", Wait::Seconds(30)),
    ];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.wait_for("the first member to be stopped", |fx| {
        fx.runs()
            .iter()
            .any(|info| info.label == "Dev: Tunnel" && info.state == RunState::Stopped)
    });
    assert!(fx.running_labels().is_empty());
    assert!(
        fx.notice().starts_with("\u{201c}Dev\u{201d} was stopped."),
        "{}",
        fx.notice()
    );
    fx.end_all();
}

#[gpui::test]
fn a_failed_start_that_is_skipped_goes_on_with_the_next_member(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    // The second member needs a file, which nothing has focused.
    let ids = fx.configure(&[
        ("Tunnel", "sh -c 'sleep 30'"),
        ("Needs a file", "sh -c 'echo $FILE_NAME'"),
        ("Frontend", "sh -c 'sleep 30'"),
    ]);
    let mut spec = RunGroup::named("Dev");
    spec.on_failed_start = OnFailedStart::Continue;
    spec.members = vec![
        member(&ids[0], "Tunnel", Wait::None),
        member(&ids[1], "Needs a file", Wait::None),
        member(&ids[2], "Frontend", Wait::None),
    ];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.started(2);
    fx.settle();
    assert_eq!(fx.labels(), ["Dev: Tunnel", "Dev: Frontend"]);
    assert!(fx.notice().contains("Needs a file"), "{}", fx.notice());
    fx.end_all();
}

#[gpui::test]
fn a_member_that_ends_later_stops_the_group_or_leaves_the_others(cx: &mut TestAppContext) {
    for stop in [true, false] {
        let mut fx = Fixture::new(&[], cx);
        let ids = fx.configure(&[
            ("Tunnel", "sh -c 'sleep 30'"),
            ("Backend", "sh -c 'sleep 0.3'"),
        ]);
        let mut spec = RunGroup::named("Dev");
        spec.on_member_exit = match stop {
            true => OnMemberExit::StopGroup,
            false => OnMemberExit::LeaveOthers,
        };
        spec.members = vec![
            member(&ids[0], "Tunnel", Wait::None),
            member(&ids[1], "Backend", Wait::None),
        ];
        let group = fx.define(spec);
        fx.press_group(&group);
        fx.wait_for("the second member to end", |fx| {
            fx.runs()
                .iter()
                .any(|info| info.label == "Dev: Backend" && !info.state.is_running())
        });
        match stop {
            true => {
                fx.wait_for("the first member to be stopped", |fx| {
                    fx.running_labels().is_empty()
                });
                assert_eq!(fx.state_of("Dev: Tunnel"), RunState::Stopped);
                assert!(fx.notice().contains("Backend"), "{}", fx.notice());
            }
            false => {
                fx.settle();
                assert_eq!(fx.running_labels(), ["Dev: Tunnel"]);
            }
        }
        fx.end_all();
    }
}

#[gpui::test]
fn a_member_stopped_by_hand_never_stops_the_group(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    let group = fx.dev_group(|group| {
        group.on_member_exit = OnMemberExit::StopGroup;
        group.on_failed_start = OnFailedStart::StopGroup;
    });
    fx.press_group(&group);
    fx.started(3);
    fx.wait_for("the members to run", |fx| fx.running_labels().len() == 3);
    // The member's own Stop button, on its row under the group's.
    let backend = fx.runs()[1].id;
    fx.press(
        &format!("run:show:{}", backend.0),
        &format!("run:stop:{}", backend.0),
    );
    fx.wait_for("the member to stop", |fx| {
        fx.state_of("Dev environment: Backend") == RunState::Stopped
    });
    fx.settle();
    assert_eq!(
        fx.running_labels(),
        ["Dev environment: Tunnel", "Dev environment: Frontend"]
    );
    fx.end_all();
}

#[gpui::test]
fn pressing_a_group_again_starts_only_what_is_missing(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    let port = free_port();
    let _open = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let ids = fx.configure(&[
        ("Tunnel", "sh -c 'echo tunnel; sleep 30'"),
        ("Backend", "sh -c 'echo backend; sleep 30'"),
    ]);
    let mut spec = RunGroup::named("Dev");
    spec.members = vec![
        member(&ids[0], "Tunnel", Wait::Port(port)),
        member(&ids[1], "Backend", Wait::None),
    ];
    let group = fx.define(spec);
    // The first member runs already, on its own.
    fx.pick(&format!("go:{}", ids[0]));
    fx.started(1);
    let tunnel = fx.runs()[0].id;
    fx.wait("the tunnel to run", |_| {
        services()
            .runs()
            .get(tunnel)
            .is_some_and(|i| i.state.is_running())
    });

    fx.press_group(&group);
    fx.wait_ticking("the backend", |fx| fx.runs().len() == 2);
    fx.settle();
    assert_eq!(
        fx.labels(),
        ["Tunnel", "Dev: Backend"],
        "the tunnel was not restarted"
    );
    assert!(services().runs().get(tunnel).unwrap().state.is_running());

    // With everything running, a press starts nothing.
    fx.press_group(&group);
    fx.settle();
    assert_eq!(fx.runs().len(), 2);
    assert_eq!(fx.running_labels().len(), 2);
    fx.end_all();
}

#[gpui::test]
fn a_parallel_group_starts_everything_at_once(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    let group = fx.dev_group(|group| {
        group.order = StartOrder::Parallel;
        // Ignored in a parallel group.
        group.members[0].wait = Wait::Port(1);
    });
    fx.press_group(&group);
    fx.wait_for("all three runs", |fx| fx.running_labels().len() == 3);
    let mut labels = fx.labels();
    labels.sort();
    assert_eq!(
        labels,
        [
            "Dev environment: Backend",
            "Dev environment: Frontend",
            "Dev environment: Tunnel"
        ]
    );
    fx.end_all();
}

#[gpui::test]
fn a_member_whose_configuration_is_gone_is_skipped_and_a_group_of_gone_members_says_so(
    cx: &mut TestAppContext,
) {
    let mut fx = Fixture::new(&[], cx);
    let ids = fx.configure(&[("Tunnel", "sh -c 'sleep 30'")]);
    let mut spec = RunGroup::named("Dev");
    spec.members = vec![
        member("gone", "Backend", Wait::None),
        member(&ids[0], "Tunnel", Wait::None),
    ];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.started(1);
    assert_eq!(fx.labels(), ["Dev: Tunnel"]);
    assert!(
        fx.notice().contains("\u{201c}Backend\u{201d} is skipped"),
        "{}",
        fx.notice()
    );
    fx.end_all();

    let mut all_gone = RunGroup::named("Lost");
    all_gone.members = vec![member("gone", "Backend", Wait::None)];
    let lost = fx.define(all_gone);
    fx.press_group(&lost);
    fx.settle();
    assert_eq!(
        fx.notice(),
        "\u{201c}Lost\u{201d} cannot start: none of its run configurations exist any more."
    );
}

#[gpui::test]
fn quick_open_has_a_run_and_a_stop_command_for_a_group(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    let group = fx.dev_group(|_| {});
    let scope = Scope {
        project: fx.project.clone(),
        folder: fx.project.clone(),
    };
    let titles = |fx: &mut Fixture| -> Vec<String> {
        fx.visual.update(|_, cx| {
            (commands::commands(&scope, cx).iter())
                .map(|command| command.title.to_string())
                .filter(|title| title.contains(GROUP))
                .collect()
        })
    };
    assert_eq!(titles(&mut fx), ["Run: Dev environment"]);
    let command = fx.visual.update(|_, cx| {
        (commands::commands(&scope, cx).into_iter())
            .find(|command| command.title == "Run: Dev environment")
            .unwrap()
    });
    fx.feature(|window, cx| (command.run)(window, cx));
    fx.wait_for("every member", |fx| fx.running_labels().len() == 3);
    assert_eq!(
        titles(&mut fx),
        ["Run: Dev environment", "Run: Stop Dev environment"]
    );
    let stop = fx.visual.update(|_, cx| {
        (commands::commands(&scope, cx).into_iter())
            .find(|command| command.title == "Run: Stop Dev environment")
            .unwrap()
    });
    fx.feature(|window, cx| (stop.run)(window, cx));
    fx.wait_for("every member to stop", |fx| fx.running_labels().is_empty());
    let _ = group;
    fx.end_all();
}

#[gpui::test]
fn a_group_with_debug_and_run_members_starts_both_and_stops_both(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[("app.py", "print('api')\n")], cx);
    let debugger = ScriptedDebugger::install(
        &mut fx,
        DebugScript {
            pause_at_start: true,
            ..DebugScript::default()
        },
    );
    let ids = fx.configure(&[
        ("API", "$PYTHON app.py"),
        ("Worker", "sh -c 'echo worker; sleep 30'"),
    ]);
    let mut spec = RunGroup::named("Dev");
    spec.members = vec![
        debug_member(&ids[0], "API", Wait::None),
        member(&ids[1], "Worker", Wait::None),
    ];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.wait_for("both members to start", |fx| {
        debugger.launches.borrow().len() == 1 && fx.running_labels() == ["Dev: Worker"]
    });
    let session = debugger.session(0);
    fx.wait_for("the debug member to pause at its breakpoint", |_| {
        matches!(session.state(), SessionState::Stopped(_))
    });
    assert_eq!(session.label(), "Dev: API");
    assert_eq!(fx.labels(), ["Dev: Worker"], "API went to the debugger");

    // The footer lists the running group with the debugged member under it,
    // marked as debugging (paused at its breakpoint), and does not duplicate
    // it as a standalone debug session row.
    let revealed: Rc<RefCell<Vec<SessionId>>> = Rc::default();
    let seen = revealed.clone();
    fx.visual.update(|_, cx| {
        launch::set_debug_revealer(Rc::new(move |id, _| seen.borrow_mut().push(id)), cx);
    });
    let menu = fx.menu();
    assert_eq!(
        shape(&menu)[..4],
        [
            "[Running]",
            "Dev > Show debugger, Restart, Stop",
            "API > Show debugger, Stop",
            "Worker > Show output, Stop",
        ]
    );
    assert!(
        !shape(&menu).iter().any(|row| row.starts_with("Debugging ")),
        "grouped debug member must not appear twice: {:?}",
        shape(&menu)
    );
    assert_eq!(value_of(&menu, "Dev").as_deref(), Some("2 of 2 running"));
    assert_eq!(
        value_of(&menu, "API").as_deref(),
        Some("debugging \u{00b7} paused")
    );
    let api_icon = menu.iter().find_map(|item| match item {
        MenuItem::Action(action) if action.label.as_ref() == "API" => action.icon,
        _ => None,
    });
    assert_eq!(api_icon, Some("bug"));
    let project = fx.project.clone();
    assert_eq!(
        fx.visual
            .update(|_, cx| crate::run_ui::footer::running_count(&project, cx)),
        2
    );
    fx.pick(&format!("debug-show:{}", session.id()));
    assert_eq!(*revealed.borrow(), [session.id()]);

    // Pressing the group again while API is paused at a breakpoint and Worker
    // runs does not start a second copy of either member.
    fx.press_group(&group);
    fx.settle();
    assert_eq!(debugger.launches.borrow().len(), 1);
    assert_eq!(fx.runs().len(), 1);

    // Stopping the group ends both the debug session and the run member.
    fx.press(
        &format!("group-show:{group}"),
        &format!("group-stop:{group}"),
    );
    fx.wait_for("both members to stop", |fx| {
        session.state().is_terminated() && fx.running_labels().is_empty()
    });
    assert_eq!(fx.state_of("Dev: Worker"), RunState::Stopped);
    assert!(!shape(&fx.menu()).contains(&"[Running]".to_owned()));
    assert_eq!(
        fx.visual
            .update(|_, cx| crate::run_ui::footer::running_count(&project, cx)),
        0
    );
    drop(session);
    debugger.finish(&mut fx);
}

#[gpui::test]
fn a_sequential_group_waits_for_a_debug_members_port_before_starting_the_next(
    cx: &mut TestAppContext,
) {
    let mut fx = Fixture::new(&[("api.py", "print('api')\n")], cx);
    let debugger = ScriptedDebugger::install(&mut fx, DebugScript::default());
    let port = free_port();
    let ids = fx.configure(&[
        ("API", "$PYTHON api.py"),
        ("Frontend", "sh -c 'echo frontend; sleep 30'"),
    ]);
    let mut spec = RunGroup::named("Dev");
    spec.members = vec![
        debug_member(&ids[0], "API", Wait::Port(port)),
        member(&ids[1], "Frontend", Wait::None),
    ];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.wait_for("the debug session to start", |_| {
        debugger.launches.borrow().len() == 1
    });
    for _ in 0..8 {
        fx.visual.run_until_parked();
        fx.visual
            .cx
            .executor()
            .advance_clock(Duration::from_millis(300));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(fx.runs().is_empty(), "Frontend waits for API's port");

    let listener = TcpListener::bind(("127.0.0.1", port)).expect("the port is free");
    fx.wait_ticking("Frontend after port opens", |fx| {
        fx.running_labels() == ["Dev: Frontend"]
    });
    drop(listener);
    debugger.finish(&mut fx);
}

#[gpui::test]
fn a_debug_member_whose_adapter_fails_follows_on_failed_start_with_its_sentence(
    cx: &mut TestAppContext,
) {
    let mut fx = Fixture::new(&[("api.py", "print('api')\n")], cx);
    let debugger = ScriptedDebugger::install(
        &mut fx,
        DebugScript {
            fail_initialize: Some("debugpy was not found in this environment."),
            ..DebugScript::default()
        },
    );
    let ids = fx.configure(&[
        ("Tunnel", "sh -c 'sleep 30'"),
        ("API", "$PYTHON api.py"),
        ("Frontend", "sh -c 'sleep 30'"),
    ]);
    let mut spec = RunGroup::named("Dev");
    spec.on_failed_start = OnFailedStart::StopGroup;
    spec.members = vec![
        member(&ids[0], "Tunnel", Wait::None),
        debug_member(&ids[1], "API", Wait::None),
        member(&ids[2], "Frontend", Wait::None),
    ];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.wait_for("Tunnel to be stopped after adapter failure", |fx| {
        fx.runs()
            .iter()
            .any(|info| info.label == "Dev: Tunnel" && info.state == RunState::Stopped)
    });
    fx.settle();
    assert_eq!(fx.labels(), ["Dev: Tunnel"], "Frontend never started");
    let notice = fx.notice();
    assert!(
        notice.contains("debugpy was not found in this environment."),
        "expected adapter error in notice: {notice}"
    );
    assert!(
        !notice.contains("The window is not ready yet."),
        "unexpected fallback notice: {notice}"
    );
    debugger.finish(&mut fx);
}

#[gpui::test]
fn a_debug_session_that_exits_stops_the_group_when_configured(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[("api.py", "print('api')\n")], cx);
    let debugger = ScriptedDebugger::install(
        &mut fx,
        DebugScript {
            pause_at_start: true,
            exit_code: 2,
            ..DebugScript::default()
        },
    );
    let ids = fx.configure(&[("API", "$PYTHON api.py"), ("Worker", "sh -c 'sleep 30'")]);
    let mut spec = RunGroup::named("Dev");
    spec.on_member_exit = OnMemberExit::StopGroup;
    spec.members = vec![
        debug_member(&ids[0], "API", Wait::None),
        member(&ids[1], "Worker", Wait::None),
    ];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.wait_for("both members", |fx| {
        debugger.launches.borrow().len() == 1 && fx.running_labels() == ["Dev: Worker"]
    });
    let session = debugger.session(0);
    fx.wait_for("API to pause", |_| {
        matches!(session.state(), SessionState::Stopped(_))
    });
    // Continuing makes the scripted debuggee exit with code 2.
    session.resume(None);
    fx.wait_for("API to terminate", |_| session.state().is_terminated());
    fx.wait_for("Worker to be stopped", |fx| fx.running_labels().is_empty());
    assert_eq!(fx.state_of("Dev: Worker"), RunState::Stopped);
    assert!(fx.notice().contains("API"), "{}", fx.notice());
    drop(session);
    debugger.finish(&mut fx);
}

#[gpui::test]
fn a_debug_session_that_exits_leaves_others_running_by_default(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[("api.py", "print('api')\n")], cx);
    let debugger = ScriptedDebugger::install(
        &mut fx,
        DebugScript {
            pause_at_start: true,
            exit_code: 2,
            ..DebugScript::default()
        },
    );
    let ids = fx.configure(&[("API", "$PYTHON api.py"), ("Worker", "sh -c 'sleep 30'")]);
    let mut spec = RunGroup::named("Dev");
    spec.on_member_exit = OnMemberExit::LeaveOthers;
    spec.members = vec![
        debug_member(&ids[0], "API", Wait::None),
        member(&ids[1], "Worker", Wait::None),
    ];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.wait_for("both members", |fx| {
        debugger.launches.borrow().len() == 1 && fx.running_labels() == ["Dev: Worker"]
    });
    let session = debugger.session(0);
    fx.wait_for("API to pause", |_| {
        matches!(session.state(), SessionState::Stopped(_))
    });
    session.resume(None);
    fx.wait_for("API to terminate", |_| session.state().is_terminated());
    fx.settle();
    assert_eq!(fx.running_labels(), ["Dev: Worker"]);
    drop(session);
    debugger.finish(&mut fx);
}

#[gpui::test]
fn a_debug_session_stopped_by_hand_never_stops_the_group(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[("api.py", "print('api')\n")], cx);
    let debugger = ScriptedDebugger::install(&mut fx, DebugScript::default());
    let ids = fx.configure(&[("API", "$PYTHON api.py"), ("Worker", "sh -c 'sleep 30'")]);
    let mut spec = RunGroup::named("Dev");
    spec.on_member_exit = OnMemberExit::StopGroup;
    spec.members = vec![
        debug_member(&ids[0], "API", Wait::None),
        member(&ids[1], "Worker", Wait::None),
    ];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.wait_for("both members", |fx| {
        debugger.launches.borrow().len() == 1 && fx.running_labels() == ["Dev: Worker"]
    });
    let session = debugger.session(0);
    fx.wait_for("API to run", |_| session.state() == SessionState::Running);
    launch::stop_debug(session.id());
    fx.wait_for("API to stop", |_| session.state().is_terminated());
    fx.settle();
    assert_eq!(fx.running_labels(), ["Dev: Worker"]);
    drop(session);
    debugger.finish(&mut fx);
}

#[gpui::test]
fn a_debug_member_that_cannot_be_debugged_or_lacks_a_debugger_fails_without_running(
    cx: &mut TestAppContext,
) {
    let mut fx = Fixture::new(&[("api.py", "print('api')\n")], cx);
    let debugger = ScriptedDebugger::install(&mut fx, DebugScript::default());
    let ids = fx.configure(&[("Frontend", "bun run dev"), ("API", "$PYTHON api.py")]);
    let mut spec = RunGroup::named("Dev");
    spec.members = vec![debug_member(&ids[0], "Frontend", Wait::None)];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.settle();
    assert!(
        fx.runs().is_empty(),
        "must not silently run without debugger"
    );
    assert!(debugger.launches.borrow().is_empty());
    assert!(
        fx.notice().contains("cannot be debugged"),
        "{}",
        fx.notice()
    );
    debugger.finish(&mut fx);

    // Without a debugger installed, a debuggable Python member also fails.
    fx.visual.update(|_, cx| launch::clear_debugger(cx));
    let mut py_spec = RunGroup::named("PyDev");
    py_spec.members = vec![debug_member(&ids[1], "API", Wait::None)];
    let py_group = fx.define(py_spec);
    fx.press_group(&py_group);
    fx.settle();
    assert!(
        fx.runs().is_empty(),
        "must not silently run without debugger"
    );
    assert!(
        fx.notice().contains("No debugger is installed."),
        "{}",
        fx.notice()
    );
    fx.end_all();
}

#[gpui::test]
fn stopping_a_member_and_then_the_group_updates_the_open_menu(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[], cx);
    let group = fx.dev_group(|_| {});
    fx.press_group(&group);
    fx.wait_for("all three members to run", |fx| {
        fx.running_labels().len() == 3
    });
    let backend = fx.runs()[1].id;

    // Open the Actions menu once.
    fx.click("footer-action-menu");
    let open = fx.open_menu_items().expect("menu is open");
    assert_eq!(
        value_of(&open, GROUP).as_deref(),
        Some("3 of 3 running"),
        "{:?}",
        shape(&open)
    );

    // Stop one member from the open menu: count drops and the menu stays open.
    fx.press_open(
        &format!("run:show:{}", backend.0),
        &format!("run:stop:{}", backend.0),
    );
    assert!(
        fx.open_menu_items().is_some(),
        "stopping a member must keep the menu open"
    );
    fx.wait_for("Backend to stop", |fx| fx.running_labels().len() == 2);
    fx.visual.run_until_parked();
    let open = fx
        .open_menu_items()
        .expect("menu must remain open after member ends");
    assert_eq!(value_of(&open, GROUP).as_deref(), Some("2 of 3 running"));

    // Stop the whole group from the same open menu without reopening it.
    fx.press_open(
        &format!("group-show:{group}"),
        &format!("group-stop:{group}"),
    );
    assert!(
        fx.open_menu_items().is_some(),
        "stopping the group must keep the menu open"
    );
    fx.wait_for("every member to stop", |fx| fx.running_labels().is_empty());
    fx.visual.run_until_parked();
    let open = fx
        .open_menu_items()
        .expect("menu must remain open after group ends");
    assert!(
        !shape(&open).contains(&"[Running]".to_owned()),
        "Running section must disappear in the open menu: {:?}",
        shape(&open)
    );
    fx.end_all();
}

#[gpui::test]
fn stopping_a_debug_member_in_a_group_shows_stopping_and_removes_its_row(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[("app.py", "print('api')\n")], cx);
    let (release_tx, release_rx) = async_channel::bounded::<()>(1);
    let debugger = ScriptedDebugger::install(
        &mut fx,
        DebugScript {
            pause_at_start: true,
            terminate_gate: Some(release_rx),
            ..DebugScript::default()
        },
    );
    let ids = fx.configure(&[
        ("API", "$PYTHON app.py"),
        ("Worker", "sh -c 'echo worker; sleep 30'"),
    ]);
    let mut spec = RunGroup::named("Dev");
    spec.members = vec![
        debug_member(&ids[0], "API", Wait::None),
        member(&ids[1], "Worker", Wait::None),
    ];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.wait_for("both members to start", |fx| {
        debugger.launches.borrow().len() == 1 && fx.running_labels() == ["Dev: Worker"]
    });
    let session = debugger.session(0);
    fx.wait_for("API to pause", |_| {
        matches!(session.state(), SessionState::Stopped(_))
    });

    // Open the menu and stop the debug member only.
    fx.click("footer-action-menu");
    fx.press_open(
        &format!("debug-show:{}", session.id()),
        &format!("stop-debug:{}", session.id()),
    );
    let open = fx
        .open_menu_items()
        .expect("stopping a debug member must keep the menu open");
    assert_eq!(disabled_of(&open, "API"), Some(true));
    assert_eq!(value_of(&open, "API").as_deref(), Some("stopping\u{2026}"));
    assert_eq!(shape(&open)[2], "API", "stopping row must have no buttons");
    assert_eq!(
        disabled_of(&open, "Dev"),
        Some(false),
        "group stays enabled while Worker is still running"
    );

    // Let the debug session end; its row leaves the open menu and the count drops.
    let _ = release_tx.try_send(());
    fx.wait_for("API to terminate", |_| session.state().is_terminated());
    fx.visual.run_until_parked();
    let open = fx
        .open_menu_items()
        .expect("menu must stay open after debug member ends");
    assert_eq!(value_of(&open, "Dev").as_deref(), Some("1 of 2 running"));
    let open_shape = shape(&open);
    let groups_ix = open_shape
        .iter()
        .position(|row| row == "[Groups]")
        .expect("Groups section is present");
    assert!(
        !open_shape[..groups_ix]
            .iter()
            .any(|row| row.starts_with("API")),
        "ended debug member must leave Running in the open menu: {open_shape:?}"
    );
    drop(session);
    debugger.finish(&mut fx);
}

#[gpui::test]
fn stopping_a_group_disables_its_row_while_every_member_stops(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[("app.py", "print('api')\n")], cx);
    let (release_tx, release_rx) = async_channel::bounded::<()>(1);
    let debugger = ScriptedDebugger::install(
        &mut fx,
        DebugScript {
            pause_at_start: true,
            terminate_gate: Some(release_rx),
            ..DebugScript::default()
        },
    );
    let ids = fx.configure(&[("API", "$PYTHON app.py")]);
    let mut spec = RunGroup::named("Dev");
    spec.members = vec![debug_member(&ids[0], "API", Wait::None)];
    let group = fx.define(spec);
    fx.press_group(&group);
    fx.wait_for("API to start", |_| debugger.launches.borrow().len() == 1);
    let session = debugger.session(0);
    fx.wait_for("API to pause", |_| {
        matches!(session.state(), SessionState::Stopped(_))
    });

    fx.click("footer-action-menu");
    fx.press_open(
        &format!("group-show:{group}"),
        &format!("group-stop:{group}"),
    );
    let open = fx
        .open_menu_items()
        .expect("stopping a group must keep the menu open");
    assert_eq!(disabled_of(&open, "Dev"), Some(true));
    assert_eq!(value_of(&open, "Dev").as_deref(), Some("stopping\u{2026}"));
    assert_eq!(disabled_of(&open, "API"), Some(true));
    assert_eq!(value_of(&open, "API").as_deref(), Some("stopping\u{2026}"));
    assert_eq!(shape(&open)[1], "Dev", "stopping group row has no buttons");

    let _ = release_tx.try_send(());
    fx.wait_for("API to terminate", |_| session.state().is_terminated());
    fx.visual.run_until_parked();
    let open = fx
        .open_menu_items()
        .expect("menu must stay open after group ends");
    assert!(!shape(&open).contains(&"[Running]".to_owned()));
    drop(session);
    debugger.finish(&mut fx);
}

#[gpui::test]
fn stopping_a_standalone_debug_session_by_button_and_row_keeps_menu_open(cx: &mut TestAppContext) {
    let mut fx = Fixture::new(&[("app.py", "print('api')\n")], cx);
    fx.visual.update(|_, cx| crate::popover::bind(cx));
    let mut threads = Vec::new();
    for by_row in [false, true] {
        let (release_tx, release_rx) = async_channel::bounded::<()>(1);
        let spawn = Spawn {
            label: if by_row { "RowStop" } else { "ButtonStop" }.into(),
            command: "python".into(),
            args: vec!["app.py".into()],
            cwd: fx.root.clone(),
            env: Vec::new(),
        };
        let options = LaunchOptions {
            console: Console::InternalConsole,
            ..LaunchOptions::default()
        };
        let request = derive(&spawn, &options).unwrap();
        let script = DebugScript {
            pause_at_start: true,
            terminate_gate: Some(release_rx),
            ..DebugScript::default()
        };
        let (session, thread) = services()
            .dap()
            .start_scripted(request, Actor::User, move |peer| run_script(peer, script))
            .unwrap();
        threads.push(thread);
        fx.wait_for("standalone debug session to pause", |_| {
            matches!(session.state(), SessionState::Stopped(_))
        });
        let label = format!("Debugging {}", session.label());
        let id = session.id();

        fx.click("footer-action-menu");
        if by_row {
            let selector: &'static str =
                Box::leak(format!("menu-action-stop-debug:{id}").into_boxed_str());
            fx.click(selector);
        } else {
            fx.press_open(&format!("stop-debug:{id}"), &format!("stop-debug:{id}"));
        }
        let open = fx
            .open_menu_items()
            .expect("stopping a standalone debug session must keep the menu open");
        assert_eq!(disabled_of(&open, &label), Some(true));
        assert_eq!(value_of(&open, &label).as_deref(), Some("stopping\u{2026}"));
        assert!(
            shape(&open).contains(&label),
            "stopping row must have no buttons: {:?}",
            shape(&open)
        );

        let _ = release_tx.try_send(());
        fx.wait_for("standalone debug session to end", |_| {
            session.state().is_terminated()
        });
        fx.visual.run_until_parked();
        let open = fx
            .open_menu_items()
            .expect("menu must remain open after standalone debug session ends");
        assert!(
            !shape(&open).contains(&"[Running]".to_owned()),
            "ended standalone debug session must disappear from open menu: {:?}",
            shape(&open)
        );
        // Close the menu before the next loop iteration.
        fx.visual.simulate_keystrokes("escape");
        fx.visual.run_until_parked();
        assert!(fx.open_menu_items().is_none());
        services().dap().remove(id);
    }
    for thread in threads {
        let _ = thread.join();
    }
    fx.end_all();
}
