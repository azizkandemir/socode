//! Go, through Delve's own adapter (`dlv dap`). Delve builds the program
//! itself, so a run is read for what `go run` or `go test` would build and
//! handed over as a package to debug. The adapter serves one session over a
//! local port and exits with it.
use super::adapter::{
    command_name, env_object, free_port, Adapter, DebugRequest, LaunchOptions, RequestKind,
};
use super::breakpoints::ExceptionFilters;
use super::client::{AdapterStart, Transport};
use super::types::DapError;
use crate::code::spawn::Spawn;
use crate::code::toolchain::Toolchain;
use serde_json::{json, Map};
use std::path::Path;

pub struct Delve;

pub const DELVE: &str = "delve";

const HOST: &str = "127.0.0.1";

impl Adapter for Delve {
    fn id(&self) -> &'static str {
        DELVE
    }

    fn locate(&self, toolchain: &Toolchain, cwd: &Path) -> Result<AdapterStart, DapError> {
        let program = toolchain
            .go_tool("dlv")
            .ok_or_else(|| DapError::ToolMissing {
                tool: "dlv".into(),
                hint: "Install it: go install github.com/go-delve/delve/cmd/dlv@latest".into(),
            })?;
        let port = free_port()?;
        Ok(AdapterStart {
            program,
            args: vec!["dap".into(), "--listen".into(), format!("{HOST}:{port}")],
            cwd: cwd.to_path_buf(),
            env: toolchain.environment.clone(),
            transport: Transport::Tcp {
                host: HOST.into(),
                port,
            },
        })
    }

    fn launch(&self, spawn: &Spawn, options: &LaunchOptions) -> Option<DebugRequest> {
        let target = go_target(spawn)?;
        let mut arguments = Map::new();
        arguments.insert("name".into(), json!(spawn.label));
        arguments.insert("type".into(), json!("go"));
        arguments.insert("request".into(), json!("launch"));
        arguments.insert("mode".into(), json!(target.mode));
        // Relative to the folder the adapter runs in, which is the run's:
        // Delve hands it to `go build` as typed.
        arguments.insert("program".into(), json!(target.program));
        arguments.insert("args".into(), json!(target.args));
        arguments.insert("cwd".into(), json!(spawn.cwd));
        arguments.insert("env".into(), env_object(spawn));
        // Delve builds with `go build`, which stamps the binary with the
        // repository's state and fails where that cannot be read; `go run`
        // and `go test`, which this stands in for, do not stamp.
        let mut build_flags = target.build_flags;
        if !build_flags.iter().any(|flag| flag.contains("buildvcs")) {
            build_flags.push("-buildvcs=false".into());
        }
        arguments.insert("buildFlags".into(), json!(build_flags));
        arguments.insert("stopOnEntry".into(), json!(options.stop_on_entry));
        // Delve starts the debuggee itself and has no terminal to give it:
        // what the program prints arrives as the session's output.
        arguments.insert("outputMode".into(), json!("remote"));
        arguments.insert("hideSystemGoroutines".into(), json!(true));
        Some(DebugRequest {
            adapter: DELVE,
            kind: RequestKind::Launch,
            label: spawn.label.clone(),
            cwd: spawn.cwd.clone(),
            arguments,
        })
    }

    fn exception_filters(&self, filters: &ExceptionFilters) -> Vec<String> {
        // Go has no exceptions to stop on as they are raised; a panic that
        // nothing recovers and a fatal error of the runtime end the program.
        match filters.uncaught {
            true => vec!["unrecovered-panic".into(), "runtime-fatal-throw".into()],
            false => Vec::new(),
        }
    }

    fn languages(&self) -> &'static [&'static str] {
        &["go"]
    }
}

struct GoTarget {
    /// `debug` for a program, `test` for a package's tests.
    mode: &'static str,
    /// A package (`.`, `./cmd/api`) or a single file.
    program: String,
    args: Vec<String>,
    build_flags: Vec<String>,
}

/// Build flags of `go run` and `go test` whose value is the next word.
const VALUED_BUILD_FLAGS: &[&str] = &[
    "-tags",
    "-ldflags",
    "-gcflags",
    "-asmflags",
    "-mod",
    "-modfile",
    "-overlay",
    "-pkgdir",
    "-p",
    "-covermode",
    "-coverpkg",
];

