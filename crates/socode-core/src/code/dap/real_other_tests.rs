//! The debugger against the real Delve and js-debug. Delve needs a folder
//! with `dlv` named by `SOCODE_TEST_GO_BIN` and `go` on the path;
//! js-debug needs its `dapDebugServer.js` named by `SOCODE_TEST_JS_DEBUG`
//! and `node` on the path, and for TypeScript a `node_modules` with `tsx`
//! named by `SOCODE_TEST_NODE_MODULES`. Without its variable a test
//! passes without doing anything.
use super::adapter::{Console, LaunchOptions};
use super::breakpoints::{BreakpointStatus, BreakpointStore};
use super::fake::wait_until;
use super::js_debug::LOCATION_VARIABLE;
use super::manager::Manager;
use super::session::Session;
use super::types::{Actor, EvaluateContext, OutputCategory, SessionState, StepKind, Stop};
use crate::code::spawn::Spawn;
use crate::code::toolchain::Toolchain;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(90);

struct Project {
    _folder: tempfile::TempDir,
    root: PathBuf,
    toolchain: Toolchain,
    manager: Manager,
}

fn project(
    files: &[(&str, &str)],
    first: Option<PathBuf>,
    variables: &[(&str, String)],
) -> Project {
    let folder = tempfile::tempdir().unwrap();
    // The debuggers report resolved paths; breakpoints must be set on them.
    let root = folder.path().canonicalize().unwrap();
    for (name, text) in files {
        std::fs::write(root.join(name), text).unwrap();
    }
    let mut search_path = std::env::var("PATH").unwrap_or_default();
    if let Some(first) = first {
        search_path = format!("{}:{search_path}", first.display());
    }
    let mut environment = vec![("PATH".to_string(), search_path.clone())];
    environment.extend(
        variables
            .iter()
            .map(|(name, value)| (name.to_string(), value.clone())),
    );
    Project {
        _folder: folder,
        root,
        toolchain: Toolchain {
            venv: None,
            environment,
            search_path,
        },
        manager: Manager::new(BreakpointStore::new()),
    }
}

fn go_project(files: &[(&str, &str)]) -> Option<Project> {
    let bin = PathBuf::from(std::env::var_os("SOCODE_TEST_GO_BIN")?);
    let mut all = vec![("go.mod", "module example.com/sample\n\ngo 1.21\n")];
    all.extend_from_slice(files);
    Some(project(&all, Some(bin), &[]))
}

fn node_project(files: &[(&str, &str)]) -> Option<Project> {
    let server = std::env::var("SOCODE_TEST_JS_DEBUG").ok()?;
    Some(project(files, None, &[(LOCATION_VARIABLE, server)]))
}

