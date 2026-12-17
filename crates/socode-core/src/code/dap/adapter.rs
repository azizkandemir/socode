//! The debug adapters the app knows and what each can debug. An adapter says
//! how its process is started from a checkout's toolchain and turns a process
//! to run into the launch request that debugs it. Python (debugpy) is here;
//! Go (Delve) and Node.js (js-debug) are in `delve.rs` and `js_debug.rs`.
//! Another language is one more implementation of `Adapter` in the registry.
use super::breakpoints::ExceptionFilters;
use super::client::{AdapterStart, Transport};
use super::delve::Delve;
use super::js_debug::JsDebug;
use super::types::DapError;
use crate::code::environments::{
    apply_interpreter_environment, toolchain_environment_for_interpreter,
};
use crate::code::run::{command_file_name, is_python_command, resolve_interpreter_path};
use crate::code::spawn::Spawn;
use crate::code::toolchain::Toolchain;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

/// Where the debuggee's input and output go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Console {
    /// The adapter asks for the debuggee to be started in a terminal of the
    /// app (`SessionEvent::RunInTerminal`); its output is that terminal's.
    #[default]
    IntegratedTerminal,
    /// The adapter starts the debuggee itself and its output arrives as
    /// session output. For callers without a terminal: agents and tests.
    InternalConsole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchOptions {
    pub console: Console,
    /// Step through and stop in the project's own code only.
    pub just_my_code: bool,
    pub stop_on_entry: bool,
    /// Debug the processes the debuggee starts, as child sessions.
    pub subprocesses: bool,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            console: Console::default(),
            just_my_code: true,
            stop_on_entry: false,
            subprocesses: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    Launch,
    Attach,
}

/// What to debug, ready to send to an adapter.
#[derive(Clone, Debug, PartialEq)]
pub struct DebugRequest {
    /// The id of the adapter in the registry.
    pub adapter: &'static str,
    pub kind: RequestKind,
    /// Shown on the session's tab.
    pub label: String,
    /// The folder the adapter runs in.
    pub cwd: PathBuf,
    /// The arguments of the `launch` or `attach` request.
    pub arguments: Map<String, Value>,
}

impl DebugRequest {
    /// Whether the debuggee is to be started in a terminal of the app.
    pub fn uses_terminal(&self) -> bool {
        self.arguments.get("console").and_then(Value::as_str) == Some("integratedTerminal")
    }
}

pub trait Adapter: Send + Sync {
    fn id(&self) -> &'static str;

    /// The adapter process for this toolchain, or which tool is missing.
    /// May run the interpreter briefly; not for the interface thread.
    fn locate(&self, toolchain: &Toolchain, cwd: &Path) -> Result<AdapterStart, DapError>;

    /// The adapter process for `request`, defaulting to [`Self::locate`].
    /// May run the interpreter briefly; not for the interface thread.
    fn locate_for(
        &self,
        toolchain: &Toolchain,
        request: &DebugRequest,
    ) -> Result<AdapterStart, DapError> {
        self.locate(toolchain, &request.cwd)
    }

    /// Adjusts `request` with `toolchain` context before starting the session.
    fn prepare_request(&self, _request: &mut DebugRequest, _toolchain: &Toolchain) {}

    /// The request that debugs `spawn`, or `None` when this adapter cannot.
    fn launch(&self, spawn: &Spawn, options: &LaunchOptions) -> Option<DebugRequest>;

    /// The request that attaches to a running process, where supported.
    fn attach_to_process(
        &self,
        _pid: u32,
        _cwd: &Path,
        _options: &LaunchOptions,
    ) -> Option<DebugRequest> {
        None
    }

    /// The adapter's names for the store's exception filters.
    fn exception_filters(&self, filters: &ExceptionFilters) -> Vec<String>;

    /// The configuration of a child session carried by one of the adapter's
    /// own events, for adapters that predate `startDebugging`.
    fn child_from_event(&self, _event: &str, _body: &Value) -> Option<Map<String, Value>> {
        None
    }

    /// Where a child session with this configuration connects, when the
    /// configuration says so. Without it a child connects where its parent
    /// did: the adapter serves all its sessions on one port.
    fn child_endpoint(&self, _configuration: &Map<String, Value>) -> Option<(String, u16)> {
        None
    }

    /// Whether the session that launches only starts the program, and the
    /// debugging of it happens in child sessions the adapter asks for, as
    /// with js-debug. Such a session never stops and has no threads.
    fn launcher(&self) -> bool {
        false
    }

    /// The languages (as the editor names them) whose files this adapter
    /// can hold breakpoints in.
    fn languages(&self) -> &'static [&'static str];
}

static ADAPTERS: [&dyn Adapter; 3] = [&Debugpy, &Delve, &JsDebug];

/// What can be debugged, to finish "there is a debugger for ...".
pub const DEBUGGABLE: &str = "Python, Go and Node.js programs";

/// Whether some adapter holds breakpoints in files of `language`.
pub fn debugs(language: &str) -> bool {
    ADAPTERS
        .iter()
        .any(|adapter| adapter.languages().contains(&language))
}