/// Flags of `go test` that the test binary takes as `-test.<name>`, and
/// whether a value follows.
const TEST_FLAGS: &[(&str, bool)] = &[
    ("run", true),
    ("skip", true),
    ("bench", true),
    ("benchtime", true),
    ("count", true),
    ("cpu", true),
    ("parallel", true),
    ("timeout", true),
    ("shuffle", true),
    ("fuzz", true),
    ("fuzztime", true),
    ("list", true),
    ("v", false),
    ("short", false),
    ("failfast", false),
    ("benchmem", false),
];

/// Reads `go run ...` and `go test ...` as far as needed to know what is
/// built and what the built program is given.
fn go_target(spawn: &Spawn) -> Option<GoTarget> {
    if command_name(&spawn.command) != "go" {
        return None;
    }
    let (verb, rest) = spawn.args.split_first()?;
    match verb.as_str() {
        "run" => go_run_target(rest),
        "test" => go_test_target(rest),
        _ => None,
    }
}

/// Whether a build flag's value is the word after it (`-tags dev`, not
/// `-tags=dev` or `-race`).
fn takes_value(word: &str) -> bool {
    let name = format!("-{}", word.trim_start_matches('-'));
    VALUED_BUILD_FLAGS.contains(&name.as_str())
}

fn go_run_target(words: &[String]) -> Option<GoTarget> {
    let mut build_flags = Vec::new();
    let mut at = 0;
    while let Some(word) = words.get(at).filter(|word| word.starts_with('-')) {
        build_flags.push(word.clone());
        at += 1;
        if takes_value(word) {
            build_flags.push(words.get(at)?.clone());
            at += 1;
        }
    }
    // What is run: one package, or the files of one.
    let files = words[at..]
        .iter()
        .take_while(|word| word.ends_with(".go"))
        .count();
    let (program, used) = match files {
        0 => (words.get(at)?.clone(), 1),
        1 => (words[at].clone(), 1),
        // Several files are a package given piecemeal: Delve takes it whole.
        _ => {
            let folder = Path::new(&words[at]).parent()?.to_string_lossy();
            let folder = match folder.is_empty() {
                true => ".".to_owned(),
                false => folder.into_owned(),
            };
            (folder, files)
        }
    };
    Some(GoTarget {
        mode: "debug",
        program,
        args: words[at + used..].to_vec(),
        build_flags,
    })
}