impl Project {
    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn debug(&self, command: &str, args: &[&str]) -> Arc<Session> {
        let spawn = Spawn {
            label: "test".into(),
            command: command.into(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: self.root.clone(),
            env: vec![("SOCODE_DEBUG_TEST".into(), "yes".into())],
        };
        let options = LaunchOptions {
            console: Console::InternalConsole,
            ..LaunchOptions::default()
        };
        self.manager
            .start(&spawn, &self.toolchain, &options, Actor::User)
            .unwrap()
    }
}

fn printed(session: &Session) -> String {
    session
        .output()
        .iter()
        .filter(|output| output.category != OutputCategory::Console)
        .map(|output| output.text.as_str())
        .collect()
}

/// What a session and the sessions under it printed.
fn everything(session: &Session) -> String {
    let mut text = printed(session);
    for child in session.children() {
        text.push_str(&everything(&child));
    }
    text
}

fn stop_of(session: &Session) -> Stop {
    match session.wait_for_stop(PATIENCE).unwrap() {
        SessionState::Stopped(stop) => stop,
        other => panic!("not stopped: {other:?}\n{}", printed(session)),
    }
}

fn local(session: &Session, name: &str) -> Option<String> {
    let stack = session.stack_with_locals(1).unwrap();
    let found = stack[0]
        .locals
        .iter()
        .find(|variable| variable.name == name);
    found.map(|variable| variable.value.clone())
}

const GO_MAIN: &str = "\
package main

import (
\t\"fmt\"
\t\"os\"
)

func work(n int) int {
\ttotal := n * 2
\tfmt.Println(\"total\", total)
\treturn total
}

func main() {
\tresult := work(21)
\tfmt.Println(\"done\", result, os.Getenv(\"SOCODE_DEBUG_TEST\"), os.Args[1:])
\tos.Exit(4)
}
";

#[test]
fn a_go_program_is_built_stopped_inspected_stepped_and_run_to_its_end() {
    let Some(project) = go_project(&[("main.go", GO_MAIN)]) else {
        return;
    };
    let file = project.path("main.go");
    let store = project.manager.breakpoints();
    store.toggle(&file, 10);
    let session = project.debug("go", &["run", ".", "--fast", "one"]);
    assert!(!session.is_launcher());

    let stop = stop_of(&session);
    assert_eq!(stop.reason, "breakpoint");
    assert_eq!(
        (stop.path.as_deref(), stop.line),
        (Some(file.as_path()), Some(10))
    );
    assert_eq!(
        store.in_file(&file)[0].status,
        BreakpointStatus::Verified { line: 10 }
    );
    let stack = session.stack_with_locals(1).unwrap();
    assert_eq!(stack[0].frame.name, "main.work");
    assert_eq!(local(&session, "n").as_deref(), Some("21"));
    assert_eq!(local(&session, "total").as_deref(), Some("42"));
    let sum = session
        .evaluate("n + total", stop.frame_id, EvaluateContext::Watch)
        .unwrap();
    assert_eq!(sum.result, "63");

    let state = session.step_and_wait(StepKind::Over, PATIENCE).unwrap();
    assert_eq!(state.stop().and_then(|stop| stop.line), Some(11));
    let state = session.step_and_wait(StepKind::Out, PATIENCE).unwrap();
    assert_eq!(state.stop().and_then(|stop| stop.line), Some(15));

    let state = session.continue_and_wait(PATIENCE).unwrap();
    assert_eq!(
        state,
        SessionState::Terminated { exit_code: Some(4) },
        "{}",
        printed(&session)
    );
    wait_until("the output", || printed(&session).contains("done"));
    let text = printed(&session);
    assert!(text.contains("total 42"), "{text}");
    assert!(text.contains("done 42 yes [--fast one]"), "{text}");
}

const GO_LIB: &str = "\
package sample

func Double(n int) int {
\treturn n * 2
}
";

const GO_TEST: &str = "\
package sample

import \"testing\"

func TestDouble(t *testing.T) {
\tgot := Double(4)
\tif got != 8 {
\t\tt.Fatal(got)
\t}
}

func TestOther(t *testing.T) {
\tt.Fatal(\"not asked for\")
}
";

#[test]
fn a_go_test_stops_inside_the_test() {
    let Some(project) = go_project(&[("lib.go", GO_LIB), ("lib_test.go", GO_TEST)]) else {
        return;
    };
    let file = project.path("lib_test.go");
    project.manager.breakpoints().toggle(&file, 7);
    let session = project.debug("go", &["test", "-run", "^TestDouble$", "-v", "."]);
    let stop = stop_of(&session);
    assert_eq!(
        (stop.path.as_deref(), stop.line),
        (Some(file.as_path()), Some(7))
    );
    assert_eq!(local(&session, "got").as_deref(), Some("8"));
    let state = session.continue_and_wait(PATIENCE).unwrap();
    assert_eq!(
        state,
        SessionState::Terminated { exit_code: Some(0) },
        "{}",
        printed(&session)
    );
    wait_until("the output", || printed(&session).contains("PASS"));
    assert!(!printed(&session).contains("not asked for"));
}

#[test]
fn a_go_program_that_does_not_build_says_why() {
    let Some(project) = go_project(&[("main.go", "package main\n\nfunc main() { missing() }\n")])
    else {
        return;
    };
    let session = project.debug("go", &["run", "."]);
    let state = session.wait_for_stop(PATIENCE).unwrap();
    assert!(state.is_terminated(), "{state:?}");
    // The compiler's words come as output, a moment after the refusal.
    let said = || format!("{:?} {}", session.failure(), printed(&session));
    wait_until("the build error", || said().contains("undefined: missing"));
}

const JS_APP: &str = "\
function work(n) {
  const total = n * 2;
  console.log('total', total);
  return total;
}

const result = work(21);
console.log('done', result, process.env.SOCODE_DEBUG_TEST, process.argv.slice(2).join(' '));
process.exitCode = 0;
";

fn lead_of(session: &Arc<Session>) -> Arc<Session> {
    assert!(session.is_launcher());
    let lead = session.wait_for_lead(PATIENCE, &|| false);
    assert_ne!(lead.id(), session.id(), "{:?}", session.failure());
    lead
}

#[test]
fn a_node_program_is_stopped_inspected_stepped_and_run_to_its_end() {
    let Some(project) = node_project(&[("app.js", JS_APP)]) else {
        return;
    };
    let file = project.path("app.js");
    let store = project.manager.breakpoints();
    store.toggle(&file, 3);
    let session = project.debug("node", &["app.js", "--fast", "one"]);
    let lead = lead_of(&session);
    assert_eq!(lead.parent(), Some(session.id()));
    assert_eq!(project.manager.sessions().len(), 1);

    let stop = stop_of(&lead);
    assert_eq!(stop.reason, "breakpoint");
    assert_eq!(
        (stop.path.as_deref(), stop.line),
        (Some(file.as_path()), Some(3))
    );
    wait_until("the breakpoint to be verified", || {
        store.in_file(&file)[0].status == BreakpointStatus::Verified { line: 3 }
    });
    let stack = lead.stack_with_locals(1).unwrap();
    // js-debug names a function by where it is defined.
    assert_eq!(stack[0].frame.name, "global.work");
    assert_eq!(local(&lead, "n").as_deref(), Some("21"));
    assert_eq!(local(&lead, "total").as_deref(), Some("42"));
    let sum = lead
        .evaluate("n + total", stop.frame_id, EvaluateContext::Watch)
        .unwrap();
    assert_eq!(sum.result, "63");
    // The launcher is the session the caller holds: it shows the stop too.
    assert_eq!(session.lead().map(|lead| lead.id()), Some(lead.id()));

    let state = lead.step_and_wait(StepKind::Over, PATIENCE).unwrap();
    assert_eq!(state.stop().and_then(|stop| stop.line), Some(4));

    let state = lead.continue_and_wait(PATIENCE).unwrap();
    assert!(state.is_terminated(), "{state:?}");
    assert!(session.wait_for_exit(PATIENCE).is_ok());
    let all = || everything(&session);
    wait_until("the output", || all().contains("done"));
    let text = all();
    assert!(text.contains("total 42"), "{text}");
    assert!(text.contains("done 42 yes --fast one"), "{text}");
    wait_until("idle breakpoints", || {
        store.in_file(&file)[0].status == BreakpointStatus::Idle
    });
}

const JS_TEST: &str = "\
const test = require('node:test');
const assert = require('node:assert');

test('adds', () => {
  const sum = 2 + 3;
  assert.strictEqual(sum, 5);
});

test('other', () => {
  assert.fail('not asked for');
});
";

#[test]
fn a_node_test_stops_inside_the_test() {
    let Some(project) = node_project(&[("math.test.js", JS_TEST)]) else {
        return;
    };
    let file = project.path("math.test.js");
    project.manager.breakpoints().toggle(&file, 6);
    let session = project.debug(
        "node",
        &["--test", "--test-name-pattern=^adds$", "math.test.js"],
    );
    // `node --test` runs each file in a process of its own: the one that
    // stops is the one to ask.
    wait_until("the stop", || {
        session
            .lead()
            .is_some_and(|lead| lead.state().stop().is_some())
    });
    let lead = session.lead().unwrap();
    let stop = stop_of(&lead);
    assert_eq!(
        (stop.path.as_deref(), stop.line),
        (Some(file.as_path()), Some(6))
    );
    assert_eq!(local(&lead, "sum").as_deref(), Some("5"));
    lead.resume(None);
    assert!(session.wait_for_exit(PATIENCE).is_ok());
}

const TS_APP: &str = "\
interface Shape {
  side: number;
}

function area(shape: Shape): number {
  const result: number = shape.side * shape.side;
  return result;
}

console.log('area', area({ side: 4 }));
";

#[test]
fn typescript_run_by_tsx_stops_on_its_own_lines() {
    let Some(modules) = std::env::var_os("SOCODE_TEST_NODE_MODULES") else {
        return;
    };
    let Some(project) = node_project(&[("app.ts", TS_APP)]) else {
        return;
    };
    #[cfg(unix)]
    std::os::unix::fs::symlink(modules, project.path("node_modules")).unwrap();
    let file = project.path("app.ts");
    project.manager.breakpoints().toggle(&file, 6);
    let session = project.debug("npx", &["--no-install", "tsx", "app.ts"]);
    wait_until("the stop", || {
        session
            .lead()
            .is_some_and(|lead| lead.state().stop().is_some())
    });
    let lead = session.lead().unwrap();
    let stop = stop_of(&lead);
    assert_eq!(
        (stop.path.as_deref(), stop.line),
        (Some(file.as_path()), Some(6))
    );
    let side = lead
        .evaluate("shape.side", stop.frame_id, EvaluateContext::Watch)
        .unwrap();
    assert_eq!(side.result, "4");
    lead.resume(None);
    assert!(session.wait_for_exit(PATIENCE).is_ok());
    // npx starts tsx, which starts Node: the program is a session further in.
    let all = everything(&session);
    assert!(all.contains("area 16"), "{all}");
}

/// The adapter serves on a port for as long as it runs: it must go with
/// the program, or every debugged run would leave a Node process behind.
#[cfg(unix)]
#[test]
fn the_node_adapter_goes_when_the_program_ends() {
    let Some(project) = node_project(&[("quick.js", "console.log('done');\n")]) else {
        return;
    };
    let session = project.debug("node", &["quick.js"]);
    let adapter = session.adapter_process_id().expect("a process of its own");
    assert!(session.wait_for_exit(PATIENCE).is_ok());
    wait_until("the adapter to leave", || {
        // SAFETY: signal 0 only asks whether the process exists.
        unsafe { libc::kill(adapter as i32, 0) != 0 }
    });
    wait_until("the output", || everything(&session).contains("done"));
}
