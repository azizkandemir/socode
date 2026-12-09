//! Node.js, through js-debug, the debugger Visual Studio Code ships
//! (`dapDebugServer.js`, run by Node itself). It serves every session of a
//! program on one local port: the session that launches only starts the
//! program, and each Node process the program turns out to be is debugged
//! in a child session the adapter asks for, as subprocesses are elsewhere.
//!
//! Nothing is downloaded, so the adapter must be on the machine already:
//! `SOCODE_JS_DEBUG` names it, or it is found where it is usually put.
use super::adapter::{
    command_name, env_object, free_port, Adapter, Console, DebugRequest, LaunchOptions, RequestKind,
};
use super::breakpoints::ExceptionFilters;
use super::client::{AdapterStart, Transport};
use super::types::DapError;
use crate::code::spawn::Spawn;
use crate::code::toolchain::Toolchain;
use serde_json::{json, Map};
use std::path::{Path, PathBuf};

pub struct JsDebug;

pub const JS_DEBUG: &str = "js-debug";

const HOST: &str = "127.0.0.1";
const SERVER: &str = "dapDebugServer.js";
/// The variable that names the adapter: its `dapDebugServer.js`, or the
/// folder the release archive unpacks to.
pub const LOCATION_VARIABLE: &str = "SOCODE_JS_DEBUG";

const HINT: &str = "Download js-debug-dap-<version>.tar.gz from \
     https://github.com/microsoft/vscode-js-debug/releases and unpack it in ~/.local/share \
     (it makes a js-debug folder), or set SOCODE_JS_DEBUG to its src/dapDebugServer.js.";

/// Wrappers some package managers install: each takes the port to listen on.
const WRAPPERS: &[&str] = &["js-debug-adapter", "js-debug"];