fn go_test_target(words: &[String]) -> Option<GoTarget> {
    let mut build_flags = Vec::new();
    let mut args = Vec::new();
    let mut packages = Vec::new();
    let mut rest = words.iter();
    while let Some(word) = rest.next() {
        if word == "-args" || word == "--args" {
            args.extend(rest.cloned());
            break;
        }
        let Some(flag) = word.strip_prefix('-') else {
            packages.push(word.clone());
            continue;
        };
        let flag = flag.strip_prefix('-').unwrap_or(flag);
        let (name, value) = match flag.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (flag, None),
        };
        let name = name.strip_prefix("test.").unwrap_or(name);
        match TEST_FLAGS.iter().find(|(known, _)| *known == name) {
            Some((_, valued)) => {
                args.push(format!("-test.{name}"));
                match (value, valued) {
                    (Some(value), _) => {
                        let flag = args.pop()?;
                        args.push(format!("{flag}={value}"));
                    }
                    (None, true) => args.push(rest.next()?.clone()),
                    (None, false) => {}
                }
            }
            None => {
                build_flags.push(word.clone());
                if takes_value(word) {
                    build_flags.push(rest.next()?.clone());
                }
            }
        }
    }
    // One package's tests are one program; a pattern of packages is many.
    let program = match packages.as_slice() {
        [] => ".".to_owned(),
        [package] if !package.contains("...") => package.clone(),
        _ => return None,
    };
    Some(GoTarget {
        mode: "test",
        program,
        args,
        build_flags,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn spawn(command: &str, args: &[&str]) -> Spawn {
        Spawn {
            label: "Run".into(),
            command: command.into(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: PathBuf::from("/p/cmd/api"),
            env: vec![("MODE".into(), "test".into())],
        }
    }

    fn launch(args: &[&str]) -> Option<DebugRequest> {
        Delve.launch(&spawn("go", args), &LaunchOptions::default())
    }

    #[test]
    fn go_runs_and_tests_become_launch_requests() {
        // args, mode, program, the program's args, build flags
        type Case<'a> = (
            &'a [&'a str],
            &'a str,
            &'a str,
            &'a [&'a str],
            &'a [&'a str],
        );
        let cases: &[Case] = &[
            (&["run", "."], "debug", ".", &[], &[]),
            (
                &["run", "./cmd/api", "--port", "8000"],
                "debug",
                "./cmd/api",
                &["--port", "8000"],
                &[],
            ),
            (
                &["run", "main.go", "serve"],
                "debug",
                "main.go",
                &["serve"],
                &[],
            ),
            (
                &["run", "cmd/main.go", "cmd/flags.go", "serve"],
                "debug",
                "cmd",
                &["serve"],
                &[],
            ),
            (
                &["run", "-race", "-tags", "dev", "."],
                "debug",
                ".",
                &[],
                &["-race", "-tags", "dev"],
            ),
            (&["test", "."], "test", ".", &[], &[]),
            (&["test"], "test", ".", &[], &[]),
            (
                &["test", "-run", "^TestPost$", "."],
                "test",
                ".",
                &["-test.run", "^TestPost$"],
                &[],
            ),
            (
                &[
                    "test",
                    "-v",
                    "-count=1",
                    "-tags",
                    "integration",
                    "./pkg/orders",
                ],
                "test",
                "./pkg/orders",
                &["-test.v", "-test.count=1"],
                &["-tags", "integration"],
            ),
            (
                &["test", "-run=TestX", "-race", ".", "-args", "-update"],
                "test",
                ".",
                &["-test.run=TestX", "-update"],
                &["-race"],
            ),
        ];
        for (args, mode, program, program_args, build_flags) in cases {
            let request = launch(args).unwrap_or_else(|| panic!("{args:?}"));
            let read = &request.arguments;
            assert_eq!(request.adapter, DELVE);
            assert_eq!(request.kind, RequestKind::Launch);
            assert_eq!(read["mode"], *mode, "{args:?}");
            assert_eq!(read["program"], *program, "{args:?}");
            assert_eq!(read["args"], json!(program_args), "{args:?}");
            let mut flags: Vec<&str> = build_flags.to_vec();
            flags.push("-buildvcs=false");
            assert_eq!(read["buildFlags"], json!(flags), "{args:?}");
            assert_eq!(read["cwd"], "/p/cmd/api");
            assert_eq!(read["env"], json!({ "MODE": "test" }));
            assert_eq!(read["outputMode"], "remote");
            // Never a terminal: Delve starts the program itself.
            assert!(!request.uses_terminal());
        }
    }

    #[test]
    fn what_delve_cannot_debug_is_left_alone() {
        for args in [
            &["build", "."][..],
            &["test", "./..."],
            &["test", "./a", "./b"],
            &["run"],
            &[],
        ] {
            assert!(launch(args).is_none(), "{args:?}");
        }
        assert!(Delve
            .launch(&spawn("python", &["run", "."]), &LaunchOptions::default())
            .is_none());
        assert!(Delve
            .launch(
                &spawn("/opt/go/bin/go", &["run", "."]),
                &LaunchOptions::default()
            )
            .is_some());
    }

    #[test]
    fn a_missing_dlv_says_how_to_install_it() {
        let folder = tempfile::tempdir().unwrap();
        // An empty GOBIN and GOPATH; `~/go/bin` may still hold a real dlv.
        let toolchain = Toolchain {
            venv: None,
            search_path: folder.path().to_string_lossy().into_owned(),
            environment: Vec::new(),
        };
        match Delve.locate(&toolchain, folder.path()) {
            Err(DapError::ToolMissing { tool, hint }) => {
                assert_eq!(tool, "dlv");
                assert!(hint.contains("go install github.com/go-delve/delve/cmd/dlv@latest"));
            }
            Ok(start) => {
                // Found in the machine's own Go bin folder.
                assert!(start.program.ends_with("dlv"));
                assert_eq!(start.args[0], "dap");
                assert!(matches!(start.transport, Transport::Tcp { .. }));
            }
            Err(other) => panic!("{other}"),
        }
    }

    #[test]
    fn panics_are_the_uncaught_filter() {
        let filters =
            |raised, uncaught| Delve.exception_filters(&ExceptionFilters { raised, uncaught });
        assert_eq!(
            filters(true, true),
            ["unrecovered-panic", "runtime-fatal-throw"]
        );
        assert!(filters(true, false).is_empty());
    }
}