/// A port nothing listens on, for an adapter that is told where to listen.
/// It is free when asked and the adapter takes it a moment later, so one
/// given out is not given again soon: the system may well name the same
/// port twice in that moment, and two sessions starting together would
/// then talk to each other's adapter.
pub(super) fn free_port() -> Result<u16, DapError> {
    static RECENT: Mutex<VecDeque<u16>> = Mutex::new(VecDeque::new());
    const REMEMBERED: usize = 64;
    let mut recent = RECENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut last = None;
    for _ in 0..REMEMBERED * 2 {
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .and_then(|listener| listener.local_addr())
            .map(|address| address.port())
            .map_err(|error| DapError::Start(format!("No local port is free: {error}.")))?;
        last = Some(port);
        if !recent.contains(&port) {
            break;
        }
    }
    let port = last.ok_or_else(|| DapError::Start("No local port is free.".into()))?;
    if recent.len() == REMEMBERED {
        recent.pop_front();
    }
    recent.push_back(port);
    Ok(port)
}

/// The last part of a command's path, without `.exe`.
pub(super) fn command_name(command: &str) -> &str {
    command_file_name(command)
}

/// A spawn's environment as a launch request carries it.
pub(super) fn env_object(spawn: &Spawn) -> Value {
    Value::Object(
        spawn
            .env
            .iter()
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect(),
    )
}

pub fn adapters() -> &'static [&'static dyn Adapter] {
    &ADAPTERS
}

pub fn adapter(id: &str) -> Option<&'static dyn Adapter> {
    ADAPTERS.iter().copied().find(|adapter| adapter.id() == id)
}

/// The debug request for a process to run, from the first adapter that can
/// debug it. `None` means the run cannot be debugged (yet).
pub fn derive(spawn: &Spawn, options: &LaunchOptions) -> Option<DebugRequest> {
    ADAPTERS
        .iter()
        .find_map(|adapter| adapter.launch(spawn, options))
}

/// The request that attaches to a running Python process. debugpy injects
/// itself with the system's debugger, which the system may refuse.
pub fn attach_to_process(pid: u32, cwd: &Path, options: &LaunchOptions) -> Option<DebugRequest> {
    ADAPTERS
        .iter()
        .find_map(|adapter| adapter.attach_to_process(pid, cwd, options))
}

/// Python, through debugpy's own adapter (`python -m debugpy.adapter`).
pub struct Debugpy;

pub const DEBUGPY: &str = "debugpy";

impl Adapter for Debugpy {
    fn id(&self) -> &'static str {
        DEBUGPY
    }

    fn locate(&self, toolchain: &Toolchain, cwd: &Path) -> Result<AdapterStart, DapError> {
        locate_debugpy(toolchain, cwd, None)
    }

    fn locate_for(
        &self,
        toolchain: &Toolchain,
        request: &DebugRequest,
    ) -> Result<AdapterStart, DapError> {
        if !request.cwd.is_dir() {
            return Err(DapError::Start(format!(
                "The working directory {} does not exist.",
                request.cwd.display()
            )));
        }
        let requested = requested_python(request);
        locate_debugpy(toolchain, &request.cwd, requested.as_deref())
    }

    fn prepare_request(&self, request: &mut DebugRequest, toolchain: &Toolchain) {
        let Some(explicit) = requested_python(request) else {
            return;
        };
        let resolved = explicit.to_string_lossy().into_owned();
        match request.arguments.get_mut("python") {
            Some(Value::String(path)) => *path = resolved,
            Some(Value::Array(items)) => {
                if let Some(first) = items.first_mut() {
                    *first = json!(resolved);
                }
            }
            _ => {}
        }
        let mut env: Vec<(String, String)> = request
            .arguments
            .get("env")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
            .collect();
        let before = env.len();
        apply_interpreter_environment(&explicit, &mut env, toolchain);
        if env.len() != before {
            let map = request
                .arguments
                .entry("env".to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(object) = map.as_object_mut() {
                for (key, value) in env.into_iter().skip(before) {
                    object.insert(key, json!(value));
                }
            }
        }
    }

    fn launch(&self, spawn: &Spawn, options: &LaunchOptions) -> Option<DebugRequest> {
        let target = python_target(spawn)?;
        let mut arguments = common_arguments(&spawn.label, options);
        arguments.insert("request".into(), json!("launch"));
        let (key, value) = match target.what {
            What::Program(path) => ("program", path),
            What::Module(name) => ("module", name),
            What::Code(code) => ("code", code),
        };
        arguments.insert(key.into(), json!(value));
        arguments.insert("args".into(), json!(target.args));
        arguments.insert("cwd".into(), json!(spawn.cwd));
        let env: Map<String, Value> = spawn
            .env
            .iter()
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect();
        arguments.insert("env".into(), Value::Object(env));
        if let Some(python) = target.interpreter {
            arguments.insert("python".into(), json!([python]));
        }
        if !target.interpreter_args.is_empty() {
            arguments.insert("pythonArgs".into(), json!(target.interpreter_args));
        }
        let console = match options.console {
            Console::IntegratedTerminal => "integratedTerminal",
            Console::InternalConsole => "internalConsole",
        };
        arguments.insert("console".into(), json!(console));
        // Without a terminal the output must come through the protocol.
        arguments.insert(
            "redirectOutput".into(),
            json!(options.console == Console::InternalConsole),
        );
        arguments.insert("stopOnEntry".into(), json!(options.stop_on_entry));
        Some(DebugRequest {
            adapter: DEBUGPY,
            kind: RequestKind::Launch,
            label: spawn.label.clone(),
            cwd: spawn.cwd.clone(),
            arguments,
        })
    }

    fn attach_to_process(
        &self,
        pid: u32,
        cwd: &Path,
        options: &LaunchOptions,
    ) -> Option<DebugRequest> {
        let label = format!("Process {pid}");
        let mut arguments = common_arguments(&label, options);
        arguments.insert("request".into(), json!("attach"));
        arguments.insert("processId".into(), json!(pid));
        Some(DebugRequest {
            adapter: DEBUGPY,
            kind: RequestKind::Attach,
            label,
            cwd: cwd.to_path_buf(),
            arguments,
        })
    }

    fn exception_filters(&self, filters: &ExceptionFilters) -> Vec<String> {
        let mut names = Vec::new();
        if filters.raised {
            names.push("raised".to_string());
        }
        if filters.uncaught {
            names.push("uncaught".to_string());
        }
        names
    }

    fn child_from_event(&self, event: &str, body: &Value) -> Option<Map<String, Value>> {
        // What debugpy sends to a client that did not announce `startDebugging`.
        (event == "debugpyAttach")
            .then(|| body.as_object().cloned())
            .flatten()
    }

    fn child_endpoint(&self, configuration: &Map<String, Value>) -> Option<(String, u16)> {
        let connect = configuration.get("connect")?;
        let host = connect.get("host").and_then(Value::as_str)?;
        let port = connect.get("port").and_then(Value::as_u64)?;
        Some((host.to_string(), u16::try_from(port).ok()?))
    }

    fn languages(&self) -> &'static [&'static str] {
        &["python"]
    }
}