/// The server script in or under `place`: the file itself, or where the
/// release archive and the editors' extension folders keep it.
fn server_in(place: &Path) -> Option<PathBuf> {
    if place.is_file() {
        return Some(place.to_path_buf());
    }
    [
        place.join(SERVER),
        place.join("src").join(SERVER),
        place.join("js-debug").join("src").join(SERVER),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

/// Where the adapter is usually found when nobody said where it is.
fn usual_places() -> Vec<PathBuf> {
    let mut places = Vec::new();
    if let Some(home) = crate::accounts::home() {
        let share = home.join(".local").join("share");
        places.push(share.join("js-debug"));
        places.push(share.join("nvim/mason/packages/js-debug-adapter"));
    }
    // The editors built on Visual Studio Code carry it as an extension.
    for app in [
        "Visual Studio Code",
        "Visual Studio Code - Insiders",
        "Cursor",
        "Windsurf",
        "VSCodium",
    ] {
        places.push(PathBuf::from(format!(
            "/Applications/{app}.app/Contents/Resources/app/extensions/ms-vscode.js-debug"
        )));
    }
    places
}

/// Where the adapter is, as `locate` would find it: the place the user
/// named or nothing, else a wrapper on the path, else a usual place.
pub fn find(toolchain: &Toolchain) -> Option<PathBuf> {
    if let Some(place) = toolchain.variable(LOCATION_VARIABLE) {
        return server_in(Path::new(&place));
    }
    (WRAPPERS.iter().find_map(|name| toolchain.tool(None, name)))
        .or_else(|| usual_places().iter().find_map(|place| server_in(place)))
}

impl Adapter for JsDebug {
    fn id(&self) -> &'static str {
        JS_DEBUG
    }

    fn locate(&self, toolchain: &Toolchain, cwd: &Path) -> Result<AdapterStart, DapError> {
        let port = free_port()?;
        let start = |program: PathBuf, mut args: Vec<String>| {
            args.extend([port.to_string(), HOST.to_owned()]);
            AdapterStart {
                program,
                args,
                cwd: cwd.to_path_buf(),
                env: toolchain.environment.clone(),
                transport: Transport::Tcp {
                    host: HOST.into(),
                    port,
                },
            }
        };
        let named = toolchain.variable(LOCATION_VARIABLE).map(PathBuf::from);
        let script = match &named {
            // A place the user named is that or nothing.
            Some(place) => Some(server_in(place).ok_or_else(|| DapError::ToolMissing {
                tool: JS_DEBUG.into(),
                hint: format!(
                    "{LOCATION_VARIABLE} is {}, which has no {SERVER}. {HINT}",
                    place.display()
                ),
            })?),
            None => None,
        };
        if script.is_none() {
            let wrapper = WRAPPERS.iter().find_map(|name| toolchain.tool(None, name));
            if let Some(wrapper) = wrapper {
                return Ok(start(wrapper, Vec::new()));
            }
        }
        let script = script
            .or_else(|| usual_places().iter().find_map(|place| server_in(place)))
            .ok_or_else(|| DapError::ToolMissing {
                tool: JS_DEBUG.into(),
                hint: HINT.into(),
            })?;
        let node = toolchain
            .tool(None, "node")
            .ok_or_else(|| DapError::ToolMissing {
                tool: "node".into(),
                hint: "Install Node.js and put node on the PATH of the project's terminals.".into(),
            })?;
        Ok(start(node, vec![script.to_string_lossy().into_owned()]))
    }

    fn launch(&self, spawn: &Spawn, options: &LaunchOptions) -> Option<DebugRequest> {
        let target = node_target(spawn)?;
        let mut arguments = Map::new();
        arguments.insert("name".into(), json!(spawn.label));
        arguments.insert("type".into(), json!("pwa-node"));
        arguments.insert("request".into(), json!("launch"));
        arguments.insert("cwd".into(), json!(spawn.cwd));
        arguments.insert("env".into(), env_object(spawn));
        if let Some(runtime) = target.runtime {
            arguments.insert("runtimeExecutable".into(), json!(runtime));
        }
        if !target.runtime_args.is_empty() {
            arguments.insert("runtimeArgs".into(), json!(target.runtime_args));
        }
        if let Some(program) = target.program {
            arguments.insert("program".into(), json!(program));
        }
        arguments.insert("args".into(), json!(target.args));
        let internal = options.console == Console::InternalConsole;
        let console = match internal {
            true => "internalConsole",
            false => "integratedTerminal",
        };
        arguments.insert("console".into(), json!(console));
        // Without a terminal the output must come through the protocol, and
        // all of it: what the program writes, not only what it logs.
        if internal {
            arguments.insert("outputCapture".into(), json!("std"));
        }
        arguments.insert("stopOnEntry".into(), json!(options.stop_on_entry));
        let skipped: &[&str] = match options.just_my_code {
            true => &["<node_internals>/**", "**/node_modules/**"],
            false => &[],
        };
        arguments.insert("skipFiles".into(), json!(skipped));
        arguments.insert(
            "autoAttachChildProcesses".into(),
            json!(options.subprocesses),
        );
        arguments.insert("sourceMaps".into(), json!(true));
        Some(DebugRequest {
            adapter: JS_DEBUG,
            kind: RequestKind::Launch,
            label: spawn.label.clone(),
            cwd: spawn.cwd.clone(),
            arguments,
        })
    }

    fn exception_filters(&self, filters: &ExceptionFilters) -> Vec<String> {
        let mut names = Vec::new();
        if filters.raised {
            names.push("all".to_string());
        }
        if filters.uncaught {
            names.push("uncaught".to_string());
        }
        names
    }

    fn launcher(&self) -> bool {
        true
    }

    fn languages(&self) -> &'static [&'static str] {
        &[
            "javascript",
            "javascriptreact",
            "typescript",
            "typescriptreact",
        ]
    }
}

struct NodeTarget {
    /// What starts Node when it is not plain `node`: a path to it, or a
    /// program that runs it (`npx`, `npm`, `tsx`).
    runtime: Option<String>,
    runtime_args: Vec<String>,
    program: Option<String>,
    args: Vec<String>,
}

/// Programs that are Node, or start it: the debugger follows into the Node
/// processes they start, so the script they end up running is debugged.
const NODE_RUNNERS: &[&str] = &[
    "npx", "npm", "pnpm", "pnpx", "yarn", "tsx", "ts-node", "vitest", "jest", "mocha", "vite",
    "nuxt", "next", "nodemon",
];

