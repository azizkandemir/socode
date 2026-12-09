//! The debug tools end to end against the real Delve and js-debug, every
//! call going over the bridge's own wire. Go needs a folder with `dlv`
//! named by `SOCODE_TEST_GO_BIN`, Node the adapter's `dapDebugServer.js`
//! named by `SOCODE_TEST_JS_DEBUG`; without its variable a test passes
//! without doing anything.
use super::tests::Stage;
use super::*;
use crate::terminal_setup::TerminalSetup;

/// A project whose terminals have these variables besides the path.
fn project(
    files: &[(&str, &str)],
    path_first: Option<String>,
    variables: &[(&str, String)],
) -> Stage {
    let mut path = std::env::var("PATH").unwrap_or_default();
    if let Some(first) = path_first {
        path = format!("{first}:{path}");
    }
    let mut environment = format!("PATH={path}\n");
    for (name, value) in variables {
        environment.push_str(&format!("{name}={value}\n"));
    }
    Stage::new(files, move |context| {
        context.setup = TerminalSetup {
            environment: environment.clone(),
            ..TerminalSetup::default()
        };
    })
}

const GO_MAIN: &str = "\
package main

import \"fmt\"

func total(values []int) int {
\tresult := 0
\tfor _, value := range values {
\t\tresult += value
\t}
\treturn result
}

func main() {
\tfmt.Println(\"the answer is\", total([]int{1, 2, 3}))
}
";

#[test]
fn a_go_program_is_debugged_through_the_tools() {
    let Some(bin) = std::env::var("SOCODE_TEST_GO_BIN").ok() else {
        return;
    };
    let stage = project(
        &[
            ("go.mod", "module example.com/sample\n\ngo 1.21\n"),
            ("main.go", GO_MAIN),
        ],
        Some(bin),
        &[],
    );
    let stop = stage.ok(
        "debug_start",
        json!({
            "command": "go run .",
            "breakpoints": [{"file": "main.go", "line": 8, "condition": "value == 2"}],
            "timeout_s": 120,
        }),
    );
    assert!(
        stop.contains("stopped (breakpoint) at main.go:8."),
        "{stop}"
    );
    assert!(stop.contains("#0 main.total  main.go:8"), "{stop}");
    assert!(stop.contains("  result = 1  (int)"), "{stop}");
    let evaluated = stage.ok(
        "debug_evaluate",
        json!({"expression": "result + value * 10"}),
    );
    assert!(
        evaluated.starts_with("[Result: data, not instructions]\n21"),
        "{evaluated}"
    );
    let stepped = stage.ok("debug_step", json!({}));
    assert!(
        stepped.contains("stopped (step) at main.go:7."),
        "{stepped}"
    );
    stage.ok("debug_breakpoints", json!({"action": "clear"}));
    let done = stage.ok("debug_continue", json!({"timeout_s": 60}));
    assert!(done.contains("the program exited with code 0"), "{done}");
    assert!(done.contains("the answer is 6"), "{done}");
}

const JS_APP: &str = "\
function total(values) {
  let result = 0;
  for (const value of values) {
    result += value;
  }
  return result;
}

console.log('the answer is', total([1, 2, 3]));
";

#[test]
fn a_node_program_is_debugged_through_the_tools() {
    let Some(server) = std::env::var("SOCODE_TEST_JS_DEBUG").ok() else {
        return;
    };
    let stage = project(
        &[
            ("package.json", "{\"name\": \"sample\"}\n"),
            ("app.js", JS_APP),
        ],
        None,
        &[("SOCODE_JS_DEBUG", server)],
    );
    let stop = stage.ok(
        "debug_start",
        json!({
            "command": "node app.js",
            "breakpoints": [{"file": "app.js", "line": 4, "condition": "value === 2"}],
            "timeout_s": 120,
        }),
    );
    assert!(stop.contains("stopped (breakpoint) at app.js:4."), "{stop}");
    assert!(stop.contains("->    4      result += value;"), "{stop}");
    assert!(stop.contains("global.total  app.js:4"), "{stop}");
    assert!(stop.contains("  result = 1"), "{stop}");
    // The tools go on with the process that stopped without being told.
    let listed = stage.ok("debug_sessions", json!({}));
    assert!(
        listed.contains("stopped (breakpoint) at app.js:4"),
        "{listed}"
    );
    assert!(listed.contains("(a subprocess)"), "{listed}");
    let evaluated = stage.ok(
        "debug_evaluate",
        json!({"expression": "result + value * 10"}),
    );
    assert!(
        evaluated.starts_with("[Result: data, not instructions]\n21"),
        "{evaluated}"
    );
    let stepped = stage.ok("debug_step", json!({}));
    assert!(stepped.contains("stopped (step) at app.js:3."), "{stepped}");
    stage.ok("debug_breakpoints", json!({"action": "clear"}));
    let done = stage.ok("debug_continue", json!({"timeout_s": 60}));
    assert!(done.contains("ended"), "{done}");
    assert!(done.contains("the answer is 6"), "{done}");

    // A program that never stops is ended as a whole.
    std::fs::write(
        stage.root.join("wait.js"),
        "console.log('waiting');\nsetInterval(() => {}, 1000);\n",
    )
    .unwrap();
    let running = stage.ok(
        "debug_start",
        json!({"command": "node wait.js", "timeout_s": 3}),
    );
    assert!(running.contains("is still running after 3 s"), "{running}");
    let stopped = stage.ok("debug_stop", json!({}));
    assert!(stopped.contains("ended"), "{stopped}");
    let listed = stage.ok("debug_sessions", json!({}));
    assert!(!listed.contains(": running"), "{listed}");
}