fn requested_python(request: &DebugRequest) -> Option<PathBuf> {
    let raw = match request.arguments.get("python")? {
        Value::String(path) => path.as_str(),
        Value::Array(items) => items.first()?.as_str()?,
        _ => return None,
    };
    if raw.trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(resolve_interpreter_path(raw, &request.cwd)))
}

fn validate_interpreter(path: &Path) -> Result<(), DapError> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Err(DapError::Start(format!(
            "{} is a directory, not a Python interpreter.",
            path.display()
        ))),
        Ok(meta) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o111 == 0 {
                    return Err(DapError::Start(format!(
                        "The Python interpreter {} is not executable.",
                        path.display()
                    )));
                }
            }
            #[cfg(not(unix))]
            let _ = meta;
            Ok(())
        }
        Err(_) => {
            if std::fs::symlink_metadata(path).is_ok() {
                Err(DapError::Start(format!(
                    "The Python interpreter {} is a broken link.",
                    path.display()
                )))
            } else {
                Err(DapError::Start(format!(
                    "The Python interpreter {} was not found.",
                    path.display()
                )))
            }
        }
    }
}

/// Asked of the interpreter itself: only it knows what it can import.
fn can_import(
    python: &Path,
    cwd: &Path,
    env: &[(String, String)],
    module: &str,
) -> std::io::Result<std::process::ExitStatus> {
    let mut probe = Command::new(python);
    probe
        .args([
            "-c",
            &format!(
                "import importlib.util, sys; sys.exit(0 if importlib.util.find_spec('{module}') else 3)"
            ),
        ])
        .envs(env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if cwd.is_dir() {
        probe.current_dir(cwd);
    }
    crate::process::configure_child(&mut probe);
    crate::process::status(&mut probe)
}

fn format_hint_path(path: &Path) -> String {
    let shown = path.display().to_string();
    shlex::try_quote(&shown)
        .map(|quoted| quoted.into_owned())
        .unwrap_or(shown)
}

fn missing_debugpy_error(
    python: &Path,
    scope: &str,
    cwd: &Path,
    env: &[(String, String)],
) -> DapError {
    let shown = format_hint_path(python);
    // An environment made by `uv venv` has no pip to ask.
    let hint = match can_import(python, cwd, env, "pip") {
        Ok(status) if !status.success() => {
            format!("Install it in {scope}: uv pip install --python {shown} debugpy")
        }
        _ => format!("Install it in {scope}: {shown} -m pip install debugpy"),
    };
    DapError::ToolMissing {
        tool: DEBUGPY.into(),
        hint,
    }
}

fn adapter_start(python: PathBuf, cwd: &Path, env: Vec<(String, String)>) -> AdapterStart {
    AdapterStart {
        program: python,
        args: vec!["-m".into(), "debugpy.adapter".into()],
        cwd: cwd.to_path_buf(),
        env,
        transport: Transport::Stdio,
    }
}

fn locate_debugpy(
    toolchain: &Toolchain,
    cwd: &Path,
    requested: Option<&Path>,
) -> Result<AdapterStart, DapError> {
    if let Some(explicit) = requested {
        validate_interpreter(explicit)?;
        let action_env = toolchain_environment_for_interpreter(explicit, toolchain);
        match can_import(explicit, cwd, &action_env, DEBUGPY) {
            Ok(status) if status.success() => {
                return Ok(adapter_start(explicit.to_path_buf(), cwd, action_env));
            }
            Ok(_) => {
                // If the action's environment lacks debugpy, reuse the project's
                // virtual environment as the adapter interpreter when it has
                // debugpy (the debuggee still runs under the action's interpreter).
                // Never fall back to a system Python outside the project.
                if let Some(project_python) = toolchain
                    .venv_python()
                    .filter(|project_python| project_python != explicit)
                {
                    if can_import(&project_python, cwd, &toolchain.environment, DEBUGPY)
                        .is_ok_and(|status| status.success())
                    {
                        return Ok(adapter_start(
                            project_python,
                            cwd,
                            toolchain.environment.clone(),
                        ));
                    }
                }
                return Err(missing_debugpy_error(
                    explicit,
                    "the action's environment",
                    cwd,
                    &action_env,
                ));
            }
            Err(error) => {
                return Err(DapError::Start(format!(
                    "Could not run {}: {error}.",
                    explicit.display()
                )));
            }
        }
    }

    let python = toolchain.python().ok_or_else(|| DapError::ToolMissing {
        tool: "python".into(),
        hint: "Create a virtual environment in the project or put python3 on the PATH.".into(),
    })?;
    match can_import(&python, cwd, &toolchain.environment, DEBUGPY) {
        Ok(status) if status.success() => {
            Ok(adapter_start(python, cwd, toolchain.environment.clone()))
        }
        Ok(_) => Err(missing_debugpy_error(
            &python,
            "the project's environment",
            cwd,
            &toolchain.environment,
        )),
        Err(error) => Err(DapError::Start(format!(
            "Could not run {}: {error}.",
            python.display()
        ))),
    }
}

fn common_arguments(label: &str, options: &LaunchOptions) -> Map<String, Value> {
    let mut arguments = Map::new();
    arguments.insert("name".into(), json!(label));
    arguments.insert("type".into(), json!("python"));
    arguments.insert("justMyCode".into(), json!(options.just_my_code));
    arguments.insert("subProcess".into(), json!(options.subprocesses));
    arguments
}

enum What {
    Program(String),
    Module(String),
    Code(String),
}

struct PythonTarget {
    /// Set when the spawn names an interpreter by path; otherwise the
    /// adapter's own interpreter runs the debuggee.
    interpreter: Option<String>,
    interpreter_args: Vec<String>,
    what: What,
    args: Vec<String>,
}

fn sibling_python(runner_path: &Path) -> Option<String> {
    let folder = runner_path.parent()?;
    ["python", "python3", "python.exe"]
        .iter()
        .map(|name| folder.join(name))
        .find(|candidate| candidate.is_file())
        .map(|path| path.to_string_lossy().into_owned())
}

/// Reads a command line the way the interpreter would, as far as needed to
/// find what it runs.
fn python_target(spawn: &Spawn) -> Option<PythonTarget> {
    let name = command_name(&spawn.command);
    if matches!(name, "pytest" | "py.test") {
        let interpreter = spawn
            .command
            .contains(['/', '\\'])
            .then(|| {
                let resolved = resolve_interpreter_path(&spawn.command, &spawn.cwd);
                sibling_python(Path::new(&resolved))
            })
            .flatten();
        return Some(PythonTarget {
            interpreter,
            interpreter_args: Vec::new(),
            what: What::Module("pytest".into()),
            args: spawn.args.clone(),
        });
    }
    if !is_python_command(&spawn.command) {
        return None;
    }
    let interpreter = spawn
        .command
        .contains(['/', '\\'])
        .then(|| resolve_interpreter_path(&spawn.command, &spawn.cwd));
    let mut interpreter_args = Vec::new();
    let mut rest = spawn.args.iter();
    let what = loop {
        let argument = rest.next()?;
        match argument.as_str() {
            "-m" => break What::Module(rest.next()?.clone()),
            "-c" => break What::Code(rest.next()?.clone()),
            // Options that take a value of their own.
            "-X" | "-W" => {
                interpreter_args.push(argument.clone());
                interpreter_args.push(rest.next()?.clone());
            }
            // Reading the program from standard input cannot be debugged.
            "-" => return None,
            option if option.starts_with('-') => {
                if let Some(module) = option.strip_prefix("-m") {
                    break What::Module(module.to_string());
                }
                interpreter_args.push(argument.clone());
            }
            _ => break What::Program(argument.clone()),
        }
    };
    // debugpy cannot debug itself, and a spawn that already runs under it
    // is not a plain program any more.
    if matches!(&what, What::Module(module) if module == "debugpy" || module.starts_with("debugpy."))
    {
        return None;
    }
    Some(PythonTarget {
        interpreter,
        interpreter_args,
        what,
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

    #[test]
    fn python_runs_become_launch_requests() {
        // command, args, the key and value of what runs, its args, python args
        type Case<'a> = (
            &'a str,
            &'a [&'a str],
            &'a str,
            &'a str,
            &'a [&'a str],
            &'a [&'a str],
        );
        let cases: &[Case] = &[
            (
                "python",
                &["app.py", "--port", "8000"],
                "program",
                "app.py",
                &["--port", "8000"],
                &[],
            ),
            (
                "python3",
                &["-m", "http.server", "9000"],
                "module",
                "http.server",
                &["9000"],
                &[],
            ),
            (
                "/p/.venv/bin/python",
                &["-u", "app.py"],
                "program",
                "app.py",
                &[],
                &["-u"],
            ),
            (
                "python3.12",
                &["-X", "dev", "-W", "error", "-m", "pkg"],
                "module",
                "pkg",
                &[],
                &["-X", "dev", "-W", "error"],
            ),
            (
                "python",
                &["-mpkg.tool", "x"],
                "module",
                "pkg.tool",
                &["x"],
                &[],
            ),
            (
                "python",
                &["-c", "print(1)", "a"],
                "code",
                "print(1)",
                &["a"],
                &[],
            ),
            (
                "pytest",
                &["tests/test_a.py::test_one", "-x"],
                "module",
                "pytest",
                &["tests/test_a.py::test_one", "-x"],
                &[],
            ),
            ("/p/.venv/bin/py.test", &[], "module", "pytest", &[], &[]),
            (
                "python",
                &["-m", "pytest", "-k", "name"],
                "module",
                "pytest",
                &["-k", "name"],
                &[],
            ),
            (
                "C:\\venv\\Scripts\\python.exe",
                &["app.py"],
                "program",
                "app.py",
                &[],
                &[],
            ),
        ];
        for (command, args, key, value, rest, python_args) in cases {
            let request = derive(&spawn(command, args), &LaunchOptions::default())
                .unwrap_or_else(|| panic!("{command} {args:?}"));
            let arguments = &request.arguments;
            assert_eq!(request.kind, RequestKind::Launch);
            assert_eq!(request.adapter, DEBUGPY);
            assert_eq!(arguments[*key], json!(value), "{command} {args:?}");
            assert_eq!(arguments["args"], json!(rest), "{command} {args:?}");
            assert_eq!(
                arguments.get("pythonArgs").cloned().unwrap_or(json!([])),
                json!(python_args)
            );
            for other in ["program", "module", "code"] {
                assert_eq!(arguments.contains_key(other), other == *key);
            }
            assert_eq!(arguments["cwd"], json!("/p"));
            assert_eq!(arguments["env"], json!({ "MODE": "test" }));
            assert_eq!(arguments["justMyCode"], json!(true));
            assert_eq!(arguments["console"], json!("integratedTerminal"));
            assert_eq!(arguments["redirectOutput"], json!(false));
            assert_eq!(arguments["request"], json!("launch"));
            assert!(request.uses_terminal());
            // Only an interpreter named by path is passed on.
            let named = command.contains(['/', '\\']) && !command.ends_with("py.test");
            assert_eq!(arguments.contains_key("python"), named, "{command}");
        }
    }

    #[test]
    fn other_runs_cannot_be_debugged() {
        let cases: &[(&str, &[&str])] = &[
            ("node", &["-e", "1"]),
            ("python", &[]),
            ("python", &["-"]),
            ("python", &["-m"]),
            ("python", &["-V"]),
            ("python", &["-m", "debugpy", "--listen", "5678", "app.py"]),
            ("pythonista", &["app.py"]),
            ("uv", &["run", "python", "app.py"]),
            ("cargo", &["test"]),
            ("./abşcde", &["app.py"]),
            ("ş.exe", &["app.py"]),
            ("./pythoş", &["app.py"]),
        ];
        for (command, args) in cases {
            assert!(
                derive(&spawn(command, args), &LaunchOptions::default()).is_none(),
                "{command} {args:?}"
            );
        }
    }

    #[test]
    fn options_shape_the_request() {
        let options = LaunchOptions {
            console: Console::InternalConsole,
            just_my_code: false,
            stop_on_entry: true,
            subprocesses: false,
        };
        let request = derive(&spawn("python", &["app.py"]), &options).unwrap();
        assert_eq!(request.arguments["console"], json!("internalConsole"));
        assert_eq!(request.arguments["redirectOutput"], json!(true));
        assert_eq!(request.arguments["justMyCode"], json!(false));
        assert_eq!(request.arguments["stopOnEntry"], json!(true));
        assert_eq!(request.arguments["subProcess"], json!(false));
        assert!(!request.uses_terminal());

        let attach = attach_to_process(4242, Path::new("/p"), &options).unwrap();
        assert_eq!(attach.kind, RequestKind::Attach);
        assert_eq!(attach.arguments["processId"], json!(4242));
        assert_eq!(attach.arguments["request"], json!("attach"));
    }

    #[test]
    fn exception_filters_and_child_endpoints_are_debugpys() {
        let adapter = adapter(DEBUGPY).unwrap();
        assert!(adapters().len() == 3 && super::adapter("lldb").is_none());
        assert!(debugs("go") && debugs("typescript") && !debugs("rust"));
        assert_eq!(
            adapter.exception_filters(&ExceptionFilters::default()),
            ["uncaught"]
        );
        let body = json!({ "request": "attach", "subProcessId": 7,
            "connect": { "host": "127.0.0.1", "port": 5001 } });
        let configuration = adapter.child_from_event("debugpyAttach", &body).unwrap();
        assert_eq!(
            adapter.child_endpoint(&configuration),
            Some(("127.0.0.1".into(), 5001))
        );
        assert!(adapter.child_from_event("output", &body).is_none());
    }

    #[test]
    fn a_missing_debugpy_is_named_with_what_to_install() {
        // A stand-in interpreter that cannot import anything.
        if !cfg!(unix) {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join(".venv/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("activate"), "").unwrap();
        // It cannot import debugpy, but has pip, as a `venv` makes it.
        std::fs::write(
            bin.join("python"),
            "#!/bin/sh\ncase \"$2\" in *\"'pip'\"*) exit 0;; esac\nexit 3\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(bin.join("python"), mode).unwrap();
        }
        let toolchain = Toolchain::with_search_path(
            &crate::terminal_setup::TerminalSetup::default(),
            root.path(),
            root.path(),
            "/usr/bin:/bin",
        );
        match Debugpy.locate(&toolchain, root.path()) {
            Err(DapError::ToolMissing { tool, hint }) => {
                assert_eq!(tool, "debugpy");
                assert!(hint.contains("-m pip install debugpy"), "{hint}");
            }
            other => panic!("{other:?}"),
        }
        // Without pip too (`uv venv`), the hint is uv's.
        std::fs::write(bin.join("python"), "#!/bin/sh\nexit 3\n").unwrap();
        match Debugpy.locate(&toolchain, root.path()) {
            Err(DapError::ToolMissing { hint, .. }) => {
                assert!(hint.contains("uv pip install --python "), "{hint}");
                assert!(hint.ends_with(" debugpy"), "{hint}");
            }
            other => panic!("{other:?}"),
        }
        let none = Toolchain::default();
        assert!(matches!(
            Debugpy.locate(&none, root.path()),
            Err(DapError::ToolMissing { tool, .. }) if tool == "python"
        ));
    }

    #[cfg(unix)]
    fn make_fake_python(path: &Path, has_debugpy: bool, has_pip: bool) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let debugpy_code = if has_debugpy { 0 } else { 3 };
        let pip_code = if has_pip { 0 } else { 3 };
        let script = format!(
            "#!/bin/sh\ncase \"$2\" in\n  *\"'debugpy'\"*) exit {debugpy_code};;\n  *\"'pip'\"*) exit {pip_code};;\nesac\nexit 0\n"
        );
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn relative_and_explicit_python_targets_resolve_against_spawn_cwd() {
        // command, arguments, folder, debug target key, debug target, remaining arguments
        type Case<'a> = (
            &'a str,
            &'a [&'a str],
            &'a str,
            &'a str,
            &'a str,
            &'a [&'a str],
        );
        let cases: &[Case] = &[
            (
                "./venv3.14/bin/python",
                &["-m", "flask", "run", "--host=0.0.0.0", "--port=5000"],
                "/p/backend",
                "module",
                "flask",
                &["run", "--host=0.0.0.0", "--port=5000"],
            ),
            (
                "./venv3.14/bin/python",
                &["app.py", "--debug"],
                "/p/my app",
                "program",
                "app.py",
                &["--debug"],
            ),
            (
                "./venv3.14/bin/python",
                &["-m", "pytest", "-k", "test_one"],
                "/p",
                "module",
                "pytest",
                &["-k", "test_one"],
            ),
            (
                "../venv3.14/bin/python",
                &["-m", "my_module", "arg1"],
                "/p/sub",
                "module",
                "my_module",
                &["arg1"],
            ),
        ];
        for (command, args, cwd, key, value, rest) in cases {
            let spawn = Spawn {
                label: "Run".into(),
                command: (*command).into(),
                args: args.iter().map(|arg| arg.to_string()).collect(),
                cwd: PathBuf::from(cwd),
                env: vec![("FLASK_APP".into(), "app.py".into())],
            };
            let request = derive(&spawn, &LaunchOptions::default()).unwrap();
            assert_eq!(request.arguments[*key], json!(value));
            assert_eq!(request.arguments["args"], json!(rest));
            let expected_python = resolve_interpreter_path(command, Path::new(cwd));
            assert_eq!(request.arguments["python"], json!([expected_python]));
            assert_eq!(request.arguments["env"], json!({ "FLASK_APP": "app.py" }));
        }
    }

    #[cfg(unix)]
    #[test]
    fn locate_for_uses_the_actions_interpreter_without_requiring_system_debugpy() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("my project");
        std::fs::create_dir_all(&project).unwrap();

        // System python has NO debugpy.
        let sys_bin = root.path().join("sys/bin");
        make_fake_python(&sys_bin.join("python3"), false, true);

        // Action's custom venv (with a non-standard name and spaces in parent) HAS debugpy.
        let action_python = project.join("venv3.14/bin/python");
        make_fake_python(&action_python, true, true);

        let toolchain = Toolchain::with_search_path(
            &crate::terminal_setup::TerminalSetup::default(),
            &project,
            &project,
            &sys_bin.to_string_lossy(),
        );
        // Automatic discovery does not see venv3.14, so toolchain falls back to system python3.
        assert_eq!(toolchain.venv, None);
        assert_eq!(toolchain.python(), Some(sys_bin.join("python3")));

        let spawn = Spawn {
            label: "Flask".into(),
            command: "./venv3.14/bin/python".into(),
            args: vec!["-m".into(), "flask".into(), "run".into()],
            cwd: project.clone(),
            env: vec![("FLASK_APP".into(), "app.py".into())],
        };
        let request = derive(&spawn, &LaunchOptions::default()).unwrap();
        assert_eq!(
            request.arguments["python"],
            json!([action_python.to_string_lossy()])
        );

        let start = Debugpy.locate_for(&toolchain, &request).unwrap();
        assert_eq!(start.program, action_python);
        assert_eq!(start.args, ["-m", "debugpy.adapter"]);
        assert_eq!(start.cwd, project);
    }

    #[cfg(unix)]
    #[test]
    fn locate_for_uses_project_venv_as_adapter_when_action_venv_lacks_debugpy() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();

        // Project .venv has debugpy.
        std::fs::create_dir_all(project.join(".venv/bin")).unwrap();
        std::fs::write(project.join(".venv/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        let project_python = project.join(".venv/bin/python");
        make_fake_python(&project_python, true, true);

        // Action's venv3.14 does NOT have debugpy.
        let action_python = project.join("venv3.14/bin/python");
        make_fake_python(&action_python, false, true);

        let toolchain = Toolchain::with_search_path(
            &crate::terminal_setup::TerminalSetup::default(),
            &project,
            &project,
            "/usr/bin:/bin",
        );
        assert_eq!(toolchain.venv_python(), Some(project_python.clone()));

        let spawn = Spawn {
            label: "Flask".into(),
            command: "./venv3.14/bin/python".into(),
            args: vec!["-m".into(), "flask".into(), "run".into()],
            cwd: project.clone(),
            env: Vec::new(),
        };
        let request = derive(&spawn, &LaunchOptions::default()).unwrap();
        // Adapter runs under project's .venv, debuggee still runs under action's venv3.14.
        let start = Debugpy.locate_for(&toolchain, &request).unwrap();
        assert_eq!(start.program, project_python);
        assert_eq!(
            request.arguments["python"],
            json!([action_python.to_string_lossy()])
        );
    }

    #[cfg(unix)]
    #[test]
    fn locate_for_reports_missing_debugpy_in_action_env_without_falling_back_to_system() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("my app");
        std::fs::create_dir_all(&project).unwrap();

        // System python HAS debugpy, but there is no project venv.
        let sys_bin = root.path().join("sys/bin");
        make_fake_python(&sys_bin.join("python3"), true, true);

        // Action's venv3.14 has NO debugpy (with pip, then without pip).
        let action_python = project.join("venv3.14/bin/python");
        make_fake_python(&action_python, false, true);

        let toolchain = Toolchain::with_search_path(
            &crate::terminal_setup::TerminalSetup::default(),
            &project,
            &project,
            &sys_bin.to_string_lossy(),
        );
        let spawn = Spawn {
            label: "Flask".into(),
            command: "./venv3.14/bin/python".into(),
            args: vec!["-m".into(), "flask".into(), "run".into()],
            cwd: project.clone(),
            env: Vec::new(),
        };
        let request = derive(&spawn, &LaunchOptions::default()).unwrap();
        match Debugpy.locate_for(&toolchain, &request) {
            Err(DapError::ToolMissing { tool, hint }) => {
                assert_eq!(tool, "debugpy");
                assert!(hint.contains("action's environment"), "{hint}");
                assert!(hint.contains("venv3.14/bin/python"), "{hint}");
                assert!(hint.contains("-m pip install debugpy"), "{hint}");
                // Space in path is quoted so copy/paste works.
                assert!(hint.contains('\''), "{hint}");
            }
            other => panic!("expected missing debugpy for action env, got {other:?}"),
        }

        // Without pip (`uv venv`), hint suggests uv pip install targeting action's interpreter.
        make_fake_python(&action_python, false, false);
        match Debugpy.locate_for(&toolchain, &request) {
            Err(DapError::ToolMissing { hint, .. }) => {
                assert!(hint.contains("uv pip install --python "), "{hint}");
                assert!(hint.contains("venv3.14/bin/python"), "{hint}");
            }
            other => panic!("expected uv hint, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn locate_for_rejects_missing_or_invalid_interpreters_and_bad_cwd() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let sys_bin = root.path().join("sys/bin");
        make_fake_python(&sys_bin.join("python3"), true, true);
        let toolchain = Toolchain::with_search_path(
            &crate::terminal_setup::TerminalSetup::default(),
            &project,
            &project,
            &sys_bin.to_string_lossy(),
        );

        // Missing interpreter: never falls back to system python3.
        let missing = derive(
            &Spawn {
                label: "Run".into(),
                command: "./missing/bin/python".into(),
                args: vec!["app.py".into()],
                cwd: project.clone(),
                env: Vec::new(),
            },
            &LaunchOptions::default(),
        )
        .unwrap();
        let err = Debugpy.locate_for(&toolchain, &missing).unwrap_err();
        assert!(
            matches!(&err, DapError::Start(msg) if msg.contains("missing/bin/python") && msg.contains("was not found")),
            "{err:?}"
        );

        // Directory instead of executable.
        let dir_py = project.join("dir_venv/bin/python");
        std::fs::create_dir_all(&dir_py).unwrap();
        let dir_req = derive(
            &Spawn {
                label: "Run".into(),
                command: "./dir_venv/bin/python".into(),
                args: vec!["app.py".into()],
                cwd: project.clone(),
                env: Vec::new(),
            },
            &LaunchOptions::default(),
        )
        .unwrap();
        let err = Debugpy.locate_for(&toolchain, &dir_req).unwrap_err();
        assert!(
            matches!(&err, DapError::Start(msg) if msg.contains("directory")),
            "{err:?}"
        );

        // Non-executable file.
        let nonexec = project.join("noexec/bin/python");
        std::fs::create_dir_all(nonexec.parent().unwrap()).unwrap();
        std::fs::write(&nonexec, "").unwrap();
        std::fs::set_permissions(&nonexec, std::fs::Permissions::from_mode(0o644)).unwrap();
        let nonexec_req = derive(
            &Spawn {
                label: "Run".into(),
                command: "./noexec/bin/python".into(),
                args: vec!["app.py".into()],
                cwd: project.clone(),
                env: Vec::new(),
            },
            &LaunchOptions::default(),
        )
        .unwrap();
        let err = Debugpy.locate_for(&toolchain, &nonexec_req).unwrap_err();
        assert!(
            matches!(&err, DapError::Start(msg) if msg.contains("not executable")),
            "{err:?}"
        );

        // Broken symlink.
        let broken = project.join("broken/bin/python");
        std::fs::create_dir_all(broken.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(root.path().join("gone"), &broken).unwrap();
        let broken_req = derive(
            &Spawn {
                label: "Run".into(),
                command: "./broken/bin/python".into(),
                args: vec!["app.py".into()],
                cwd: project.clone(),
                env: Vec::new(),
            },
            &LaunchOptions::default(),
        )
        .unwrap();
        let err = Debugpy.locate_for(&toolchain, &broken_req).unwrap_err();
        assert!(
            matches!(&err, DapError::Start(msg) if msg.contains("broken link")),
            "{err:?}"
        );

        // Invalid working directory.
        let bad_cwd = derive(
            &Spawn {
                label: "Run".into(),
                command: "python".into(),
                args: vec!["app.py".into()],
                cwd: project.join("no-such-folder"),
                env: Vec::new(),
            },
            &LaunchOptions::default(),
        )
        .unwrap();
        let err = Debugpy.locate_for(&toolchain, &bad_cwd).unwrap_err();
        assert!(
            matches!(&err, DapError::Start(msg) if msg.contains("working directory") && msg.contains("does not exist")),
            "{err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_pytest_path_in_a_venv_uses_its_sibling_python() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("venv3.14/bin");
        let python = bin.join("python");
        let pytest = bin.join("pytest");
        make_fake_python(&python, true, true);
        std::fs::write(&pytest, "#!/bin/sh\n").unwrap();
        let spawn = Spawn {
            label: "Tests".into(),
            command: "./venv3.14/bin/pytest".into(),
            args: vec!["-q".into()],
            cwd: root.path().to_path_buf(),
            env: Vec::new(),
        };
        let request = derive(&spawn, &LaunchOptions::default()).unwrap();
        assert_eq!(request.arguments["module"], json!("pytest"));
        assert_eq!(request.arguments["args"], json!(["-q"]));
        assert_eq!(
            request.arguments["python"],
            json!([python.to_string_lossy()])
        );
    }

    #[cfg(unix)]
    #[test]
    fn prepare_request_preserves_action_env_and_applies_explicit_venv_vars() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let action_venv = project.join("venv3.14");
        let project_venv = project.join(".venv");
        let action_py = action_venv.join("bin/python");
        let project_py = project_venv.join("bin/python");
        std::fs::create_dir_all(action_venv.join("bin")).unwrap();
        std::fs::write(action_venv.join("pyvenv.cfg"), "version = 3.14.0\n").unwrap();
        make_fake_python(&action_py, true, true);
        std::fs::create_dir_all(project_venv.join("bin")).unwrap();
        std::fs::write(project_venv.join("pyvenv.cfg"), "version = 3.12.0\n").unwrap();
        make_fake_python(&project_py, true, true);

        let search_path =
            std::env::join_paths([project_venv.join("bin"), PathBuf::from("/usr/bin")])
                .unwrap()
                .to_string_lossy()
                .into_owned();
        let toolchain = Toolchain {
            venv: Some(project_venv.clone()),
            search_path: search_path.clone(),
            environment: vec![
                (
                    "VIRTUAL_ENV".into(),
                    project_venv.to_string_lossy().into_owned(),
                ),
                ("PATH".into(), search_path),
            ],
        };

        let spawn = Spawn {
            label: "Flask".into(),
            command: "./venv3.14/bin/python".into(),
            args: vec![
                "-m".into(),
                "flask".into(),
                "run".into(),
                "--host=0.0.0.0".into(),
                "--port=5000".into(),
            ],
            cwd: project.clone(),
            env: vec![
                ("FLASK_APP".into(), "hydra_aziz.py".into()),
                ("FLASK_ENV".into(), "development".into()),
                ("FLASK_DEBUG".into(), "0".into()),
            ],
        };
        let mut request = derive(&spawn, &LaunchOptions::default()).unwrap();
        Debugpy.prepare_request(&mut request, &toolchain);
        // Idempotent when called a second time.
        let snapshot = request.arguments.clone();
        Debugpy.prepare_request(&mut request, &toolchain);
        assert_eq!(request.arguments, snapshot);

        let env = request.arguments["env"].as_object().unwrap();
        assert_eq!(env["FLASK_APP"], json!("hydra_aziz.py"));
        assert_eq!(env["FLASK_ENV"], json!("development"));
        assert_eq!(env["FLASK_DEBUG"], json!("0"));
        assert_eq!(env["VIRTUAL_ENV"], json!(action_venv.to_string_lossy()));
        let path_entries: Vec<PathBuf> =
            std::env::split_paths(env["PATH"].as_str().unwrap()).collect();
        assert_eq!(path_entries.first(), Some(&action_venv.join("bin")));
        assert!(!path_entries.contains(&project_venv.join("bin")));

        // User-supplied VIRTUAL_ENV / PATH are preserved untouched.
        let mut custom_request = derive(
            &Spawn {
                env: vec![
                    ("VIRTUAL_ENV".into(), "/custom/venv".into()),
                    ("PATH".into(), "/custom/bin".into()),
                ],
                ..spawn
            },
            &LaunchOptions::default(),
        )
        .unwrap();
        Debugpy.prepare_request(&mut custom_request, &toolchain);
        let custom_env = custom_request.arguments["env"].as_object().unwrap();
        assert_eq!(custom_env["VIRTUAL_ENV"], json!("/custom/venv"));
        assert_eq!(custom_env["PATH"], json!("/custom/bin"));

        // Adapter spawned for the action's interpreter also gets action_venv's env.
        let start = Debugpy.locate_for(&toolchain, &request).unwrap();
        let adapter_env: std::collections::HashMap<_, _> = start.env.into_iter().collect();
        assert_eq!(PathBuf::from(&adapter_env["VIRTUAL_ENV"]), action_venv);
    }
}