/// Options of `node` whose value is the next word.
const VALUED_NODE_OPTIONS: &[&str] = &[
    "-r",
    "--require",
    "--import",
    "--loader",
    "--experimental-loader",
    "-C",
    "--conditions",
    "--env-file",
    "--test-reporter",
    "--test-reporter-destination",
    "--watch-path",
    "--title",
];

fn node_target(spawn: &Spawn) -> Option<NodeTarget> {
    let name = command_name(&spawn.command);
    if NODE_RUNNERS.contains(&name) {
        return Some(NodeTarget {
            runtime: Some(spawn.command.clone()),
            runtime_args: spawn.args.clone(),
            program: None,
            args: Vec::new(),
        });
    }
    if !matches!(name, "node" | "nodejs") {
        return None;
    }
    // A bare `node` is found on the path of the project's terminals.
    let runtime = (name != spawn.command).then(|| spawn.command.clone());
    let mut runtime_args = Vec::new();
    let mut rest = spawn.args.iter();
    let mut program = None;
    while let Some(word) = rest.next() {
        match word.as_str() {
            // Code given on the command line or read from the input has no
            // file to hold a breakpoint, and the inspector is the debugger's.
            "-e" | "--eval" | "-p" | "--print" | "-" | "inspect" => return None,
            option if option.starts_with("--inspect") => return None,
            option if option.starts_with('-') => {
                runtime_args.push(word.clone());
                if VALUED_NODE_OPTIONS.contains(&option) {
                    runtime_args.push(rest.next()?.clone());
                }
            }
            _ => {
                program = Some(word.clone());
                break;
            }
        }
    }
    // `node --test` with no file runs the folder's tests.
    if program.is_none() && runtime_args.is_empty() {
        return None;
    }
    Some(NodeTarget {
        runtime,
        runtime_args,
        program,
        args: rest.cloned().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn(command: &str, args: &[&str]) -> Spawn {
        Spawn {
            label: "Run".into(),
            command: command.into(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: PathBuf::from("/p"),
            env: vec![("MODE".into(), "test".into())],
        }
    }

    fn launch(command: &str, args: &[&str]) -> Option<DebugRequest> {
        JsDebug.launch(&spawn(command, args), &LaunchOptions::default())
    }

    #[test]
    fn node_runs_become_launch_requests() {
        // command, args, runtime, runtime args, program, the program's args
        type Case<'a> = (
            &'a str,
            &'a [&'a str],
            Option<&'a str>,
            &'a [&'a str],
            Option<&'a str>,
            &'a [&'a str],
        );
        let cases: &[Case] = &[
            (
                "node",
                &["app.js", "--port", "8000"],
                None,
                &[],
                Some("app.js"),
                &["--port", "8000"],
            ),
            (
                "/opt/node/bin/node",
                &["--enable-source-maps", "dist/main.js"],
                Some("/opt/node/bin/node"),
                &["--enable-source-maps"],
                Some("dist/main.js"),
                &[],
            ),
            (
                "node",
                &["--require", "./setup.js", "--test", "math.test.js"],
                None,
                &["--require", "./setup.js", "--test"],
                Some("math.test.js"),
                &[],
            ),
            (
                "node",
                &["--test", "--test-name-pattern=^adds$", "math.test.js"],
                None,
                &["--test", "--test-name-pattern=^adds$"],
                Some("math.test.js"),
                &[],
            ),
            ("node", &["--test"], None, &["--test"], None, &[]),
            (
                "npx",
                &["--no-install", "vitest", "run", "src/math.test.ts"],
                Some("npx"),
                &["--no-install", "vitest", "run", "src/math.test.ts"],
                None,
                &[],
            ),
            (
                "npm",
                &["run", "dev"],
                Some("npm"),
                &["run", "dev"],
                None,
                &[],
            ),
            (
                "node_modules/.bin/tsx",
                &["server.ts"],
                Some("node_modules/.bin/tsx"),
                &["server.ts"],
                None,
                &[],
            ),
        ];
        for (command, args, runtime, runtime_args, program, program_args) in cases {
            let request = launch(command, args).unwrap_or_else(|| panic!("{command} {args:?}"));
            let read = &request.arguments;
            let text = |key: &str| read.get(key).and_then(|value| value.as_str());
            assert_eq!(request.adapter, JS_DEBUG);
            assert_eq!(read["type"], "pwa-node");
            assert_eq!(text("runtimeExecutable"), *runtime, "{command} {args:?}");
            assert_eq!(
                read.get("runtimeArgs").cloned().unwrap_or(json!([])),
                json!(runtime_args),
                "{command} {args:?}"
            );
            assert_eq!(text("program"), *program, "{command} {args:?}");
            assert_eq!(read["args"], json!(program_args), "{command} {args:?}");
            assert_eq!(read["cwd"], "/p");
            assert_eq!(read["env"], json!({ "MODE": "test" }));
            assert!(request.uses_terminal());
            assert_eq!(read["skipFiles"][1], "**/node_modules/**");
        }
        // For a caller without a terminal the output comes with the session.
        let options = LaunchOptions {
            console: Console::InternalConsole,
            just_my_code: false,
            ..LaunchOptions::default()
        };
        let request = JsDebug
            .launch(&spawn("node", &["app.js"]), &options)
            .unwrap();
        assert!(!request.uses_terminal());
        assert_eq!(request.arguments["outputCapture"], "std");
        assert_eq!(request.arguments["skipFiles"], json!([]));
    }

    #[test]
    fn what_js_debug_cannot_debug_is_left_alone() {
        for (command, args) in [
            ("node", &[][..]),
            ("node", &["-e", "console.log(1)"]),
            ("node", &["--inspect-brk", "app.js"]),
            ("node", &["-"]),
            ("node", &["--require"]),
            ("bun", &["run", "app.ts"]),
            ("deno", &["run", "app.ts"]),
            ("python", &["app.js"]),
            ("go", &["run", "."]),
        ] {
            assert!(launch(command, args).is_none(), "{command} {args:?}");
        }
    }

    #[test]
    fn the_adapter_is_found_where_it_was_unpacked() {
        let folder = tempfile::tempdir().unwrap();
        let bin = folder.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("node"), "").unwrap();
        let unpacked = folder.path().join("share/js-debug");
        std::fs::create_dir_all(unpacked.join("src")).unwrap();
        let script = unpacked.join("src").join(SERVER);
        std::fs::write(&script, "").unwrap();
        let toolchain = |place: &Path| Toolchain {
            venv: None,
            search_path: bin.to_string_lossy().into_owned(),
            environment: vec![(
                LOCATION_VARIABLE.into(),
                place.to_string_lossy().into_owned(),
            )],
        };
        // Named by its folder, by the folder above it, or by the file.
        for place in [&unpacked, &folder.path().join("share"), &script] {
            let start = JsDebug.locate(&toolchain(place), folder.path()).unwrap();
            assert_eq!(start.program, bin.join("node"));
            assert_eq!(start.args[0], script.to_string_lossy());
            let Transport::Tcp { host, port } = &start.transport else {
                panic!("{:?}", start.transport);
            };
            assert_eq!(host, HOST);
            assert_eq!(start.args[1..], [port.to_string(), HOST.to_owned()]);
        }
        // A place that does not hold it is said so, never passed over.
        match JsDebug.locate(&toolchain(&bin), folder.path()) {
            Err(DapError::ToolMissing { tool, hint }) => {
                assert_eq!(tool, JS_DEBUG);
                assert!(hint.contains("has no dapDebugServer.js"), "{hint}");
                assert!(hint.contains("vscode-js-debug/releases"), "{hint}");
            }
            other => panic!("{:?}", other.map(|start| start.program)),
        }
        // A wrapper on the path is run as it is.
        std::fs::write(bin.join("js-debug-adapter"), "").unwrap();
        let plain = Toolchain {
            venv: None,
            search_path: bin.to_string_lossy().into_owned(),
            environment: Vec::new(),
        };
        if std::env::var_os(LOCATION_VARIABLE).is_none() {
            let start = JsDebug.locate(&plain, folder.path()).unwrap();
            assert_eq!(start.program, bin.join("js-debug-adapter"));
            assert_eq!(start.args.len(), 2);
        }
    }

    #[test]
    fn caught_and_uncaught_are_the_two_filters() {
        let filters = JsDebug.exception_filters(&ExceptionFilters {
            raised: true,
            uncaught: true,
        });
        assert_eq!(filters, ["all", "uncaught"]);
        assert!(JsDebug.launcher());
    }
}
